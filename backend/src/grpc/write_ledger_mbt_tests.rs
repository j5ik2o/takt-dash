//! `specs/quint/decision-write-retry/writeRetry.qnt`（`fixed`）の `--mbt` トレースを
//! 実コードの [`WriteLedger`] へリプレイする Quint MBT パイロットテスト。

use std::{
  collections::BTreeMap,
  sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
  },
};

use quint_connect::{quint_run, switch, Driver, Result, State, Step};
use serde::Deserialize;
use tokio::{runtime::Runtime, sync::oneshot, task::JoinHandle};
use tonic::{Code, Response, Status};

use super::{Settled, WriteFailure, WriteLedger};
use crate::domain::IdempotencyKey;

const KEYS: [&str; 2] = ["k1", "k2"];
const REQUEST: &str = "decision-write-payload";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum Phase {
  Arrived,
  Writing,
  Unacked,
  Orphaned,
  Joined,
  Finished,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum View {
  Waiting,
  SawOk,
  SawRejected,
  SawUnknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
#[serde(tag = "tag")]
enum LedgerState {
  Absent,
  InFlight,
  Succeeded,
  Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
struct AttemptState {
  key:   String,
  phase: Phase,
  view:  View,
  wrote: bool,
}

#[derive(Debug, Eq, PartialEq, Deserialize)]
struct WriteRetryState {
  #[serde(rename = "fixed::writeRetry::attempts")]
  attempts: BTreeMap<i64, AttemptState>,
  #[serde(rename = "fixed::writeRetry::applied")]
  applied:  BTreeMap<String, usize>,
  #[serde(rename = "fixed::writeRetry::ledger")]
  ledger:   BTreeMap<String, LedgerState>,
}

struct AttemptSlot {
  key:      String,
  phase:    Phase,
  view:     View,
  wrote:    bool,
  handle:   Option<JoinHandle<std::result::Result<Response<String>, Status>>>,
  reply_tx: Option<oneshot::Sender<std::result::Result<String, WriteFailure>>>,
}

impl AttemptSlot {
  fn seen(&mut self, view: View) {
    if self.view == View::Waiting {
      self.view = view;
    }
  }
}

struct WriteLedgerDriver {
  runtime:  Runtime,
  ledger:   WriteLedger,
  attempts: BTreeMap<i64, AttemptSlot>,
  applied:  BTreeMap<String, usize>,
}

impl Default for WriteLedgerDriver {
  fn default() -> Self {
    let runtime =
      tokio::runtime::Builder::new_current_thread().build().expect("単一スレッド Tokio ランタイムを作成できます");
    let mut driver =
      Self { runtime, ledger: WriteLedger::default(), attempts: BTreeMap::new(), applied: BTreeMap::new() };
    driver.reset();
    driver
  }
}

impl State<WriteLedgerDriver> for WriteRetryState {
  fn from_driver(driver: &WriteLedgerDriver) -> Result<Self> {
    let attempts = driver
      .attempts
      .iter()
      .map(|(&id, slot)| {
        (id, AttemptState { key: slot.key.clone(), phase: slot.phase, view: slot.view, wrote: slot.wrote })
      })
      .collect();

    let entries = driver.ledger.entries.lock().expect("書き込み台帳のロックが壊れています");
    let ledger = KEYS
      .iter()
      .map(|&key| {
        let state = match entries.get(key) {
          | None => LedgerState::Absent,
          | Some(entry) => match entry.settled.borrow().as_ref() {
            | None => LedgerState::InFlight,
            | Some(Settled::Succeeded(_)) => LedgerState::Succeeded,
            | Some(Settled::Unknown(_)) => LedgerState::Unknown,
            | Some(Settled::Failed(_)) => LedgerState::Absent,
          },
        };
        (key.to_owned(), state)
      })
      .collect();

    Ok(Self { attempts, applied: driver.applied.clone(), ledger })
  }
}

impl Driver for WriteLedgerDriver {
  type State = WriteRetryState;

  fn step(&mut self, step: &Step) -> Result {
    switch!(step {
      init => self.reset(),
      // Quint 0.32.0 Rust evaluator は有限手数で終端したトレースの次トレース先頭（index 0）に
      // "step" を残すことがあるため、初期化として同等に扱う。
      step => self.reset(),
      submit(id, k) => self.submit(id, k),
      receive(id) => self.receive(id),
      taktApply(id) => self.takt_apply(id),
      taktAck(id) => self.takt_ack(id),
      taktReject(id) => self.takt_reject(id),
      taktEmptyReply(id) => self.takt_empty_reply(id),
      taktTimeout(id) => self.takt_timeout(id),
      callerTimeout(id) => self.caller_timeout(id),
    })
  }
}

impl WriteLedgerDriver {
  fn reset(&mut self) {
    for slot in self.attempts.values_mut() {
      if let Some(handle) = slot.handle.take() {
        handle.abort();
      }
      slot.reply_tx.take();
    }
    self.drain_runtime();
    self.ledger = WriteLedger::default();
    self.attempts.clear();
    self.applied = KEYS.iter().map(|&k| (k.to_owned(), 0)).collect();
  }

  fn drain_runtime(&self) {
    self.runtime.block_on(async {
      for _ in 0..16 {
        tokio::task::yield_now().await;
      }
    });
  }

  fn submit(&mut self, id: i64, key: String) {
    self.attempts.insert(id, AttemptSlot {
      key,
      phase: Phase::Arrived,
      view: View::Waiting,
      wrote: false,
      handle: None,
      reply_tx: None,
    });
  }

  fn receive(&mut self, id: i64) {
    let key = self.attempts.get(&id).expect("submit 済みの試行です").key.clone();
    let idempotency_key = IdempotencyKey::try_from(key.as_str()).expect("テストの鍵は有効です");
    let ledger = self.ledger.clone();
    let prepared = Arc::new(AtomicBool::new(false));
    let prepared_flag = prepared.clone();
    let (tx, rx) = oneshot::channel::<std::result::Result<String, WriteFailure>>();

    let handle = self.runtime.spawn(async move {
      ledger
        .run("WriteDecision", Some(idempotency_key), &REQUEST.to_owned(), move || {
          prepared_flag.store(true, Ordering::SeqCst);
          Ok(async move {
            rx.await
              .unwrap_or_else(|_| Err(WriteFailure::Unknown(Status::deadline_exceeded("dropped"))))
          })
        })
        .await
    });

    self.drain_runtime();

    let slot = self.attempts.get_mut(&id).expect("試行が存在します");
    if handle.is_finished() {
      let view = Self::outcome_to_view(self.runtime.block_on(handle));
      slot.phase = Phase::Finished;
      slot.seen(view);
    } else if prepared.load(Ordering::SeqCst) {
      slot.phase = Phase::Writing;
      slot.handle = Some(handle);
      slot.reply_tx = Some(tx);
    } else {
      slot.phase = Phase::Joined;
      slot.handle = Some(handle);
    }
  }

  /// 擬似 takt の ground-truth（適用回数と wrote）のみを更新する。
  /// `WriteLedger::run` に渡した write future はここでは解決しない（二相写像）。
  fn takt_apply(&mut self, id: i64) {
    let slot = self.attempts.get_mut(&id).expect("試行が存在します");
    let key = slot.key.clone();
    slot.wrote = true;
    slot.phase = match slot.phase {
      | Phase::Writing => Phase::Unacked,
      | Phase::Orphaned => Phase::Finished,
      | other => panic!("taktApply が想定外の phase で呼ばれました: {other:?}"),
    };
    *self.applied.entry(key).or_insert(0) += 1;
  }

  fn takt_ack(&mut self, id: i64) {
    self.resolve_write(id, Ok("applied".to_owned()), Phase::Finished, View::SawOk);
  }

  fn takt_reject(&mut self, id: i64) {
    self.resolve_write(
      id,
      Err(WriteFailure::Failed(Status::failed_precondition("rejected"))),
      Phase::Finished,
      View::SawRejected,
    );
  }

  fn takt_empty_reply(&mut self, id: i64) {
    self.resolve_write(
      id,
      Err(WriteFailure::Unknown(Status::internal("empty reply"))),
      Phase::Finished,
      View::SawUnknown,
    );
  }

  fn takt_timeout(&mut self, id: i64) {
    let next_phase = match self.attempts.get(&id).expect("試行が存在します").phase {
      | Phase::Writing => Phase::Orphaned,
      | Phase::Unacked => Phase::Finished,
      | other => panic!("taktTimeout が想定外の phase で呼ばれました: {other:?}"),
    };
    self.resolve_write(
      id,
      Err(WriteFailure::Unknown(Status::deadline_exceeded("takt timeout"))),
      next_phase,
      View::SawUnknown,
    );
  }

  fn resolve_write(
    &mut self,
    id: i64,
    outcome: std::result::Result<String, WriteFailure>,
    next_phase: Phase,
    fallback_view: View,
  ) {
    let tx = self
      .attempts
      .get_mut(&id)
      .expect("試行が存在します")
      .reply_tx
      .take()
      .expect("write future の解決チャネルが存在します");
    let _ = tx.send(outcome);
    self.drain_runtime();

    let finished_ids: Vec<i64> = self
      .attempts
      .iter()
      .filter_map(|(&attempt_id, slot)| slot.handle.as_ref().is_some_and(JoinHandle::is_finished).then_some(attempt_id))
      .collect();

    for attempt_id in finished_ids {
      let handle = self
        .attempts
        .get_mut(&attempt_id)
        .expect("試行が存在します")
        .handle
        .take()
        .expect("完了したハンドルが存在します");
      let view = Self::outcome_to_view(self.runtime.block_on(handle));
      let slot = self.attempts.get_mut(&attempt_id).expect("試行が存在します");
      slot.seen(view);
      slot.phase = if attempt_id == id { next_phase } else { Phase::Finished };
    }

    // 呼び出し側が先に callerTimeout で abort していた試行（自身および同じ鍵の Joined）は
    // handle が既に None のため、台帳の決着に合わせて phase を確定させる。
    let settled_key = self.attempts.get(&id).expect("試行が存在します").key.clone();
    for (&attempt_id, slot) in &mut self.attempts {
      if attempt_id == id {
        slot.phase = next_phase;
        slot.seen(fallback_view);
      } else if slot.key == settled_key && slot.phase == Phase::Joined && slot.handle.is_none() {
        slot.phase = Phase::Finished;
        slot.seen(fallback_view);
      }
    }
  }

  fn caller_timeout(&mut self, id: i64) {
    if let Some(handle) = self.attempts.get_mut(&id).expect("試行が存在します").handle.take() {
      handle.abort();
      self.drain_runtime();
    }
    let slot = self.attempts.get_mut(&id).expect("試行が存在します");
    slot.seen(View::SawUnknown);
  }

  fn outcome_to_view(
    result: std::result::Result<std::result::Result<Response<String>, Status>, tokio::task::JoinError>,
  ) -> View {
    match result {
      | Ok(Ok(_)) => View::SawOk,
      | Ok(Err(status)) if status.code() == Code::FailedPrecondition => View::SawRejected,
      | Ok(Err(_)) | Err(_) => View::SawUnknown,
    }
  }
}

#[quint_run(
  spec = "../specs/quint/decision-write-retry/writeRetry.qnt",
  main = "fixed",
  max_samples = 100,
  max_steps = 20,
  seed = "0x305"
)]
fn mbt_write_ledger_matches_decision_write_retry_spec() -> impl Driver {
  WriteLedgerDriver::default()
}
