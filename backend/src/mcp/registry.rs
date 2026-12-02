//! プロジェクト単位の takt-mcp 子プロセスの共有レジストリ。
//!
//! 接続は用途別のレーンに分けます。定期読み取り（[`crate::poller::Poller`]）は
//! [`Lane::Poller`]、画面からの読み取りは [`Lane::Screen`]、書き込み RPC は
//! [`Lane::Write`] を使い、レーンごとに別の子プロセスを持ちます。重い読み取りが
//! 走っても、書き込みと画面の読み取りは別の子プロセスで進みます。
//! 起動設定が変わったプロジェクトは旧ハンドルを外して作り直し、作り直したことを記録して
//! 定期読み取り側が差分基準をリセットできるようにします。
//!
//! あわせて、プロジェクトごとの書き込みの通し番号を持ちます。書き込み RPC が成功する
//! たびに進め、定期読み取りは読み取り開始時点の番号と比べることで、読み取りの途中で
//! 書き込みが完了した場合に古い読み取り結果を捨てられます。
//!
//! 通し番号の判定と反映が書き込みと競合しないよう、プロジェクトごとの書き込みゲートも
//! 持ちます。書き込み側は書き込み RPC の発行前から通し番号の記録まで、定期読み取りは
//! 古さの確認から結果の反映の完了まで、同じゲートを保持して直列化します。

use std::{
  collections::{BTreeMap, BTreeSet},
  path::PathBuf,
  sync::{Arc, Mutex},
  time::Duration,
};

use tokio::{sync::Mutex as AsyncMutex, task::JoinSet};

use super::{http::SESSION_CLOSE_BOUND, HttpReadHandle, HttpSession, McpClient, McpClientConfig};
use crate::{config::HttpMcpServer, domain::ScreenReadLanes};

/// backend の停止で、takt-mcp への接続を閉じる段の上限。
///
/// 閉じる処理はすべて同時に始めるので、応答しないサーバーも 1 件の上限
/// （[`SESSION_CLOSE_BOUND`]）で打ち切られ、この上限の前に終わります。これを超えて待つのは、
/// 画面の読み書きの要求が道具の呼び出しの間クライアントの鍵を持っている stdio の子プロセスだけで、
/// それは見捨てます（プロセスの終了で `kill_on_drop` により止まります）。
pub const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(15);

const _: () = assert!(
  SESSION_CLOSE_BOUND.as_secs() < SHUTDOWN_DEADLINE.as_secs(),
  "応答しないサーバーも、閉じる段の上限の前に打ち切られるようにします"
);

/// takt-mcp への接続の用途を表すレーン。
///
/// レーンごとに子プロセスが分かれるため、1つのレーンの重い呼び出しが他のレーンを
/// 待たせることはありません。画面読み取りレーンだけが複数本にでき、本数は設定で決まります。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
  /// poller の定期読み取り。プロジェクトごとに1本で固定します。
  Poller,
  /// 画面からの読み取り。プロジェクトごとに設定値（1〜3本）だけ持ちます。
  Screen,
  /// 書き込み RPC。プロジェクトごとに1本で固定します。
  Write,
  /// manager 用の接続。終了依頼（`takt_finish_goal`）だけを投函します。`manager: true` を
  /// 付けた stdio エントリが設定されているときだけ使い、読み取り・書き込みのレーンとは
  /// 子プロセスを共有しません。
  Manager,
}

impl Lane {
  /// ログと識別に使うレーンの名前。
  pub fn name(self) -> &'static str {
    match self {
      | Lane::Poller => "poller",
      | Lane::Screen => "screen",
      | Lane::Write => "write",
      | Lane::Manager => "manager",
    }
  }
}

/// レジストリの内部キー。画面読み取りレーンは本数分の番号で区別します。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum LaneKey {
  Poller,
  Screen(u32),
  Write,
  Manager,
}

impl LaneKey {
  /// 子プロセスのログへ出すレーン名。画面読み取りは番号つきで区別します。
  fn label(&self) -> String {
    match self {
      | LaneKey::Poller => "poller".to_owned(),
      | LaneKey::Screen(index) => format!("screen-{index}"),
      | LaneKey::Write => "write".to_owned(),
      | LaneKey::Manager => "manager".to_owned(),
    }
  }
}

/// レジストリのキー。設定上、プロジェクト名はサーバー内で一意です。
type ClientKey = (String, String, LaneKey);

/// プロジェクトを指すキー。poller の再構築記録とレーンをまたぐ書き込みの記録に使います。
type ProjectKey = (String, String);

/// レジストリが貸し出すクライアントの取っ手。クライアントごとの排他はこの中の
/// [`tokio::sync::Mutex`] で行います。
pub type ClientHandle = Arc<AsyncMutex<McpClient>>;

/// 定期読み取りへ渡す、同じ取得時点の読取先と、書き込み先の通し番号。
pub(crate) struct ClientRead {
  pub(crate) client:         ClientHandle,
  pub(crate) cwd:            std::path::PathBuf,
  pub(crate) rebuilt:        bool,
  pub(crate) write_sequence: u64,
}

/// 1 レーン分のクライアントと、その起動設定。
struct Entry {
  config:       McpClientConfig,
  /// 子プロセスの起動位置。Remote / Unknown ではプロジェクト外の信頼した起点です。
  spawn_origin: Option<PathBuf>,
  client:       ClientHandle,
}

/// 常駐 HTTP サーバー 1 台分のセッションと、その接続先。
struct HttpEntry {
  server:  HttpMcpServer,
  session: HttpSession,
}

/// レジストリの内部状態。map と「作り直した」集合と書き込みの通し番号を同じロックで保護します。
#[derive(Default)]
struct RegistryInner {
  clients:        BTreeMap<ClientKey, Entry>,
  rebuilt:        BTreeSet<ProjectKey>,
  /// 設定の反映で HTTP と分かったサーバーと、その接続先。旧設定で開始済みの要求に、
  /// レーンや旧接続先の置き場を登録させないために使います。
  http_endpoints: BTreeMap<String, HttpMcpServer>,
  /// 設定を 1 回でも反映したか。反映の前は、`http_endpoints` が空でも「設定から消えた」とは
  /// みなしません。
  configured:     bool,
  /// 常駐 HTTP サーバーごとのセッション。画面の読み取りと書き込みの要求が共有します。
  http_sessions:  BTreeMap<String, HttpEntry>,
  /// 画面読み取りレーンの次回割り当て位置。プロジェクトごとにラウンドロビンで進めます。
  screen_next:    BTreeMap<ProjectKey, u32>,
  /// プロジェクトごとの書き込みの通し番号。書き込みが成功するたびに1つ進めます。
  write_counts:   BTreeMap<ProjectKey, u64>,
  /// プロジェクトごとの書き込みゲート。書き込み経路と定期読み取りの反映の段が共有し、
  /// 通し番号の前進と読み取り結果の反映を直列化します。通し番号そのものとは別の構造に
  /// することで、ゲートを保持したまま通し番号を記録してもデッドロックしません。
  write_gates:    BTreeMap<ProjectKey, Arc<AsyncMutex<()>>>,
}

/// プロジェクトごとの takt-mcp クライアントをレーン別に所有するレジストリ。
///
/// map 自体の排他は [`std::sync::Mutex`] で行い、ガードは各メソッドの式の中だけに閉じて
/// `.await` を跨ぎません。クライアントごとの排他は [`tokio::sync::Mutex`] で行い、1 回の
/// 道具操作の間だけ保持します。
#[derive(Clone, Default)]
pub struct McpClientRegistry {
  inner: Arc<Mutex<RegistryInner>>,
}

impl McpClientRegistry {
  pub fn new() -> Self {
    Self::default()
  }

  /// 指定したプロジェクト・レーンのクライアントを返す。
  ///
  /// 登録が無ければ `make` で起動設定を作って登録します。登録済みのクライアントの起動設定が
  /// `make` の返す設定と異なる場合は、旧ハンドルをレジストリから外して新しい設定で作り直し、
  /// poller レーンの作り直しを記録します。戻り値の2つ目は、クライアントを新規に
  /// 作った（作り直しを含む）かどうかで、呼び出し側が起動時の温めを行う判断に使います。
  ///
  /// 子プロセスの起動は最初の道具呼び出しまで遅延します（温めは呼び出し側が行います）。
  pub fn client(
    &self,
    server_id: &str,
    project: &str,
    lane: Lane,
    make: impl FnOnce() -> McpClientConfig,
  ) -> (ClientHandle, bool) {
    let lane_key = match lane {
      | Lane::Poller => LaneKey::Poller,
      | Lane::Write => LaneKey::Write,
      | Lane::Manager => LaneKey::Manager,
      // 画面読み取りを本数で選ぶ場合は screen_client を使います。ここでは1本目を返します。
      | Lane::Screen => LaneKey::Screen(0),
    };
    self.client_for_key(server_id, project, lane_key, make(), None)
  }

  /// 子プロセスの起動位置を指定して、レーンのクライアントを取得または作成する。
  ///
  /// Remote / Unknown のプロジェクトで、存在しないローカルの project.cwd を
  /// `current_dir` にしないために使います。起動位置が変わったプロジェクトは、
  /// 設定が同じでも旧クライアントを外して作り直します。
  pub fn client_with_origin(
    &self,
    server_id: &str,
    project: &str,
    lane: Lane,
    make: impl FnOnce() -> McpClientConfig,
    spawn_origin: Option<PathBuf>,
  ) -> (ClientHandle, bool) {
    let lane_key = match lane {
      | Lane::Poller => LaneKey::Poller,
      | Lane::Write => LaneKey::Write,
      | Lane::Manager => LaneKey::Manager,
      | Lane::Screen => LaneKey::Screen(0),
    };
    self.client_for_key(server_id, project, lane_key, make(), spawn_origin)
  }

  /// 画面読み取りレーンのクライアントを、要求ごとにラウンドロビンで1本選んで返す。
  ///
  /// `lanes` 本の中から前回の次の位置を選びます。全本が使用中でも、選んだ1本のロックが
  /// 空くのを待つ形で構いません（呼び出し側がロック取得で待ちます）。
  pub fn screen_client(
    &self,
    server_id: &str,
    project: &str,
    lanes: ScreenReadLanes,
    make: impl FnOnce() -> McpClientConfig,
  ) -> ClientHandle {
    let lanes = lanes.get();
    let index = {
      let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      let project_key = (server_id.to_owned(), project.to_owned());
      let next = inner.screen_next.entry(project_key).or_insert(0);
      let index = *next % lanes;
      *next = next.wrapping_add(1);
      index
    };
    self.client_for_key(server_id, project, LaneKey::Screen(index), make(), None).0
  }

  /// 画面読み取りレーンのクライアントを、起動位置を指定して取得または作成する。
  pub fn screen_client_with_origin(
    &self,
    server_id: &str,
    project: &str,
    lanes: ScreenReadLanes,
    make: impl FnOnce() -> McpClientConfig,
    spawn_origin: Option<PathBuf>,
  ) -> ClientHandle {
    let lanes = lanes.get();
    let index = {
      let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      let project_key = (server_id.to_owned(), project.to_owned());
      let next = inner.screen_next.entry(project_key).or_insert(0);
      let index = *next % lanes;
      *next = next.wrapping_add(1);
      index
    };
    self.client_for_key(server_id, project, LaneKey::Screen(index), make(), spawn_origin).0
  }

  /// 常駐 HTTP サーバーのセッションを返す。画面の読み取りと書き込みの要求が共有します。
  ///
  /// takt-mcp はセッションに期限を持たないため、要求ごとにセッションを作らず、サーバーごとに
  /// 1 つを使い回します。登録済みの接続先（URL とトークン）が `server` と異なる場合は、
  /// 置き場を作り直します。外した置き場は、利用中の要求が終わって最後の持ち主が消えた
  /// 時点で、古いセッションを DELETE で閉じます。
  ///
  /// 設定を反映した後は、反映済みの接続先と `server` を比べます。設定から消えたサーバーと、
  /// 接続先が反映済みのものと違う要求（旧設定で解決済みの要求）は登録せず、その要求だけが
  /// 使うセッションを返します。旧接続先の置き場を登録し直して、新しい接続先の置き場を
  /// 追い出さないためです。
  pub fn http_session(&self, server_id: &str, server: &HttpMcpServer) -> HttpSession {
    let (session, replaced) = {
      let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      if inner.configured && inner.http_endpoints.get(server_id) != Some(server) {
        // その要求だけが使うセッションを渡し、要求が終われば閉じます。
        return HttpSession::for_server(server.clone());
      }
      if let Some(entry) = inner.http_sessions.get(server_id) {
        if &entry.server == server {
          return entry.session.clone();
        }
      }
      let session = HttpSession::for_server(server.clone());
      let entry = HttpEntry { server: server.clone(), session: session.clone() };
      (session, inner.http_sessions.insert(server_id.to_owned(), entry))
    };
    drop(replaced);
    session
  }

  /// プロジェクトの全レーンのクライアントをそろえる。poller のセットアップが使います。
  ///
  /// 定期読み取り・画面読み取り（`screen_lanes` 本）・書き込みの各レーンを作り、書き込み
  /// レーンのハンドルと、書き込みレーンを新規に作ったかどうかを返します。呼び出し側は、
  /// 新規に作った書き込みレーンだけを温めます。
  pub fn ensure_lanes(
    &self,
    server_id: &str,
    project: &str,
    screen_lanes: ScreenReadLanes,
    make: impl Fn() -> McpClientConfig,
  ) -> (ClientHandle, bool) {
    self.ensure_lanes_with_origin(server_id, project, screen_lanes, make, None)
  }

  /// 所属を考慮した起動位置で、プロジェクトの全レーンのクライアントをそろえる。
  pub fn ensure_lanes_with_origin(
    &self,
    server_id: &str,
    project: &str,
    screen_lanes: ScreenReadLanes,
    make: impl Fn() -> McpClientConfig,
    spawn_origin: Option<PathBuf>,
  ) -> (ClientHandle, bool) {
    self.client_for_key(server_id, project, LaneKey::Poller, make(), spawn_origin.clone());
    for index in 0..screen_lanes.get() {
      self.client_for_key(server_id, project, LaneKey::Screen(index), make(), spawn_origin.clone());
    }
    let write = self.client_for_key(server_id, project, LaneKey::Write, make(), spawn_origin);
    self.prune_surplus_screen_lanes(server_id, project, screen_lanes);
    write
  }

  /// 本数を超えた画面読み取りレーンのクライアントをレジストリから外す。
  ///
  /// 設定で本数が減った場合に、余ったレーンのクライアントと子プロセスが残り続けない
  /// ようにします。外したハンドルは map のロックを解放してから破棄します。利用者が
  /// まだ保持している場合は、その操作が終わって最後のハンドルが消えた時点で
  /// 子プロセスが停止します。
  fn prune_surplus_screen_lanes(&self, server_id: &str, project: &str, screen_lanes: ScreenReadLanes) {
    let removed: Vec<Entry> = {
      let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      let surplus: Vec<ClientKey> = inner
        .clients
        .keys()
        .filter(|(owner_server, owner_project, lane_key)| {
          owner_server.as_str() == server_id
            && owner_project.as_str() == project
            && matches!(lane_key, LaneKey::Screen(index) if *index >= screen_lanes.get())
        })
        .cloned()
        .collect();
      surplus.iter().filter_map(|key| inner.clients.remove(key)).collect()
    };
    drop(removed);
  }

  /// キーで指定したレーンのクライアントを取得または作成する共通処理。
  fn client_for_key(
    &self,
    server_id: &str,
    project: &str,
    lane_key: LaneKey,
    wanted: McpClientConfig,
    spawn_origin: Option<PathBuf>,
  ) -> (ClientHandle, bool) {
    let key = (server_id.to_owned(), project.to_owned(), lane_key.clone());
    let make_handle = || {
      Arc::new(AsyncMutex::new(
        McpClient::with_lane(wanted.clone(), &lane_key.label()).with_spawn_origin(spawn_origin.clone()),
      ))
    };
    let (handle, created, replaced) = {
      let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      if inner.http_endpoints.contains_key(server_id) {
        // 旧設定を解決済みの要求には元の接続先を渡し、要求が終われば子プロセスを解放します。
        return (make_handle(), true);
      }
      if let Some(entry) = inner.clients.get(&key) {
        if entry.config == wanted && entry.spawn_origin == spawn_origin {
          return (entry.client.clone(), false);
        }
      }
      let handle = make_handle();
      let replaced = inner.clients.insert(key, Entry {
        config:       wanted,
        spawn_origin: spawn_origin.clone(),
        client:       handle.clone(),
      });
      // 作り直しの記録は、既存のクライアントを設定の違いで置き換えた場合だけに残します。
      // 新しいレーンの追加（画面読み取りレーンの増設など）では定期読み取りの接続先は
      // 変わっていないため、差分基準をリセットしません。
      if replaced.is_some() && lane_key == LaneKey::Poller {
        inner.rebuilt.insert((server_id.to_owned(), project.to_owned()));
      }
      (handle, true, replaced)
    };
    // 旧ハンドルは map のロックを解放してから破棄する。利用者がまだ保持している場合は、
    // その操作が終わって最後のハンドルが消えた時点で子プロセスが停止します。
    drop(replaced);
    (handle, created)
  }

  /// poller のハンドル・cwd・再構築記録・書き込み通し番号を同じロック内で取得する。
  ///
  /// RPC が別レーンを置き換えても、準備済みの poller の読取先と比較基準は変えません。
  /// 取得した cwd は道具とローカル run の両方に使い、周期冒頭の設定との混在を防ぎます。
  pub(crate) fn take_for_read(&self, server_id: &str, project: &str, write_server_id: &str) -> Option<ClientRead> {
    let key = (server_id.to_owned(), project.to_owned());
    let lane_key = (server_id.to_owned(), project.to_owned(), LaneKey::Poller);
    let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    let entry = inner.clients.get(&lane_key).map(|entry| (entry.client.clone(), entry.config.cwd.clone()));
    let rebuilt = inner.rebuilt.remove(&key);
    // 通し番号は書き込み先（`write_server_id`）のものです。読み取り先と書き込み先が
    // 分かれる設定でも、書き込みゲートと同じ通し番号で読み取り結果の採用を判断します。
    let write_key = (write_server_id.to_owned(), project.to_owned());
    let write_sequence = inner.write_counts.get(&write_key).copied().unwrap_or(0);
    entry.map(|(client, cwd)| ClientRead { client, cwd, rebuilt, write_sequence })
  }

  /// 有効なキーの書き込み状態を保持し、stdio 接続先にだけ子プロセスのレーンを残す。
  ///
  /// 誰も保持していないクライアントはここで破棄され、子プロセスは
  /// [`McpClient`] の `kill_on_drop` で停止します。利用者がまだ同じハンドルを
  /// 保持している場合は、その操作が終わってハンドルが消えた時点で停止します。
  /// 設定から消えた HTTP サーバーのセッションも、同じように手放して閉じます。
  ///
  /// `http` は、設定にある HTTP サーバーとその接続先です。接続先（URL とトークン）が変わった
  /// サーバーのセッションも、次の画面の要求を待たずにここで手放して閉じます。
  pub(crate) fn retain_configured(&self, wanted: &BTreeSet<ProjectKey>, http: BTreeMap<String, HttpMcpServer>) {
    let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    let keep_stdio = |key: &ProjectKey| !http.contains_key(&key.0) && wanted.contains(key);
    inner.clients.retain(|(server_id, project, _), _| keep_stdio(&(server_id.clone(), project.clone())));
    inner.rebuilt.retain(keep_stdio);
    inner.screen_next.retain(|key, _| keep_stdio(key));
    inner.write_counts.retain(|key, _| wanted.contains(key));
    inner.write_gates.retain(|key, _| wanted.contains(key));
    let removed: Vec<HttpEntry> = {
      let stale: Vec<String> = inner
        .http_sessions
        .iter()
        .filter(|(id, entry)| http.get(*id) != Some(&entry.server))
        .map(|(id, _)| id.clone())
        .collect();
      stale.iter().filter_map(|server_id| inner.http_sessions.remove(server_id)).collect()
    };
    inner.http_endpoints = http;
    inner.configured = true;
    // 設定から消えた HTTP サーバーの置き場は、map のロックを解放してから破棄します。
    drop(inner);
    drop(removed);
  }

  /// プロジェクトの現在の書き込みの通し番号を返す。書き込みがまだ無ければ0です。
  pub fn write_sequence(&self, server_id: &str, project: &str) -> u64 {
    let key = (server_id.to_owned(), project.to_owned());
    let inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    inner.write_counts.get(&key).copied().unwrap_or(0)
  }

  /// 書き込みの成功を記録し、通し番号を1つ進めて新しい番号を返す。
  ///
  /// この関数は書き込みゲートを取得しません。ゲートを保持したまま呼んでも
  /// デッドロックしないため、書き込み経路はゲートの中でそのまま呼べます。
  pub fn record_write(&self, server_id: &str, project: &str) -> u64 {
    let key = (server_id.to_owned(), project.to_owned());
    let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    let count = inner.write_counts.entry(key).or_insert(0);
    *count = count.saturating_add(1);
    *count
  }

  /// プロジェクトの書き込みゲートの取っ手を返す。登録が無ければ作ります。
  ///
  /// 書き込み経路は、書き込み RPC を発行する前から [`Self::record_write`] で通し番号を
  /// 進め終わるまでこのゲートを保持します。定期読み取りは、読み取り結果の古さの確認の
  /// 直前から、そのプロジェクトの出来事の記録と状態の反映が終わるまで同じゲートを
  /// 保持します。これにより、確認と反映の間に書き込みが割り込むことも、書き込みの
  /// 適用と番号の前進の間に読み取りが完了して古い結果が反映されることもありません。
  /// ゲートはプロジェクトごとであり、別プロジェクト同士は待たせ合いません。
  pub fn write_gate(&self, server_id: &str, project: &str) -> Arc<AsyncMutex<()>> {
    let key = (server_id.to_owned(), project.to_owned());
    let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    inner.write_gates.entry(key).or_insert_with(|| Arc::new(AsyncMutex::new(()))).clone()
  }

  /// すべてのクライアントと HTTP セッションを閉じる。[`Self::shutdown_within`] を
  /// [`SHUTDOWN_DEADLINE`] で呼びます。
  pub async fn shutdown_all(&self) {
    self.shutdown_within(SHUTDOWN_DEADLINE, Vec::new()).await;
  }

  /// すべてのクライアントと HTTP セッションを map から取り出し、`reads`（定期読み取りの
  /// プロジェクトごとの読み取りハンドル）とあわせて同時に閉じ始め、`deadline` まで待つ。
  ///
  /// stdio のクライアントは鍵を取って子プロセスを止め、HTTP セッションは DELETE で閉じます。
  /// 1 件ずつ閉じると、応答しない相手が後ろの相手を待たせるため、同時に閉じます。
  /// `deadline` を過ぎたら残りを見捨てて返ります。見捨てた stdio の子プロセスは、鍵を持つ
  /// 要求が終わるか、プロセスの終了で `kill_on_drop` により止まります。
  ///
  /// map のロックは取り出しの後すぐに解放します。クライアントごとのロックだけを
  /// 取得するため、停止が別の操作を待つことはあってもデッドロックしません。
  pub async fn shutdown_within(&self, deadline: Duration, reads: Vec<Arc<AsyncMutex<HttpReadHandle>>>) {
    let (clients, sessions) = {
      let mut inner = self.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
      inner.rebuilt.clear();
      let clients: Vec<ClientHandle> =
        std::mem::take(&mut inner.clients).into_values().map(|entry| entry.client).collect();
      let sessions: Vec<HttpSession> =
        std::mem::take(&mut inner.http_sessions).into_values().map(|entry| entry.session).collect();
      (clients, sessions)
    };
    let mut closing = JoinSet::new();
    for client in clients {
      closing.spawn(async move { client.lock().await.shutdown().await });
    }
    for session in sessions {
      closing.spawn(async move { session.close().await });
    }
    for read in reads {
      closing.spawn(async move { read.lock().await.close().await });
    }
    let finished = tokio::time::timeout(deadline, async { while closing.join_next().await.is_some() {} }).await;
    if finished.is_err() {
      tracing::warn!(
        remaining = closing.len(),
        deadline_secs = deadline.as_secs_f64(),
        "停止の上限までに閉じ終えられなかった takt-mcp への接続を見捨てます。"
      );
    }
    // `closing` を捨てると、残りの閉じる処理は中断されます。
  }
}

#[cfg(test)]
mod tests {
  //! レーンの分離とラウンドロビンと書き込みの通し番号を固定する。
  //!
  //! クライアントは子プロセスを起動しないまま作れるため、ハンドルの同一性だけで
  //! レーンの割り当てを観測します。

  use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
  };

  use super::{Lane, LaneKey, McpClientRegistry};
  use crate::{domain::ScreenReadLanes, mcp::McpClientConfig};

  fn config() -> McpClientConfig {
    McpClientConfig {
      command:         "node".to_owned(),
      args:            Vec::new(),
      env:             Default::default(),
      cwd:             PathBuf::from("/tmp"),
      request_timeout: Duration::from_secs(5),
      tool_timeouts:   Default::default(),
    }
  }

  #[test]
  fn lanes_have_distinct_clients() {
    let registry = McpClientRegistry::new();
    let (poller, _) = registry.client("local", "proj", Lane::Poller, config);
    let (write, _) = registry.client("local", "proj", Lane::Write, config);
    let screen = registry.screen_client("local", "proj", ScreenReadLanes::clamped(1), config);
    assert!(!Arc::ptr_eq(&poller, &write), "定期読み取りと書き込みは別のクライアントです");
    assert!(!Arc::ptr_eq(&poller, &screen), "定期読み取りと画面読み取りは別のクライアントです");
    assert!(!Arc::ptr_eq(&write, &screen), "書き込みと画面読み取りは別のクライアントです");
    let (poller_again, created) = registry.client("local", "proj", Lane::Poller, config);
    assert!(Arc::ptr_eq(&poller, &poller_again), "同じレーンは同じクライアントを返します");
    assert!(!created, "既存のクライアントは新規作成ではありません");
  }

  #[test]
  fn http_switch_preserves_other_lanes_and_allows_reuse_after_switching_back_to_stdio() {
    let registry = McpClientRegistry::new();
    let wanted = BTreeSet::from([("switching".to_owned(), "proj".to_owned()), ("local".to_owned(), "proj".to_owned())]);
    let (local, _) = registry.client("local", "proj", Lane::Write, config);
    registry.retain_configured(&wanted, BTreeMap::from([("switching".to_owned(), http_server(4100))]));
    let (late, _) = registry.client("switching", "proj", Lane::Write, config);
    assert!(Arc::ptr_eq(&local, &registry.client("local", "proj", Lane::Write, config).0));

    registry.retain_configured(&wanted, BTreeMap::new());
    let (switched_back, created) = registry.client("switching", "proj", Lane::Write, config);
    assert!(created, "HTTP に切り替えた後に到着した旧レーンは、再利用のために残しません");
    assert!(!Arc::ptr_eq(&late, &switched_back));
    assert!(Arc::ptr_eq(&switched_back, &registry.client("switching", "proj", Lane::Write, config).0));
  }

  #[test]
  fn screen_clients_rotate_round_robin() {
    let registry = McpClientRegistry::new();
    let first = registry.screen_client("local", "proj", ScreenReadLanes::clamped(2), config);
    let second = registry.screen_client("local", "proj", ScreenReadLanes::clamped(2), config);
    let third = registry.screen_client("local", "proj", ScreenReadLanes::clamped(2), config);
    assert!(!Arc::ptr_eq(&first, &second), "2本の画面読み取りは別のクライアントです");
    assert!(Arc::ptr_eq(&first, &third), "3回目は1本目へ戻ります");
  }

  #[test]
  fn write_sequence_advances_per_project() {
    let registry = McpClientRegistry::new();
    assert_eq!(registry.write_sequence("local", "proj"), 0);
    assert_eq!(registry.record_write("local", "proj"), 1);
    assert_eq!(registry.record_write("local", "proj"), 2);
    assert_eq!(registry.write_sequence("local", "proj"), 2);
    assert_eq!(registry.write_sequence("local", "other"), 0, "通し番号はプロジェクトごとに独立です");
  }

  #[test]
  fn read_acquisition_keeps_the_poller_source_when_other_lanes_change() {
    let registry = McpClientRegistry::new();
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(1), config);
    let mut changed = config();
    changed.cwd = PathBuf::from("/tmp/changed");
    registry.client("local", "proj", Lane::Write, || changed.clone());
    registry.client("local", "proj", Lane::Screen, || changed.clone());
    registry.record_write("local", "proj");

    let read = registry.take_for_read("local", "proj", "local").expect("poller があります");
    let (poller, _) = registry.client("local", "proj", Lane::Poller, config);
    assert!(Arc::ptr_eq(&read.client, &poller), "書き込みレーンのハンドルを読み取りに使いません");
    assert_eq!(read.cwd, config().cwd);
    assert!(!read.rebuilt, "他レーンの置換では読取先の再構築を通知しません");
    assert_eq!(read.write_sequence, 1);
    registry.record_write("local", "proj");
    assert_eq!(read.write_sequence, 1, "取得済みの通し番号は取得後の書き込みでは変わりません");

    registry.client("local", "proj", Lane::Poller, || changed.clone());
    let read = registry.take_for_read("local", "proj", "local").expect("新しい poller があります");
    assert_eq!(read.cwd, changed.cwd);
    assert!(read.rebuilt);
    assert_eq!(read.write_sequence, 2);
    assert!(!registry.take_for_read("local", "proj", "local").expect("poller があります").rebuilt);
  }

  #[test]
  fn read_acquisition_requires_a_poller_lane() {
    let registry = McpClientRegistry::new();
    assert!(registry.take_for_read("local", "proj", "local").is_none());
    registry.client("local", "proj", Lane::Write, config);
    assert!(registry.take_for_read("local", "proj", "local").is_none(), "書き込みレーンだけでは読み取りできません");
  }

  /// プロジェクトの画面読み取りレーンの番号の一覧。レジストリの中身を直接観測します。
  fn screen_lane_indexes(registry: &McpClientRegistry, server_id: &str, project: &str) -> Vec<u32> {
    let inner = registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    inner
      .clients
      .keys()
      .filter_map(|(owner_server, owner_project, lane_key)| match lane_key {
        | LaneKey::Screen(index) if owner_server.as_str() == server_id && owner_project.as_str() == project => {
          Some(*index)
        },
        | _ => None,
      })
      .collect()
  }

  #[test]
  fn adding_a_screen_lane_does_not_mark_the_project_rebuilt() {
    let registry = McpClientRegistry::new();
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(1), config);
    assert!(
      !registry.take_for_read("local", "proj", "local").expect("poller があります").rebuilt,
      "初回のそろえでは作り直しとして記録しません"
    );
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(2), config);
    assert!(
      !registry.take_for_read("local", "proj", "local").expect("poller があります").rebuilt,
      "画面レーンの増設だけでは差分基準をリセットしません"
    );
  }

  #[test]
  fn replacing_clients_with_a_different_config_marks_the_project_rebuilt() {
    let registry = McpClientRegistry::new();
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(1), config);
    assert!(
      !registry.take_for_read("local", "proj", "local").expect("poller があります").rebuilt,
      "同じ設定のそろえでは作り直しとして記録しません"
    );
    let mut changed = config();
    changed.command = "node-changed".to_owned();
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(1), move || changed.clone());
    assert!(
      registry.take_for_read("local", "proj", "local").expect("poller があります").rebuilt,
      "設定が変わって置き換えた場合は作り直しとして記録します"
    );
  }

  #[test]
  fn reducing_screen_lanes_removes_surplus_clients() {
    let registry = McpClientRegistry::new();
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(3), config);
    assert_eq!(screen_lane_indexes(&registry, "local", "proj"), vec![0, 1, 2], "3本の画面レーンがそろいます");
    registry.ensure_lanes("local", "proj", ScreenReadLanes::clamped(1), config);
    assert_eq!(screen_lane_indexes(&registry, "local", "proj"), vec![0], "本数を超えた画面レーンは外します");
  }

  fn http_server(port: u16) -> crate::config::HttpMcpServer {
    http_server_with(port, "test-token")
  }

  fn http_server_with(port: u16, token: &str) -> crate::config::HttpMcpServer {
    crate::config::HttpMcpServer {
      endpoint:      crate::config::HttpServerEndpoint::try_from(format!("http://127.0.0.1:{port}/").as_str())
        .expect("ループバックの URL を解釈できます"),
      authorization: format!("Bearer {token}"),
    }
  }

  #[test]
  fn http_requests_to_the_same_server_share_one_session() {
    let registry = McpClientRegistry::new();
    let first = registry.http_session("resident", &http_server(4100));
    let second = registry.http_session("resident", &http_server(4100));
    assert!(first.shares_with(&second), "同じ接続先の要求は 1 つのセッションを共有します");

    let moved = registry.http_session("resident", &http_server(4101));
    assert!(!first.shares_with(&moved), "接続先が変わったら置き場を作り直します");
  }

  #[test]
  fn a_request_resolved_with_an_old_config_does_not_reregister_a_removed_http_server() {
    // 設定から消えた HTTP サーバーを、旧設定で解決済みの要求が登録し直さない。
    let registry = McpClientRegistry::new();
    let before = registry.http_session("resident", &http_server(4100));
    registry.retain_configured(&BTreeSet::new(), BTreeMap::new());

    let stale = registry.http_session("resident", &http_server(4100));
    let again = registry.http_session("resident", &http_server(4100));
    assert!(!before.shares_with(&stale), "設定から消えたサーバーの置き場は外れています");
    assert!(!stale.shares_with(&again), "旧設定の要求は、その要求だけのセッションを使い、登録し直しません");

    registry.retain_configured(&BTreeSet::new(), BTreeMap::from([("resident".to_owned(), http_server(4100))]));
    let restored = registry.http_session("resident", &http_server(4100));
    let shared = registry.http_session("resident", &http_server(4100));
    assert!(restored.shares_with(&shared), "設定に戻ったサーバーは、また 1 つのセッションを共有します");
  }

  #[test]
  fn a_stale_request_does_not_evict_the_session_of_the_new_endpoint() {
    // 接続先を 4100 から 4101 へ変えて反映したあと、4100 で解決済みの要求が来ても、4101 の
    // 置き場を追い出さない。旧設定の要求は、その要求だけが使うセッションを受け取る。
    let registry = McpClientRegistry::new();
    registry.retain_configured(&BTreeSet::new(), BTreeMap::from([("resident".to_owned(), http_server(4100))]));
    registry.retain_configured(&BTreeSet::new(), BTreeMap::from([("resident".to_owned(), http_server(4101))]));
    let current = registry.http_session("resident", &http_server(4101));

    let stale = registry.http_session("resident", &http_server(4100));

    assert!(!stale.shares_with(&current), "旧設定の要求は、新しい接続先の置き場を使いません");
    assert!(
      current.shares_with(&registry.http_session("resident", &http_server(4101))),
      "新しい接続先の置き場は登録されたままです"
    );
    assert!(
      !stale.shares_with(&registry.http_session("resident", &http_server(4100))),
      "旧設定の要求の置き場は登録しません"
    );
  }

  #[test]
  fn reloading_a_config_with_a_changed_endpoint_drops_the_old_session() {
    // 同じサーバー ID の接続先が変わったら、次の画面の要求を待たずに、設定の反映で旧接続先の
    // 置き場を手放す（最後の持ち主が消えた時点でセッションを閉じる）。
    let registry = McpClientRegistry::new();
    let old = registry.http_session("resident", &http_server(4100));
    let holders_before = old.holder_count();

    registry.retain_configured(&BTreeSet::new(), BTreeMap::from([("resident".to_owned(), http_server(4101))]));

    assert_eq!(old.holder_count(), holders_before - 1, "レジストリは旧接続先の置き場を手放します");
    let kept = registry.http_session("resident", &http_server(4101));
    registry.retain_configured(&BTreeSet::new(), BTreeMap::from([("resident".to_owned(), http_server(4101))]));
    assert!(
      kept.shares_with(&registry.http_session("resident", &http_server(4101))),
      "接続先が同じなら置き場を保ちます"
    );
  }

  /// 性質のテストで選ぶ接続先。ポート 2 種とトークン 2 種の組み合わせです。
  fn endpoint_strategy() -> impl proptest::strategy::Strategy<Value = (u16, bool)> + Clone {
    use proptest::prelude::*;
    (prop_oneof![Just(4100u16), Just(4101u16)], any::<bool>())
  }

  fn endpoint_of((port, alternate_token): (u16, bool)) -> crate::config::HttpMcpServer {
    http_server_with(port, if alternate_token { "rotated-token" } else { "test-token" })
  }

  /// `http_session` の性質のテストの操作。
  #[derive(Debug, Clone)]
  enum SessionOp {
    /// 設定を反映する。ID `a`・`b` ごとに、接続先か、設定に無いか。
    Reflect([Option<(u16, bool)>; 2]),
    /// ID と接続先を選んで置き場を求め、返った置き場を持つ。
    Request(usize, (u16, bool)),
    /// 持っている置き場を 1 つ手放す（要求の終わり）。
    Release(usize),
  }

  fn session_op_strategy() -> impl proptest::strategy::Strategy<Value = SessionOp> {
    use proptest::prelude::*;
    let reflect_entry = proptest::option::of(endpoint_strategy());
    prop_oneof![
      [reflect_entry.clone(), reflect_entry].prop_map(SessionOp::Reflect),
      (0usize..2, endpoint_strategy()).prop_map(|(id, endpoint)| SessionOp::Request(id, endpoint)),
      any::<usize>().prop_map(SessionOp::Release),
    ]
  }

  const SESSION_IDS: [&str; 2] = ["a", "b"];

  /// レジストリに登録された置き場の、ID ごとの写し。
  fn registered_sessions(registry: &McpClientRegistry) -> BTreeMap<String, super::HttpSession> {
    let inner = registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
    inner.http_sessions.iter().map(|(id, entry)| (id.clone(), entry.session.clone())).collect()
  }

  proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

    /// `http_session` は、反映の後は反映済みの接続先と同じ要求だけに登録済みの置き場を渡し、
    /// 違う要求（接続先が違う、トークンだけが違う、設定に無い）には、登録に触れずに、
    /// その要求だけが使う置き場を渡す。反映の前は、要求の接続先の置き場を登録する。
    #[test]
    fn http_sessions_follow_the_reflected_endpoints(ops in proptest::collection::vec(session_op_strategy(), 1..24)) {
      let registry = McpClientRegistry::new();
      let mut reflected: Option<BTreeMap<String, crate::config::HttpMcpServer>> = None;
      let mut held: Vec<super::HttpSession> = Vec::new();
      for op in ops {
        match op {
          | SessionOp::Reflect(entries) => {
            let http: BTreeMap<String, crate::config::HttpMcpServer> = SESSION_IDS
              .iter()
              .zip(entries)
              .filter_map(|(id, entry)| entry.map(|endpoint| ((*id).to_owned(), endpoint_of(endpoint))))
              .collect();
            registry.retain_configured(&BTreeSet::new(), http.clone());
            reflected = Some(http);
          },
          | SessionOp::Request(id_index, endpoint) => {
            let id = SESSION_IDS[id_index];
            let wanted = endpoint_of(endpoint);
            let before = registered_sessions(&registry);
            let session = registry.http_session(id, &wanted);
            let after = registered_sessions(&registry);
            proptest::prop_assert_eq!(session.server(), &wanted, "要求の接続先の置き場を返します");
            let matches_reflected = reflected.as_ref().map(|http| http.get(id) == Some(&wanted));
            match matches_reflected {
              | Some(false) => {
                proptest::prop_assert_eq!(before.keys().collect::<Vec<_>>(), after.keys().collect::<Vec<_>>());
                for (key, registered) in &before {
                  proptest::prop_assert!(registered.shares_with(&after[key]), "登録済みの置き場を変えません");
                  proptest::prop_assert!(!registered.shares_with(&session), "登録済みの置き場を渡しません");
                }
              },
              | Some(true) | None => {
                let registered = after.get(id).expect("要求の置き場が登録されています");
                proptest::prop_assert!(registered.shares_with(&session), "登録した置き場を渡します");
                if let Some(previous) = before.get(id) {
                  if previous.server() == &wanted {
                    proptest::prop_assert!(previous.shares_with(&session), "同じ接続先の置き場は共有します");
                  }
                }
              },
            }
            held.push(session);
          },
          | SessionOp::Release(index) => {
            if !held.is_empty() {
              let index = index % held.len();
              held.remove(index);
            }
          },
        }
        if let Some(http) = &reflected {
          for (id, registered) in registered_sessions(&registry) {
            proptest::prop_assert_eq!(http.get(&id), Some(registered.server()), "登録は反映済みの接続先だけです");
          }
        }
      }
    }
  }

  /// 停止の性質のテストで選ぶ、閉じる対象 1 件の状態。`true` はテストが鍵を持ったまま。
  fn busy_flags(max: usize) -> impl proptest::strategy::Strategy<Value = Vec<bool>> {
    proptest::collection::vec(proptest::prelude::any::<bool>(), 0..=max)
  }

  proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

    /// `shutdown_within` は、鍵を持たれたものが 1 つでもあれば止めた時計でちょうど `deadline`
    /// で返り、無ければ時計を進めずに返る。返ったあと、レジストリは空で、閉じる処理は鍵を
    /// 持ち続けない。
    #[test]
    fn shutdown_returns_at_the_deadline_only_when_something_is_held(
      clients in busy_flags(3),
      reads in busy_flags(3),
      sessions in 0usize..=2,
      deadline_secs in 1u64..=30,
    ) {
      let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("テストの tokio ランタイムを作れます");
      runtime.block_on(async {
        let registry = McpClientRegistry::new();
        let client_handles: Vec<(super::ClientHandle, bool)> = clients
          .iter()
          .enumerate()
          .map(|(index, busy)| (registry.client("local", &format!("proj-{index}"), Lane::Write, config).0, *busy))
          .collect();
        for index in 0..sessions {
          drop(registry.http_session(&format!("resident-{index}"), &http_server(4100 + index as u16)));
        }
        let read_handles: Vec<(Arc<tokio::sync::Mutex<super::HttpReadHandle>>, bool)> = reads
          .iter()
          .map(|busy| {
            let handle = super::HttpReadHandle::new(
              crate::config::McpConnection::Http(http_server(4200)),
              Duration::from_secs(5),
            );
            (Arc::new(tokio::sync::Mutex::new(handle)), *busy)
          })
          .collect();
        let mut client_guards = Vec::new();
        for (handle, busy) in &client_handles {
          if *busy {
            client_guards.push(handle.clone().lock_owned().await);
          }
        }
        let mut read_guards = Vec::new();
        for (handle, busy) in &read_handles {
          if *busy {
            read_guards.push(handle.clone().lock_owned().await);
          }
        }
        let anything_held = !client_guards.is_empty() || !read_guards.is_empty();
        let deadline = Duration::from_secs(deadline_secs);

        let started = tokio::time::Instant::now();
        registry.shutdown_within(deadline, read_handles.iter().map(|(handle, _)| handle.clone()).collect()).await;
        let elapsed = started.elapsed();

        if anything_held {
          proptest::prop_assert_eq!(elapsed, deadline, "鍵を持たれたものがあれば、上限ちょうどで返ります");
        } else {
          proptest::prop_assert_eq!(elapsed, Duration::ZERO, "鍵を持たれたものが無ければ、待たずに返ります");
        }
        {
          let inner = registry.inner.lock().expect("takt-mcp レジストリのロックが壊れています");
          proptest::prop_assert!(inner.clients.is_empty() && inner.http_sessions.is_empty(), "レジストリは空です");
        }
        drop(client_guards);
        drop(read_guards);
        // 見捨てた閉じる処理は中断されており、鍵を持ち続けません。
        tokio::task::yield_now().await;
        for (handle, _) in &client_handles {
          proptest::prop_assert!(handle.try_lock().is_ok(), "クライアントの鍵は空いています");
        }
        for (handle, _) in &read_handles {
          proptest::prop_assert!(handle.try_lock().is_ok(), "読み取りハンドルの鍵は空いています");
        }
        Ok(())
      })?;
    }
  }
}

#[cfg(all(test, feature = "quint-mbt"))]
#[path = "registry_mbt_tests.rs"]
mod mbt_tests;
