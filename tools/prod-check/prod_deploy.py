"""反映のスクリプト（tools/deploy）と組むときの検査（docs/design/issue-302.md §5.3）。"""

import json
import subprocess

from prod_result import FAIL, PASS, UNKNOWN, Result


def check_expected_deployed(deploy_dir, expect):
    """--expect-commit のとき「main の展開」の代わりに流す。git fetch は流さない（反映のスクリプトの前後の確認）。"""
    name = "期待した版の展開"
    try:
        r = subprocess.run(["git", "-C", deploy_dir, "rev-parse", "HEAD"],
                           capture_output=True, text=True, timeout=60)
    except Exception as e:
        return Result(name, UNKNOWN, "git で確認できません: %s" % e), ""
    head = r.stdout.strip()
    if r.returncode != 0 or not head:
        return Result(name, UNKNOWN, "展開先の HEAD を読めません: %s" % r.stderr.strip()[:200]), ""
    short = head[:7]
    if not (len(expect) >= 7 and head.startswith(expect)):
        return Result(name, FAIL, "展開先の HEAD %s は、期待した版 %s ではありません" % (head, expect)), short
    return Result(name, PASS, "展開先の HEAD は期待した版 %s です" % expect), short


def deploy_state_note(deploy_dir, state_path):
    """定期の検査で「main の展開」が不合格のとき、反映のスクリプトの状態から出ていない理由を添える（§5.3）。"""
    try:
        with open(state_path, encoding="utf-8") as f:
            state = json.load(f)
    except (OSError, ValueError) as e:
        return "反映の状態を読めません: %s" % e
    rejected = set(state.get("rejected") or [])
    try:
        r = subprocess.run(["git", "-C", deploy_dir, "rev-list", "--first-parent", "HEAD..origin/main"],
                           capture_output=True, text=True, timeout=60)
        pending = r.stdout.split() if r.returncode == 0 else []
    except Exception:
        pending = []
    back = [sha[:7] for sha in pending if sha in rejected]
    note = "反映の段は %s、current は %s。" % (state.get("phase", "不明"), (state.get("current") or "不明")[:7])
    if back:
        note += "出ていない main のコミットのうち、戻した版は %s。" % "、".join(back)
    others = len(pending) - len(back)
    if others > 0:
        note += ("ほかの %d 件は、CI が赤いか、CI 中か、まだ反映していない版です"
                 "（prod-check は GitHub を読まないので、この3つは分けません）。" % others)
    return note
