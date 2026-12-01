//! #79 権威ファイル発行（Rust 側）の固定赤テスト。
//!
//! 製品コード（`backend/src`）を変更する前に、起動順・`EADDRINUSE` 非破壊・
//! 実効設定変更時の世代単調増加（A→B→A 含む）・再起動時世代継承・秘密非混入・
//! ファイル権限 `0600` の契約を外部ブラックボックス試験として固定する。

use std::{
  fs,
  net::{SocketAddr, TcpListener, TcpStream},
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
  process::{Child, Command, Stdio},
  thread,
  time::{Duration, Instant},
};

use serde_json::{json, Value};
use tempfile::TempDir;

const AUTHORITY_ENV: &str = "TAKTDASH_ACTIVITY_AUTHORITY_PATH";
const DASHBOARD_ENV: &str = "TAKTDASH_DASHBOARD_ID";

struct ChildGuard(Child);

impl ChildGuard {
  fn id(&self) -> u32 {
    self.0.id()
  }

  fn stop(&mut self) {
    let _ = self.0.kill();
    let _ = self.0.wait();
  }
}

impl Drop for ChildGuard {
  fn drop(&mut self) {
    self.stop();
  }
}

fn free_loopback_addr() -> SocketAddr {
  let listener = TcpListener::bind("127.0.0.1:0").expect("空きポートを確保できます");
  listener.local_addr().expect("待ち受けアドレスを読めます")
}

struct ConfigVariant<'a> {
  http_url:    &'a str,
  auth_token:  &'a str,
  stdio_arg:   &'a str,
  stdio_env:   &'a str,
  project_cwd: &'a Path,
}

fn write_config(path: &Path, listen: SocketAddr, variant: &ConfigVariant<'_>) {
  let payload = json!({
    "mcpServers": {
      "srv-http": {
        "type": "http",
        "url": variant.http_url,
        "headers": {
          "Authorization": format!("Bearer {}", variant.auth_token)
        }
      },
      "srv-stdio": {
        "command": "/bin/sh",
        "args": ["-c", variant.stdio_arg],
        "env": {
          "SECRET_ENV_KEY": variant.stdio_env
        }
      }
    },
    "servers": {
      "srv-http": { "name": "HTTP Server", "kind": "mac-mini", "concurrency": 1 },
      "srv-stdio": { "name": "Stdio Server", "kind": "mac-mini", "concurrency": 1 }
    },
    "projects": [
      { "name": "proj-http", "server": "srv-http", "cwd": variant.project_cwd },
      { "name": "proj-stdio", "server": "srv-stdio", "cwd": variant.project_cwd }
    ],
    "intervalSeconds": 1,
    "listen": listen.to_string()
  });
  let tmp = path.with_extension("json.tmp");
  fs::write(&tmp, payload.to_string()).expect("一時設定を書けます");
  fs::rename(&tmp, path).expect("設定を原子的に差し替えられます");
}

fn spawn_backend(
  config: &Path,
  sqlite: &Path,
  listen: SocketAddr,
  authority_override: Option<&Path>,
  dashboard_id: Option<&str>,
) -> ChildGuard {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_takt-dash-backend"));
  cmd
    .arg("--config")
    .arg(config)
    .arg("--sqlite")
    .arg(sqlite)
    .arg("--listen")
    .arg(listen.to_string())
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  match authority_override {
    | Some(path) => {
      cmd.env(AUTHORITY_ENV, path);
    },
    | None => {
      cmd.env_remove(AUTHORITY_ENV);
    },
  }
  match dashboard_id {
    | Some(id) => {
      cmd.env(DASHBOARD_ENV, id);
    },
    | None => {
      cmd.env_remove(DASHBOARD_ENV);
    },
  }
  ChildGuard(cmd.spawn().expect("backend プロセスを起動できます"))
}

fn wait_for_port(addr: SocketAddr, timeout: Duration) {
  let deadline = Instant::now() + timeout;
  while Instant::now() < deadline {
    if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok() {
      return;
    }
    thread::sleep(Duration::from_millis(25));
  }
  panic!("backend が {addr} で待ち受けませんでした");
}

fn wait_for_authority(path: &Path, timeout: Duration, predicate: impl Fn(&Value) -> bool) -> Option<(String, Value)> {
  let deadline = Instant::now() + timeout;
  while Instant::now() < deadline {
    if let Ok(raw) = fs::read_to_string(path) {
      if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
        if predicate(&parsed) {
          return Some((raw, parsed));
        }
      }
    }
    thread::sleep(Duration::from_millis(30));
  }
  None
}

fn assert_no_secrets_and_mode_0600(path: &Path, raw: &str, secrets: &[&str]) {
  let mode = fs::metadata(path).expect("権威ファイルの metadata を読めます").permissions().mode() & 0o777;
  assert_eq!(mode, 0o600, "権威ファイルは一時ファイル作成段階から 0600 である必要があります");
  for secret in secrets {
    assert!(!raw.contains(secret), "権威 JSON に秘密・接続先・cwd ({secret}) を出力してはいけません");
  }
}

#[test]
fn startup_publishes_active_authority_with_0600_mode_and_no_secrets() {
  let dir = TempDir::new().expect("一時ディレクトリを作れます");
  let cwd = dir.path().join("secret-cwd-alpha");
  fs::create_dir_all(&cwd).expect("cwd を作れます");
  let config_path = dir.path().join("taktdash.config.json");
  let sqlite_path = dir.path().join("taktdash.sqlite");
  let default_authority_path = dir.path().join("activity-authority.json");
  let listen = free_loopback_addr();

  write_config(&config_path, listen, &ConfigVariant {
    http_url:    "http://127.0.0.1:19999/",
    auth_token:  "SECRET_TOKEN_ALPHA",
    stdio_arg:   "exit 0",
    stdio_env:   "SECRET_ENV_ALPHA",
    project_cwd: &cwd,
  });

  let backend = spawn_backend(&config_path, &sqlite_path, listen, None, Some("dash-startup"));
  wait_for_port(listen, Duration::from_secs(10));

  let found = wait_for_authority(&default_authority_path, Duration::from_secs(2), |value| value["status"] == "active");
  let (raw, parsed) = found.expect("起動後に --sqlite 親ディレクトリへ active な activity-authority.json が発行される");
  assert_eq!(parsed["version"], 1);
  assert_eq!(parsed["dashboardId"], "dash-startup");
  assert_eq!(parsed["generation"], 1);
  assert_eq!(parsed["publisherPid"], u64::from(backend.id()));
  assert!(parsed["publisherId"].as_str().is_some_and(|s| !s.is_empty()));
  assert!(parsed["scope"].as_str().is_some_and(|s| !s.is_empty()));
  assert_no_secrets_and_mode_0600(&default_authority_path, &raw, &[
    "SECRET_TOKEN_ALPHA",
    "SECRET_ENV_ALPHA",
    "secret-cwd-alpha",
    "127.0.0.1:19999",
  ]);
}

#[test]
fn duplicate_startup_bind_failure_does_not_clobber_active_authority() {
  let dir = TempDir::new().expect("一時ディレクトリを作れます");
  let cwd = dir.path().join("proj-cwd");
  fs::create_dir_all(&cwd).expect("cwd を作れます");
  let config_path = dir.path().join("taktdash.config.json");
  let sqlite_path = dir.path().join("taktdash.sqlite");
  let authority_path = dir.path().join("activity-authority.json");
  let listen = free_loopback_addr();

  write_config(&config_path, listen, &ConfigVariant {
    http_url:    "http://127.0.0.1:19998/",
    auth_token:  "SECRET_TOKEN_DUP",
    stdio_arg:   "exit 0",
    stdio_env:   "SECRET_ENV_DUP",
    project_cwd: &cwd,
  });

  let primary = spawn_backend(&config_path, &sqlite_path, listen, Some(&authority_path), Some("dash-dup"));
  wait_for_port(listen, Duration::from_secs(10));
  let (before_raw, _) = wait_for_authority(&authority_path, Duration::from_secs(2), |value| {
    value["status"] == "active" && value["publisherPid"] == u64::from(primary.id())
  })
  .expect("先行プロセスが active な権威ファイルを発行している");

  let status = Command::new(env!("CARGO_BIN_EXE_takt-dash-backend"))
    .arg("--config")
    .arg(&config_path)
    .arg("--sqlite")
    .arg(&sqlite_path)
    .arg("--listen")
    .arg(listen.to_string())
    .env(AUTHORITY_ENV, &authority_path)
    .env(DASHBOARD_ENV, "dash-dup")
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .status()
    .expect("重複プロセスを実行できます");
  assert!(!status.success(), "重複起動は EADDRINUSE で失敗終了する");

  let after_raw = fs::read_to_string(&authority_path).expect("稼働中権威ファイルを読めます");
  assert_eq!(after_raw, before_raw, "重複起動の bind 失敗で稼働中プロセスの権威ファイルを破壊しない");
}

#[test]
fn effective_config_changes_bump_generation_monotonically_and_unchanged_cycle_keeps_it() {
  let dir = TempDir::new().expect("一時ディレクトリを作れます");
  let cwd_a = dir.path().join("secret-cwd-a");
  let cwd_b = dir.path().join("secret-cwd-b");
  fs::create_dir_all(&cwd_a).expect("cwd_a を作れます");
  fs::create_dir_all(&cwd_b).expect("cwd_b を作れます");
  let config_path = dir.path().join("taktdash.config.json");
  let sqlite_path = dir.path().join("taktdash.sqlite");
  let authority_path = dir.path().join("activity-authority.json");
  let listen = free_loopback_addr();

  let variant_a = ConfigVariant {
    http_url:    "http://127.0.0.1:19991/",
    auth_token:  "SECRET_TOKEN_A",
    stdio_arg:   "exit 0",
    stdio_env:   "SECRET_ENV_A",
    project_cwd: &cwd_a,
  };
  let variant_b = ConfigVariant {
    http_url:    "http://127.0.0.1:19992/",
    auth_token:  "SECRET_TOKEN_B",
    stdio_arg:   "exit 0 # changed",
    stdio_env:   "SECRET_ENV_B",
    project_cwd: &cwd_b,
  };

  write_config(&config_path, listen, &variant_a);
  let _backend = spawn_backend(&config_path, &sqlite_path, listen, Some(&authority_path), Some("dash-gen"));
  wait_for_port(listen, Duration::from_secs(10));

  wait_for_authority(&authority_path, Duration::from_secs(2), |v| v["status"] == "active" && v["generation"] == 1)
    .expect("初回起動で generation 1 が active になる");

  thread::sleep(Duration::from_millis(1300));
  let after_idle: Value =
    serde_json::from_str(&fs::read_to_string(&authority_path).expect("権威ファイルを読めます")).expect("JSON");
  assert_eq!(after_idle["generation"], 1, "実効設定が無変更の周期では generation を維持する");

  write_config(&config_path, listen, &variant_b);
  let (raw_b, _) =
    wait_for_authority(&authority_path, Duration::from_secs(4), |v| v["status"] == "active" && v["generation"] == 2)
      .expect("同一 ID の接続先・認証・cwd 変更で generation 2 へ単調増加する");
  assert_no_secrets_and_mode_0600(&authority_path, &raw_b, &["SECRET_TOKEN_B", "SECRET_ENV_B", "secret-cwd-b"]);

  write_config(&config_path, listen, &variant_a);
  wait_for_authority(&authority_path, Duration::from_secs(4), |v| v["status"] == "active" && v["generation"] == 3)
    .expect("A→B→A へ戻しても旧 generation 1 を再利用せず generation 3 になる");
}

#[test]
fn restart_monotonically_increments_existing_disk_generation() {
  let dir = TempDir::new().expect("一時ディレクトリを作れます");
  let cwd = dir.path().join("proj-restart");
  fs::create_dir_all(&cwd).expect("cwd を作れます");
  let config_path = dir.path().join("taktdash.config.json");
  let sqlite_path = dir.path().join("taktdash.sqlite");
  let authority_path: PathBuf = dir.path().join("activity-authority.json");
  let listen = free_loopback_addr();

  fs::write(
    &authority_path,
    json!({
      "version": 1,
      "dashboardId": "dash-restart",
      "publisherId": "previous-boot-id",
      "publisherPid": 99_999_999,
      "generation": 5,
      "status": "active",
      "scope": "old-scope"
    })
    .to_string(),
  )
  .expect("既存権威ファイルを配置できます");

  write_config(&config_path, listen, &ConfigVariant {
    http_url:    "http://127.0.0.1:19997/",
    auth_token:  "SECRET_TOKEN_RESTART",
    stdio_arg:   "exit 0",
    stdio_env:   "SECRET_ENV_RESTART",
    project_cwd: &cwd,
  });

  let backend = spawn_backend(&config_path, &sqlite_path, listen, Some(&authority_path), Some("dash-restart"));
  wait_for_port(listen, Duration::from_secs(10));

  let (raw, parsed) = wait_for_authority(&authority_path, Duration::from_secs(2), |v| {
    v["status"] == "active" && v["publisherPid"] == u64::from(backend.id())
  })
  .expect("再起動後に新発行者で active な権威ファイルが更新される");
  assert_eq!(parsed["generation"], 6, "再起動時はディスク上の既存 generation (5) から 6 へ単調増加する");
  assert_ne!(parsed["publisherId"], "previous-boot-id", "再起動で新しい publisherId を発行する");
  assert_no_secrets_and_mode_0600(&authority_path, &raw, &["SECRET_TOKEN_RESTART", "SECRET_ENV_RESTART"]);
}

fn wait_for_exit_within(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
  let deadline = Instant::now() + timeout;
  while Instant::now() < deadline {
    if let Some(status) = child.try_wait().expect("子プロセスの状態を確認できます") {
      return Some(status);
    }
    thread::sleep(Duration::from_millis(25));
  }
  None
}

#[test]
fn corrupted_or_unknown_version_authority_fails_startup_without_reusing_generation_one() {
  let cases = [
    ("不正 JSON", "{broken".to_owned()),
    (
      "未知バージョン",
      json!({
        "version": 2,
        "dashboardId": "dash-corrupt",
        "publisherId": "future-boot",
        "publisherPid": 99_999_999,
        "generation": 9,
        "status": "active",
        "scope": "future-scope"
      })
      .to_string(),
    ),
  ];

  for (label, initial_contents) in cases {
    let dir = TempDir::new().expect("一時ディレクトリを作れます");
    let cwd = dir.path().join("proj-corrupt");
    fs::create_dir_all(&cwd).expect("cwd を作れます");
    let config_path = dir.path().join("taktdash.config.json");
    let sqlite_path = dir.path().join("taktdash.sqlite");
    let authority_path = dir.path().join("activity-authority.json");
    let listen = free_loopback_addr();

    fs::write(&authority_path, &initial_contents).expect("破損または未知版の権威ファイルを配置できます");
    write_config(&config_path, listen, &ConfigVariant {
      http_url:    "http://127.0.0.1:19996/",
      auth_token:  "SECRET_TOKEN_CORRUPT",
      stdio_arg:   "exit 0",
      stdio_env:   "SECRET_ENV_CORRUPT",
      project_cwd: &cwd,
    });

    let mut guard = spawn_backend(&config_path, &sqlite_path, listen, Some(&authority_path), Some("dash-corrupt"));
    let exit_status = wait_for_exit_within(&mut guard.0, Duration::from_secs(2));
    guard.stop();

    assert!(
      exit_status.is_some_and(|status| !status.success()),
      "{label} の既存権威ファイルでは generation 1 へフォールバックせず起動を失敗終了する"
    );
    let after = fs::read_to_string(&authority_path).expect("既存の権威ファイルが残っている");
    assert_eq!(after, initial_contents, "{label} の既存権威ファイルを generation 1 で上書きしない");
  }
}
