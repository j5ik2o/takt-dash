//! Remote / Unknown 所属のプロジェクト用の直接読みの境界（issue #281 フェーズ 1）。
//!
//! 接続先のプロジェクトのファイルは、この端末からは読めません。所属が Remote または
//! Unknown のときは、いかなるローカル I/O も行わず、直接読みの未対応を即座に返します
//! （設計書 §4.2）。この未対応は、対応表に無い run（`NotListed`）とも、保存場所が
//! 残っていない run（`Missing`）とも区別します（設計書 §5.1）。

use crate::{domain::ServerHost, run_progress::RunReadFailure};

/// ローカルのファイルを読まない所属の直接読み元。
///
/// 所属は [`ServerHost::Remote`] か [`ServerHost::Unknown`] だけです。起動時に作った
/// 所属のまま固定し、読みのたびにローカル I/O を行いません。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnsupportedRunFileSource {
  host: ServerHost,
}

impl UnsupportedRunFileSource {
  /// 所属を固定した直接読み元を作る。
  ///
  /// `Local` を渡すのは呼び出し側の誤りですが、安全側としてローカル I/O を行わない
  /// 未対応のまま扱います。
  pub(crate) fn new(host: ServerHost) -> Self {
    Self { host }
  }

  /// 直接読みを断るときの固定の分類名を返す。gRPC の `x-takt-dash-failure` に載せます。
  pub(crate) fn unsupported_reason(&self) -> &'static str {
    self.host.unsupported_reason().unwrap_or("run-files-unsupported-unknown")
  }

  /// 直接読みが未対応であることを表す失敗を返す。ローカル I/O は行いません。
  pub(crate) fn read_failure(&self) -> RunReadFailure {
    RunReadFailure::Unsupported(self.unsupported_reason())
  }
}
