//! backend が動作するローカルホストの負荷（CPU 使用率・実効メモリ使用量・load
//! average）の採取と判定。
//!
//! プラットフォーム固有のカーネル API 呼び出しは `macos.rs` に閉じ込め、
//! 本モジュールはプラットフォーム非依存の safe Rust
//! として計算・異常水準判定・フォールバックを担う。

#[cfg(target_os = "macos")]
mod macos;

#[cfg(test)]
mod tests;

use chrono::{DateTime, Utc};

/// CPU 使用率の異常判定閾値（%）。
pub const HIGH_CPU_PERCENT_THRESHOLD: f64 = 90.0;
/// 実効メモリ使用率の異常判定閾値（%）。
pub const HIGH_MEMORY_PERCENT_THRESHOLD: f64 = 90.0;

/// 累積 CPU ticks（システム全体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTicks {
  pub user:   u32,
  pub system: u32,
  pub idle:   u32,
  pub nice:   u32,
}

/// ホスト負荷採取で返る生の数値スナップショット。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawHostMetrics {
  pub cpu_ticks:          Option<CpuTicks>,
  pub memory_used_bytes:  u64,
  pub memory_total_bytes: u64,
  pub load_avg:           [f64; 3],
  pub cpu_logical_cores:  u32,
}

/// ホスト負荷の異常水準。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLoadLevel {
  Normal,
  High,
}

/// ホスト負荷の採取結果。
#[derive(Debug, Clone, PartialEq)]
pub enum HostLoadSample {
  Ok {
    sampled_at:         DateTime<Utc>,
    level:              HostLoadLevel,
    cpu_usage_percent:  Option<f64>,
    memory_used_bytes:  u64,
    memory_total_bytes: u64,
    load_avg_1m:        f64,
    load_avg_5m:        f64,
    load_avg_15m:       f64,
    cpu_logical_cores:  u32,
  },
  Unavailable {
    sampled_at: DateTime<Utc>,
  },
}

/// `StoreSignature` で変化検知に使う要約状態（数値の微変動や `sampled_at` は除外）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLoadSummary {
  Ok(HostLoadLevel),
  Unavailable,
}

impl HostLoadSample {
  pub fn summary(&self) -> HostLoadSummary {
    match self {
      | Self::Ok { level, .. } => HostLoadSummary::Ok(*level),
      | Self::Unavailable { .. } => HostLoadSummary::Unavailable,
    }
  }
}

/// ホスト負荷採取時の失敗種別（秘密情報や自由文は含めない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HostLoadError {
  #[error("この OS ではローカルホスト負荷の採取に対応していません")]
  UnsupportedPlatform,
  #[error("load average を取得できませんでした")]
  LoadAvgFailed,
  #[error("sysctl からホスト情報を取得できませんでした")]
  SysctlFailed,
  #[error("ページサイズを取得できませんでした")]
  PageSizeFailed,
  #[error("Mach CPU 統計を取得できませんでした")]
  CpuStatsFailed,
  #[error("Mach 仮想メモリ統計を取得できませんでした")]
  VmStatsFailed,
}

/// ホスト負荷の採取口。本番は macOS カーネル実装、非 macOS
/// は未対応実装、テストはフェイク実装を使う。
pub trait HostLoadSampler: Send {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError>;
}

/// 非 macOS 向けの既定サンプラ。常に `UnsupportedPlatform` を返し、フォールバック経路へ倒す。
#[derive(Debug, Default)]
pub struct UnsupportedHostLoadSampler;

impl HostLoadSampler for UnsupportedHostLoadSampler {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError> {
    Err(HostLoadError::UnsupportedPlatform)
  }
}

/// プラットフォーム既定のサンプラを返す。構築時に OS 呼び出しは行わない。
pub fn default_sampler() -> Box<dyn HostLoadSampler> {
  #[cfg(target_os = "macos")]
  {
    Box::new(macos::MacOsHostLoadSampler)
  }
  #[cfg(not(target_os = "macos"))]
  {
    Box::new(UnsupportedHostLoadSampler)
  }
}

/// 2 回の累積 CPU ticks の差分から CPU 使用率（0.0〜100.0%）を算出する。
///
/// `u32` カウンタのラップアラウンドは `wrapping_sub` で処理し、`Δtotal == 0` のときは `None`
/// を返す。
pub fn compute_cpu_usage_percent(previous: CpuTicks, current: CpuTicks) -> Option<f64> {
  let d_user = u64::from(current.user.wrapping_sub(previous.user));
  let d_system = u64::from(current.system.wrapping_sub(previous.system));
  let d_idle = u64::from(current.idle.wrapping_sub(previous.idle));
  let d_nice = u64::from(current.nice.wrapping_sub(previous.nice));
  let busy = d_user.saturating_add(d_system).saturating_add(d_nice);
  let total = busy.saturating_add(d_idle);
  if total == 0 {
    return None;
  }
  Some(((busy as f64) / (total as f64) * 100.0).clamp(0.0, 100.0))
}

/// Activity Monitor 準拠の実効メモリ使用量（バイト）を算出する。
///
/// `vm_statistics64` の各カウンタ（`u32`）は加算・乗算前に必ず `u64` へ拡張し、
/// 飽和演算と `memory_total_bytes` 上限クランプでオーバーフローを防ぐ。
pub fn compute_memory_used_bytes(
  internal_page_count: u32,
  purgeable_count: u32,
  wire_count: u32,
  compressor_page_count: u32,
  page_size: u64,
  memory_total_bytes: u64,
) -> u64 {
  let app_pages = u64::from(internal_page_count).saturating_sub(u64::from(purgeable_count));
  let used_pages = app_pages.saturating_add(u64::from(wire_count)).saturating_add(u64::from(compressor_page_count));
  used_pages.saturating_mul(page_size).min(memory_total_bytes)
}

/// メモリ使用率（%）を算出する。総量が 0 のときは `0.0`。
pub fn compute_memory_usage_percent(used_bytes: u64, total_bytes: u64) -> f64 {
  if total_bytes == 0 {
    return 0.0;
  }
  ((used_bytes as f64) / (total_bytes as f64) * 100.0).clamp(0.0, 100.0)
}

/// 負荷指標から異常水準を判定する。
///
/// 次のいずれか 1 つ以上を満たすとき [`HostLoadLevel::High`] を返す：
/// - `load_avg_1m > cpu_logical_cores` または `load_avg_5m > cpu_logical_cores`（`cpu_logical_cores
///   > 0`）
/// - `cpu_usage_percent >= 90.0`
/// - `memory_usage_percent >= 90.0`
pub fn evaluate_host_load_level(
  cpu_usage_percent: Option<f64>,
  memory_used_bytes: u64,
  memory_total_bytes: u64,
  load_avg_1m: f64,
  load_avg_5m: f64,
  cpu_logical_cores: u32,
) -> HostLoadLevel {
  let cores = f64::from(cpu_logical_cores);
  let load_high = cpu_logical_cores > 0 && (load_avg_1m > cores || load_avg_5m > cores);
  let cpu_high = cpu_usage_percent.is_some_and(|percent| percent >= HIGH_CPU_PERCENT_THRESHOLD);
  let memory_high =
    compute_memory_usage_percent(memory_used_bytes, memory_total_bytes) >= HIGH_MEMORY_PERCENT_THRESHOLD;
  if load_high || cpu_high || memory_high {
    HostLoadLevel::High
  } else {
    HostLoadLevel::Normal
  }
}

/// 定期読み取りサイクルごとにホスト負荷を採取し、前回 CPU ticks との差分を管理する。
pub struct HostLoadCollector {
  sampler:    Box<dyn HostLoadSampler>,
  prev_ticks: Option<CpuTicks>,
}

impl Default for HostLoadCollector {
  fn default() -> Self {
    Self::new(default_sampler())
  }
}

impl HostLoadCollector {
  /// 副作用なしで初期化する。初回サイクルの CPU 使用率は `None`（未計測）となる。
  pub fn new(sampler: Box<dyn HostLoadSampler>) -> Self {
    Self { sampler, prev_ticks: None }
  }

  /// 1 サイクル分のホスト負荷を採取する。失敗時はパニック・エラー伝播せず
  /// [`HostLoadSample::Unavailable`] を返す。
  pub fn sample_at(&mut self, sampled_at: DateTime<Utc>) -> HostLoadSample {
    match self.sampler.sample_raw() {
      | Ok(raw) => {
        let cpu_usage_percent = match (self.prev_ticks, raw.cpu_ticks) {
          | (Some(prev), Some(curr)) => compute_cpu_usage_percent(prev, curr),
          | _ => None,
        };
        if let Some(curr) = raw.cpu_ticks {
          self.prev_ticks = Some(curr);
        }
        let [load_avg_1m, load_avg_5m, load_avg_15m] = raw.load_avg;
        let level = evaluate_host_load_level(
          cpu_usage_percent,
          raw.memory_used_bytes,
          raw.memory_total_bytes,
          load_avg_1m,
          load_avg_5m,
          raw.cpu_logical_cores,
        );
        HostLoadSample::Ok {
          sampled_at,
          level,
          cpu_usage_percent,
          memory_used_bytes: raw.memory_used_bytes,
          memory_total_bytes: raw.memory_total_bytes,
          load_avg_1m,
          load_avg_5m,
          load_avg_15m,
          cpu_logical_cores: raw.cpu_logical_cores,
        }
      },
      | Err(error) => {
        tracing::warn!(error = %error, "ローカルホスト負荷の採取に失敗しました。");
        HostLoadSample::Unavailable { sampled_at }
      },
    }
  }
}
