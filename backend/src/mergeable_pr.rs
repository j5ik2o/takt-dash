//! マージ可能なプルリクエストの滞留検知（issue #135）。
//!
//! Local プロジェクトに対して `gh api graphql` で開いている PR 一覧を取得し、
//! 全 7 条件（OPEN・非 Draft・MERGEABLE・CLEAN・未解決スレッド 0 件かつ全件確認済み・
//! `commits(last:1).commit.oid == headRefOid`・`statusCheckRollup.state == SUCCESS`）を
//! 同時に満たす PR を追跡する。1 つでも欠損・未知値・条件外があればフェイルクローズする。

use std::{collections::BTreeMap, time::Duration};

use chrono::{DateTime, Utc};
use serde_json::Value;

pub use crate::pull_request::{probe_open_pull_requests_with, probe_open_pull_requests_with_budget};
use crate::{
  domain::{GoalId, MergeablePrStaleMinutes, PullRequestNumber},
  model::{GoalEntry, GoalStatus},
};

/// 1 ページ（1 プロセス起動）あたりのタイムアウト上限。
pub const GH_PAGE_TIMEOUT: Duration = Duration::from_secs(10);
/// 1 プロジェクト全ページ合計のタイムアウト予算。
pub const GH_PROJECT_PROBE_BUDGET: Duration = Duration::from_secs(15);
/// ページ追従の上限（30 件 × 3 ページ = 最大 90 OPEN PR）。
pub const MAX_PR_PAGES: usize = 3;
/// 連続失敗で追跡記録を全件破棄する回数。
pub const MAX_PROBE_FAILURES: u32 = 3;
/// GraphQL レート制限残量がこれを下回ったら自動バックオフする。
pub const RATE_LIMIT_REMAINING_FLOOR: u64 = 500;
/// レート制限バックオフおよび未確認保持の上限（15 分）。
pub const RATE_LIMIT_BACKOFF_CAP_SECONDS: i64 = 15 * 60;
/// 動的間引き間隔の最小値（秒）。
pub const PR_READINESS_MIN_INTERVAL_SECONDS: u64 = 120;
/// 動的間引き間隔の Local プロジェクト数係数（秒/プロジェクト）。
pub const PR_READINESS_PER_PROJECT_SECONDS: u64 = 30;

/// Local プロジェクト数に応じた GraphQL 照会の動的間引き間隔を返す。
///
/// `max(config_interval, 120s, 30s * N_local)` により、プロジェクト数が増えても
/// GitHub GraphQL 上限 5,000 points/hour の約 36%（1,800 pts/h）以下に自動頭打ちする。
pub fn effective_probe_interval(config_interval: Duration, local_project_count: usize) -> Duration {
  let min_interval = Duration::from_secs(PR_READINESS_MIN_INTERVAL_SECONDS);
  let scaled = Duration::from_secs(PR_READINESS_PER_PROJECT_SECONDS.saturating_mul(local_project_count as u64));
  config_interval.max(min_interval).max(scaled)
}

/// GraphQL の `rateLimit` 情報。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphQlRateLimit {
  pub cost:      u64,
  pub remaining: u64,
  pub reset_at:  Option<DateTime<Utc>>,
}

/// 残量ガードのバックオフ終了時刻を計算する。残量が閾値以上なら `None`。
pub fn compute_backoff_until(rate_limit: &GraphQlRateLimit, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
  if rate_limit.remaining >= RATE_LIMIT_REMAINING_FLOOR {
    return None;
  }
  let cap = now + chrono::Duration::seconds(RATE_LIMIT_BACKOFF_CAP_SECONDS);
  let target = rate_limit.reset_at.map_or(cap, |reset| reset.min(cap));
  Some(target.max(now))
}

/// GraphQL 1 件分の PR 評価結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPullRequestCandidate {
  pub number:    PullRequestNumber,
  pub url:       String,
  pub title:     String,
  pub head_oid:  String,
  pub mergeable: bool,
}

/// GraphQL 1 ページ分の解析結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPrPage {
  pub prs:           Vec<OpenPullRequestCandidate>,
  pub has_next_page: bool,
  pub end_cursor:    Option<String>,
  pub rate_limit:    Option<GraphQlRateLimit>,
}

/// 1 プロジェクト分の全ページ照会結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPrProbeResult {
  pub prs:        Vec<OpenPullRequestCandidate>,
  pub rate_limit: Option<GraphQlRateLimit>,
}

/// 照会失敗時の結果。レート制限応答が取れていた場合はバックオフ判定用に保持する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeFailure {
  pub reason:     String,
  pub rate_limit: Option<GraphQlRateLimit>,
}

/// 連続してマージ可能と確認している 1 PR の追跡状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedMergeablePr {
  pub number:            PullRequestNumber,
  pub url:               String,
  pub title:             String,
  pub head_oid:          String,
  pub mergeable_since:   DateTime<Utc>,
  pub last_confirmed_at: DateTime<Utc>,
}

/// 滞留閾値を超えた PR の投影結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleMergeablePr {
  pub server_id:       String,
  pub project:         String,
  pub number:          PullRequestNumber,
  pub url:             String,
  pub title:           String,
  pub goal_id:         Option<GoalId>,
  pub mergeable_since: DateTime<Utc>,
}

/// プロジェクト単位のマージ可能 PR 追跡状態。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectMergeablePrState {
  pub tracked:                    BTreeMap<PullRequestNumber, TrackedMergeablePr>,
  pub consecutive_probe_failures: u32,
}

impl ProjectMergeablePrState {
  /// 照会成功時に追跡状態を更新する。
  ///
  /// マージ可能な PR のうち同一 `head_oid` のものは `mergeable_since` を単調保持し、
  /// `head_oid` が変化したもの・新規のものは `observed_at` を起点にする。
  /// 非マージ可能または一覧から消えた PR は即座に削除する。
  pub fn apply_probe_success(&mut self, prs: &[OpenPullRequestCandidate], observed_at: DateTime<Utc>) {
    self.consecutive_probe_failures = 0;
    let mut next = BTreeMap::new();
    for pr in prs {
      if !pr.mergeable {
        continue;
      }
      let mergeable_since = match self.tracked.get(&pr.number) {
        | Some(existing) if existing.head_oid == pr.head_oid => existing.mergeable_since,
        | _ => observed_at,
      };
      next.insert(pr.number, TrackedMergeablePr {
        number: pr.number,
        url: pr.url.clone(),
        title: pr.title.clone(),
        head_oid: pr.head_oid.clone(),
        mergeable_since,
        last_confirmed_at: observed_at,
      });
    }
    self.tracked = next;
  }

  /// 照会失敗時の更新。連続 3 回失敗でフェイルクローズ破棄する。
  pub fn apply_probe_failure(&mut self) {
    self.consecutive_probe_failures = self.consecutive_probe_failures.saturating_add(1);
    if self.consecutive_probe_failures >= MAX_PROBE_FAILURES {
      self.tracked.clear();
    }
  }

  /// 別経路（`takt-mcp` / `gh pr view`）で `CLOSED` / `MERGED` を確認した PR を即時除外する。
  pub fn evict_closed(&mut self, number: PullRequestNumber) {
    self.tracked.remove(&number);
  }

  /// レート制限バックオフ中に最終確認から上限時間（15 分）を超えた追跡記録を破棄する。
  pub fn evict_expired_during_backoff(&mut self, now: DateTime<Utc>) {
    let cap = chrono::Duration::seconds(RATE_LIMIT_BACKOFF_CAP_SECONDS);
    self.tracked.retain(|_, pr| now.signed_duration_since(pr.last_confirmed_at) < cap);
  }

  /// 時刻 `now` で閾値以上滞留している PR を投影する。
  pub fn stale_prs(
    &self,
    server_id: &str,
    project: &str,
    goals: &[GoalEntry],
    threshold: MergeablePrStaleMinutes,
    now: DateTime<Utc>,
  ) -> Vec<StaleMergeablePr> {
    let required = chrono::Duration::minutes(i64::from(threshold.get()));
    let mut result: Vec<StaleMergeablePr> = self
      .tracked
      .values()
      .filter(|pr| now.signed_duration_since(pr.mergeable_since) >= required)
      .map(|pr| StaleMergeablePr {
        server_id:       server_id.to_owned(),
        project:         project.to_owned(),
        number:          pr.number,
        url:             pr.url.clone(),
        title:           pr.title.clone(),
        goal_id:         linked_goal_id(goals, pr.number),
        mergeable_since: pr.mergeable_since,
      })
      .collect();
    result.sort_by(|a, b| {
      a.mergeable_since
        .cmp(&b.mergeable_since)
        .then_with(|| a.project.cmp(&b.project))
        .then_with(|| a.number.cmp(&b.number))
    });
    result
  }
}

/// 対象 PR 番号に紐づく未完了ゴールの ID を決定的に選ぶ（複数一致時は `goal_id` 昇順の先頭）。
fn linked_goal_id(goals: &[GoalEntry], number: PullRequestNumber) -> Option<GoalId> {
  goals
    .iter()
    .filter(|goal| goal.status != GoalStatus::Completed && goal.pull_request_number == Some(number))
    .map(|goal| goal.goal_id.clone())
    .min()
}

/// `gh api graphql` の標準出力 JSON を 1 ページ分解析する。
pub fn parse_open_pr_page(stdout: &[u8]) -> Result<OpenPrPage, String> {
  let root: Value =
    serde_json::from_slice(stdout).map_err(|_| "GraphQL 応答 JSON を解釈できませんでした".to_owned())?;
  if root.get("errors").and_then(Value::as_array).is_some_and(|errors| !errors.is_empty()) {
    return Err("GraphQL 応答に errors が含まれています".to_owned());
  }
  let data = root.get("data").ok_or_else(|| "GraphQL 応答に data がありません".to_owned())?;
  let rate_limit = data.get("rateLimit").and_then(parse_rate_limit);
  let pull_requests = data
    .get("repository")
    .and_then(|repo| repo.get("pullRequests"))
    .ok_or_else(|| "GraphQL 応答に repository.pullRequests がありません".to_owned())?;
  let page_info = pull_requests.get("pageInfo");
  let has_next_page = page_info.and_then(|info| info.get("hasNextPage")).and_then(Value::as_bool).unwrap_or(false);
  let end_cursor = page_info
    .and_then(|info| info.get("endCursor"))
    .and_then(Value::as_str)
    .filter(|cursor| !cursor.is_empty())
    .map(str::to_owned);
  let nodes = pull_requests
    .get("nodes")
    .and_then(Value::as_array)
    .ok_or_else(|| "GraphQL 応答に pullRequests.nodes 配列がありません".to_owned())?;
  let mut prs = Vec::with_capacity(nodes.len());
  for node in nodes {
    let Some(number) = node.get("number").and_then(Value::as_i64).and_then(|n| PullRequestNumber::try_from(n).ok())
    else {
      continue;
    };
    let url = node.get("url").and_then(Value::as_str).unwrap_or_default().to_owned();
    let title = node.get("title").and_then(Value::as_str).unwrap_or_default().to_owned();
    let head_oid = node.get("headRefOid").and_then(Value::as_str).unwrap_or_default().to_owned();
    let mergeable = evaluate_node_mergeable(node, &head_oid);
    prs.push(OpenPullRequestCandidate { number, url, title, head_oid, mergeable });
  }
  Ok(OpenPrPage { prs, has_next_page, end_cursor, rate_limit })
}

fn parse_rate_limit(value: &Value) -> Option<GraphQlRateLimit> {
  let remaining = value.get("remaining").and_then(Value::as_u64)?;
  let cost = value.get("cost").and_then(Value::as_u64).unwrap_or(0);
  let reset_at = value
    .get("resetAt")
    .and_then(Value::as_str)
    .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
    .map(|dt| dt.with_timezone(&Utc));
  Some(GraphQlRateLimit { cost, remaining, reset_at })
}

/// 1 PR ノードについて全 7 条件をフェイルクローズで判定する。
fn evaluate_node_mergeable(node: &Value, head_oid: &str) -> bool {
  if node.get("state").and_then(Value::as_str) != Some("OPEN") {
    return false;
  }
  if node.get("isDraft").and_then(Value::as_bool) != Some(false) {
    return false;
  }
  if node.get("mergeable").and_then(Value::as_str) != Some("MERGEABLE") {
    return false;
  }
  if node.get("mergeStateStatus").and_then(Value::as_str) != Some("CLEAN") {
    return false;
  }
  if !all_review_threads_resolved(node.get("reviewThreads")) {
    return false;
  }
  if head_oid.is_empty() {
    return false;
  }
  let Some(last_commit) = node
    .get("commits")
    .and_then(|commits| commits.get("nodes"))
    .and_then(Value::as_array)
    .and_then(|nodes| nodes.last())
    .and_then(|entry| entry.get("commit"))
  else {
    return false;
  };
  if last_commit.get("oid").and_then(Value::as_str) != Some(head_oid) {
    return false;
  }
  last_commit.get("statusCheckRollup").and_then(|rollup| rollup.get("state")).and_then(Value::as_str) == Some("SUCCESS")
}

fn all_review_threads_resolved(review_threads: Option<&Value>) -> bool {
  let Some(review_threads) = review_threads else {
    return false;
  };
  let has_next_page = review_threads.get("pageInfo").and_then(|info| info.get("hasNextPage")).and_then(Value::as_bool);
  if has_next_page != Some(false) {
    return false;
  }
  let Some(nodes) = review_threads.get("nodes").and_then(Value::as_array) else {
    return false;
  };
  nodes.iter().all(|thread| thread.get("isResolved").and_then(Value::as_bool) == Some(true))
}

#[cfg(test)]
#[path = "mergeable_pr_tests.rs"]
mod tests;
