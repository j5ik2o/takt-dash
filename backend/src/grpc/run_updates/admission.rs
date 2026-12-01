//! v1 の窓の保持枠（issue #80 A1）。
//!
//! プロジェクトごとに32枠を、入場の記録（lease）で数えます。参照がある間と、
//! 成功後の lease が切れるまでは枠を保持し、入場で退避が決まった窓の鍵は、
//! 遠隔の取得側とローカルの読み側が受け取ります。

use std::{
  collections::{HashMap, HashSet},
  sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
  },
};

use chrono::{DateTime, Utc};

use crate::domain::RunSlug;

/// v1 の窓を一意に識別する鍵：`(プロジェクト名, 所属世代キー, runSlug)`。
/// 同じプロジェクト・同じ `runSlug` でも所属（Remote A / Remote B / Local / Unknown）が
/// 切り替わった場合は別の枠として扱い、旧所属の 10 秒キャッシュや進行中取得を混線させない
/// （issue #281 設計書 §3.3）。
pub(in crate::grpc) type V1Key = (String, String, String);

/// v1 の窓の入場記録。参照がある間と、成功後の lease が切れるまでは枠を保持します。
pub(in crate::grpc) struct V1Lease {
  pub(super) refs:  usize,
  pub(super) until: Option<DateTime<Utc>>,
  /// 入場した順序。退避の候補が同点のときに、古い方を選ぶために使います。
  pub(super) order: u64,
}

/// 入場の順序の採番。
pub(super) static NEXT_V1_LEASE_ORDER: AtomicU64 = AtomicU64::new(1);

/// v1 の入場を保持するガード。落ちると参照だけを外します。
pub(in crate::grpc) struct V1Admission {
  pub(super) leases: Arc<Mutex<HashMap<V1Key, V1Lease>>>,
  pub(super) key:    V1Key,
  /// 待ち手の生存を表す印。ガードが落ちたら消え、実行待ちの読みと進行中の
  /// 読みへ、最後の待ち手が離れたことを知らせます。
  pub(super) active: Arc<AtomicBool>,
}

impl V1Admission {
  /// 待ち手の生存を表す印の写しを返す。読み取り側が離脱の判定に使います。
  pub(super) fn guard(&self) -> Arc<AtomicBool> {
    self.active.clone()
  }
}

/// プロジェクトごとの v1 閲覧保護の集合の表。集計（[`crate::run_progress::ProjectRunLogs`]）と
/// 共有し、入場・lease がある run の窓を追い出しと整理から守ります。
pub(in crate::grpc) type V1ProtectedSets = Arc<Mutex<HashMap<String, Arc<Mutex<HashSet<RunSlug>>>>>>;

/// 入場で退避が決まった窓の鍵の集合。入場側が積み、遠隔の取得側とローカルの
/// 読み側がそれぞれ受け取って、対応する状態を入場と一体で退避させます。
/// 退避は新しい窓1件の入場につき、期限切れの候補1件だけです。成功したことが
/// ない窓は、取得の失敗の共有が切れるまでは候補にしません（失敗の時刻に10秒を
/// 足した期限が lease に残り、その期限が切れて初めて候補になります）。
pub(in crate::grpc) type V1RetiredKeys = Arc<Mutex<RetiredKeys>>;

/// プロジェクトごとに保持する退避記録の上限。保持枠の数に合わせた32件です。
const MAX_RETIRED_KEYS_PER_PROJECT: usize = 32;

/// 退避が決まった窓の鍵を、積んだ順序と一緒に持つ記録。再入場しない窓の記録が
/// 積み上がり続けないよう、プロジェクトごとに上限を保ちます。落とした記録の
/// 鍵は入場側へ返し、入場側が対応する遠隔の状態を入場の中で捨てます。
/// 記録だけが落ちて状態が残ると、再入場で古い世代が再利用されてしまうためです。
#[derive(Default)]
pub(crate) struct RetiredKeys {
  marks: HashMap<V1Key, u64>,
  next:  u64,
}

impl RetiredKeys {
  /// 退避の鍵を積みます。同じプロジェクトの記録が上限を超えたら、古いものから
  /// 落とし、落とした鍵を返します。
  pub(crate) fn insert(&mut self, key: V1Key) -> Vec<V1Key> {
    let order = self.next;
    self.next = self.next.saturating_add(1);
    self.marks.insert(key.clone(), order);
    let mut pruned = Vec::new();
    while self.marks.keys().filter(|(project, _, _)| project == &key.0).count() > MAX_RETIRED_KEYS_PER_PROJECT {
      let oldest = self
        .marks
        .iter()
        .filter(|((project, _, _), _)| project == &key.0)
        .min_by_key(|(_, order)| **order)
        .map(|(candidate, _)| candidate.clone());
      match oldest {
        | Some(candidate) => {
          self.marks.remove(&candidate);
          pruned.push(candidate);
        },
        | None => break,
      }
    }
    pruned
  }

  /// 退避の鍵を1件受け取ります。記録があれば true を返します。
  pub(crate) fn remove(&mut self, key: &V1Key) -> bool {
    self.marks.remove(key).is_some()
  }

  /// 退避の鍵をすべて受け取ります。
  pub(crate) fn drain(&mut self) -> Vec<V1Key> {
    self.marks.drain().map(|(key, _)| key).collect()
  }
}

impl Drop for V1Admission {
  fn drop(&mut self) {
    self.active.store(false, Ordering::SeqCst);
    if let Ok(mut leases) = self.leases.lock() {
      if let Some(lease) = leases.get_mut(&self.key) {
        lease.refs = lease.refs.saturating_sub(1);
      }
    }
  }
}
