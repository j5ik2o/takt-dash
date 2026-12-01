//! Requested Rust heap bytes on the measured thread. No platform heap APIs or
//! process-wide RSS, and no allocations inside allocator callbacks.
use std::{
  alloc::{GlobalAlloc, Layout, System},
  cell::Cell,
  sync::{atomic::AtomicBool, Arc},
};

use takt_dash_backend::{
  domain::RunSlug,
  run_log::InitialRead,
  run_progress::{LogCursor, ProjectRunLogs, RunUpdatesV1},
};

use super::*;

#[derive(Clone, Copy, Default)]
struct Counts {
  largest_request: usize,
  freed:           usize,
  live_delta:      isize,
  peak_delta:      isize,
}
thread_local! {
  static ACTIVE: Cell<Option<Counts>> = const { Cell::new(None) };
}

fn note(update: impl FnOnce(&mut Counts)) {
  let _ = ACTIVE.try_with(|slot| {
    if let Some(mut counts) = slot.get() {
      update(&mut counts);
      slot.set(Some(counts));
    }
  });
}

fn track_request(p: *mut u8, old_size: usize, size: usize) -> *mut u8 {
  if !p.is_null() {
    note(|c| {
      c.largest_request = c.largest_request.max(size);
      c.live_delta += size as isize - old_size as isize;
      c.peak_delta = c.peak_delta.max(c.live_delta);
    });
  }
  p
}

fn start() {
  ACTIVE.with(|slot| assert!(slot.replace(Some(Counts::default())).is_none()));
}

fn stop() -> Counts {
  ACTIVE.with(|slot| slot.take().expect("the measurement must end on the thread that started it"))
}

struct MeasuredSystem;

#[global_allocator]
static ALLOCATOR: MeasuredSystem = MeasuredSystem;

unsafe impl GlobalAlloc for MeasuredSystem {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    track_request(unsafe { System.alloc(layout) }, 0, layout.size())
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    track_request(unsafe { System.alloc_zeroed(layout) }, 0, layout.size())
  }

  unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    track_request(unsafe { System.realloc(p, layout, size) }, layout.size(), size)
  }

  unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
    note(|c| {
      c.freed += layout.size();
      c.live_delta -= layout.size() as isize;
    });
    unsafe { System.dealloc(p, layout) };
  }
}

#[test]
fn decoded_short_rows_own_at_most_two_mib_before_projection() {
  let (harness, files) = fixture();
  let row = b"{\"type\":\"step_start\",\"step\":\"plan\"}\n";
  std::fs::write(files.body_log(SLUG), row.repeat(MIB / row.len())).unwrap();
  let mut reader = RunLogReader::with_initial_read(
    harness.project_dir().into(),
    harness.project_dir().join("worktrees"),
    takt_dash_backend::run_log::InitialRead::Tail(MIB as u64),
  );
  let batch = reader.read_body_log(&files.run_dir(SLUG));
  assert!(batch.bytes_read > 0 && !batch.records.is_empty());
  // Only this Vec and its owned JSON nodes/strings are destroyed here.
  // The file cursors, input buffers and any projected window are not charged.
  start();
  drop(batch.records);
  let bytes = stop().freed;
  assert!((1..=2 * MIB).contains(&bytes), "the decoded records alone held {bytes} heap bytes");
}

async fn largest_empty_poll_allocation(svc: &impl TaktDashService, cursor: &Window) -> usize {
  tokio::task::spawn_blocking(start).await.unwrap();
  let (reply, _) = read(svc, Some(cursor)).await;
  let counts = tokio::task::spawn_blocking(stop).await.unwrap();
  assert!(!reply.reset && reply.records.is_empty());
  assert_eq!((reply.epoch, reply.next), (cursor.epoch, cursor.next));
  counts.largest_request
}

fn check_empty_poll_work(largest: usize) {
  // Give even a combined allocation the full allowance for one input line
  // and one chunk. The response is empty and the window is already resident.
  let work = largest.saturating_sub(MIB + 64 * 1024);
  assert!(work <= 2 * MIB, "one empty-poll worker allocation requested {largest} bytes, at least {work} of work");
}

#[test]
fn an_empty_poll_of_a_confirmed_run_fits_the_worker_allocation_budget() {
  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let (harness, files) = fixture();
    let svc = service(&harness);
    let (mut cursor, _) = read(&svc, None).await;
    check_empty_poll_work(largest_empty_poll_allocation(&svc, &cursor).await);

    let row = step_start_record("plan", "workflow", 1, "2026-11-30T09:01:00Z", &["plan"]).to_string() + "\n";
    let group = row.repeat(4000);
    let mut file = std::fs::OpenOptions::new().append(true).open(files.body_log(SLUG)).unwrap();
    for _ in 0..6 {
      file.write_all(group.as_bytes()).unwrap();
      // Let implementations with smaller batches reach a confirmed empty delta.
      tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
          let (next, _) = read(&svc, Some(&cursor)).await;
          let quiet = !next.reset && next.records.is_empty() && next.next == cursor.next;
          cursor = next;
          if quiet {
            break;
          }
        }
      })
      .await
      .expect("the finite synthetic input should settle");
    }

    check_empty_poll_work(largest_empty_poll_allocation(&svc, &cursor).await);
  });
}

/// Measure the synchronous worker used by local v1 updates on one thread.
/// The existing history is the starting baseline. Keep both the new history
/// and its returned window alive at the end, and exclude any net growth.
fn measured_update(logs: &mut ProjectRunLogs, cursor: &mut Option<LogCursor>) -> (RunUpdatesV1, usize) {
  let slug = RunSlug::try_from(SLUG).unwrap();
  let guard = Arc::new(AtomicBool::new(true));
  start();
  let result = logs.read_updates_v1(&slug, *cursor, Some(guard));
  let counts = stop();
  let reply = result.unwrap();
  *cursor = Some(LogCursor { epoch: reply.epoch, sequence: reply.next });
  let transient = (counts.peak_delta - counts.live_delta.max(0)) as usize;
  // Allow the full input line and chunk even for a one-line append. This is a
  // lower bound on additional work, not a charge for resident run history.
  (reply, transient.saturating_sub(MIB + 64 * 1024))
}

#[test]
fn body_and_sidecar_decoding_share_one_worker_budget() {
  let (harness, files) = fixture();
  let body_row = "{\"type\":\"step_start\",\"step\":\"plan\"}\n";
  let side_row = "{\"event_type\":\"tool_use\",\"step\":\"side-control\"}\n";
  let body = files.body_log(SLUG);
  let sidecar = files.run_dir(SLUG).join("logs/session-provider-events.jsonl");
  // No workflow_start: these rows exercise decoding and projection without
  // also growing the confirmed history of starts.
  std::fs::write(&body, body_row.repeat(4000)).unwrap();
  std::fs::write(&sidecar, side_row.repeat(4000)).unwrap();
  let mut logs = ProjectRunLogs::with_initial_read(harness.project_dir().into(), InitialRead::Tail(MIB as u64));
  let mut cursor = None;
  let mut peak = 0;
  let mut last_sequence = 0;
  let mut saw_body = false;
  let mut saw_sidecar = false;
  for _ in 0..128 {
    let (reply, work) = measured_update(&mut logs, &mut cursor);
    peak = peak.max(work);
    if reply.records.is_empty() {
      assert_eq!(reply.next, last_sequence);
      continue;
    }
    saw_body |= reply.records.iter().any(|row| row.source() == "body" && row.kind() == "step_start");
    saw_sidecar |= reply.records.iter().any(|row| row.kind() == "tool_use");
    assert!(reply.next > last_sequence && reply.next <= 8000);
    assert_eq!(reply.records.last().unwrap().sequence(), reply.next);
    last_sequence = reply.next;
    if last_sequence == 8000 {
      break;
    }
  }
  assert_eq!(last_sequence, 8000, "the initial measured workload reached its end");
  assert!(saw_body && saw_sidecar, "both input sources appeared during the measured workload");
  // Confirm both inputs still make forward progress from the settled cursor.
  let epoch = cursor.unwrap().epoch;
  std::fs::OpenOptions::new().append(true).open(body).unwrap().write_all(body_row.as_bytes()).unwrap();
  std::fs::OpenOptions::new().append(true).open(sidecar).unwrap().write_all(side_row.as_bytes()).unwrap();
  let mut kinds = Vec::new();
  while kinds.len() < 2 {
    let (delta, _) = measured_update(&mut logs, &mut cursor);
    assert!(!delta.reset && delta.epoch == epoch && !delta.records.is_empty());
    kinds.extend(delta.records.iter().map(|record| record.kind().to_owned()));
  }
  kinds.sort();
  assert_eq!(kinds, ["step_start", "tool_use"]);
  assert!(peak <= 2 * MIB, "body and sidecar required at least {peak} temporary worker bytes");
}

#[test]
fn one_append_to_a_confirmed_history_fits_the_worker_budget() {
  let (harness, files) = fixture();
  let mut logs = ProjectRunLogs::with_initial_read(harness.project_dir().into(), InitialRead::Tail(MIB as u64));
  let mut cursor = None;
  let (initial, _) = measured_update(&mut logs, &mut cursor);
  assert!(initial.reset && initial.next == 1);
  let row = step_start_record("plan", "workflow", 1, "2026-11-30T09:01:00Z", &["plan"]).to_string() + "\n";
  let group = row.repeat(4000);
  let mut body = std::fs::OpenOptions::new().append(true).open(files.body_log(SLUG)).unwrap();
  for group_number in 1..=6 {
    body.write_all(group.as_bytes()).unwrap();
    loop {
      let previous = cursor.unwrap().sequence;
      let (reply, _) = measured_update(&mut logs, &mut cursor);
      assert_eq!(reply.epoch, initial.epoch);
      if reply.records.is_empty() {
        assert_eq!(previous, 1 + 4000 * group_number);
        assert_eq!(reply.next, previous);
        break;
      }
      assert!(reply.next > previous && reply.next <= 1 + 4000 * group_number);
    }
  }
  body.write_all(row.as_bytes()).unwrap();
  let (delta, work) = measured_update(&mut logs, &mut cursor);
  assert!(!delta.reset && delta.epoch == initial.epoch && delta.next == 24_002);
  assert_eq!(delta.records.len(), 1);
  assert_eq!(delta.records[0].sequence(), delta.next);
  assert_eq!(
    (delta.records[0].kind(), delta.records[0].iteration(), delta.records[0].step()),
    ("step_start", Some(1), None)
  );
  let (quiet, _) = measured_update(&mut logs, &mut cursor);
  assert!(!quiet.reset && quiet.records.is_empty());
  assert_eq!((quiet.epoch, quiet.next), (delta.epoch, delta.next));
  assert!(work <= 2 * MIB, "one confirmed append required at least {work} temporary worker bytes");
}
