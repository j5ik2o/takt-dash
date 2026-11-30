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
  pub(super) leases: Arc<Mutex<HashMap<(String, String), V1Lease>>>,
  pub(super) key:    (String, String),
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
/// 退避は新しい窓1件の入場につき、期限切れの候補1件だけです。lease を更新した
/// ことがない窓（取得の失敗の共有が残る窓）は候補にしません。
pub(in crate::grpc) type V1RetiredKeys = Arc<Mutex<HashSet<(String, String)>>>;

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
