use std::collections::VecDeque;

use chrono::{TimeZone, Utc};

use super::*;

struct FakeSampler {
  results: VecDeque<Result<RawHostMetrics, HostLoadError>>,
}

impl FakeSampler {
  fn new(results: Vec<Result<RawHostMetrics, HostLoadError>>) -> Self {
    Self { results: results.into() }
  }
}

impl HostLoadSampler for FakeSampler {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError> {
    self.results.pop_front().unwrap_or(Err(HostLoadError::LoadAvgFailed))
  }
}

fn sample_metrics(ticks: Option<CpuTicks>, used_gb: u64, total_gb: u64, load: [f64; 3], cores: u32) -> RawHostMetrics {
  let gib = 1024_u64 * 1024 * 1024;
  RawHostMetrics {
    cpu_ticks:          ticks,
    memory_used_bytes:  used_gb * gib,
    memory_total_bytes: total_gb * gib,
    load_avg:           load,
    cpu_logical_cores:  cores,
  }
}

#[test]
fn cpu_usage_handles_normal_zero_full_wraparound_and_empty_delta() {
  let base = CpuTicks { user: 100, system: 50, idle: 850, nice: 0 };
  let next = CpuTicks { user: 130, system: 70, idle: 900, nice: 0 };
  let pct = compute_cpu_usage_percent(base, next).expect("差分あり");
  assert!((pct - 50.0).abs() < 1e-6);

  let idle_only = CpuTicks { user: 100, system: 50, idle: 950, nice: 0 };
  assert_eq!(compute_cpu_usage_percent(base, idle_only), Some(0.0));

  let busy_only = CpuTicks { user: 150, system: 100, idle: 850, nice: 0 };
  assert_eq!(compute_cpu_usage_percent(base, busy_only), Some(100.0));

  assert_eq!(compute_cpu_usage_percent(base, base), None);

  let wrapped_prev = CpuTicks { user: u32::MAX - 9, system: u32::MAX - 4, idle: u32::MAX - 19, nice: 0 };
  let wrapped_curr = CpuTicks { user: 10, system: 5, idle: 60, nice: 0 };
  let wrapped_pct = compute_cpu_usage_percent(wrapped_prev, wrapped_curr).expect("ラップアラウンド");
  // d_user=20, d_system=10, d_idle=80 => 30 / 110
  assert!((wrapped_pct - (30.0 / 110.0 * 100.0)).abs() < 1e-6);
}

#[test]
fn memory_used_casts_u32_to_u64_before_multiplying_and_clamps() {
  let page_size = 16_384_u64;
  let total_64g = 64_u64 * 1024 * 1024 * 1024;
  // 実機 Mac mini の実測と同等: internal=1968032, purgeable=11117, wire=264071, compressor=280431
  let used = compute_memory_used_bytes(1_968_032, 11_117, 264_071, 280_431, page_size, total_64g);
  assert_eq!(used, 40_983_216_128);

  // purgeable > internal でもアンダーフローしない
  let saturated = compute_memory_used_bytes(10, 50, 100, 20, page_size, total_64g);
  assert_eq!(saturated, 120 * page_size);

  // 64GiB 超のページ数でも u32 乗算オーバーフローを起こさず total へクランプされる
  let total_128g = 128_u64 * 1024 * 1024 * 1024;
  let clamped = compute_memory_used_bytes(u32::MAX, 0, u32::MAX, u32::MAX, page_size, total_128g);
  assert_eq!(clamped, total_128g);

  assert_eq!(compute_memory_usage_percent(0, 0), 0.0);
}

#[test]
fn level_evaluation_checks_load_cpu_and_memory_boundaries() {
  let gib = 1024_u64 * 1024 * 1024;
  // load_1m == cores は正常、超えたら高負荷
  assert_eq!(evaluate_host_load_level(Some(50.0), 32 * gib, 64 * gib, 14.0, 14.0, 14), HostLoadLevel::Normal);
  assert_eq!(evaluate_host_load_level(Some(50.0), 32 * gib, 64 * gib, 14.01, 10.0, 14), HostLoadLevel::High);
  assert_eq!(evaluate_host_load_level(Some(50.0), 32 * gib, 64 * gib, 10.0, 14.01, 14), HostLoadLevel::High);
  // CPU 境界
  assert_eq!(evaluate_host_load_level(Some(89.9), 32 * gib, 64 * gib, 1.0, 1.0, 14), HostLoadLevel::Normal);
  assert_eq!(evaluate_host_load_level(Some(90.0), 32 * gib, 64 * gib, 1.0, 1.0, 14), HostLoadLevel::High);
  assert_eq!(evaluate_host_load_level(None, 32 * gib, 64 * gib, 1.0, 1.0, 14), HostLoadLevel::Normal);
  // メモリ境界（90%）
  assert_eq!(evaluate_host_load_level(None, 899, 1000, 1.0, 1.0, 14), HostLoadLevel::Normal);
  assert_eq!(evaluate_host_load_level(None, 900, 1000, 1.0, 1.0, 14), HostLoadLevel::High);
}

#[test]
fn collector_returns_none_cpu_on_first_cycle_diff_on_second_and_unavailable_on_error() {
  let t1 = Utc.with_ymd_and_hms(2026, 12, 2, 1, 0, 0).unwrap();
  let t2 = Utc.with_ymd_and_hms(2026, 12, 2, 1, 0, 30).unwrap();
  let t3 = Utc.with_ymd_and_hms(2026, 12, 2, 1, 1, 0).unwrap();
  let sampler = FakeSampler::new(vec![
    Ok(sample_metrics(Some(CpuTicks { user: 100, system: 50, idle: 850, nice: 0 }), 32, 64, [4.0, 3.0, 2.0], 14)),
    Ok(sample_metrics(Some(CpuTicks { user: 190, system: 60, idle: 850, nice: 0 }), 32, 64, [15.0, 12.0, 8.0], 14)),
    Err(HostLoadError::VmStatsFailed),
  ]);
  let mut collector = HostLoadCollector::new(Box::new(sampler));

  let first = collector.sample_at(t1);
  assert_eq!(first.summary(), HostLoadSummary::Ok(HostLoadLevel::Normal));
  match first {
    | HostLoadSample::Ok { cpu_usage_percent, load_avg_1m, cpu_logical_cores, .. } => {
      assert_eq!(cpu_usage_percent, None);
      assert_eq!(load_avg_1m, 4.0);
      assert_eq!(cpu_logical_cores, 14);
    },
    | HostLoadSample::Unavailable { .. } => panic!("1 回目は成功するはず"),
  }

  let second = collector.sample_at(t2);
  assert_eq!(second.summary(), HostLoadSummary::Ok(HostLoadLevel::High));
  match second {
    | HostLoadSample::Ok { cpu_usage_percent, .. } => {
      assert_eq!(cpu_usage_percent, Some(100.0));
    },
    | HostLoadSample::Unavailable { .. } => panic!("2 回目は成功するはず"),
  }

  let third = collector.sample_at(t3);
  assert_eq!(third, HostLoadSample::Unavailable { sampled_at: t3 });
  assert_eq!(third.summary(), HostLoadSummary::Unavailable);
}

#[test]
fn unsupported_sampler_returns_unsupported_platform_error() {
  let mut sampler = UnsupportedHostLoadSampler;
  assert_eq!(sampler.sample_raw(), Err(HostLoadError::UnsupportedPlatform));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_sampler_reads_valid_live_host_metrics() {
  let mut sampler = macos::MacOsHostLoadSampler;
  let metrics = sampler.sample_raw().expect("macOS 実機でホスト負荷を取得できる");
  assert!(metrics.cpu_ticks.is_some());
  assert!(metrics.cpu_logical_cores > 0);
  assert!(metrics.memory_total_bytes > 0);
  assert!(metrics.memory_used_bytes <= metrics.memory_total_bytes);
  assert!(metrics.load_avg.iter().all(|v| v.is_finite() && *v >= 0.0));
}
