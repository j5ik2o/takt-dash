use std::{
  collections::VecDeque,
  fs,
  sync::{Arc, Mutex},
};

use chrono::{TimeZone, Utc};
use serde_json::json;
use takt_dash_backend::{
  activity::ActivityStore,
  config::load_config,
  host_load::{CpuTicks, HostLoadError, HostLoadLevel, HostLoadSample, HostLoadSampler, RawHostMetrics},
  mcp::McpClientRegistry,
  poller::Poller,
  store::StateStore,
};
use tempfile::TempDir;
use tokio::sync::broadcast;

struct QueueSampler {
  results: Arc<Mutex<VecDeque<Result<RawHostMetrics, HostLoadError>>>>,
}

impl HostLoadSampler for QueueSampler {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError> {
    self.results.lock().unwrap().pop_front().unwrap_or(Err(HostLoadError::VmStatsFailed))
  }
}

fn metrics(user: u32, idle: u32, load_1m: f64) -> RawHostMetrics {
  let gib = 1024_u64 * 1024 * 1024;
  RawHostMetrics {
    cpu_ticks:          Some(CpuTicks { user, system: 0, idle, nice: 0 }),
    memory_used_bytes:  32 * gib,
    memory_total_bytes: 64 * gib,
    load_avg:           [load_1m, 2.0, 1.0],
    cpu_logical_cores:  14,
  }
}

fn write_config(dir: &TempDir, file_host: &str) -> std::path::PathBuf {
  let path = dir.path().join("taktdash.config.json");
  let project_dir = dir.path().join("proj");
  fs::create_dir_all(&project_dir).unwrap();
  // 到達不能なループバック HTTP ポートを指定し、プロジェクト読み取りは失敗するが
  // ローカルホスト負荷の採取は独立して完走することを確かめる。
  let body = json!({
    "mcpServers": {
      "mac-mini": {
        "type": "http",
        "url": "http://127.0.0.1:1/",
        "headers": { "Authorization": "Bearer test-token" },
        "fileHost": file_host
      }
    },
    "servers": {
      "mac-mini": { "name": "Mac mini", "kind": "Mac mini" }
    },
    "projects": [
      {
        "name": "sample",
        "server": "mac-mini",
        "about": "sample",
        "cwd": project_dir.to_string_lossy()
      }
    ],
    "intervalSeconds": 30,
    "sqlite": { "path": dir.path().join("activity.sqlite").to_string_lossy() }
  });
  fs::write(&path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
  path
}

#[tokio::test]
async fn poller_samples_host_load_independently_handles_failure_and_tracks_signature_and_reload() {
  let dir = TempDir::new().unwrap();
  let config_path = write_config(&dir, "local");
  let config = load_config(&config_path).unwrap();
  let activity = Arc::new(ActivityStore::open(&config.sqlite_path).unwrap());
  let store = Arc::new(StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds));
  store.set_server_hosts(config.server_hosts.clone());
  let (changes_tx, mut changes_rx) = broadcast::channel(16);
  let queue = Arc::new(Mutex::new(VecDeque::from([
    Ok(metrics(100, 900, 4.0)),
    Ok(metrics(120, 980, 4.5)),   // Normal のまま微変動
    Ok(metrics(140, 1060, 18.0)), // Normal -> High へ遷移
    Err(HostLoadError::VmStatsFailed),
  ])));
  let mut poller = Poller::new(config_path.clone(), activity, store.clone(), changes_tx, McpClientRegistry::new())
    .with_read_timeout(std::time::Duration::from_millis(200))
    .with_host_load_sampler(Box::new(QueueSampler { results: queue }));

  let now = Utc.with_ymd_and_hms(2026, 12, 2, 1, 0, 0).unwrap();

  // 1 サイクル目: プロジェクト読み取りは失敗するがサイクルは Ok、初回 CPU% は None
  let report1 = poller.read_cycle_once_at(now).await.expect("サイクル 1 成功");
  assert_eq!(report1.projects_failed, 1);
  assert!(matches!(
    store.host_load(),
    Some(HostLoadSample::Ok { level: HostLoadLevel::Normal, cpu_usage_percent: None, .. })
  ));
  assert!(changes_rx.try_recv().is_ok(), "初回は変化通知が送られる");

  // 2 サイクル目: 接続状態が既に Delayed のまま、host_load も Normal の微変動のみなら通知されない
  poller.read_cycle_once_at(now).await.expect("サイクル 2 成功");
  assert!(matches!(
    store.host_load(),
    Some(HostLoadSample::Ok { level: HostLoadLevel::Normal, cpu_usage_percent: Some(_), .. })
  ));
  assert!(changes_rx.try_recv().is_err(), "Normal 内の微変動では不要通知しない");

  // 3 サイクル目: Normal -> High 遷移で即時通知される
  poller.read_cycle_once_at(now).await.expect("サイクル 3 成功");
  assert!(matches!(store.host_load(), Some(HostLoadSample::Ok { level: HostLoadLevel::High, .. })));
  assert!(changes_rx.try_recv().is_ok(), "Normal -> High で即時通知される");

  // 4 サイクル目: 採取失敗してもサイクルは Ok、store には Unavailable が入り即時通知される
  poller.read_cycle_once_at(now).await.expect("サイクル 4 成功");
  assert!(matches!(store.host_load(), Some(HostLoadSample::Unavailable { .. })));
  assert!(changes_rx.try_recv().is_ok(), "Ok -> Unavailable で即時通知される");

  // 5 サイクル目: 設定リロードで Local -> Remote に変わると host_load が即座に None になる
  write_config(&dir, "dgx-spark");
  poller.read_cycle_once_at(now).await.expect("サイクル 5 成功");
  assert!(store.host_load().is_none(), "Remote へ切り替わったら host_load をクリアする");
}
