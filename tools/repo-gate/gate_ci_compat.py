"""CI の互換性の関門（proto の破壊的変更の検査と、本番と同じ起動形の e2e）の配線を検査する。

この検査は PR 自身の木の ci.yml と repo-gate で流れる。配線を外す変更がこのファイルも同時に
書き換えれば通るので、止められるのはうっかり配線を外した変更だけである。意図して外す変更は
PR のレビューで止める（docs/design/issue-177.md の §3.4）。
"""
import re

from gate_ci import _allows_failure, _is_statically_false_if, _job_allows_failure_statically
from gate_common import GateError, read_json, read_workflow

CI_PATH = ".github/workflows/ci.yml"
PROTO_ENTRY = "check-proto-compatibility.sh"
BUF_ACTION = "bufbuild/buf-action@"
BUF_PACKAGE = "@bufbuild/buf"
# 比較元のコミットから取り出したスクリプトを実行する行。コメントや失敗を潰す形は受け付けない。
PROTO_RUN_LINE = re.compile(r"\s*bash\s+\S*" + re.escape(PROTO_ENTRY) + r'"?(\s[^|;&]*)?')
RESULT_EXPRESSION = r"\$\{\{\s*needs\.%s\.result\s*\}\}"


def _job(jobs, name):
    job = jobs.get(name)
    if not isinstance(job, dict):
        raise GateError(f"{CI_PATH} に {name} ジョブがありません")
    if _is_statically_false_if(job) or _job_allows_failure_statically(job):
        raise GateError(f"{CI_PATH} の {name} ジョブが常に飛ばされるか、失敗を許しています")
    steps = job.get("steps")
    if not isinstance(steps, list):
        raise GateError(f"{CI_PATH} の {name} ジョブに steps がありません")
    return job, [step if isinstance(step, dict) else {} for step in steps]


def _run_lines(step):
    run = step.get("run")
    return run.splitlines() if isinstance(run, str) else []


def _runs_command(step, command):
    return any(line.strip().split()[: len(command)] == command for line in _run_lines(step) if line.strip())


def _required(step, label):
    if _allows_failure(step):
        raise GateError(f"{label} に continue-on-error があり、失敗しても先へ進みます")
    if _is_statically_false_if(step):
        raise GateError(f"{label} の if が常に偽で、実行されません")


def _check_proto_step(steps):
    """done ジョブで、比較元から取り出した proto の検査が make done より前に必ず流れるかを検査する。"""
    make_done = [index for index, step in enumerate(steps) if _runs_command(step, ["make", "done"])]
    if not make_done:
        raise GateError(f"{CI_PATH} の done ジョブが make done を流していません")
    proto = [
        index
        for index, step in enumerate(steps)
        if any(PROTO_RUN_LINE.fullmatch(line) for line in _run_lines(step))
    ]
    if not proto:
        raise GateError(
            f"{CI_PATH} の done ジョブに、{PROTO_ENTRY} を実行する proto の互換性の検査の手順がありません"
        )
    proto_index = proto[0]
    step = steps[proto_index]
    _required(step, "proto の互換性の検査の手順")
    if "if" in step:
        raise GateError("proto の互換性の検査の手順に if があり、飛ばされることがあります")
    run = step.get("run")
    extracted = all(
        re.search(r"^\s*git cat-file blob \S+ >\s*\S*" + re.escape(name) + r'"?\s*$', run, re.MULTILINE)
        for name in ("buf.yaml", PROTO_ENTRY)
    )
    if not extracted or f":scripts/{PROTO_ENTRY}" not in run or ":buf.yaml" not in run:
        raise GateError(
            "proto の互換性の検査の手順が、方針（buf.yaml と "
            f"{PROTO_ENTRY}）を比較元のコミットから git cat-file blob で取り出していません"
        )
    if re.search(r"(^|\s)set\s+\+e\b", run, re.MULTILINE):
        raise GateError("proto の互換性の検査の手順が set +e で失敗を潰しています")
    if proto_index > make_done[0]:
        raise GateError("proto の互換性の検査の手順が make done より後にあります")
    return proto_index


def _check_buf_version(root, steps, proto_index):
    """done ジョブの buf-action の版が、ルートの package.json の @bufbuild/buf の版と同じかを検査する。"""
    actions = [
        (index, step)
        for index, step in enumerate(steps)
        if str(step.get("uses") or "").startswith(BUF_ACTION)
    ]
    if not actions or actions[0][0] > proto_index:
        raise GateError(f"{CI_PATH} の done ジョブが proto の互換性の検査より前に {BUF_ACTION} で buf を入れていません")
    _, action = actions[0]
    _required(action, "buf を入れる手順")
    ci_version = str((action.get("with") or {}).get("version") or "").strip()
    manifest = read_json(root / "package.json")
    local_version = str(((manifest.get("devDependencies") or {}).get(BUF_PACKAGE)) or "").strip()
    if not local_version:
        raise GateError(f"package.json の devDependencies に {BUF_PACKAGE} がありません")
    if ci_version != local_version:
        raise GateError(
            f"CI の buf の版（{ci_version!r}）と package.json の {BUF_PACKAGE} の版（{local_version!r}）が違います"
        )
    return ci_version


def _check_e2e_step(steps):
    runs = [step for step in steps if _runs_command(step, ["make", "e2e"])]
    if not runs:
        raise GateError(f"{CI_PATH} の e2e ジョブが make e2e を流していません")
    _required(runs[0], "e2e ジョブの make e2e")


def _check_required_ci(jobs):
    """required-ci が done と e2e を待ち、両方の結果が success であることを要求するかを検査する。"""
    job = jobs.get("required-ci")
    if not isinstance(job, dict):
        raise GateError(f"{CI_PATH} に required-ci ジョブがありません")
    needs = job.get("needs")
    needs = [needs] if isinstance(needs, str) else list(needs or [])
    missing = [name for name in ("done", "e2e") if name not in needs]
    if missing:
        raise GateError(f"required-ci の needs に {missing} がありません")
    # needs のジョブが失敗すると、always() の無いジョブは飛ばされ、飛ばされた必須検査は通ったとみなされる。
    if "always()" not in str(job.get("if") or ""):
        raise GateError("required-ci の if に always() がありません。done や e2e が失敗すると飛ばされます")
    for name in ("done", "e2e"):
        if not any(_requires_success(step, name) for step in job.get("steps") or [] if isinstance(step, dict)):
            raise GateError(f"required-ci が needs.{name}.result の success を要求していません")


def _requires_success(step, name):
    if _allows_failure(step) or _is_statically_false_if(step):
        return False
    run = step.get("run")
    if not isinstance(run, str):
        return False
    env = step.get("env") or {}
    variables = [key for key, value in env.items() if re.fullmatch(RESULT_EXPRESSION % name, str(value).strip())]
    return any(re.search(r'"\$\{?' + re.escape(key) + r'\}?"\s*!=\s*success\b', run) for key in variables)


def check_ci_compat(root):
    workflow = read_workflow(root / CI_PATH)
    jobs = workflow.get("jobs") if isinstance(workflow, dict) else None
    if not isinstance(jobs, dict):
        raise GateError(f"{CI_PATH} に jobs がありません")
    _, done_steps = _job(jobs, "done")
    proto_index = _check_proto_step(done_steps)
    buf_version = _check_buf_version(root, done_steps, proto_index)
    _, e2e_steps = _job(jobs, "e2e")
    _check_e2e_step(e2e_steps)
    _check_required_ci(jobs)
    return {"buf": buf_version, "required": ["done", "e2e"]}
