//! Requested Rust heap bytes on the measured thread. No platform heap APIs or
//! process-wide RSS, and no allocations inside allocator callbacks.
use std::{
  alloc::{GlobalAlloc, Layout, System},
  cell::Cell,
};

use super::*;

#[derive(Clone, Copy, Default)]
struct Counts {
  largest_request: usize,
  freed:           usize,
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

fn track_request(p: *mut u8, size: usize) -> *mut u8 {
  if !p.is_null() {
    note(|c| c.largest_request = c.largest_request.max(size));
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
    track_request(unsafe { System.alloc(layout) }, layout.size())
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    track_request(unsafe { System.alloc_zeroed(layout) }, layout.size())
  }

  unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    track_request(unsafe { System.realloc(p, layout, size) }, size)
  }

  unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
    note(|c| c.freed += layout.size());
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
