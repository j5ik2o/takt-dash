//! 出来事の保持期限（`ActivityStore::purge_expired`）と、掃除の仕事
//! （`activity_retention::purge_expired_until_stopped`）を確かめる
//! （設計: docs/design/issue-318.md の「A-12：アクティビティの保持期限」）。
//!
//! 残る行の期待は、期限の外の行のうち「組ごとの最新の接続の出来事」と「全種別の最新 100 件」だけを
//! 残すという規則から、このファイルの Rust で計算する。

use std::{
  collections::{BTreeSet, HashMap},
  path::{Path, PathBuf},
  sync::Arc,
  time::Duration as StdDuration,
};

use chrono::{DateTime, Duration, Utc};
use proptest::{collection::vec, prelude::*, sample::select};
use rusqlite::Connection;
use takt_dash_backend::{
  activity::{ActivityStore, DailyCount, ServerCount},
  activity_retention::{purge_expired_until_stopped, PURGE_INTERVAL},
  domain::TaskCount,
  model::{ActivityEvent, EventKind},
};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;
const JST_OFFSET_MS: i64 = 9 * HOUR_MS;
/// 期限の外でも残す、全種別の最新の件数（設計の「消さない行」の 2）。
const KEEP_RECENT: usize = 100;

const ALL_KINDS: [EventKind; 15] = [
  EventKind::GoalCreated,
  EventKind::RunStarted,
  EventKind::TaskCompleted,
  EventKind::Inquiry,
  EventKind::AwaitingMerge,
  EventKind::Paused,
  EventKind::Blocked,
  EventKind::ConnectionLost,
  EventKind::ConnectionRestored,
  EventKind::TaskFailed,
  EventKind::TaskExceeded,
  EventKind::TaskPrFailed,
  EventKind::RunFailed,
  EventKind::RunAborted,
  EventKind::BackendStarted,
];
const CONNECTION_KINDS: [EventKind; 2] = [EventKind::ConnectionLost, EventKind::ConnectionRestored];
/// 空のサーバーは、どのサーバーにも属さない出来事（backend の起動など）。
const SERVERS: [&str; 3] = ["", "mac-mini", "studio"];
const PROJECTS: [&str; 2] = ["takt-dash", "takt"];

/// events の1行。id と保存された値をそのまま持つ。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
  id:          i64,
  occurred_at: String,
  server_id:   String,
  project:     Option<String>,
  kind:        String,
  body:        String,
}

impl Row {
  fn occurred_ms(&self) -> i64 {
    DateTime::parse_from_rfc3339(&self.occurred_at).expect("保存した時刻を解析できます").timestamp_millis()
  }

  fn is_connection(&self) -> bool {
    CONNECTION_KINDS.iter().any(|kind| kind.as_str() == self.kind)
  }
}

fn at_ms(ms: i64) -> DateTime<Utc> {
  DateTime::from_timestamp_millis(ms).expect("生成した時刻は chrono の範囲に収まります")
}

fn at(text: &str) -> DateTime<Utc> {
  DateTime::parse_from_rfc3339(text).expect("時刻を解析できます").with_timezone(&Utc)
}

/// `now` を含む JST の日から数えて 30 日目の JST 0 時（UTC のミリ秒）。
fn cutoff_ms(now_ms: i64) -> i64 {
  let jst_day_start = (now_ms + JST_OFFSET_MS).div_euclid(DAY_MS) * DAY_MS;
  jst_day_start - 29 * DAY_MS - JST_OFFSET_MS
}

fn event(occurred_at: DateTime<Utc>, server: &str, project: &str, kind: EventKind) -> ActivityEvent {
  ActivityEvent {
    occurred_at,
    server_id: server.to_owned(),
    project: Some(project.to_owned()),
    kind,
    body: format!("{} の出来事", kind.as_str()),
    run_slug: None,
  }
}

fn open_store(directory: &tempfile::TempDir, name: &str) -> (PathBuf, ActivityStore) {
  let path = directory.path().join(name);
  let store = ActivityStore::open(&path).expect("ファイルの SQLite を開けます");
  (path, store)
}

/// store とは別の接続で、全行を id の順に読む。
fn all_rows(path: &Path) -> Vec<Row> {
  let connection = Connection::open(path).expect("同じファイルを別の接続で開けます");
  let mut statement = connection
    .prepare("SELECT id, occurred_at, server_id, project, kind, body FROM events ORDER BY id")
    .expect("全行を読む文を用意できます");
  statement
    .query_map([], |row| {
      Ok(Row {
        id:          row.get(0)?,
        occurred_at: row.get(1)?,
        server_id:   row.get(2)?,
        project:     row.get(3)?,
        kind:        row.get(4)?,
        body:        row.get(5)?,
      })
    })
    .expect("全行を読めます")
    .collect::<Result<_, _>>()
    .expect("各行を読めます")
}

/// 掃除の規則から、`now` で残る行を計算する。
fn expected_survivors(rows: &[Row], now_ms: i64) -> Vec<Row> {
  let cutoff = cutoff_ms(now_ms);
  let mut newest_first: Vec<&Row> = rows.iter().collect();
  newest_first.sort_by_key(|row| std::cmp::Reverse((row.occurred_ms(), row.id)));
  let recent: BTreeSet<i64> = newest_first.iter().take(KEEP_RECENT).map(|row| row.id).collect();
  let mut latest_connection: HashMap<(&str, Option<&str>), &Row> = HashMap::new();
  for row in rows.iter().filter(|row| row.is_connection()) {
    let key = (row.server_id.as_str(), row.project.as_deref());
    let replace = latest_connection
      .get(&key)
      .is_none_or(|current| (row.occurred_ms(), row.id) > (current.occurred_ms(), current.id));
    if replace {
      latest_connection.insert(key, row);
    }
  }
  let connection_ids: BTreeSet<i64> = latest_connection.values().map(|row| row.id).collect();
  rows
    .iter()
    .filter(|row| row.occurred_ms() >= cutoff || recent.contains(&row.id) || connection_ids.contains(&row.id))
    .cloned()
    .collect()
}

/// 掃除の前後で変わってはならない読み取りの結果（R3）。
#[derive(Debug, PartialEq, Eq)]
struct Reads {
  last_connections: Vec<Option<(EventKind, DateTime<Utc>)>>,
  daily:            Vec<DailyCount>,
  today_by_server:  Vec<ServerCount>,
  completed:        Vec<TaskCount>,
  recent_20:        Vec<ActivityEvent>,
  recent_100:       Vec<ActivityEvent>,
}

fn reads(store: &ActivityStore, now: DateTime<Utc>) -> Reads {
  let mut last_connections = Vec::new();
  for server in SERVERS {
    for project in PROJECTS {
      last_connections.push(store.last_connection_event(server, project).expect("最新の接続の出来事を読めます"));
    }
  }
  Reads {
    last_connections,
    daily: store.daily_summaries(now).expect("日次集計を読めます"),
    today_by_server: store.today_counts_by_server(now).expect("サーバー別の件数を読めます"),
    completed: PROJECTS
      .iter()
      .map(|project| store.completed_tasks_since(project, now - Duration::hours(24)).expect("完了数を読めます"))
      .collect(),
    recent_20: store.recent_events(20).expect("20 件の一覧を読めます"),
    recent_100: store.recent_events(100).expect("100 件の一覧を読めます"),
  }
}

/// 生成する `now` の範囲（2020-01-01〜2030-01-01）。
const NOW_MIN_MS: i64 = 1_577_836_800_000;
const NOW_MAX_MS: i64 = 1_893_456_000_000;

/// 出来事の時刻。半分ほどを期限の前後（-1 ms、0、+1 ms）に寄せ、残りを `now` の 40 日前〜1
/// 日後に散らす。 時（hour）に丸めた時刻も混ぜ、同じ時刻の行を作る。
fn time_ms(now_ms: i64) -> impl Strategy<Value = i64> {
  let cutoff = cutoff_ms(now_ms);
  let range = (now_ms - 40 * DAY_MS)..=(now_ms + DAY_MS);
  prop_oneof![
    2 => select(vec![cutoff - 1, cutoff, cutoff + 1]),
    1 => range.clone(),
    1 => range.prop_map(|ms| ms.div_euclid(HOUR_MS) * HOUR_MS),
  ]
}

fn in_range_time_ms(now_ms: i64) -> impl Strategy<Value = i64> {
  cutoff_ms(now_ms)..=(now_ms + DAY_MS)
}

fn kind() -> impl Strategy<Value = EventKind> {
  prop_oneof![2 => select(CONNECTION_KINDS.to_vec()), 3 => select(ALL_KINDS.to_vec())]
}

fn generated_event(time: impl Strategy<Value = i64>) -> impl Strategy<Value = ActivityEvent> {
  (time, select(SERVERS.to_vec()), select(PROJECTS.to_vec()), kind())
    .prop_map(|(ms, server, project, kind)| event(at_ms(ms), server, project, kind))
}

/// `now` と出来事の集まり（0〜150 件）。半分ほどは期限内に 100〜140
/// 件を置き、期限の外に消える行を作る。 残りは期限内が少ないことが多く、最新 100 件の例外が効く。
fn scenario() -> impl Strategy<Value = (i64, Vec<ActivityEvent>)> {
  (NOW_MIN_MS..NOW_MAX_MS).prop_flat_map(|now_ms| {
    let sparse = vec(generated_event(time_ms(now_ms)), 0..=150).boxed();
    let dense = (100usize..=140)
      .prop_flat_map(move |in_range| {
        (
          vec(generated_event(in_range_time_ms(now_ms)), in_range),
          vec(generated_event(time_ms(now_ms)), 0..=150 - in_range),
        )
      })
      .prop_flat_map(|(in_range, others)| {
        let mut events = in_range;
        events.extend(others);
        Just(events).prop_shuffle()
      })
      .boxed();
    (Just(now_ms), prop_oneof![sparse, dense])
  })
}

proptest! {
  #![proptest_config(ProptestConfig::with_cases(256))]

  #[test]
  fn purge_keeps_the_retention_window_latest_connections_and_newest_rows(
    (now_ms, events) in scenario(),
    earlier_days in 0i64..=5,
  ) {
    let now = at_ms(now_ms);
    let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
    let (path, store) = open_store(&directory, "activity.sqlite");
    store.record_all(&events).expect("出来事を記録できます");

    let before = all_rows(&path);
    let expected = expected_survivors(&before, now_ms);
    let reads_before = reads(&store, now);

    let purged = store.purge_expired(now).expect("期限を過ぎた行を消せます");
    let after = all_rows(&path);
    prop_assert_eq!(&after, &expected, "R1・R2: 期限内の行と 2 つの例外に当たる行だけが残ります");
    prop_assert_eq!(purged, before.len() - expected.len(), "消した行の数を返します");
    prop_assert_eq!(reads(&store, now), reads_before, "R3: 掃除の前後で読み取りの結果は同じです");
    prop_assert_eq!(store.purge_expired(now).expect("2 回目も流せます"), 0, "R4: 同じ now の 2 回目は 0 行です");

    let (other_path, other) = open_store(&directory, "stepwise.sqlite");
    other.record_all(&events).expect("出来事を記録できます");
    other.purge_expired(now - Duration::days(earlier_days)).expect("前の now で消せます");
    other.purge_expired(now).expect("後の now で消せます");
    prop_assert_eq!(all_rows(&other_path), after, "R4: now1 <= now2 の順に呼んだ結果は now2 の 1 回と同じです");
  }
}

/// 2026-12-06T12:00 JST。期限は 2026-11-07 の JST 0 時（2026-11-06T15:00:00.000Z）。
const NOW: &str = "2026-12-06T03:00:00Z";
const CUTOFF: &str = "2026-11-06T15:00:00.000Z";

/// 期限内に `count` 行（接続の出来事でない種類）を、`now` の直前から 1 分ずつ遡って置く。
fn in_range_events(now: DateTime<Utc>, count: i64) -> Vec<ActivityEvent> {
  (1..=count)
    .map(|minutes| event(now - Duration::minutes(minutes), "mac-mini", "takt-dash", EventKind::GoalCreated))
    .collect()
}

#[test]
fn the_cutoff_instant_is_kept_and_one_millisecond_before_is_purged() {
  let now = at(NOW);
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (path, store) = open_store(&directory, "activity.sqlite");
  let cutoff = at(CUTOFF);
  let mut events = vec![
    event(cutoff, "mac-mini", "takt-dash", EventKind::RunStarted),
    event(cutoff - Duration::milliseconds(1), "mac-mini", "takt-dash", EventKind::RunFailed),
  ];
  events.extend(in_range_events(now, 100));
  store.record_all(&events).expect("出来事を記録できます");

  assert_eq!(store.purge_expired(now).expect("期限を過ぎた行を消せます"), 1);
  let rows = all_rows(&path);
  assert_eq!(rows.len(), 101);
  assert!(rows.iter().any(|row| row.occurred_at == CUTOFF), "期限ちょうどの行は残ります");
  assert!(!rows.iter().any(|row| row.occurred_at == "2026-11-06T14:59:59.999Z"), "期限の 1 ms 前の行は消えます");
}

#[test]
fn an_old_unrestored_disconnection_survives_the_purge() {
  let now = at(NOW);
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (path, store) = open_store(&directory, "activity.sqlite");
  let lost_at = now - Duration::days(40);
  let mut events = vec![
    event(now - Duration::days(41), "mac-mini", "takt-dash", EventKind::ConnectionRestored),
    event(lost_at, "mac-mini", "takt-dash", EventKind::ConnectionLost),
  ];
  events.extend(in_range_events(now, 100));
  store.record_all(&events).expect("出来事を記録できます");

  assert_eq!(store.purge_expired(now).expect("期限を過ぎた行を消せます"), 1, "古い復帰だけが消えます");
  assert_eq!(
    store.last_connection_event("mac-mini", "takt-dash").expect("最新の接続の出来事を読めます"),
    Some((EventKind::ConnectionLost, lost_at)),
    "復帰の対応していない切断は残り、再起動の後に二重に記録しません"
  );
  assert_eq!(all_rows(&path).len(), 101);
}

#[test]
fn a_sparse_window_keeps_the_newest_100_rows_and_the_activity_list() {
  let now = at(NOW);
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (path, store) = open_store(&directory, "activity.sqlite");
  let mut events = in_range_events(now, 3);
  let old_start = now - Duration::days(31);
  events.extend(
    (0..199)
      .map(|minutes| event(old_start - Duration::minutes(minutes), "mac-mini", "takt-dash", EventKind::TaskCompleted)),
  );
  let oldest_lost = now - Duration::days(60);
  events.push(event(oldest_lost, "studio", "takt", EventKind::ConnectionLost));
  store.record_all(&events).expect("出来事を記録できます");
  let list_before = store.recent_events(100).expect("一覧を読めます");

  assert_eq!(store.purge_expired(now).expect("期限を過ぎた行を消せます"), 102);
  let rows = all_rows(&path);
  let old_survivors: Vec<&Row> = rows.iter().filter(|row| row.occurred_ms() < at(CUTOFF).timestamp_millis()).collect();
  assert_eq!(old_survivors.len(), 98, "期限外は新しい 97 行と、組の最新の接続の出来事が残ります");
  assert_eq!(store.recent_events(100).expect("一覧を読めます"), list_before, "一覧は掃除の前と同じ 100 件です");
  assert_eq!(
    store.last_connection_event("studio", "takt").expect("最新の接続の出来事を読めます"),
    Some((EventKind::ConnectionLost, oldest_lost))
  );
}

#[test]
fn an_empty_table_purges_nothing() {
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (_path, store) = open_store(&directory, "activity.sqlite");
  assert_eq!(store.purge_expired(at(NOW)).expect("空の表でも流せます"), 0);
}

#[test]
fn the_dry_run_script_counts_the_rows_purge_expired_deletes_without_touching_the_source() {
  let now = at(NOW);
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (path, store) = open_store(&directory, "activity.sqlite");
  let mut events = in_range_events(now, 3);
  events.extend(
    (1..=150)
      .map(|minutes| event(at(CUTOFF) - Duration::minutes(minutes), "mac-mini", "takt-dash", EventKind::RunStarted)),
  );
  events.push(event(now - Duration::days(45), "studio", "takt", EventKind::ConnectionRestored));
  store.record_all(&events).expect("出来事を記録できます");
  let before = all_rows(&path);

  let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/activity-retention-dry-run.sh");
  let output = std::process::Command::new(script).arg(&path).arg(NOW).output().expect("確かめのスクリプトを動かせます");
  assert!(output.status.success(), "スクリプトが失敗しました: {}", String::from_utf8_lossy(&output.stderr));
  let report = String::from_utf8(output.stdout).expect("報告は UTF-8 です");
  assert_eq!(all_rows(&path), before, "元のファイルは書き換えません");

  let purged = store.purge_expired(now).expect("期限を過ぎた行を消せます");
  assert_eq!(purged, 53, "期限外の 150 行のうち、最新 100 件に入る 97 行を除いて消えます");
  for line in [
    format!("cutoff: {CUTOFF}"),
    format!("deleted: {purged}"),
    "kept_latest_connection_only: 1".to_owned(),
    "kept_recent_only: 97".to_owned(),
    "top100_same: yes".to_owned(),
    "latest_connection_same: yes".to_owned(),
  ] {
    assert!(report.lines().any(|reported| reported == line), "報告に {line} がありません:\n{report}");
  }
}

/// 期限よりずっと古い行の数（掃除の仕事の `now` は実時計なので、35 日より前を数える）。
fn old_rows(path: &Path) -> usize {
  let threshold = Utc::now() - Duration::days(35);
  all_rows(path).iter().filter(|row| row.occurred_ms() < threshold.timestamp_millis()).count()
}

/// どちらの例外にも当たらない古い行。期限内の 100 行より古く、接続の出来事でない。
fn record_old_row(store: &ActivityStore) {
  store
    .record(&event(Utc::now() - Duration::days(40), "mac-mini", "takt-dash", EventKind::GoalCreated))
    .expect("古い出来事を記録できます");
}

#[tokio::test(start_paused = true)]
async fn the_purge_job_runs_at_startup_every_hour_survives_failures_and_stops() {
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (path, store) = open_store(&directory, "activity.sqlite");
  let store = Arc::new(store);
  store.record_all(&in_range_events(Utc::now() - Duration::hours(1), 100)).expect("期限内の行を記録できます");
  record_old_row(&store);
  let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
  let job = tokio::spawn(purge_expired_until_stopped(store.clone(), stop_rx));

  tokio::time::sleep(StdDuration::from_secs(1)).await;
  assert_eq!(old_rows(&path), 0, "起動の直後に 1 回消します");

  record_old_row(&store);
  tokio::time::sleep(PURGE_INTERVAL).await;
  assert_eq!(old_rows(&path), 0, "1 時間後にもう一度消します");

  let blocker = Connection::open(&path).expect("同じファイルを別の接続で開けます");
  blocker
    .execute_batch("CREATE TRIGGER fail_purge BEFORE DELETE ON events BEGIN SELECT RAISE(ABORT, 'purge blocked'); END")
    .expect("消す処理を失敗させる trigger を作れます");
  record_old_row(&store);
  tokio::time::sleep(PURGE_INTERVAL).await;
  assert_eq!(old_rows(&path), 1, "消す処理が失敗した刻みでは古い行が残ります");
  assert!(!job.is_finished(), "消す処理が失敗しても仕事は止まりません");

  blocker.execute_batch("DROP TRIGGER fail_purge").expect("trigger を消せます");
  tokio::time::sleep(PURGE_INTERVAL).await;
  assert_eq!(old_rows(&path), 0, "次の刻みでやり直して消します");

  stop_tx.send(true).expect("停止の合図を送れます");
  tokio::time::timeout(StdDuration::from_secs(1), job)
    .await
    .expect("停止の合図で仕事が終わります")
    .expect("仕事は panic しません");
}

#[tokio::test(start_paused = true)]
async fn the_purge_job_ends_when_the_stop_sender_is_dropped() {
  let directory = tempfile::tempdir().expect("一時ディレクトリを作れます");
  let (_path, store) = open_store(&directory, "activity.sqlite");
  let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
  let job = tokio::spawn(purge_expired_until_stopped(Arc::new(store), stop_rx));
  drop(stop_tx);
  tokio::time::timeout(StdDuration::from_secs(1), job)
    .await
    .expect("停止の合図の送り手が無くなると仕事が終わります")
    .expect("仕事は panic しません");
}
