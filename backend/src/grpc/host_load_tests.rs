use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use prost::Message;

use super::*;
use crate::{
  config::ServerMeta,
  domain::{ProjectName, RemoteHost, ServerHost, ServerId},
  host_load::{HostLoadLevel, HostLoadSample},
};

fn project_view(name: &str, server_id: &str, write_server_id: &str, host: ServerHost) -> model::ProjectView {
  model::ProjectView {
    name: ProjectName::try_from(name).expect("valid project name"),
    about: String::new(),
    server_id: ServerId::try_from(server_id).expect("valid server id"),
    write_server_id: ServerId::try_from(write_server_id).expect("valid write server id"),
    concurrency: 1,
    host,
    connected: true,
    connection_state: Some(model::ConnectionState::Connected),
    last_read_at: None,
    restored_saved_at: None,
    goals: Vec::new(),
    tasks: Vec::new(),
    runs: Vec::new(),
    snapshot: None,
  }
}

fn sample_ok() -> HostLoadSample {
  HostLoadSample::Ok {
    sampled_at:         Utc.with_ymd_and_hms(2026, 12, 2, 1, 9, 0).unwrap(),
    level:              HostLoadLevel::Normal,
    cpu_usage_percent:  Some(38.7),
    memory_used_bytes:  40_983_216_128,
    memory_total_bytes: 68_719_476_736,
    load_avg_1m:        8.85,
    load_avg_5m:        7.61,
    load_avg_15m:       6.43,
    cpu_logical_cores:  14,
  }
}

#[test]
fn is_local_display_server_covers_all_config_patterns() {
  let remote_dgx = ServerHost::Remote(RemoteHost::try_from("dgx-spark").unwrap());

  // 1. stdio ローカル構成: 直接 Local
  let hosts = BTreeMap::from([("mac-mini".to_owned(), ServerHost::Local)]);
  let views = vec![project_view("p1", "mac-mini", "mac-mini", ServerHost::Local)];
  assert!(is_local_display_server("mac-mini", &hosts, &views));

  // 2. HTTP 読み構成: 読みカード（直接 Local）＋書込専用カード（fileHost 省略、W 全件 Local）
  let hosts =
    BTreeMap::from([("mac-mini-read".to_owned(), ServerHost::Local), ("mac-mini".to_owned(), ServerHost::Unknown)]);
  let views = vec![project_view("p1", "mac-mini-read", "mac-mini", ServerHost::Local)];
  assert!(is_local_display_server("mac-mini-read", &hosts, &views));
  assert!(is_local_display_server("mac-mini", &hosts, &views));

  // 3. 書込専用カードに Local と Remote が混在 → フェイルクローズ（false）
  let hosts = BTreeMap::from([
    ("mac-mini-read".to_owned(), ServerHost::Local),
    ("spark-read".to_owned(), remote_dgx.clone()),
    ("shared-writer".to_owned(), ServerHost::Unknown),
  ]);
  let views = vec![
    project_view("p1", "mac-mini-read", "shared-writer", ServerHost::Local),
    project_view("p2", "spark-read", "shared-writer", remote_dgx.clone()),
  ];
  assert!(!is_local_display_server("shared-writer", &hosts, &views));

  // 4. 書込専用カードに Remote を明示宣言 → 規則 1 が最優先で false
  let hosts =
    BTreeMap::from([("mac-mini-read".to_owned(), ServerHost::Local), ("remote-writer".to_owned(), remote_dgx.clone())]);
  let views = vec![project_view("p1", "mac-mini-read", "remote-writer", ServerHost::Local)];
  assert!(!is_local_display_server("remote-writer", &hosts, &views));

  // 5. リモートサーバー / fileHost 全面省略 → false
  let hosts =
    BTreeMap::from([("dgx-spark".to_owned(), remote_dgx.clone()), ("legacy".to_owned(), ServerHost::Unknown)]);
  let views = vec![
    project_view("p1", "dgx-spark", "dgx-spark", remote_dgx),
    project_view("p2", "legacy", "legacy", ServerHost::Unknown),
  ];
  assert!(!is_local_display_server("dgx-spark", &hosts, &views));
  assert!(!is_local_display_server("legacy", &hosts, &views));
  assert!(!is_local_display_server("unregistered", &hosts, &views));
}

#[test]
fn assemble_servers_attaches_host_load_only_to_local_servers_and_preserves_wire_compat() {
  let remote_dgx = ServerHost::Remote(RemoteHost::try_from("dgx-spark").unwrap());
  let servers = BTreeMap::from([
    ("mac-mini".to_owned(), ServerMeta { name: "Mac mini".to_owned(), kind: "Mac mini".to_owned() }),
    ("dgx".to_owned(), ServerMeta { name: "DGX Spark".to_owned(), kind: "DGX".to_owned() }),
  ]);
  let server_hosts = BTreeMap::from([
    ("mac-mini-read".to_owned(), ServerHost::Local),
    ("mac-mini".to_owned(), ServerHost::Unknown),
    ("dgx".to_owned(), remote_dgx.clone()),
  ]);
  let views = vec![
    project_view("p-local", "mac-mini-read", "mac-mini", ServerHost::Local),
    project_view("p-remote", "dgx", "dgx", remote_dgx),
  ];
  let sample = sample_ok();
  let assembled = assemble_servers(&servers, &server_hosts, Some(&sample), &views);
  let mini = assembled.iter().find(|s| s.server_id == "mac-mini").expect("mac-mini");
  let dgx = assembled.iter().find(|s| s.server_id == "dgx").expect("dgx");

  assert!(mini.write_only);
  let load = mini.host_load.as_ref().expect("ローカル書込専用カードに host_load が付く");
  assert_eq!(load.status, v1::HostLoadStatus::Ok as i32);
  assert_eq!(load.level, v1::HostLoadLevel::Normal as i32);
  assert_eq!(load.cpu_logical_cores, Some(14));
  assert!(dgx.host_load.is_none(), "リモートサーバーには host_load を付けない");

  // wire ラウンドトリップ互換確認
  let encoded = mini.encode_to_vec();
  let decoded = v1::Server::decode(encoded.as_slice()).expect("Server decode");
  assert_eq!(decoded, *mini);

  // 旧 backend（host_load なし）の wire を新 Server として decode すると host_load = None
  let legacy = v1::Server { host_load: None, ..mini.clone() };
  let legacy_decoded = v1::Server::decode(legacy.encode_to_vec().as_slice()).expect("legacy decode");
  assert!(legacy_decoded.host_load.is_none());
}
