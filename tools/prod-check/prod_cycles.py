"""prod-check の読み取りサイクルの検査（docs/design/issue-573.md、docs/design/issue-579.md）。"""

from datetime import timedelta

from prod_log import cycles_since_start, read_backend_log
from prod_result import FAIL, PASS, UNKNOWN, WARN, Result

# 読み取りサイクルの窓。直近 CYCLE_WINDOW サイクルと直近 CYCLE_WINDOW_SEC 秒の、サイクルの多いほう。
# 時間の下限は反映の後の確認（期限 + 最後の試行）より長く保つ（docs/design/issue-579.md §4・§7.2）。
CYCLE_WINDOW = 40
CYCLE_WINDOW_SEC = 3600


def cycle_window_start(since):
    """since のうち判定に使う窓の始まりの位置を返す（docs/design/issue-579.md §3.1 の 3）。

    数の下限と時間の下限の、前のほう（サイクルの多いほう）。時間の基準は時刻の読める最後の
    サイクルで、時刻の読めないサイクルは飛ばして窓に含める。時間の下限は、基準から 60 分の内の
    最も前のサイクルまで窓を広げるので、時計が戻っても 60 分の内のサイクルを切り落とさない。
    """
    by_count = max(0, len(since) - CYCLE_WINDOW)
    stamps = [(i, c["at"]) for i, c in enumerate(since) if c["at"] is not None]
    if not stamps:
        return 0
    cutoff = stamps[-1][1] - timedelta(seconds=CYCLE_WINDOW_SEC)
    first_in = next(i for i, at in stamps if at >= cutoff)
    by_time = max((i + 1 for i, _ in stamps if i < first_in), default=0)
    return min(by_count, by_time)


def window_minutes(window):
    stamps = [c["at"] for c in window if c["at"] is not None]
    if len(stamps) < 2:
        return ""
    return "（%d 分）" % ((stamps[-1] - stamps[0]).total_seconds() // 60)


def check_cycles(deploy_dir):
    name = "読み取りサイクル"
    log_text, _ = read_backend_log(deploy_dir)
    if log_text is None:
        return Result(name, UNKNOWN, "backend のログがありません"), None
    cycles = cycles_since_start(log_text)
    # 起動直後の高負荷で落ちたサイクルは、最初の成功より前のものだけ数えない（docs/design/issue-573.md）。
    # 一度も成功していなければ、ずっと落ちている backend を不合格と言えるよう、全件で判定する。
    first_ok = next((i for i, c in enumerate(cycles) if c["projects_failed"] == 0), 0)
    since = cycles[first_ok:]
    # 成功率は直近の窓で数え、窓より前に止んだ高負荷を覚え続けない（docs/design/issue-579.md）。
    start = cycle_window_start(since)
    window = since[start:]
    warmup = "起動直後の失敗 %d 件（最初の成功より前）は数えていません。" % first_ok if first_ok else ""
    if len(window) < 3:
        return Result(name, UNKNOWN, "%s判定するサイクルが %d 件しかありません" % (warmup, len(window))), cycles
    total = len(window)
    succeeded = sum(1 for c in window if c["projects_failed"] == 0)
    spawn_failed = sum(1 for c in since if c["projects_failed"] > 0 and c["tool_calls"] == 0)
    timeouts = sum(c["tool_timeouts"] or 0 for c in window)
    unmeasured = sum(1 for c in window if c["tool_calls"] is None)
    rate = succeeded * 100 // total
    scope = "最初の成功からの" if first_ok else "起動後の"
    cumulative_low = False
    if start == 0:
        detail = "%s%s %d サイクル中 %d 件が成功（%d%%）。起動・初期化の失敗 %d 件、道具の時間切れ %d 件" % (
            warmup, scope, total, succeeded, rate, spawn_failed, timeouts)
    else:
        since_ok = sum(1 for c in since if c["projects_failed"] == 0)
        since_rate = since_ok * 100 // len(since)
        cumulative_low = since_rate < 80
        detail = ("%s直近 %d サイクル%s中 %d 件が成功（%d%%）。%s累計は %d サイクル中 %d 件（%d%%）。"
                  "起動・初期化の失敗 %d 件（最初の成功から）、道具の時間切れ %d 件") % (
            warmup, total, window_minutes(window), succeeded, rate,
            scope, len(since), since_ok, since_rate, spawn_failed, timeouts)
    if unmeasured:
        detail += "。道具の内訳が無いサイクル %d 件を含みます" % unmeasured
    if spawn_failed > 0:
        return Result(name, FAIL, detail + "。起動・初期化の失敗が残っています"), cycles
    if rate < 80:
        return Result(name, FAIL, detail), cycles
    if cumulative_low:
        return Result(name, WARN, detail + "。累計は 80% を割っています。窓より前の失敗を含みます"), cycles
    return Result(name, PASS, detail), cycles
