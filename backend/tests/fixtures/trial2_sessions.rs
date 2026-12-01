//! Session admission and progress across completed input batches.
use std::{
  collections::BTreeSet,
  fs,
  path::PathBuf,
  time::{Duration, UNIX_EPOCH},
};

use super::*;

fn session_path(phase: &Path, step: &str, n: i32) -> PathBuf {
  phase.join(format!("{step}-{n}-550e8400-e29b-41d4-a716-{n:012}.jsonl"))
}

fn phase_dir(files: &RunFixture) -> PathBuf {
  let phase = files.run_dir(SLUG).join("logs/phase1-execution");
  fs::create_dir_all(&phase).unwrap();
  phase
}

fn iterations(window: &Window) -> Vec<i32> {
  use takt_dash_backend::takt_dash::v1::RunLogRecord;
  window
    .records
    .iter()
    .map(|bytes| RunLogRecord::decode(bytes.as_slice()).unwrap())
    .filter(|row| row.source == "session")
    .map(|row| row.iteration.unwrap())
    .collect()
}

#[tokio::test]
async fn non_provider_rows_do_not_consume_a_sequence_or_inflate_activity() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let (before, _) = read(&svc, None).await;
  let path = session_path(&phase_dir(&files), "plan", 1);
  let data = format!(
    "{}\n{}\n{}",
    json!({"kind":"content_chunk", "iteration":1}),
    json!({"kind":"provider_event","event":"not an object","iteration":2}),
    session_row("plan", 3)
  );
  fs::write(path, data).unwrap();
  let (after, activity) = read(&svc, Some(&before)).await;
  assert_eq!(activity, 1);
  assert!(!after.reset && after.epoch == before.epoch);
  assert_eq!((after.records.len(), after.next - before.next), (1, 1), "only the provider event receives a sequence");
  assert_eq!(iterations(&after), [3]);
  let (quiet, count) = read(&svc, Some(&after)).await;
  assert!(quiet.records.is_empty() && quiet.next == after.next && count == activity);
}

#[tokio::test]
async fn phase1_record_batches_resume_after_fifty_complete_rows() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let path = session_path(&phase_dir(&files), "plan", 1);
  fs::write(path, (1..=53).map(|i| session_row("plan", i)).collect::<String>()).unwrap();
  let (first, activity) = read(&svc, None).await;
  assert_eq!(activity, 50);
  assert_eq!(iterations(&first), (1..=50).collect::<Vec<_>>());
  let (delta, activity) = read(&svc, Some(&first)).await;
  assert_eq!((iterations(&delta), activity), (vec![51, 52, 53], 53));
  assert!(!delta.reset && delta.epoch == first.epoch && delta.next == first.next + 3);
}

#[tokio::test]
async fn new_phase1_records_start_at_the_tail_boundary_used_by_activity() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let path = session_path(&phase_dir(&files), "plan", 1);
  let mut input = session_row("plan", 1);
  // Two complete, fixed-width JSON lines in the tail. The preceding newline is exactly at boundary
  // - 1.
  for i in [2, 3] {
    let row = session_row("plan", i);
    input.push_str(&" ".repeat(32 * 1024 - row.len()));
    input.push_str(&row);
  }
  fs::write(path, input).unwrap();
  let (first, activity) = read(&svc, None).await;
  assert_eq!(activity, 2);
  assert_eq!(iterations(&first), [2, 3]);
}

#[tokio::test]
async fn new_phase1_tail_read_marks_history_omitted() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let path = session_path(&phase_dir(&files), "plan", 1);
  let mut input = session_row("plan", 1);
  for i in [2, 3] {
    let row = session_row("plan", i);
    input.push_str(&" ".repeat(32 * 1024 - row.len()));
    input.push_str(&row);
  }
  fs::write(path, input).unwrap();
  let (first, activity) = read(&svc, None).await;
  assert_eq!(activity, 2);
  assert_eq!(iterations(&first), [2, 3]);
  assert!(first.omitted, "skipping the head of a large phase1 session file sets history_omitted");
}

fn session_page(reader: &mut RunLogReader, run: &Path) -> (Vec<i64>, u64) {
  reader.begin_input_batch(None);
  let records = reader.read_session_records(run).records;
  let activity = reader.read_session_activity(run).tool_use_count;
  assert!(reader.end_input_batch());
  (records.into_iter().map(|row| row.record["iteration"].as_i64().unwrap()).collect(), activity)
}

#[test]
fn all_distinct_session_steps_make_progress_across_directory_pages() {
  let (harness, files) = fixture();
  let run = files.run_dir(SLUG);
  let phase = phase_dir(&files);
  let count = 80;
  for n in 1..=count {
    let step = format!("step-{n:02}");
    fs::write(session_path(&phase, &step, n), session_row(&step, n)).unwrap();
  }
  let mut reader = RunLogReader::new(harness.project_dir().into(), harness.home().into());
  let mut seen = BTreeSet::new();
  // Enough batches even for one new file per visit to each of the two pages.
  for _ in 0..count * 3 {
    let (rows, activity) = session_page(&mut reader, &run);
    assert!(rows.len() <= 3);
    for n in rows {
      assert!(seen.insert(n), "a file's only event was returned twice");
    }
    assert_eq!(activity, seen.len() as u64, "activity and records progress through the same files");
    if seen.len() == count as usize {
      break;
    }
  }
  assert_eq!(seen.len(), count as usize, "some steps never advanced across repeated directory walks");
}

#[test]
fn introduced_session_steps_make_progress_across_directory_pages_after_append() {
  let (harness, files) = fixture();
  let run = files.run_dir(SLUG);
  let phase = phase_dir(&files);
  let count = 80;
  let paths: Vec<_> = (1..=count)
    .map(|n| {
      let step = format!("step-{n:02}");
      let path = session_path(&phase, &step, n);
      fs::write(&path, session_row(&step, n)).unwrap();
      (path, step, n)
    })
    .collect();
  let mut reader = RunLogReader::new(harness.project_dir().into(), harness.home().into());
  let mut initial_seen = BTreeSet::new();
  for _ in 0..count * 3 {
    let (rows, _) = session_page(&mut reader, &run);
    initial_seen.extend(rows);
    if initial_seen.len() == count as usize {
      break;
    }
  }
  assert_eq!(initial_seen.len(), count as usize);

  for (path, step, n) in &paths {
    fs::OpenOptions::new().append(true).open(path).unwrap().write_all(session_row(step, 100 + n).as_bytes()).unwrap();
  }
  let mut appended_seen = BTreeSet::new();
  for _ in 0..count * 3 {
    let (rows, _) = session_page(&mut reader, &run);
    assert!(rows.len() <= 3);
    for n in rows {
      if n > 100 {
        appended_seen.insert(n);
      }
    }
    if appended_seen.len() == count as usize {
      break;
    }
  }
  assert_eq!(
    appended_seen.len(),
    count as usize,
    "introduced steps beyond the first three of each directory page must also receive appends"
  );
}

#[test]
fn already_introduced_files_progress_while_the_newest_two_trade_places() {
  let (harness, files) = fixture();
  let run = files.run_dir(SLUG);
  let phase = phase_dir(&files);
  let paths: Vec<_> = (1..=3).map(|i| session_path(&phase, "plan", i)).collect();
  let modify = |path: &Path, tick: u64| {
    fs::File::options()
      .write(true)
      .open(path)
      .unwrap()
      .set_modified(UNIX_EPOCH + Duration::from_secs(1_800_000_000 + tick))
      .unwrap();
  };
  for (i, path) in paths.iter().enumerate() {
    fs::write(path, session_row("plan", i as i32 + 1)).unwrap();
    modify(path, i as u64);
  }
  let mut reader = RunLogReader::new(harness.project_dir().into(), harness.home().into());
  let initial: Vec<_> = (0..3).flat_map(|_| session_page(&mut reader, &run).0).collect();
  assert_eq!(initial, [3, 2, 1]);
  for (i, path) in paths.iter().enumerate() {
    fs::OpenOptions::new()
      .append(true)
      .open(path)
      .unwrap()
      .write_all(session_row("plan", i as i32 + 11).as_bytes())
      .unwrap();
    modify(path, 10 - i as u64);
  }
  let mut seen = BTreeSet::new();
  for round in 0..12 {
    let path = &paths[round % 2];
    fs::OpenOptions::new()
      .append(true)
      .open(path)
      .unwrap()
      .write_all(session_row("plan", 20 + round as i32).as_bytes())
      .unwrap();
    modify(path, 20 + round as u64);
    let (records, activity) = session_page(&mut reader, &run);
    seen.extend(records);
    assert_eq!(activity, 3 + seen.len() as u64, "activity and records see the same pending events");
  }
  assert!(seen.contains(&11) && seen.contains(&12));
  assert!(seen.contains(&13), "the third introduced file never delivered its pending event");
}
