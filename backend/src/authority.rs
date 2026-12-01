//! アクティビティ一覧の閲覧範囲を確定するための権威記録を発行する。
//!
//! 権威ファイルは同一ホスト上の BFF が読む唯一の真実源である。秘密・接続先 URL・
//! 認証ヘッダー・子プロセスの起動情報・cwd は決して出力せず、起動ごとに一意な
//! `publisherId`、再利用しない `generation`、非秘密の閲覧範囲を表す `scope` だけを持つ。
//! 実効設定の差分検知は、秘密を含むためメモリ内のフィンガープリントだけで行い、
//! ディスクへは出さない。
//!
//! 書き込みは排他ロックの下で、一時ファイルを権限 `0600` で作成してから原子的に
//! リネームする。待ち受けアドレスの確保に失敗したプロセスはこのモジュールへ到達
//! しないため、重複起動の `EADDRINUSE` で稼働中の権威ファイルを壊さない。

use std::{
  fs::{self, File, OpenOptions},
  io::{self, Read, Write},
  os::unix::fs::{OpenOptionsExt, PermissionsExt},
  path::{Path, PathBuf},
  sync::atomic::{AtomicU64, Ordering},
  time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::config::{Config, McpServer};

/// 権威ファイルの絶対パスを明示する環境変数。未設定時は `--sqlite` の親を使う。
pub const AUTHORITY_PATH_ENV: &str = "TAKTDASH_ACTIVITY_AUTHORITY_PATH";
/// 配備固定のダッシュボード識別子。未設定時は設定ファイル基準の固定識別子になる。
pub const DASHBOARD_ID_ENV: &str = "TAKTDASH_DASHBOARD_ID";

const AUTHORITY_FILE_NAME: &str = "activity-authority.json";
const LOCK_FILE_NAME: &str = "activity-authority.lock";
const RECORD_VERSION: u8 = 1;
const STATUS_APPLYING: &str = "applying";
const STATUS_ACTIVE: &str = "active";

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize)]
struct AuthorityRecord {
  version:       u8,
  #[serde(rename = "dashboardId")]
  dashboard_id:  String,
  #[serde(rename = "publisherId")]
  publisher_id:  String,
  #[serde(rename = "publisherPid")]
  publisher_pid: u32,
  generation:    u64,
  status:        String,
  scope:         String,
}

/// 権威ファイルを発行・更新する。プロセス内に 1 つだけ持つ。
#[derive(Debug)]
pub struct ActivityAuthority {
  authority_path: PathBuf,
  lock_path:      PathBuf,
  dashboard_id:   String,
  publisher_id:   String,
  publisher_pid:  u32,
  generation:     u64,
  scope:          String,
  fingerprint:    Option<u64>,
}

impl ActivityAuthority {
  /// 配置から権威ファイルのパスを決め、この起動の識別子を用意する。
  /// ファイルへはまだ書かない。待ち受けの確保後に [`ActivityAuthority::start`] を呼ぶ。
  pub fn new(sqlite_path: &Path, config_path: &Path) -> io::Result<Self> {
    let authority_path = authority_path(sqlite_path);
    if let Some(parent) = authority_path.parent() {
      fs::create_dir_all(parent)?;
    }
    let lock_path = authority_path.with_file_name(LOCK_FILE_NAME);
    let dashboard_id = std::env::var(DASHBOARD_ID_ENV)
      .ok()
      .filter(|value| !value.is_empty())
      .unwrap_or_else(|| format!("taktdash-{:016x}", fingerprint_text(&config_path.to_string_lossy())));
    let publisher_pid = std::process::id();
    let publisher_id = new_publisher_id(publisher_pid);
    Ok(ActivityAuthority {
      authority_path,
      lock_path,
      dashboard_id,
      publisher_id,
      publisher_pid,
      generation: 0,
      scope: String::new(),
      fingerprint: None,
    })
  }

  /// 起動時に「反映中」を確定する。既存の世代を読み、排他ロックの下で 1 つ進める。
  pub fn start(&mut self, scope: &str) -> io::Result<()> {
    let lock = self.open_lock()?;
    lock.lock()?;
    // 既存ファイルが読めない・不正・未知の版なら、世代 1 へ戻さず起動を失敗させる。
    // 初回でファイルが無い場合だけ、設計どおり世代 1 から始める。
    let existing = read_generation(&self.authority_path)?;
    self.generation = existing.map(|value| value.saturating_add(1)).unwrap_or(1);
    self.scope = scope.to_owned();
    let result = self.write_record(STATUS_APPLYING);
    let _ = lock.unlock();
    result
  }

  /// 初期設定の適用と基準破棄が終わった時点で「有効」を確定する。
  pub fn confirm_initial(&mut self, scope: &str, fingerprint: u64) -> io::Result<()> {
    self.scope = scope.to_owned();
    let result = self.write_status(STATUS_ACTIVE);
    if result.is_ok() {
      self.fingerprint = Some(fingerprint);
    }
    result
  }

  /// 実効設定のフィンガープリントを比べ、変わっていれば真を返す。
  /// 初回はこの起動の基準として覚えるだけで、世代を進めない。
  pub fn effective_config_changed(&mut self, fingerprint: u64) -> bool {
    match self.fingerprint {
      | Some(existing) => existing != fingerprint,
      | None => {
        self.fingerprint = Some(fingerprint);
        false
      },
    }
  }

  /// 稼働中の実効設定変更で、ストアを触る前に「反映中」を確定し、成功したときだけ
  /// 世代を 1 つ進める。確定できなければ変更を開始しない（設計 L78）。
  pub fn begin_change(&mut self) -> io::Result<()> {
    self.write_status(STATUS_APPLYING)?;
    self.generation = self.generation.saturating_add(1);
    Ok(())
  }

  /// 世代・閲覧範囲・「有効」を一括確定する。フィンガープリントは確定後だけ更新する。
  pub fn confirm_change(&mut self, scope: &str, fingerprint: u64) -> io::Result<()> {
    self.scope = scope.to_owned();
    let result = self.write_status(STATUS_ACTIVE);
    if result.is_ok() {
      self.fingerprint = Some(fingerprint);
    }
    result
  }

  /// 実効設定のフィンガープリント。秘密・接続先・cwd を含むため、メモリ内の比較にだけ使う。
  pub fn fingerprint_for(config: &Config) -> u64 {
    let mut parts: Vec<String> = Vec::new();
    for (server_id, server) in &config.servers {
      match server {
        | McpServer::Stdio(stdio) => {
          parts.push(format!("server:{server_id}:stdio:{}", stdio.command));
          for argument in &stdio.args {
            parts.push(format!("arg:{argument}"));
          }
          for (key, value) in &stdio.env {
            parts.push(format!("env:{key}={value}"));
          }
        },
        | McpServer::Http(http) => {
          parts.push(format!("server:{server_id}:http:{}", http.endpoint.url()));
          parts.push(format!("authorization:{server_id}:{}", http.authorization));
        },
      }
    }
    for project in &config.projects {
      parts.push(format!(
        "project:{}:{}:{}:{}",
        project.name,
        project.server,
        project.write_server,
        project.cwd.to_string_lossy()
      ));
    }
    fingerprint_text(&parts.join("\n"))
  }

  /// 閲覧範囲のうち非秘密の値（サーバー ID とプロジェクトの所属名）だけを正規化してハッシュにする。
  pub fn scope_for(config: &Config) -> String {
    let mut parts: Vec<String> = Vec::new();
    for server_id in config.servers.keys() {
      parts.push(format!("server:{server_id}"));
    }
    for project in &config.projects {
      parts.push(format!("project:{}:{}:{}", project.name, project.server, project.write_server));
    }
    format!("{:016x}", fingerprint_text(&parts.join("\n")))
  }

  fn open_lock(&self) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&self.lock_path)
  }

  fn write_status(&self, status: &str) -> io::Result<()> {
    let lock = self.open_lock()?;
    lock.lock()?;
    let result = self.write_record(status);
    let _ = lock.unlock();
    result
  }

  /// 排他ロックを保持したまま、一時ファイルを `0600` で作って原子的に差し替える。
  fn write_record(&self, status: &str) -> io::Result<()> {
    let record = AuthorityRecord {
      version:       RECORD_VERSION,
      dashboard_id:  self.dashboard_id.clone(),
      publisher_id:  self.publisher_id.clone(),
      publisher_pid: self.publisher_pid,
      generation:    self.generation,
      status:        status.to_owned(),
      scope:         self.scope.clone(),
    };
    let encoded = serde_json::to_vec(&record).map_err(io::Error::other)?;
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp_path =
      self.authority_path.with_file_name(format!(".{AUTHORITY_FILE_NAME}.tmp.{}.{}", self.publisher_pid, sequence));
    let result = (|| {
      let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp_path)?;
      file.set_permissions(fs::Permissions::from_mode(0o600))?;
      file.write_all(&encoded)?;
      file.sync_all()?;
      drop(file);
      fs::rename(&temp_path, &self.authority_path)
    })();
    if result.is_err() {
      let _ = fs::remove_file(&temp_path);
    }
    result
  }
}

/// 環境変数があればそのパス、無ければ `--sqlite` の親ディレクトリの既定ファイルを使う。
pub fn authority_path(sqlite_path: &Path) -> PathBuf {
  if let Ok(configured) = std::env::var(AUTHORITY_PATH_ENV) {
    if !configured.is_empty() {
      return PathBuf::from(configured);
    }
  }
  let parent = sqlite_path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
  parent.join(AUTHORITY_FILE_NAME)
}

/// 既存の権威ファイルから世代を読む。ファイルが無ければ `None`（初回起動）を返し、
/// 読取不能・不正 JSON・未知の版・不正な世代はエラーにしてフェイルクローズさせる。
fn read_generation(path: &Path) -> io::Result<Option<u64>> {
  let mut raw = String::new();
  match File::open(path) {
    | Ok(mut file) => {
      file.read_to_string(&mut raw)?;
    },
    | Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
    | Err(error) => return Err(error),
  }
  let record: AuthorityRecord = serde_json::from_str(&raw).map_err(|error| {
    io::Error::new(io::ErrorKind::InvalidData, format!("activity authority record is invalid: {error}"))
  })?;
  if record.version != RECORD_VERSION || record.generation < 1 {
    return Err(io::Error::new(
      io::ErrorKind::InvalidData,
      "activity authority record has an unsupported version or generation",
    ));
  }
  Ok(Some(record.generation))
}

fn new_publisher_id(pid: u32) -> String {
  let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_nanos()).unwrap_or_default();
  let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
  format!("{pid}-{nanos}-{sequence}")
}

/// FNV-1a の 64 ビット。メモリ内の比較と非秘密のハッシュ表示だけに使う。
fn fingerprint_text(text: &str) -> u64 {
  let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
  for byte in text.as_bytes() {
    hash ^= u64::from(*byte);
    hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
  }
  hash
}
