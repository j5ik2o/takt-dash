""".github/workflows/ の CI が make done と aislop のゲートを呼び、ツールチェーンを用意するかを検査する。"""
import re

from gate_aislop import (
    AISLOP_CHECK_COMMAND,
    AISLOP_FAILURE_NOTE,
    AISLOP_TEST_COMMAND,
    invokes_aislop_check,
    invokes_aislop_test,
)
from gate_common import GateError, read_workflow


def _allows_failure(step):
    continue_on_error = step.get("continue-on-error", False)
    return continue_on_error is not False and (
        not isinstance(continue_on_error, str)
        or re.fullmatch(r"\s*\$\{\{\s*false\s*\}\}\s*", continue_on_error) is None
    )


def _job_allows_failure_statically(job):
    """ジョブの continue-on-error が静的に有効と確定するときだけ True を返す。

    ステップ用の _allows_failure は、実行時に決まる式も失敗許容とみなす。ジョブへ
    そのまま適用すると、動的な設定まで必須検査の呼出しから外れて従来の判定が
    変わるため、ジョブは静的に true と確定する値だけを対象にする。
    """
    value = job.get("continue-on-error", False)
    if value is True:
        return True
    if not isinstance(value, str):
        return False
    expr = value.strip()
    match = re.fullmatch(r"\$\{\{\s*(.*?)\s*\}\}", expr)
    if match:
        expr = match.group(1).strip()
    return expr.lower() in ("true", "'true'", '"true"')


def _is_statically_false_if(step):
    if "if" not in step:
        return False
    cond = step.get("if")
    if cond is False or cond is None or cond == 0:
        return True
    if not isinstance(cond, str):
        return False
    expr = cond.strip()
    match = re.fullmatch(r"\$\{\{\s*(.*?)\s*\}\}", expr)
    if match:
        expr = match.group(1).strip()
    return expr.lower() in ("false", "'false'", '"false"', "0", "''", '""', "null", "!true")


def _scan_workflow(workflow):
    ordered_runs = []
    has_stable = False
    has_nightly_rustfmt = False
    has_node = False
    # チェックアウト順の不変条件はジョブ単位で判定する。ファイル全体で 1 回だけ
    # 初期化すると、先のジョブの checkout が後続ジョブへ累積し、aislop を含む
    # ジョブ自身に checkout が無くても合格してしまう。
    aislop_misordered_jobs = []
    aislop_ordered_jobs = []
    aislop_test_misordered_jobs = []
    aislop_test_ordered_jobs = []
    for job_id, job in (workflow.get("jobs") or {}).items():
        # ジョブ全体が静的に偽なら実行されない。静的に失敗許容と確定するジョブも、
        # 必須検査が失敗してもワークフローを失敗させない。どちらも必須検査の
        # 呼出しには数えない。実行時に決まるジョブ設定と、未指定・明示的な false は
        # 従来どおり数える（ステップ側の _allows_failure の判定は変えない）。
        if (
            not isinstance(job, dict)
            or _is_statically_false_if(job)
            or _job_allows_failure_statically(job)
        ):
            continue
        checkout_seen = False
        job_calls_aislop = False
        job_aislop_ordered = False
        job_calls_aislop_test = False
        job_aislop_test_ordered = False
        for step in job.get("steps") or []:
            if not isinstance(step, dict) or _is_statically_false_if(step):
                continue
            uses = str(step.get("uses") or "")
            if uses.startswith("actions/checkout"):
                checkout_seen = True
            options = step.get("with") or {}
            if uses == "dtolnay/rust-toolchain@stable":
                has_stable = True
            if uses == "dtolnay/rust-toolchain@nightly":
                components = re.split(r"[\s,]+", str(options.get("components", "")))
                has_nightly_rustfmt |= "rustfmt" in components
            if uses.startswith("actions/setup-node@"):
                version = str(options.get("node-version", "")).strip()
                has_node |= re.fullmatch(r"[0-9.x]+", version) is not None
            run = step.get("run")
            if not isinstance(run, str) or _allows_failure(step):
                continue
            ordered_runs.append(run)
            if invokes_aislop_check(run):
                job_calls_aislop = True
                if checkout_seen:
                    job_aislop_ordered = True
                else:
                    aislop_misordered_jobs.append(job_id)
            if invokes_aislop_test(run):
                job_calls_aislop_test = True
                if checkout_seen:
                    job_aislop_test_ordered = True
                else:
                    aislop_test_misordered_jobs.append(job_id)
        if job_calls_aislop:
            aislop_ordered_jobs.append(job_aislop_ordered)
        if job_calls_aislop_test:
            aislop_test_ordered_jobs.append(job_aislop_test_ordered)
    return {
        "ordered_runs": ordered_runs,
        "has_stable": has_stable,
        "has_nightly_rustfmt": has_nightly_rustfmt,
        "has_node": has_node,
        "aislop_ordered_jobs": aislop_ordered_jobs,
        "aislop_misordered_jobs": aislop_misordered_jobs,
        "aislop_test_ordered_jobs": aislop_test_ordered_jobs,
        "aislop_test_misordered_jobs": aislop_test_misordered_jobs,
    }


def _workflow_problems(scan):
    problems = []
    if not scan["has_stable"]:
        problems.append("Rust の stable をセットアップしていません")
    if not scan["has_nightly_rustfmt"]:
        problems.append("Rust の nightly と rustfmt をセットアップしていません")
    if not scan["has_node"]:
        problems.append("Node をセットアップしていません")
    if not scan["aislop_ordered_jobs"]:
        problems.append(
            f"aislop のゲート（node {AISLOP_CHECK_COMMAND}）を呼んでいません"
            f"（{AISLOP_FAILURE_NOTE}）"
        )
    elif scan["aislop_misordered_jobs"]:
        problems.append("aislop のゲートをチェックアウトより前に呼んでいます")
    if not scan["aislop_test_ordered_jobs"]:
        problems.append(
            f"aislop の自己テスト（{AISLOP_TEST_COMMAND}）を呼んでいません"
            f"（{AISLOP_FAILURE_NOTE}）"
        )
    elif scan["aislop_test_misordered_jobs"]:
        problems.append("aislop の自己テストをチェックアウトより前に呼んでいます")
    return problems


def check_ci(root):
    workflows_dir = root / ".github/workflows"
    files = sorted(
        path
        for path in workflows_dir.glob("*")
        if path.suffix in (".yml", ".yaml") and path.is_file()
    )
    if not files:
        raise GateError(".github/workflows/ に CI の定義がありません")

    found = []
    for path in files:
        scan = _scan_workflow(read_workflow(path))
        make_done = [
            line
            for run in scan["ordered_runs"]
            for line in run.splitlines()
            if [token for token in line.strip().split() if token][:2] == ["make", "done"]
        ]
        if not make_done:
            continue
        found.append({"file": str(path.relative_to(root)), "problems": _workflow_problems(scan)})

    if not found:
        raise GateError(".github/workflows/ の CI が make done を呼んでいません")
    problems = [problem for item in found for problem in item["problems"]]
    if problems:
        raise GateError("; ".join(problems))
    return {"workflows": found}
