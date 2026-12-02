use std::{os::unix::fs::PermissionsExt, time::Duration};

use chrono::{TimeZone, Utc};
use serde_json::json;

use super::*;
use crate::model::{ExecutionStatus, PreviewText};

fn pr_node(overrides: serde_json::Value) -> serde_json::Value {
  let mut base = json!({
    "number": 131,
    "url": "https://github.com/j5ik2o/takt-dash/pull/131",
    "title": "fix: sample PR",
    "state": "OPEN",
    "isDraft": false,
    "mergeable": "MERGEABLE",
    "mergeStateStatus": "CLEAN",
    "headRefOid": "05b8306",
    "reviewThreads": {
      "pageInfo": { "hasNextPage": false },
      "nodes": [{ "isResolved": true }]
    },
    "commits": {
      "nodes": [{
        "commit": {
          "oid": "05b8306",
          "statusCheckRollup": { "state": "SUCCESS" }
        }
      }]
    }
  });
  if let (Some(target), Some(patch)) = (base.as_object_mut(), overrides.as_object()) {
    for (k, v) in patch {
      target.insert(k.clone(), v.clone());
    }
  }
  base
}

fn page_json(nodes: Vec<serde_json::Value>) -> Vec<u8> {
  serde_json::to_vec(&json!({
    "data": {
      "rateLimit": { "cost": 15, "remaining": 4800, "resetAt": "2026-12-02T13:00:00Z" },
      "repository": {
        "pullRequests": {
          "pageInfo": { "hasNextPage": false, "endCursor": null },
          "nodes": nodes
        }
      }
    }
  }))
  .expect("JSON 生成に成功します")
}

#[test]
fn parses_clean_mergeable_pr_and_rate_limit() {
  let page = parse_open_pr_page(&page_json(vec![pr_node(json!({}))])).expect("解析に成功します");
  assert_eq!(page.prs.len(), 1);
  assert_eq!(page.prs[0].number.get(), 131);
  assert!(page.prs[0].mergeable);
  assert_eq!(page.prs[0].head_oid, "05b8306");
  let rl = page.rate_limit.expect("rateLimit があります");
  assert_eq!(rl.cost, 15);
  assert_eq!(rl.remaining, 4800);
}

#[test]
fn fails_closed_on_every_non_mergeable_condition() {
  let cases = [
    ("draft", pr_node(json!({ "isDraft": true }))),
    ("closed", pr_node(json!({ "state": "CLOSED" }))),
    ("merged", pr_node(json!({ "state": "MERGED" }))),
    ("conflicting", pr_node(json!({ "mergeable": "CONFLICTING" }))),
    ("unknown_mergeable", pr_node(json!({ "mergeable": "UNKNOWN" }))),
    ("behind", pr_node(json!({ "mergeStateStatus": "BEHIND" }))),
    ("blocked", pr_node(json!({ "mergeStateStatus": "BLOCKED" }))),
    ("dirty", pr_node(json!({ "mergeStateStatus": "DIRTY" }))),
    ("unstable", pr_node(json!({ "mergeStateStatus": "UNSTABLE" }))),
    (
      "unresolved_thread",
      pr_node(json!({
        "reviewThreads": { "pageInfo": { "hasNextPage": false }, "nodes": [{ "isResolved": false }] }
      })),
    ),
    (
      "truncated_threads",
      pr_node(json!({
        "reviewThreads": { "pageInfo": { "hasNextPage": true }, "nodes": [{ "isResolved": true }] }
      })),
    ),
    (
      "head_oid_mismatch",
      pr_node(json!({
        "headRefOid": "new_head",
        "commits": { "nodes": [{ "commit": { "oid": "old_head", "statusCheckRollup": { "state": "SUCCESS" } } }] }
      })),
    ),
    (
      "rollup_null",
      pr_node(json!({
        "commits": { "nodes": [{ "commit": { "oid": "05b8306", "statusCheckRollup": null } }] }
      })),
    ),
    (
      "rollup_pending",
      pr_node(json!({
        "commits": { "nodes": [{ "commit": { "oid": "05b8306", "statusCheckRollup": { "state": "PENDING" } } }] }
      })),
    ),
    (
      "rollup_failure",
      pr_node(json!({
        "commits": { "nodes": [{ "commit": { "oid": "05b8306", "statusCheckRollup": { "state": "FAILURE" } } }] }
      })),
    ),
    (
      "rollup_error",
      pr_node(json!({
        "commits": { "nodes": [{ "commit": { "oid": "05b8306", "statusCheckRollup": { "state": "ERROR" } } }] }
      })),
    ),
  ];
  for (label, node) in cases {
    let page = parse_open_pr_page(&page_json(vec![node])).expect("ページ自体は解析できます");
    assert!(!page.prs[0].mergeable, "ケース {label} はフェイルクローズで false になります");
  }
}

#[test]
fn rejects_graphql_errors_and_malformed_json() {
  assert!(parse_open_pr_page(b"not json").is_err());
  assert!(parse_open_pr_page(br#"{"errors":[{"message":"rate limit"}]}"#).is_err());
  assert!(parse_open_pr_page(br#"{"data":{}}"#).is_err());
}

#[test]
fn tracker_monotonicity_head_reset_threshold_and_eviction() {
  let mut state = ProjectMergeablePrState::default();
  let t0 = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
  let threshold = MergeablePrStaleMinutes::try_from(30).unwrap();
  let pr = OpenPullRequestCandidate {
    number:    PullRequestNumber::try_from(131).unwrap(),
    url:       "https://github.com/j5ik2o/takt-dash/pull/131".to_owned(),
    title:     "fix: sample".to_owned(),
    head_oid:  "aaa".to_owned(),
    mergeable: true,
  };
  let goals = vec![GoalEntry {
    goal_id:             GoalId::try_from("goal-1").unwrap(),
    status:              GoalStatus::AwaitingMerge,
    execution_status:    ExecutionStatus::Active,
    objective:           PreviewText::complete("obj"),
    integration_branch:  "main".to_owned(),
    pull_request_number: Some(pr.number),
    pull_request_url:    Some(pr.url.clone()),
    pull_request_state:  None,
    awaiting_merge_at:   None,
    paused_reason:       None,
  }];

  state.apply_probe_success(std::slice::from_ref(&pr), t0);
  // 同一 head_oid の再観測では mergeable_since が進まない
  state.apply_probe_success(std::slice::from_ref(&pr), t0 + chrono::Duration::minutes(10));
  assert!(state.stale_prs("srv", "proj", &goals, threshold, t0 + chrono::Duration::minutes(29)).is_empty());
  let stale = state.stale_prs("srv", "proj", &goals, threshold, t0 + chrono::Duration::minutes(30));
  assert_eq!(stale.len(), 1);
  assert_eq!(stale[0].mergeable_since, t0);
  assert_eq!(stale[0].goal_id.as_ref().map(GoalId::as_str), Some("goal-1"));

  // head_oid 変化で起点がリセットされる
  let updated = OpenPullRequestCandidate { head_oid: "bbb".to_owned(), ..pr.clone() };
  let t_push = t0 + chrono::Duration::minutes(35);
  state.apply_probe_success(&[updated], t_push);
  assert!(state.stale_prs("srv", "proj", &goals, threshold, t_push + chrono::Duration::minutes(10)).is_empty());

  // 連続失敗 1〜2 回は維持、3 回目で全破棄
  state.apply_probe_failure();
  state.apply_probe_failure();
  assert_eq!(state.tracked.len(), 1);
  state.apply_probe_failure();
  assert!(state.tracked.is_empty());
}

#[test]
fn tracker_evicts_on_non_mergeable_closed_and_backoff_expiry() {
  let mut state = ProjectMergeablePrState::default();
  let t0 = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
  let num = PullRequestNumber::try_from(42).unwrap();
  let pr = OpenPullRequestCandidate {
    number:    num,
    url:       "https://github.com/o/r/pull/42".to_owned(),
    title:     "t".to_owned(),
    head_oid:  "abc".to_owned(),
    mergeable: true,
  };
  state.apply_probe_success(std::slice::from_ref(&pr), t0);
  assert_eq!(state.tracked.len(), 1);

  // 非マージ可能で即削除
  let not_ready = OpenPullRequestCandidate { mergeable: false, ..pr.clone() };
  state.apply_probe_success(&[not_ready], t0 + chrono::Duration::minutes(1));
  assert!(state.tracked.is_empty());

  // 再出現しても新起点
  let t_re = t0 + chrono::Duration::minutes(5);
  state.apply_probe_success(std::slice::from_ref(&pr), t_re);
  assert_eq!(state.tracked[&num].mergeable_since, t_re);

  // バックオフ 15 分超過で破棄
  state.evict_expired_during_backoff(t_re + chrono::Duration::minutes(14));
  assert_eq!(state.tracked.len(), 1);
  state.evict_expired_during_backoff(t_re + chrono::Duration::minutes(15));
  assert!(state.tracked.is_empty());

  // evict_closed で即時削除
  state.apply_probe_success(&[pr], t_re);
  state.evict_closed(num);
  assert!(state.tracked.is_empty());
}

#[test]
fn dynamic_interval_and_rate_limit_backoff_bounds() {
  assert_eq!(effective_probe_interval(Duration::from_secs(30), 1), Duration::from_secs(120));
  assert_eq!(effective_probe_interval(Duration::from_secs(30), 5), Duration::from_secs(150));
  assert_eq!(effective_probe_interval(Duration::from_secs(30), 10), Duration::from_secs(300));
  assert_eq!(effective_probe_interval(Duration::from_secs(600), 1), Duration::from_secs(600));

  let now = Utc.with_ymd_and_hms(2026, 12, 2, 10, 0, 0).unwrap();
  assert_eq!(compute_backoff_until(&GraphQlRateLimit { cost: 15, remaining: 500, reset_at: None }, now), None);
  let far_reset = now + chrono::Duration::minutes(50);
  assert_eq!(
    compute_backoff_until(&GraphQlRateLimit { cost: 15, remaining: 499, reset_at: Some(far_reset) }, now),
    Some(now + chrono::Duration::minutes(15)),
  );
  let near_reset = now + chrono::Duration::minutes(5);
  assert_eq!(
    compute_backoff_until(&GraphQlRateLimit { cost: 15, remaining: 100, reset_at: Some(near_reset) }, now),
    Some(near_reset),
  );
}

#[tokio::test]
async fn probe_removes_gh_repo_env_and_enforces_project_budget() {
  let dir = tempfile::tempdir().expect("tempdir 作成");
  let script_path = dir.path().join("fake-gh");
  let env_dump = dir.path().join("gh-repo-seen.txt");
  let script = format!(
    "#!/bin/sh\nprintf '%s' \"${{GH_REPO:-UNSET}}\" > '{}'\ncat <<'EOF'\n{}\nEOF\n",
    env_dump.display(),
    String::from_utf8(page_json(vec![pr_node(json!({}))])).unwrap(),
  );
  std::fs::write(&script_path, script).unwrap();
  std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

  let result =
    probe_open_pull_requests_with_budget(&script_path, dir.path(), Duration::from_secs(5), Duration::from_secs(5))
      .await
      .expect("偽 gh の照会に成功します");
  assert_eq!(result.prs.len(), 1);
  assert_eq!(std::fs::read_to_string(&env_dump).unwrap(), "UNSET");

  // 予算超過テスト（ページ1は 120ms かかり hasNextPage:true、合計予算 150ms で 2
  // ページ目がタイムアウト）
  let slow_script = dir.path().join("slow-gh");
  let slow_body = serde_json::to_string(&json!({
    "data": {
      "rateLimit": { "cost": 15, "remaining": 4000, "resetAt": "2026-12-02T13:00:00Z" },
      "repository": {
        "pullRequests": {
          "pageInfo": { "hasNextPage": true, "endCursor": "c1" },
          "nodes": [pr_node(json!({}))]
        }
      }
    }
  }))
  .unwrap();
  std::fs::write(&slow_script, format!("#!/bin/sh\nsleep 0.12\nprintf '%s' '{slow_body}'\n")).unwrap();
  std::fs::set_permissions(&slow_script, std::fs::Permissions::from_mode(0o755)).unwrap();

  let err =
    probe_open_pull_requests_with_budget(&slow_script, dir.path(), Duration::from_secs(5), Duration::from_millis(180))
      .await
      .expect_err("合計予算超過で失敗します");
  assert!(err.reason.contains("タイムアウト") || err.reason.contains("予算"));
}
