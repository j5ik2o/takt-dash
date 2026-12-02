//! gh を使ったプルリクエストの状態確認。
//!
//! 読み取りサイクルの中で、対象のゴールのプルリクエストが閉じているか（`CLOSED`/`MERGED`）を
//! 確認します。gh はシェルを介さず引数配列で起動し、プロジェクトの cwd を作業ディレクトリに、
//! 期限で打ち切ります。非ゼロ終了・タイムアウト・非 JSON・未知の字面・出力なしは「確認できない」
//! として扱い、呼び出し側は表示を維持します（誤って隠さない）。
//!
//! テストでは PATH 上の偽の `gh` を差し替え、各状態と各失敗を決定的に再現します。実 gh の
//! 認証は gh 自身の設定に委ね、backend は認証情報を持ちません。

use std::{path::Path, process::Stdio, time::Duration};

use serde_json::Value;
use tokio::{
  process::Command,
  time::{timeout, Instant},
};

use crate::{
  domain::{PullRequestNumber, PullRequestState},
  mergeable_pr::{
    parse_open_pr_page, ProbeFailure, ProjectPrProbeResult, GH_PAGE_TIMEOUT, GH_PROJECT_PROBE_BUDGET, MAX_PR_PAGES,
    RATE_LIMIT_REMAINING_FLOOR,
  },
};

const OPEN_PRS_GRAPHQL_QUERY: &str = "\
query($owner: String!, $repo: String!, $cursor: String) { \
  rateLimit { cost remaining resetAt } \
  repository(owner: $owner, name: $repo) { \
    pullRequests(states: OPEN, first: 30, after: $cursor) { \
      pageInfo { hasNextPage endCursor } \
      nodes { \
        number url title state isDraft mergeable mergeStateStatus headRefOid \
        reviewThreads(first: 50) { pageInfo { hasNextPage } nodes { isResolved } } \
        commits(last: 1) { nodes { commit { oid statusCheckRollup { state } } } } \
      } \
    } \
  } \
}";

/// gh の呼び出しの期限。ネットワーク越しの応答に余裕を持たせます。
const GH_TIMEOUT: Duration = Duration::from_secs(10);

/// プルリクエストの状態確認の結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestProbe {
  /// 状態を確認できた。`OPEN`・`CLOSED`・`MERGED` のいずれか。
  Confirmed(PullRequestState),
  /// 状態を確認できなかった（失敗・時間切れ・解釈できない出力）。表示を維持する。
  Unknown,
}

/// 指定した gh の実行ファイルで、プルリクエストの状態を確認する。
///
/// `program` は gh の実行ファイルのパスです（テストは偽の gh を指します）。`cwd` は
/// プロジェクトの cwd で、gh はこのディレクトリからリポジトリを解決します。gh が実行できない・
/// 非ゼロで終わる・期限を超える・JSON でない・状態の字面が既知でない場合は、すべて
/// [`PullRequestProbe::Unknown`] にします。この関数は状態を確認するだけで、終了の副作用は
/// 持ちません。
pub async fn probe_pull_request_with(program: &Path, cwd: &Path, pull_request: PullRequestNumber) -> PullRequestProbe {
  let number = pull_request.get().to_string();
  let output = timeout(
    GH_TIMEOUT,
    Command::new(program)
      .args(["pr", "view", &number, "--json", "state"])
      .current_dir(cwd)
      .stdin(Stdio::null())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .kill_on_drop(true)
      .output(),
  )
  .await;
  let output = match output {
    | Ok(Ok(output)) => output,
    | Ok(Err(_)) | Err(_) => return PullRequestProbe::Unknown,
  };
  if !output.status.success() {
    return PullRequestProbe::Unknown;
  }
  parse_state(&output.stdout)
}

/// gh の JSON 出力から状態を取り出す。`{"state":"OPEN"}` のような形だけを受け付けます。
///
/// 型・キーの欠落・空・未知の字面は「確認できない」にします。
fn parse_state(stdout: &[u8]) -> PullRequestProbe {
  let Ok(value) = serde_json::from_slice::<Value>(stdout) else {
    return PullRequestProbe::Unknown;
  };
  let Some(state) = value.get("state").and_then(Value::as_str) else {
    return PullRequestProbe::Unknown;
  };
  match PullRequestState::try_from(state) {
    | Ok(state) => PullRequestProbe::Confirmed(state),
    | Err(_) => PullRequestProbe::Unknown,
  }
}

/// `gh api graphql` を実行し、1 プロジェクトの開いている PR 一覧を取得する（issue #135）。
pub async fn probe_open_pull_requests_with(program: &Path, cwd: &Path) -> Result<ProjectPrProbeResult, ProbeFailure> {
  probe_open_pull_requests_with_budget(program, cwd, GH_PAGE_TIMEOUT, GH_PROJECT_PROBE_BUDGET).await
}

/// タイムアウト予算を指定して `gh api graphql` を実行する（テスト用口）。
pub async fn probe_open_pull_requests_with_budget(
  program: &Path,
  cwd: &Path,
  page_timeout: Duration,
  project_budget: Duration,
) -> Result<ProjectPrProbeResult, ProbeFailure> {
  let deadline = Instant::now() + project_budget;
  let mut all_prs = Vec::new();
  let mut last_rate_limit = None;
  let mut cursor: Option<String> = None;
  for page_index in 0..MAX_PR_PAGES {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
      return Err(ProbeFailure {
        reason:     "プロジェクト合計のタイムアウト予算を超過しました".to_owned(),
        rate_limit: last_rate_limit,
      });
    }
    let step_timeout = page_timeout.min(remaining);
    let mut command = Command::new(program);
    command
      .args([
        "api",
        "graphql",
        "-H",
        "Accept: application/vnd.github.merge-info-preview+json",
        "-F",
        "owner={owner}",
        "-F",
        "repo={repo}",
        "-f",
      ])
      .arg(format!("query={OPEN_PRS_GRAPHQL_QUERY}"))
      .current_dir(cwd)
      .env_remove("GH_REPO")
      .stdin(Stdio::null())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .kill_on_drop(true);
    if let Some(cursor_value) = &cursor {
      command.arg("-f").arg(format!("cursor={cursor_value}"));
    }
    let output = match timeout(step_timeout, command.output()).await {
      | Ok(Ok(output)) => output,
      | Ok(Err(_)) => {
        return Err(ProbeFailure {
          reason:     "gh プロセスの起動に失敗しました".to_owned(),
          rate_limit: last_rate_limit,
        });
      },
      | Err(_) => {
        return Err(ProbeFailure {
          reason:     "gh api graphql がタイムアウトしました".to_owned(),
          rate_limit: last_rate_limit,
        });
      },
    };
    if !output.status.success() {
      return Err(ProbeFailure {
        reason:     "gh api graphql が非ゼロで終了しました".to_owned(),
        rate_limit: last_rate_limit,
      });
    }
    let page =
      parse_open_pr_page(&output.stdout).map_err(|reason| ProbeFailure { reason, rate_limit: last_rate_limit })?;
    if page.rate_limit.is_some() {
      last_rate_limit = page.rate_limit;
    }
    all_prs.extend(page.prs);
    if !page.has_next_page || page.end_cursor.is_none() {
      return Ok(ProjectPrProbeResult { prs: all_prs, rate_limit: last_rate_limit });
    }
    if page_index + 1 < MAX_PR_PAGES && last_rate_limit.is_some_and(|rl| rl.remaining < RATE_LIMIT_REMAINING_FLOOR) {
      return Err(ProbeFailure {
        reason:     "GraphQL レート制限残量が下限を下回ったためページ追従を中断しました".to_owned(),
        rate_limit: last_rate_limit,
      });
    }
    cursor = page.end_cursor;
  }
  Ok(ProjectPrProbeResult { prs: all_prs, rate_limit: last_rate_limit })
}

#[cfg(test)]
mod tests {
  use super::{parse_state, PullRequestProbe, OPEN_PRS_GRAPHQL_QUERY};
  use crate::domain::PullRequestState;

  #[test]
  fn graphql_query_separates_head_ref_oid_and_review_threads_with_whitespace() {
    assert!(!OPEN_PRS_GRAPHQL_QUERY.contains("headRefOidreviewThreads"));
    assert!(OPEN_PRS_GRAPHQL_QUERY.contains("headRefOid reviewThreads(first: 50)"));
    let tokens: Vec<&str> = OPEN_PRS_GRAPHQL_QUERY.split_whitespace().collect();
    assert!(tokens.contains(&"headRefOid"));
    assert!(tokens.contains(&"mergeStateStatus"));
    assert!(tokens.contains(&"reviewThreads(first:"));
    assert!(tokens.contains(&"commits(last:"));
  }

  #[test]
  fn parses_known_states() {
    assert_eq!(parse_state(br#"{"state":"OPEN"}"#), PullRequestProbe::Confirmed(PullRequestState::Open));
    assert_eq!(parse_state(br#"{"state":"CLOSED"}"#), PullRequestProbe::Confirmed(PullRequestState::Closed));
    assert_eq!(parse_state(br#"{"state":"MERGED"}"#), PullRequestProbe::Confirmed(PullRequestState::Merged));
  }

  #[test]
  fn unknown_state_and_malformed_output_stay_unknown() {
    assert_eq!(parse_state(br#"{"state":"open"}"#), PullRequestProbe::Unknown);
    assert_eq!(parse_state(br#"{"state":"DRAFT"}"#), PullRequestProbe::Unknown);
    assert_eq!(parse_state(br#"{"state":""}"#), PullRequestProbe::Unknown);
    assert_eq!(parse_state(br#"{}"#), PullRequestProbe::Unknown);
    assert_eq!(parse_state(b"not a json"), PullRequestProbe::Unknown);
    assert_eq!(parse_state(b""), PullRequestProbe::Unknown);
    assert_eq!(parse_state(br#"{"state":42}"#), PullRequestProbe::Unknown);
  }
}
