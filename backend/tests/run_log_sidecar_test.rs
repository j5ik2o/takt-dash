//! 本体ログ（`logs/<sessionId>.jsonl`）の読み取りが、同じ `logs/` に takt が書く付随の JSONL を
//! 本体ログとして拾わないことを、一時ディレクトリの run の保存場所だけで検証する（issue #464）。
//!
//! 付随の JSONL があっても、本体ログの読み（`read_body_log`）、step の集計、ログ群の更新時刻
//! （`latest_log_update`）、run データの有無（場所の解決）は、付随の JSONL が無いときと同じで
//! なければならない。付随の JSONL だけが残る run は、本体ログを持つ run と数えない。
//!
//! 固定例は takt 0.77.0 の書き手が書く形（ファイル名・欄・欄の順）に合わせた合成データで、
//! 実在のプロンプト本文は含めない。欄の順を保つため、`json!` を使わずに1行の文字列で書く。

mod common;

use std::{
  io::Write,
  path::{Path, PathBuf},
  time::{Duration, UNIX_EPOCH},
};

use common::*;
use takt_dash_backend::{
  domain::RunSlug,
  run_log::{BodyLogRead, InitialRead, RunLocation, RunLogReader},
  run_progress::{LogCursor, ProjectRunLogs},
};

const WORKFLOW: &str = "development-core";
const RUN: &str = "r1";
/// takt の `generateSessionId` の形（`YYYYMMDD-HHMMSS-` と英小文字・数字の6文字）。
const SESSION_ID: &str = "20261129-101500-a1b2c3";
/// 再開した run が持つ2つ目のセッションの本体ログ。
const RESUMED_SESSION_ID: &str = "20261129-113000-d4e5f6";

const BODY_MTIME: u64 = 1_700_000_000;
const SIDECAR_MTIME: u64 = 1_700_000_500;

/// takt の付随の JSONL の1種類。`first` は本体ログの最初の記録と同じ頃に、`later` は本体ログの
/// 追記と同じ頃に書かれる行です。
struct Sidecar {
  suffix: &'static str,
  first:  &'static [&'static str],
  later:  &'static [&'static str],
}

/// takt 0.77.0 の `src/core/logging/contracts.ts` の `SESSION_LOG_SIDECAR_SUFFIXES` を、同じ並びで
/// 写したもの。takt 自身の読み手（`features/web-ui/run-store.ts` の `isSessionLog`、
/// `features/interactive/runSessionReader.ts`）は、`.jsonl` のうちこれらの接尾辞で終わる名前を
/// 本体ログから外します。takt が種類を足したら、ここへ足し、本番の除外の規則も合わせます。
///
/// 書き手（すべて `runPaths.logsAbs`、つまり run の `logs/` へ `<sessionId><接尾辞>` で書く。
/// `features/tasks/execute/workflowExecutionBootstrap.ts`）：
/// - `-prompts.jsonl`：`features/tasks/execute/promptLog.ts`（debug のとき）。prompt・response
///   の本文を持つ。
/// - `-provider-events.jsonl`：`core/logging/providerEventLogger.ts`（`logging.provider_events`）。
/// - `-usage-events.jsonl`：`core/logging/usageEventLogger.ts`（`logging.usage_events`）。
/// - `-usage-events.phase.jsonl`：`core/logging/phaseUsageEvent.ts`（`observability.
///   usage_events_phase`）。
/// - `-otel-session-shadow.jsonl`：`infra/observability/sessionLogSpanProcessor.ts`
///   （`observability.session_log_exporter`）。本体ログと同じ `type` の記録の写し。
const TAKT_VERSION: &str = "0.77.0";
const SIDECARS: [Sidecar; 5] = [
  // promptLog.ts の PromptLogRecord（sessionLoggerRecordFactory.ts の buildPromptLogRecord の順）。
  Sidecar {
    suffix: "-prompts.jsonl",
    first:  &[
      r#"{"step":"plan","phase":1,"iteration":1,"scope":"{\"step\":\"plan\",\"stack\":[]}","phaseExecutionId":"plan:1:1:1","prompt":"合成の指示","systemPrompt":"合成のシステムプロンプト","userInstruction":"合成の指示","response":"合成の応答","timestamp":"2026-11-29T01:16:00.000Z"}"#,
    ],
    later:  &[
      r#"{"step":"implement","phase":1,"iteration":1,"scope":"{\"step\":\"implement\",\"stack\":[]}","phaseExecutionId":"implement:1:1:1","prompt":"合成の指示","systemPrompt":"合成のシステムプロンプト","userInstruction":"合成の指示","response":"合成の応答","timestamp":"2026-11-29T01:26:00.000Z"}"#,
    ],
  },
  // providerEvent.ts の normalizeProviderEvent の順。tool_use の data は StreamToolUseEventData、
  // call_id は data の id から拾う。
  Sidecar {
    suffix: "-provider-events.jsonl",
    first:  &[
      r#"{"timestamp":"2026-11-29T01:15:10.000Z","provider":"claude","provider_model":"claude-sonnet-4-5","event_type":"tool_use","run_id":"r1","step":"plan","call_id":"toolu_01","data":{"tool":"Read","input":{"file_path":"src/main.rs"},"id":"toolu_01"}}"#,
    ],
    later:  &[
      r#"{"timestamp":"2026-11-29T01:25:10.000Z","provider":"claude","provider_model":"claude-sonnet-4-5","event_type":"tool_use","run_id":"r1","step":"implement","call_id":"toolu_02","data":{"tool":"Edit","input":{"file_path":"src/main.rs"},"id":"toolu_02"}}"#,
    ],
  },
  // usageEvent.ts の buildUsageEventRecord の順。
  Sidecar {
    suffix: "-usage-events.jsonl",
    first:  &[
      r#"{"run_id":"r1","session_id":"20261129-101500-a1b2c3","provider":"claude","provider_model":"claude-sonnet-4-5","step":"plan","step_type":"normal","timestamp":"2026-11-29T01:16:00.000Z","success":true,"usage_missing":false,"usage":{"input_tokens":1200,"output_tokens":300,"total_tokens":1500,"cache_read_input_tokens":800}}"#,
    ],
    later:  &[
      r#"{"run_id":"r1","session_id":"20261129-101500-a1b2c3","provider":"claude","provider_model":"claude-sonnet-4-5","step":"implement","step_type":"normal","timestamp":"2026-11-29T01:26:00.000Z","success":true,"usage_missing":true,"reason":"usage_not_available","usage":{}}"#,
    ],
  },
  // phaseUsageEvent.ts の buildRecord の順。
  Sidecar {
    suffix: "-usage-events.phase.jsonl",
    first:  &[
      r#"{"run_id":"r1","session_id":"20261129-101500-a1b2c3","provider":"claude","provider_model":"claude-sonnet-4-5","step":"plan","step_type":"agent","persona":"architect","phase":"phase1_execute","phase_name":"execute","phase_execution_id":"plan:1:1:1","timestamp":"2026-11-29T01:16:00.000Z","success":true,"usage_missing":false,"usage":{"input_tokens":1200,"output_tokens":300,"total_tokens":1500}}"#,
    ],
    later:  &[
      r#"{"run_id":"r1","session_id":"20261129-101500-a1b2c3","provider":"claude","provider_model":"claude-sonnet-4-5","step":"implement","step_type":"agent","persona":"coder","phase":"phase1_execute","phase_name":"execute","phase_execution_id":"implement:1:1:1","timestamp":"2026-11-29T01:26:00.000Z","success":true,"usage_missing":false,"usage":{"input_tokens":2400,"output_tokens":600,"total_tokens":3000}}"#,
    ],
  },
  // sessionLogSpanProcessor.ts の register（workflow_start）と span-to-ndjson-mapper.ts の
  // mapStepStart・mapStepComplete の順。本体ログと同じ step を写す。
  Sidecar {
    suffix: "-otel-session-shadow.jsonl",
    first:  &[
      r#"{"type":"workflow_start","task":"合成のタスク","workflowName":"development-core","startTime":"2026-11-29T01:15:00.000Z"}"#,
      r#"{"type":"step_start","step":"plan","persona":"architect","iteration":1,"timestamp":"2026-11-29T01:15:05.000Z","workflow":"development-core","stack":[{"workflow":"development-core","step":"plan","kind":"agent","occurrence":1}]}"#,
      r#"{"type":"step_complete","step":"plan","persona":"architect","iteration":1,"status":"done","content":"","instruction":"","workflow":"development-core","stack":[{"workflow":"development-core","step":"plan","kind":"agent","occurrence":1}],"timestamp":"2026-11-29T01:20:00.000Z"}"#,
    ],
    later:  &[
      r#"{"type":"step_start","step":"implement","persona":"coder","iteration":1,"timestamp":"2026-11-29T01:21:00.000Z","workflow":"development-core","stack":[{"workflow":"development-core","step":"implement","kind":"agent","occurrence":1}]}"#,
      r#"{"type":"step_complete","step":"implement","persona":"coder","iteration":1,"status":"done","content":"","instruction":"","workflow":"development-core","stack":[{"workflow":"development-core","step":"implement","kind":"agent","occurrence":1}],"timestamp":"2026-11-29T01:30:00.000Z"}"#,
    ],
  },
];

/// 本体ログの最初の記録。
fn body_first() -> Vec<serde_json::Value> {
  vec![
    workflow_start_record(WORKFLOW),
    step_start_record("plan", WORKFLOW, 1, "2026-11-29T01:15:05Z", &["plan"]),
    step_complete_record("plan", "architect", 1, "2026-11-29T01:20:00Z"),
  ]
}

/// 本体ログへ後から足す記録。
fn body_later() -> Vec<serde_json::Value> {
  vec![
    step_start_record("implement", WORKFLOW, 1, "2026-11-29T01:21:00Z", &["implement"]),
    step_complete_record("implement", "coder", 1, "2026-11-29T01:30:00Z"),
  ]
}

fn run_slug(value: &str) -> RunSlug {
  RunSlug::try_from(value).expect("テストの run slug は有効です")
}

fn append_lines(path: &Path, lines: impl IntoIterator<Item = String>) {
  let mut file = std::fs::OpenOptions::new().append(true).create(true).open(path).expect("JSONL を開けます");
  for mut line in lines {
    line.push('\n');
    file.write_all(line.as_bytes()).expect("JSONL へ追記できます");
  }
}

fn set_modified(path: &Path, seconds: u64) {
  let file = std::fs::File::options().write(true).open(path).expect("ファイルを開けます");
  file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds)).expect("更新時刻を設定できます");
}

/// 1つのプロジェクトに run `r1` を1つ持つ一時ディレクトリ。
struct Scenario {
  _root:          tempfile::TempDir,
  cwd:            PathBuf,
  worktrees_root: PathBuf,
  fixture:        RunFixture,
}

impl Scenario {
  /// tasks.yaml に `r1` だけを載せ、`.takt/runs/r1/logs/` を作る。meta.json も本体ログも書かない。
  fn empty() -> Scenario {
    let root = tempfile::tempdir().expect("一時ディレクトリを作れます");
    let base = std::fs::canonicalize(root.path()).expect("実パスを解決できます");
    let cwd = base.join("project");
    let worktrees_root = base.join("takt-worktrees");
    std::fs::create_dir_all(&worktrees_root).expect("worktree 置き場を作れます");
    let fixture = RunFixture::new(&cwd);
    fixture.write_tasks(&[RunTaskLine { run_slug: Some(RUN), source_run_slug: None }]);
    fixture.run_dir(RUN);
    Scenario { _root: root, cwd, worktrees_root, fixture }
  }

  /// 実行中の run `r1` に、本体ログの最初の記録と、`sidecar` があればその最初の行を書く。
  fn running(sidecar: Option<&Sidecar>) -> Scenario {
    let scenario = Scenario::empty();
    scenario.fixture.write_meta(RUN, &running_meta("implement", 1, WORKFLOW, "2026-11-29T01:15:00Z"));
    scenario.append_body(&body_first());
    if let Some(sidecar) = sidecar {
      scenario.append_sidecar(sidecar, sidecar.first);
    }
    scenario
  }

  fn run_dir(&self) -> PathBuf {
    self.fixture.run_dir(RUN)
  }

  fn body_log(&self) -> PathBuf {
    self.run_dir().join("logs").join(format!("{SESSION_ID}.jsonl"))
  }

  fn sidecar_path(&self, sidecar: &Sidecar) -> PathBuf {
    self.run_dir().join("logs").join(format!("{SESSION_ID}{}", sidecar.suffix))
  }

  fn append_body(&self, records: &[serde_json::Value]) {
    append_lines(&self.body_log(), records.iter().map(serde_json::Value::to_string));
  }

  fn append_sidecar(&self, sidecar: &Sidecar, lines: &[&str]) {
    append_lines(&self.sidecar_path(sidecar), lines.iter().map(|line| (*line).to_owned()));
  }

  fn reader(&self) -> RunLogReader {
    RunLogReader::new(self.cwd.clone(), self.worktrees_root.clone())
  }
}

/// step の集計のうち、付随の JSONL の有無で変わってはならないもの。
#[derive(Debug, PartialEq)]
struct Aggregate {
  step_logs:                    Vec<takt_dash_backend::model::StepLogEntry>,
  log_tail:                     String,
  body_log_bytes_read:          u64,
  current_step_started_at:      Option<chrono::DateTime<chrono::Utc>>,
  current_step_execution_count: Option<i32>,
}

fn aggregate(logs: &mut ProjectRunLogs) -> Aggregate {
  let view = logs.read(&run_slug(RUN)).expect("run を読めます");
  Aggregate {
    step_logs:                    view.step_logs(),
    log_tail:                     view.log_tail(),
    body_log_bytes_read:          view.body_log_bytes_read,
    current_step_started_at:      view.current_step_started_at,
    current_step_execution_count: view.current_step_execution_count,
  }
}

/// 最初の読みと、本体ログ（と付随の JSONL）へ追記した後の読みの集計。
fn aggregates_over_two_reads(sidecar: Option<&Sidecar>) -> (Aggregate, Aggregate) {
  let scenario = Scenario::running(sidecar);
  let mut logs = ProjectRunLogs::new(scenario.cwd.clone());
  let first = aggregate(&mut logs);
  scenario.append_body(&body_later());
  if let Some(sidecar) = sidecar {
    scenario.append_sidecar(sidecar, sidecar.later);
  }
  let second = aggregate(&mut logs);
  (first, second)
}

#[test]
fn the_sidecar_fixtures_copy_the_takt_list_of_session_log_sidecar_suffixes() {
  let suffixes: Vec<&str> = SIDECARS.iter().map(|sidecar| sidecar.suffix).collect();
  assert_eq!(
    suffixes,
    [
      "-prompts.jsonl",
      "-provider-events.jsonl",
      "-usage-events.jsonl",
      "-usage-events.phase.jsonl",
      "-otel-session-shadow.jsonl",
    ],
    "takt {TAKT_VERSION} の SESSION_LOG_SIDECAR_SUFFIXES と同じ並びで写します"
  );
}

/// 対照：付随の JSONL が無いとき、`logs/` の `.jsonl` は（再開した run のように2つあっても）
/// すべて本体ログとして読む。除外の規則がセッション ID の形に頼らないことも見ます。
#[test]
fn without_sidecars_every_jsonl_in_logs_is_read_as_a_body_log() {
  let scenario = Scenario::running(None);
  let resumed = scenario.run_dir().join("logs").join(format!("{RESUMED_SESSION_ID}.jsonl"));
  append_lines(&resumed, body_later().iter().map(serde_json::Value::to_string));
  let other = scenario.run_dir().join("logs").join("session.jsonl");
  append_lines(&other, [workflow_start_record(WORKFLOW).to_string()]);

  let read = scenario.reader().read_body_log(&scenario.run_dir());

  assert_eq!(read.records.len(), 6, "3つの本体ログの記録をすべて読みます: {:?}", read.records);
  assert_eq!(read.skipped, 0);
  assert!(!read.missing);
}

#[test]
fn read_body_log_is_the_same_with_and_without_sidecar_jsonl() {
  let without = Scenario::running(None);
  let expected: BodyLogRead = without.reader().read_body_log(&without.run_dir());
  assert_eq!(expected.records.len(), 3, "対照の run は本体ログの3件だけを読みます");

  let mut leaked = Vec::new();
  for sidecar in &SIDECARS {
    let with = Scenario::running(Some(sidecar));
    let read = with.reader().read_body_log(&with.run_dir());
    if read != expected {
      leaked.push(format!(
        "{}: 記録 {} 件（対照 {} 件）、{} バイト（対照 {} バイト）",
        sidecar.suffix,
        read.records.len(),
        expected.records.len(),
        read.bytes_read,
        expected.bytes_read
      ));
    }
  }

  assert!(leaked.is_empty(), "付随の JSONL を本体ログとして読みました:\n{}", leaked.join("\n"));
}

#[test]
fn step_aggregation_is_the_same_with_and_without_sidecar_jsonl() {
  let expected = aggregates_over_two_reads(None);
  assert_eq!(
    expected.1.step_logs.iter().map(|log| log.step_name.as_str()).collect::<Vec<_>>(),
    ["plan", "implement"],
    "対照の run は本体ログの step だけを数えます"
  );

  let mut leaked = Vec::new();
  for sidecar in &SIDECARS {
    let actual = aggregates_over_two_reads(Some(sidecar));
    if actual != expected {
      leaked.push(format!(
        "{}: step {:?}（対照 {:?}）、実行回数 {:?}（対照 {:?}）、読んだバイト {} / {}（対照 {} / {}）",
        sidecar.suffix,
        actual.1.step_logs.iter().map(|log| log.step_name.as_str()).collect::<Vec<_>>(),
        expected.1.step_logs.iter().map(|log| log.step_name.as_str()).collect::<Vec<_>>(),
        actual.1.current_step_execution_count,
        expected.1.current_step_execution_count,
        actual.0.body_log_bytes_read,
        actual.1.body_log_bytes_read,
        expected.0.body_log_bytes_read,
        expected.1.body_log_bytes_read
      ));
    }
  }

  assert!(leaked.is_empty(), "付随の JSONL で step の集計が変わりました:\n{}", leaked.join("\n"));
}

/// run 詳細の差分の取っ手（末尾から読む）は、本体ログの続きを読む。後から付随の JSONL が
/// 現れても（usage-events などは最初の書き込みでファイルができる）、ログの行の続きを失って
/// 全体の置き換え（reset）を返してはならない。
#[test]
fn a_sidecar_jsonl_appearing_later_does_not_reset_the_log_updates() {
  fn updates_after_append(sidecar: Option<&Sidecar>) -> (bool, Vec<String>) {
    let scenario = Scenario::running(None);
    let mut logs = ProjectRunLogs::with_initial_read(scenario.cwd.clone(), InitialRead::Tail(64 * 1024));
    let first = logs.read_updates(&run_slug(RUN), None).expect("run の行を読めます");
    let cursor = LogCursor {
      epoch:    first.epoch,
      sequence: first.lines.last().expect("最初の読みで行があります").sequence,
    };
    scenario.append_body(&body_later());
    if let Some(sidecar) = sidecar {
      scenario.append_sidecar(sidecar, sidecar.first);
    }
    let next = logs.read_updates(&run_slug(RUN), Some(cursor)).expect("run の続きを読めます");
    (next.reset, next.lines.into_iter().map(|line| line.text).collect())
  }

  let expected = updates_after_append(None);
  assert_eq!(
    expected,
    (false, vec![
      "2026-11-29T01:21:00Z step_start implement".to_owned(),
      "2026-11-29T01:30:00Z step_complete implement".to_owned()
    ]),
    "対照の run は追記した2行だけを続きとして返します"
  );

  let mut leaked = Vec::new();
  for sidecar in &SIDECARS {
    let actual = updates_after_append(Some(sidecar));
    if actual != expected {
      leaked.push(format!("{}: reset {}、行 {:?}", sidecar.suffix, actual.0, actual.1));
    }
  }

  assert!(leaked.is_empty(), "付随の JSONL が現れて差分の続きが崩れました:\n{}", leaked.join("\n"));
}

#[test]
fn latest_log_update_ignores_sidecar_jsonl() {
  let without = Scenario::running(None);
  set_modified(&without.body_log(), BODY_MTIME);
  let expected = without.reader().latest_log_update(&without.run_dir()).map(|time| time.timestamp());
  assert_eq!(expected, Some(BODY_MTIME as i64), "対照の run は本体ログの更新時刻を返します");

  let mut leaked = Vec::new();
  for sidecar in &SIDECARS {
    let with = Scenario::running(Some(sidecar));
    set_modified(&with.body_log(), BODY_MTIME);
    set_modified(&with.sidecar_path(sidecar), SIDECAR_MTIME);
    let latest = with.reader().latest_log_update(&with.run_dir()).map(|time| time.timestamp());
    if latest != expected {
      leaked.push(format!("{}: {latest:?}（対照 {expected:?}）", sidecar.suffix));
    }
  }

  assert!(leaked.is_empty(), "付随の JSONL の更新時刻をログ群の更新時刻に使いました:\n{}", leaked.join("\n"));
}

#[test]
fn a_run_with_only_sidecar_jsonl_has_no_run_data() {
  let mut leaked = Vec::new();
  for sidecar in &SIDECARS {
    let scenario = Scenario::empty();
    scenario.append_sidecar(sidecar, sidecar.first);
    let reader = scenario.reader();
    let location = reader.resolve(&run_slug(RUN));
    let mut read_reader = scenario.reader();
    let read = read_reader.read_body_log(&scenario.run_dir());
    if location != RunLocation::Missing || !read.records.is_empty() {
      leaked.push(format!("{}: 解決 {location:?}、本体ログの記録 {} 件", sidecar.suffix, read.records.len()));
    }
  }

  assert!(leaked.is_empty(), "付随の JSONL だけの run を本体ログを持つ run と数えました:\n{}", leaked.join("\n"));
}

/// worktree 側の run に付随の JSONL しか残っていないときは、run データを持つプロジェクト側を返す。
#[test]
fn a_worktree_run_with_only_sidecar_jsonl_falls_back_to_the_project_run_data() {
  let mut leaked = Vec::new();
  for sidecar in &SIDECARS {
    let scenario = Scenario::running(None);
    let worktree = scenario.worktrees_root.join("wt-sidecar");
    let worktree_logs = worktree.join(".takt").join("runs").join(RUN).join("logs");
    std::fs::create_dir_all(&worktree_logs).expect("worktree 側の logs を作れます");
    append_lines(
      &worktree_logs.join(format!("{SESSION_ID}{}", sidecar.suffix)),
      sidecar.first.iter().map(|line| (*line).to_owned()),
    );
    scenario.fixture.write_worktree_tasks(&[WorktreeTaskLine {
      run_slug:        Some(RUN),
      source_run_slug: None,
      worktree_path:   &worktree,
    }]);

    let location = scenario.reader().resolve(&run_slug(RUN));
    let expected = RunLocation::Found(std::fs::canonicalize(scenario.run_dir()).expect("実パスを解決できます"));
    if location != expected {
      leaked.push(format!("{}: {location:?}", sidecar.suffix));
    }
  }

  assert!(
    leaked.is_empty(),
    "worktree 側の付随の JSONL を run データと数え、プロジェクト側を返しませんでした:\n{}",
    leaked.join("\n")
  );
}
