//! Observe successful libc reads and directory entries in this test executable.
//! Only the selected fixture inode(s) count. There are no product hooks.
use std::{
  ffi::{c_int, c_void, CStr},
  fs::{File, Metadata},
  os::{fd::FromRawFd, unix::fs::MetadataExt},
  sync::{
    atomic::{AtomicBool, Ordering},
    Condvar, Mutex, OnceLock,
  },
  time::Duration,
};

use super::*;

type Id = (u64, u64);
fn id(meta: &Metadata) -> Id {
  (meta.dev(), meta.ino())
}

unsafe extern "C" {
  fn dlsym(handle: *mut c_void, name: *const std::ffi::c_char) -> *mut c_void;
  fn dirfd(dir: *mut c_void) -> c_int;
  fn dup(fd: c_int) -> c_int;
  fn lseek(fd: c_int, offset: i64, whence: c_int) -> i64;
}

fn next_symbol(name: &CStr) -> *mut c_void {
  // RTLD_NEXT on Darwin and glibc.
  let address = unsafe { dlsym((-1isize) as *mut c_void, name.as_ptr()) };
  assert!(!address.is_null(), "missing libc symbol {name:?}");
  address
}

fn fd_id(fd: c_int) -> Option<Id> {
  // dup gives the observer its own descriptor, with the same file identity.
  let owned = unsafe { dup(fd) };
  if owned < 0 {
    return None;
  }
  unsafe { File::from_raw_fd(owned) }.metadata().ok().map(|meta| id(&meta))
}

struct Measurement {
  body:    Id,
  dirs:    Vec<(Id, u64)>,
  bytes:   usize,
  spans:   Vec<std::ops::Range<u64>>,
  entries: Vec<u64>,
  pause:   bool,
  waiting: bool,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static MEASUREMENT: Mutex<Option<Measurement>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();

struct Observer;

impl Observer {
  fn start(body: &Path, dirs: &[&Path], pause: bool) -> Self {
    let dirs = dirs
      .iter()
      .map(|path| (id(&path.metadata().unwrap()), path.parent().unwrap().metadata().unwrap().ino()))
      .collect();
    let mut slot = CHANGED.wait_while(MEASUREMENT.lock().unwrap(), |slot| slot.is_some()).unwrap();
    *slot = Some(Measurement {
      body: id(&body.metadata().unwrap()),
      dirs,
      bytes: 0,
      spans: Vec::new(),
      entries: Vec::new(),
      pause,
      waiting: false,
    });
    ENABLED.store(true, Ordering::Release);
    Self
  }

  fn counts(&self) -> (usize, usize) {
    let guard = MEASUREMENT.lock().unwrap();
    let m = guard.as_ref().unwrap();
    (m.bytes, m.entries.len())
  }

  fn listed_inodes(&self) -> Vec<u64> {
    MEASUREMENT.lock().unwrap().as_ref().unwrap().entries.clone()
  }

  fn take_spans(&self) -> Vec<std::ops::Range<u64>> {
    std::mem::take(&mut MEASUREMENT.lock().unwrap().as_mut().unwrap().spans)
  }

  fn wait_for_read(&self) -> bool {
    let (guard, _) = CHANGED
      .wait_timeout_while(MEASUREMENT.lock().unwrap(), Duration::from_secs(10), |m| !m.as_ref().unwrap().waiting)
      .unwrap();
    guard.as_ref().unwrap().waiting
  }

  fn resume(&self) {
    MEASUREMENT.lock().unwrap().as_mut().unwrap().pause = false;
    CHANGED.notify_all();
  }
}
impl Drop for Observer {
  fn drop(&mut self) {
    ENABLED.store(false, Ordering::Release);
    *MEASUREMENT.lock().unwrap() = None;
    CHANGED.notify_all();
  }
}

#[export_name = "read"]
unsafe extern "C" fn observed_read(fd: c_int, buffer: *mut c_void, len: usize) -> isize {
  type Read = unsafe extern "C" fn(c_int, *mut c_void, usize) -> isize;
  static NEXT: OnceLock<Read> = OnceLock::new();
  let read = NEXT.get_or_init(|| unsafe { std::mem::transmute::<*mut c_void, Read>(next_symbol(c"read")) });
  let count = unsafe { read(fd, buffer, len) };
  if count > 0 && ENABLED.load(Ordering::Acquire) {
    let mut guard = MEASUREMENT.lock().unwrap();
    if let Some(m) = guard.as_mut().filter(|m| Some(m.body) == fd_id(fd)) {
      m.bytes += count as usize;
      // This is the sole reader of the fixture file. SEEK_CUR leaves its offset intact.
      let end = unsafe { lseek(fd, 0, 1) };
      if end >= count as i64 {
        m.spans.push((end - count as i64) as u64..end as u64);
      }
      if m.pause {
        m.waiting = true;
        CHANGED.notify_all();
        let body = m.body;
        // A regression that moves a blocking read onto the request thread must
        // fail the rendezvous instead of deadlocking the entire test process.
        let (mut observed, timeout) = CHANGED
          .wait_timeout_while(guard, Duration::from_secs(30), |s| s.as_ref().is_some_and(|m| m.body == body && m.pause))
          .unwrap();
        if timeout.timed_out() {
          if let Some(m) = observed.as_mut() {
            m.waiting = false;
            m.pause = false;
          }
        }
      }
    }
  }
  count
}

#[cfg_attr(target_os = "macos", export_name = "readdir")]
#[cfg_attr(target_os = "linux", export_name = "readdir64")]
unsafe extern "C" fn observed_readdir(dir: *mut c_void) -> *mut c_void {
  type Readdir = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
  static NEXT: OnceLock<Readdir> = OnceLock::new();
  #[cfg(target_os = "macos")]
  let symbol = c"readdir";
  #[cfg(target_os = "linux")]
  let symbol = c"readdir64";
  let readdir = NEXT.get_or_init(|| unsafe { std::mem::transmute::<*mut c_void, Readdir>(next_symbol(symbol)) });
  let entry = unsafe { readdir(dir) };
  if !entry.is_null() && ENABLED.load(Ordering::Acquire) {
    let mut guard = MEASUREMENT.lock().unwrap();
    if let Some(m) = guard.as_mut() {
      let directory = fd_id(unsafe { dirfd(dir) });
      // Both supported dirent ABIs start with a 64-bit inode. In the fixture,
      // only "." and ".." refer to the directory itself or to its parent.
      let ino = unsafe { entry.cast::<u64>().read_unaligned() };
      if m.dirs.iter().any(|(key, parent)| Some(*key) == directory && ino != key.1 && ino != *parent) {
        m.entries.push(ino);
      }
    }
  }
  entry
}

#[tokio::test]
async fn a_batch_enumerates_at_most_64_actual_entries_across_both_log_directories() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let logs = files.run_dir(SLUG).join("logs");
  let phase = logs.join("phase1-execution");
  std::fs::create_dir(&phase).unwrap();
  for n in 0..40 {
    std::fs::write(logs.join(format!("aux-{n}-provider-events.jsonl")), b"{}\n").unwrap();
    std::fs::write(phase.join(format!("plan-{n}.jsonl")), session_row("plan", 1)).unwrap();
  }
  let meter = Observer::start(&files.body_log(SLUG), &[&logs, &phase], false);
  // Verify the counter in the same binary before measuring the real handler.
  let listed = std::fs::read_dir(&logs).unwrap().count() + std::fs::read_dir(&phase).unwrap().count();
  let baseline = meter.counts().1;
  assert_eq!(baseline, listed);
  let (window, _) = read(&svc, None).await;
  assert!(window.reset && window.next > 0);
  let enumerated = meter.counts().1 - baseline;
  assert!(enumerated <= 64, "first batch enumerated {enumerated} entries");
}

fn write_nine_mib_body(path: &Path) {
  let mut row = [b' '; 4096];
  let json = br#"{"type":"step_start","step":"plan"}"#;
  row[..json.len()].copy_from_slice(json);
  row[4095] = b'\n';
  std::fs::write(path, row.repeat(9 * MIB / row.len())).unwrap();
}

#[tokio::test]
async fn first_detail_of_a_nine_mib_body_reads_at_most_one_mib() {
  use takt_dash_backend::takt_dash::v1::GetRunDetailRequest;

  let (harness, files) = fixture();
  let svc = service(&harness);
  let body = files.body_log(SLUG);
  write_nine_mib_body(&body);
  let meter = Observer::start(&body, &[], false);
  let detail = svc.get_run_detail(tonic::Request::new(GetRunDetailRequest { run_slug: SLUG.into() })).await.unwrap();
  assert_eq!(detail.get_ref().run_slug, SLUG);
  assert!(!detail.get_ref().log_tail.is_empty());
  assert!(harness.recorded_calls().is_empty());
  let bytes = meter.counts().0;
  assert!((1..=MIB).contains(&bytes), "first detail read {bytes} bytes from the body");
}

#[tokio::test]
async fn first_updates_of_a_nine_mib_body_stay_within_one_mib() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let body = files.body_log(SLUG);
  write_nine_mib_body(&body);
  let meter = Observer::start(&body, &[], false);
  for req in [GetRunUpdatesRequest { run_slug: SLUG.into(), ..Default::default() }, v1_request(SLUG)] {
    let before = meter.counts().0;
    let result = svc.get_run_updates(tonic::Request::new(req)).await.unwrap().into_inner();
    let bytes = meter.counts().0 - before;
    assert!(result.reset && (1..=MIB).contains(&bytes), "first updates read {bytes} bytes");
  }
}

fn add_read_spans(seen: &mut Vec<std::ops::Range<u64>>, spans: impl IntoIterator<Item = std::ops::Range<u64>>) {
  seen.extend(spans);
  seen.sort_unstable_by_key(|span| span.start);
  let mut merged = Vec::<std::ops::Range<u64>>::with_capacity(seen.len());
  for span in seen.drain(..) {
    if let Some(previous) = merged.last_mut() {
      if span.start <= previous.end {
        previous.end = previous.end.max(span.end);
        continue;
      }
    }
    merged.push(span);
  }
  *seen = merged;
}

#[test]
fn prior_read_spans_are_stored_as_a_union() {
  let mut seen = Vec::new();
  add_read_spans(&mut seen, [7..16, 1..8, 3..4, 20..25, 16..17]);
  add_read_spans(&mut seen, std::iter::once(23..29));
  assert_eq!(seen, [1..17, 20..29]);
}

#[tokio::test]
async fn unchanged_oversized_unterminated_input_does_not_rescan_the_tail() {
  let (harness, files) = fixture();
  let svc = service(&harness);
  let body = files.body_log(SLUG);
  let size = 2 * MIB + 37;
  std::fs::write(&body, vec![b'x'; size]).unwrap();
  let meter = Observer::start(&body, &[], false);
  let (mut cursor, _) = read(&svc, None).await;
  assert_eq!(cursor.next, 0);
  let mut seen = Vec::new();
  add_read_spans(&mut seen, meter.take_spans());
  assert!(!seen.is_empty(), "no initial body read observed");
  for _ in 0..3 {
    (cursor, _) = read(&svc, Some(&cursor)).await;
    assert_eq!(cursor.next, 0);
    assert!(cursor.records.is_empty());
    let spans = meter.take_spans();
    // Reading one byte can classify the start of a tail. No block of the
    // already-inspected unterminated line needs to be decoded again.
    let overlap: u64 = spans
      .iter()
      .flat_map(|new| seen.iter().map(move |old| new.end.min(old.end).saturating_sub(new.start.max(old.start))))
      .sum();
    assert!(overlap <= 1, "unchanged oversized tail reread {overlap} bytes in one poll");
    add_read_spans(&mut seen, spans);
  }
}

#[test]
fn last_waiter_leaving_during_a_chunk_does_not_publish_the_abandoned_record() {
  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let (harness, files) = fixture();
    let svc = service(&harness);
    let (before, _) = read(&svc, None).await;
    files.append_records(SLUG, &[step_complete_record("pending", "coder", 2, "2026-11-30T09:01:00Z")]);
    let body = files.body_log(SLUG);
    File::options().append(true).open(&body).unwrap().write_all(&vec![b' '; 2 * 65536]).unwrap();
    let meter = Observer::start(&body, &[], true);
    let mut abandoned = svc.get_run_updates(request(Some(&before)));
    tokio::select! { biased;
      _ = &mut abandoned => panic!("completed while the first read was held"),
      _ = std::future::ready(()) => {}
    }
    let reached = meter.wait_for_read();
    drop(abandoned);
    let at_drop = meter.counts().0;
    meter.resume();
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    assert!(reached && at_drop > 0, "the file worker never reached the read barrier");
    assert_eq!(meter.counts().0, at_drop, "more body bytes were read after the last waiter left");
    drop(meter);
    files.overwrite_body_log_in_place(SLUG, r#""iteration":2"#, r#""iteration":3"#);
    let (next, _) = read(&svc, Some(&before)).await;
    assert!(!next.reset && next.epoch == before.epoch, "abandoning the read discarded the confirmed window");
    assert!(!has_iteration(&next, 2), "the abandoned read advanced the published window");
    assert!(has_iteration(&next, 3));
  });
}

#[test]
fn leaving_during_the_activity_tail_search_stops_before_the_next_chunk() {
  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    const OTHER: &str = "other-run";
    let (harness, files) = fixture_with_runs(&[SLUG, OTHER]);
    let svc = service(&harness);
    let (before, _) = read(&svc, None).await;
    let (other, _) = read_for(&svc, OTHER, None).await;
    let dir = files.run_dir(SLUG).join("logs/phase1-execution");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("plan-1-550e8400-e29b-41d4-a716-446655440000.jsonl");
    let size = 256 * 1024;
    let mut data = vec![b' '; size];
    let row = session_row("pending", 2);
    data[size - 64 * 1024 - 1] = b'\n';
    data[size - row.len() - 1] = b'\n';
    data[size - row.len()..].copy_from_slice(row.as_bytes());
    std::fs::write(&path, &data).unwrap();

    let meter = Observer::start(&path, &[], true);
    let mut abandoned = svc.get_run_updates(request(Some(&before)));
    tokio::select! { biased;
      _ = &mut abandoned => panic!("completed while the first session read was held"),
      _ = std::future::ready(()) => {}
    }
    let reached = meter.wait_for_read();
    drop(abandoned);
    let at_drop = meter.counts().0;
    meter.resume();
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    let after = meter.counts().0;
    drop(meter);
    assert!(reached && at_drop > 0 && at_drop < size - 64 * 1024, "expected a read inside the boundary search");

    // Keep the inode, size and record boundary. A consumed pending row must
    // neither be published nor hide the replacement from the next reader.
    use std::io::{Seek, SeekFrom};
    let replacement = session_row_with_tool("applied", 3, "Edit");
    assert_eq!(row.len(), replacement.len());
    let mut file = File::options().write(true).open(&path).unwrap();
    file.seek(SeekFrom::End(-(row.len() as i64))).unwrap();
    file.write_all(replacement.as_bytes()).unwrap();
    let reply = svc.get_run_updates(request(Some(&before))).await.unwrap().into_inner();
    let next = Window::decode(reply.encode_to_vec().as_slice()).unwrap();
    let activity = reply.activity.expect("recovered activity");
    assert!(!next.reset && next.epoch == before.epoch);
    assert!(!has_iteration(&next, 2) && has_iteration(&next, 3));
    assert_eq!(activity.tool_use_count, 1);
    assert_eq!(activity.latest_tool.as_deref(), Some("Edit"));

    files.append_records(OTHER, &[step_complete_record("control", "coder", 1, "2026-11-30T09:01:00Z")]);
    let (kept, _) = read_for(&svc, OTHER, Some(&other)).await;
    assert!(!kept.reset && kept.epoch == other.epoch && kept.next == other.next + 1 && has_iteration(&kept, 1));
    assert_eq!(after - at_drop, 0, "activity tail search read more bytes after the last waiter left");
  });
}

#[tokio::test]
async fn listed_body_and_sidecar_rows_are_consumed_from_the_same_page() {
  use std::collections::{BTreeMap, BTreeSet};
  let (harness, files) = fixture();
  let svc = service(&harness);
  let logs = files.run_dir(SLUG).join("logs");
  let body = files.body_log(SLUG);
  let mut iterations = BTreeMap::new();
  for n in 0..64 {
    let step = format!("entry-{n}");
    let (path, row) = if n % 2 == 1 {
      (logs.join(format!("{n}-provider-events.jsonl")), json!({"event_type":"tool_use","step":step,"iteration":n+1}))
    } else {
      let path = if n == 0 { body.clone() } else { logs.join(format!("body-{n}.jsonl")) };
      (path, json!({"type":"step_start","step":step,"iteration":n+1}))
    };
    std::fs::write(&path, format!("{row}\n")).unwrap();
    iterations.insert(path.metadata().unwrap().ino(), n + 1);
  }
  let meter = Observer::start(&body, &[&logs], false);
  let (window, _) = read(&svc, None).await;
  let listed = meter.listed_inodes();
  drop(meter);
  assert!(window.reset && !window.omitted && !window.tail_unconfirmed);
  assert!(!listed.is_empty() && listed.len() <= 64);
  let expected: BTreeSet<_> = listed.iter().map(|ino| iterations[ino]).collect();
  let actual: BTreeSet<_> = window
    .records
    .iter()
    .map(|row| takt_dash_backend::takt_dash::v1::RunLogRecord::decode(row.as_slice()).unwrap().iteration.unwrap())
    .collect();
  assert_eq!(actual, expected, "every listed input fits in this batch with its siblings");
}

#[test]
fn cancelled_directory_page_resumes_at_its_uncommitted_row() {
  use std::collections::BTreeMap;
  tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap().block_on(async {
    let (harness, files) = fixture();
    let svc = service(&harness);
    let control = service(&harness);
    let logs = files.run_dir(SLUG).join("logs");
    std::fs::remove_file(files.body_log(SLUG)).unwrap();
    let mut remaining = BTreeMap::new();
    for n in 0..65 {
      let step = format!("side-{n}");
      let path = logs.join(format!("{n}-provider-events.jsonl"));
      std::fs::write(&path, format!("{}\n", json!({"event_type":"tool_use","step":step,"iteration":n+1}))).unwrap();
      remaining.insert(n + 1, path);
    }
    let (before, _) = read(&svc, None).await;
    let (control_before, _) = read(&control, None).await;
    // Identify the next page from the delivered records rather than assuming
    // filesystem order. The uninterrupted service reads the same fixture.
    assert_eq!(before.records, control_before.records);
    for row in &before.records {
      remaining
        .remove(&takt_dash_backend::takt_dash::v1::RunLogRecord::decode(row.as_slice()).unwrap().iteration.unwrap())
        .unwrap();
    }
    let (control_next, _) = read(&control, Some(&control_before)).await;
    let first = takt_dash_backend::takt_dash::v1::RunLogRecord::decode(
      control_next.records.first().expect("the next page has work").as_slice(),
    )
    .unwrap();
    let meter = Observer::start(&remaining[&first.iteration.unwrap()], &[], true);
    let mut pending = svc.get_run_updates(request(Some(&before)));
    tokio::select! { biased;
      _ = &mut pending => panic!("completed before the selected page read was released"),
      _ = std::future::ready(()) => {}
    }
    let reached = meter.wait_for_read();
    drop(pending);
    meter.resume();
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    drop(meter);
    assert!(reached, "cancellation must occur inside the uncommitted page read");
    let (resumed, _) = read(&svc, Some(&before)).await;
    assert!(!resumed.reset && resumed.epoch == before.epoch);
    assert_eq!((resumed.next, resumed.records), (control_next.next, control_next.records));
  });
}

#[tokio::test]
async fn legacy_detail_reads_the_body_without_reading_provider_sidecar_bytes() {
  use takt_dash_backend::takt_dash::v1::GetRunDetailRequest;
  let (harness, files) = fixture();
  files.append_records(SLUG, &[step_complete_record("plan", "coder", 2, "2026-11-30T09:01:00Z")]);
  let path = files.run_dir(SLUG).join("logs/session-provider-events.jsonl");
  let row = serde_json::json!({"event_type":"tool_use","iteration":3}).to_string();
  std::fs::write(&path, format!("{row}\n").repeat(2048)).unwrap();
  let svc = service(&harness);
  let meter = Observer::start(&path, &[], false);
  let detail = svc
    .get_run_detail(tonic::Request::new(GetRunDetailRequest { run_slug: SLUG.to_owned() }))
    .await
    .unwrap()
    .into_inner();
  assert_eq!(detail.step_logs.len(), 1);
  assert_eq!(detail.step_logs[0].iteration, 2);
  assert_eq!(detail.log_tail.lines().last(), Some("2026-11-30T09:01:00Z step_complete"));
  let bytes = meter.counts().0;
  assert_eq!(bytes, 0, "the legacy detail has no consumer for v1 provider records");
}
