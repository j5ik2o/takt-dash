"""反映する版の絞り方（docs/design/issue-302.md §3）と、権威の記録の形式の比べ（§5.1）。"""

import re

SUCCESS, FAILURE, PENDING, UNKNOWN = "success", "failure", "pending", "unknown"
REQUIRED_JOB = "takt-dash required CI"

# 権威の記録の形式の版を書いた場所（§5.1）。
RECORD_VERSION_FILES = (
    ("backend/src/authority.rs", re.compile(r"^\s*const\s+RECORD_VERSION\s*:\s*\w+\s*=\s*(\d+)\s*;", re.M)),
    ("frontend/web/src/server/activity-authority.ts", re.compile(r"^\s*const\s+RECORD_VERSION\s*=\s*(\d+)\s*;", re.M)),
)


def judge_runs(sha, runs_payload, fetch_jobs):
    """§3.2 の判定。runs_payload は workflows/ci.yml/runs の応答、fetch_jobs(run_id, attempt) は jobs の応答を返す。

    応答の形が欠けているか型が違うときは UNKNOWN（判定できず）にする。正規の空の一覧は PENDING にする。
    """
    if not isinstance(runs_payload, dict) or not isinstance(runs_payload.get("workflow_runs"), list):
        return UNKNOWN
    runs = [r for r in runs_payload["workflow_runs"]
            if isinstance(r, dict)
            and r.get("event") == "push"
            and r.get("head_branch") == "main"
            and r.get("head_sha") == sha]
    if not runs:
        return PENDING
    if not all(_positive_int(r.get("id")) and _positive_int(r.get("run_attempt")) for r in runs):
        return UNKNOWN
    run = max(runs, key=lambda r: (r.get("run_number") or 0, r["id"]))
    jobs_payload = fetch_jobs(run["id"], run["run_attempt"])
    if not isinstance(jobs_payload, dict) or not isinstance(jobs_payload.get("jobs"), list):
        return UNKNOWN
    jobs = [j for j in jobs_payload["jobs"] if isinstance(j, dict) and j.get("name") == REQUIRED_JOB]
    if not jobs:
        return PENDING
    job = jobs[-1]
    if job.get("status") != "completed":
        return PENDING
    return SUCCESS if job.get("conclusion") == "success" else FAILURE


def _positive_int(value):
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def select_candidate(host, state, require_tip=False, limit=300):
    """§3.1 の候補。返り値は (SHA または None, 飛ばした SHA と理由の一覧, CI を判定できなかったか)。

    host.first_parent(limit) は origin/main の first-parent を新しい順に返す。
    ci_status が判定できなかった回は、その回の反映をやめる（None と真を返す）。
    """
    skipped = []
    commits = host.first_parent(limit)
    newer = []
    for sha in commits:
        if sha == state.current:
            break
        if host.is_ancestor(state.current, sha):
            newer.append(sha)
    if require_tip:
        newer = newer[:1]
    for sha in newer:
        if sha in state.rejected:
            skipped.append((sha, "戻した版"))
            continue
        status = host.ci_status(sha)
        if status == SUCCESS:
            return sha, skipped, False
        if status == UNKNOWN:
            skipped.append((sha, "CI を判定できない"))
            return None, skipped, True
        skipped.append((sha, "CI が赤" if status == FAILURE else "CI 中"))
    return None, skipped, False


_COMMENTS = re.compile(r"/\*.*?\*/|//[^\n]*", re.S)


def record_versions(host, sha):
    """版の2つの RECORD_VERSION を返す。コメントの中の宣言は数えず、宣言が1つに決まらなければ None を入れる。"""
    values = []
    for path, pattern in RECORD_VERSION_FILES:
        text = host.show_file(sha, path)
        found = pattern.findall(_COMMENTS.sub("", text)) if text else []
        values.append(int(found[0]) if len(found) == 1 else None)
    return tuple(values)


def record_versions_compatible(host, current, cand):
    """いまの版と候補の4つの値が、読み取れてすべて同じなら真（§5.1）。"""
    now = record_versions(host, current)
    new = record_versions(host, cand)
    values = now + new
    if any(v is None for v in values):
        return False, "権威の記録の形式の版を読み取れません（いま %s、候補 %s）" % (now, new)
    if len(set(values)) != 1:
        return False, "権威の記録の形式の版が違います（いま %s、候補 %s）" % (now, new)
    return True, ""
