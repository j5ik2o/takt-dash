//! taktDash のバックエンドを起動する。
//!
//! 設定を読んで gRPC サーバーと定期読み取りを一緒に起動し、SIGTERM/SIGINT の終了シグナルで
//! 両方を停止します。gRPC サーバーは設定の listen か `--listen` の待ち受けアドレスで待ち受けます。
//! 停止は、終了シグナルから [`STOP_DEADLINE`] で打ち切り、ランタイムの後始末も
//! [`RUNTIME_SHUTDOWN_TIMEOUT`] で打ち切って、launchd が SIGKILL する前に終えます。

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use takt_dash_backend::{
  activity::ActivityStore,
  activity_retention::purge_expired_until_stopped,
  authority::ActivityAuthority,
  config::load_config,
  conversation::{ConversationPaths, ConversationReader},
  grpc::{serve_with_listener, ServiceDeps, TaktDashServiceImpl},
  mcp::McpClientRegistry,
  poller::{run_until_stop_deadline, run_until_stopped, Poller, RUNTIME_SHUTDOWN_TIMEOUT, STOP_DEADLINE},
  refresh::RefreshDemand,
  store::StateStore,
};

/// bin の引数。
struct Arguments {
  config_path: PathBuf,
  sqlite_path: Option<PathBuf>,
  listen:      Option<SocketAddr>,
}

fn parse_arguments() -> Result<Arguments, String> {
  let mut config_path = PathBuf::from("taktdash.config.json");
  let mut sqlite_path = None;
  let mut listen = None;
  let mut args = std::env::args().skip(1);
  while let Some(argument) = args.next() {
    match argument.as_str() {
      | "--config" => {
        let value = args.next().ok_or_else(|| "--config にはパスが必要です。".to_owned())?;
        config_path = PathBuf::from(value);
      },
      | "--sqlite" => {
        let value = args.next().ok_or_else(|| "--sqlite にはパスが必要です。".to_owned())?;
        sqlite_path = Some(PathBuf::from(value));
      },
      | "--listen" => {
        let value = args.next().ok_or_else(|| "--listen には待ち受けアドレスが必要です。".to_owned())?;
        listen = Some(
          value.parse::<SocketAddr>().map_err(|error| format!("--listen {value} を解釈できませんでした: {error}"))?,
        );
      },
      | other => return Err(format!("未知の引数です: {other}")),
    }
  }
  Ok(Arguments { config_path, sqlite_path, listen })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
  tracing_subscriber::fmt().with_writer(std::io::stderr).init();
  let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
  let result = runtime.block_on(run());
  // ランタイムを捨てるときは、始まった `spawn_blocking`（run ログの読み取りなど）の終わりを
  // 待ちます。待つ時間にも上限を設け、停止の全体を launchd の SIGKILL より前に終えます。
  runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
  result
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
  let arguments = parse_arguments().map_err(|error| format!("引数を解釈できませんでした: {error}"))?;
  let config = load_config(&arguments.config_path)?;
  let sqlite_path = arguments.sqlite_path.unwrap_or_else(|| config.sqlite_path.clone());
  if let Some(parent) = sqlite_path.parent() {
    std::fs::create_dir_all(parent)?;
  }
  let listen = arguments.listen.unwrap_or(config.listen);
  // 待ち受けアドレスを先に確保する。確保に失敗したら、
  // 定期読み取りを始める前に即座にエラー終了する。
  let listener = tokio::net::TcpListener::bind(listen).await?;
  // 待ち受けを確保できた後・状態ストアを作る前に「反映中」を確定する。重複起動は
  // ここへ到達する前に bind で終わるため、稼働中の権威ファイルを壊さない。
  let mut authority = ActivityAuthority::new(&sqlite_path, &arguments.config_path)?;
  let authority_scope = ActivityAuthority::scope_for(&config);
  authority.start(&authority_scope)?;
  let initial_fingerprint = ActivityAuthority::fingerprint_for(&config);
  let activity = Arc::new(ActivityStore::open(&sqlite_path)?);
  let store = Arc::new(StateStore::new(config.server_meta.clone(), config.projects.clone(), config.thresholds));
  store.set_server_hosts(config.server_hosts.clone());
  let restored =
    takt_dash_backend::snapshot_store::restore_into_state_store(&activity, &store, &config, &authority_scope);
  if restored > 0 {
    tracing::info!(restored, "前回の永続化スナップショットを状態ストアへ復元しました。");
  }
  // 初期設定と前回スナップショットの復元はストア構築時点で完了しているため、ここで
  // 新しい世代・閲覧範囲・「有効」を確定する。
  authority.confirm_initial(&authority_scope, initial_fingerprint)?;
  let (changes, _) = tokio::sync::broadcast::channel(16);
  let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
  tokio::spawn(purge_expired_until_stopped(activity.clone(), stop_rx.clone()));
  let registry = McpClientRegistry::new();
  let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
  let conversation = Arc::new(ConversationReader::new(ConversationPaths::from_home(home)));
  let refresh_demand = RefreshDemand::new();
  let service = TaktDashServiceImpl::new(ServiceDeps {
    store: store.clone(),
    activity: activity.clone(),
    config_path: arguments.config_path.clone(),
    conversation,
    changes: changes.clone(),
    shutdown: stop_rx.clone(),
    registry: registry.clone(),
    refresh_demand: refresh_demand.clone(),
  });
  let mut poller = Poller::new(arguments.config_path.clone(), activity, store, changes, registry)
    .with_refresh_demand(refresh_demand)
    .with_start_recorded(chrono::Utc::now())
    .with_authority(authority);
  let signal_sender = stop_tx.clone();
  tokio::spawn(async move {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
      .expect("SIGTERM の受信を用意できませんでした");
    tokio::select! {
      _ = tokio::signal::ctrl_c() => {}
      _ = term.recv() => {}
    }
    let _ = signal_sender.send(true);
  });

  tracing::info!(%listen, "gRPC サーバーを起動します。");
  let server = serve_with_listener(listener, service, stop_rx.clone());
  let poller_stop = stop_rx.clone();
  let poll = async move {
    run_until_stopped(&mut poller, poller_stop).await;
  };
  match run_until_stop_deadline(async { tokio::join!(server, poll) }, stop_rx, STOP_DEADLINE).await {
    | Some((server_result, ())) => server_result?,
    | None => tracing::warn!(
      deadline_secs = STOP_DEADLINE.as_secs(),
      "終了シグナルから停止の上限までに gRPC サーバーと定期読み取りが止まらないため、打ち切って終了します。"
    ),
  }
  Ok(())
}
