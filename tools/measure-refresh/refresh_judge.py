"""#40 PR 1b の負荷の合格線（#130）の計算: backend のログの周期の行の読みと L1〜L5 の判定。

設計: docs/design/issue-40.md の「負荷の合格線」。設計が数で決めていないところの決めは
measure_refresh.py の冒頭に書く。
"""
import re
from datetime import datetime, timedelta, timezone
from fractions import Fraction

SEGMENT_SECONDS = 600
SEGMENTS = (1, 2, 3)
STREAMS_PER_SEGMENT = {1: 0, 2: 1, 3: 3}
L4_INTERVAL_SECONDS = 10
# 要求の接続を区間の終わりまで保てたときの curl の終了コード（--max-time に達した）。
STREAM_HELD_EXIT = 28

L1_P50_LIMIT_US = 1_500_000
L1_P95_LIMIT_US = 3_000_000
L1_MIN_CYCLES = 300
L2_LIMIT = Fraction(10, 100)
L3_LIMITS = {"takt_mcp": Fraction(50, 100), "backend": Fraction(10, 100)}
L4_LIMIT = Fraction(3, 2)
P50 = Fraction(50, 100)
P95 = Fraction(95, 100)

# L4 で読む URL。run_detail は PR 2a で入るので --with-run-detail のときだけ読む。
L4_REQUIRED = ("tasks", "run_updates")
L4_OPTIONAL = ("run_detail",)

EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
CYCLE_LINE_RE = re.compile(
    r"^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)\s+INFO\s+takt_dash_backend::poller:\s+"
    r"定期読み取りの1サイクルを終えました。\s+(.*)$"
)
CYCLE_MS_RE = re.compile(r"(?:^|\s)cycle_ms=(\d+)(?=\s|$)")
TOOL_CALLS_RE = re.compile(r"(?:^|\s)tool_calls=(\d+)(?=\s|$)")
TOOLS_RE = re.compile(r"(?:^|\s)tools=(.*)$")


class MeasureError(Exception):
    pass


# ---------------------------------------------------------------- 時刻と数


def to_us(iso):
    """UTC の ISO 時刻をエポックからのマイクロ秒（整数）にする。"""
    dt = datetime.fromisoformat(iso.replace("Z", "+00:00"))
    return (dt - EPOCH) // timedelta(microseconds=1)


def from_us(us):
    return (EPOCH + timedelta(microseconds=us)).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def now_iso():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def quantile(values, p):
    """下から floor(p·n)+1 本目。60 本の p95 は上から 3 本目。空なら None。"""
    ordered = sorted(values)
    if not ordered:
        return None
    return ordered[min(len(ordered) - 1, int(p * len(ordered)))]


def ps_seconds(text):
    """`ps -o time=` の [[dd-]hh:]mm:ss[.ss] を秒（Fraction）にする。"""
    text = text.strip()
    days = 0
    if "-" in text:
        day_text, text = text.split("-", 1)
        days = int(day_text)
    total = Fraction(0)
    for part in text.split(":"):
        total = total * 60 + Fraction(part)
    return total + days * 86400


def fmt_us(us):
    return "—" if us is None else "%.3f 秒" % (us / 1_000_000)


def fmt_frac(value, digits=4):
    return "—" if value is None else ("%." + str(digits) + "f") % float(value)


# ---------------------------------------------------------------- backend のログ


def parse_cycles(log_text):
    """backend のログから poller の周期の行（poller.rs の INFO）を読み、時刻の順に返す。

    poller_stop.rs の同じ文言の debug の行は cycle_ms を持たないので入れない。
    """
    cycles = []
    for raw in log_text.splitlines():
        line = ANSI.sub("", raw)
        m = CYCLE_LINE_RE.match(line)
        if not m:
            continue
        fields = m.group(2)
        cycle_ms = CYCLE_MS_RE.search(fields)
        tool_calls = TOOL_CALLS_RE.search(fields)
        if not cycle_ms or not tool_calls:
            continue
        end_us = to_us(m.group(1))
        tools = TOOLS_RE.search(fields)
        cycles.append({
            "end_us": end_us,
            "start_us": end_us - int(cycle_ms.group(1)) * 1000,
            "cycle_ms": int(cycle_ms.group(1)),
            "tool_calls": int(tool_calls.group(1)),
            "tools": tools.group(1) if tools else "",
        })
    cycles.sort(key=lambda c: c["end_us"])
    return cycles


# ---------------------------------------------------------------- 合格線の計算


def window(segment):
    start = to_us(segment["start"])
    return start, start + segment["seconds"] * 1_000_000


def cycles_in(cycles, segment):
    lo, hi = window(segment)
    return [c for c in cycles if lo <= c["start_us"] < hi]


def judge_l1(cycles, segment):
    inside = sorted(cycles_in(cycles, segment), key=lambda c: c["start_us"])
    starts = [c["start_us"] for c in inside]
    intervals = [b - a for a, b in zip(starts, starts[1:])]
    p50 = quantile(intervals, P50)
    p95 = quantile(intervals, P95)
    reasons = []
    if len(inside) < L1_MIN_CYCLES:
        reasons.append("周期が %d 本で %d 本に届かない" % (len(inside), L1_MIN_CYCLES))
    if not intervals:
        reasons.append("周期の間隔が無い")
    else:
        if p50 > L1_P50_LIMIT_US:
            reasons.append("p50 %s が 1.5 秒を超える" % fmt_us(p50))
        if p95 > L1_P95_LIMIT_US:
            reasons.append("p95 %s が 3 秒を超える" % fmt_us(p95))
    return {
        "cycles": len(inside),
        "intervals": len(intervals),
        "p50_us": p50,
        "p95_us": p95,
        "pass": not reasons,
        "reasons": reasons,
    }


def overlaps(cycles, chosen):
    """chosen の周期のうち、開始が直前の周期の行の時刻より後でないものを返す。"""
    index = {id(c): i for i, c in enumerate(cycles)}
    found = []
    for c in chosen:
        i = index[id(c)]
        if i > 0 and c["start_us"] <= cycles[i - 1]["end_us"]:
            found.append({"start": from_us(c["start_us"]), "previous_end": from_us(cycles[i - 1]["end_us"])})
    return found


def judge_l2(cycles, seg2, seg3):
    in2 = cycles_in(cycles, seg2)
    in3 = cycles_in(cycles, seg3)
    calls2 = sum(c["tool_calls"] for c in in2)
    calls3 = sum(c["tool_calls"] for c in in3)
    rate2 = Fraction(calls2, seg2["seconds"])
    rate3 = Fraction(calls3, seg3["seconds"])
    diff = abs(rate3 - rate2) / rate2 if rate2 else None
    found = overlaps(cycles, in2 + in3)
    reasons = []
    if diff is None:
        reasons.append("区間 2 の呼び出しが 0")
    elif diff > L2_LIMIT:
        reasons.append("差 %s%% が 10%% を超える" % fmt_frac(diff * 100, 2))
    if found:
        reasons.append("重なる周期が %d 本" % len(found))
    return {
        "calls_per_second_2": rate2,
        "calls_per_second_3": rate3,
        "diff": diff,
        "overlaps": found,
        "pass": not reasons,
        "reasons": reasons,
    }


def judge_l3(seg2):
    result = {"pass": True, "reasons": [], "processes": {}}
    for name, limit in L3_LIMITS.items():
        cpu = seg2["cpu"][name]
        used = ps_seconds(cpu["end"]) - ps_seconds(cpu["start"])
        share = used / seg2["seconds"]
        ok = share <= limit
        result["processes"][name] = {"cpu_seconds": used, "share": share, "limit": limit, "pass": ok}
        if not ok:
            result["pass"] = False
            result["reasons"].append("%s が 1 コアの %s%% で %s%% を超える" % (
                name, fmt_frac(share * 100, 2), fmt_frac(limit * 100, 0)))
    return result


def l4_p95(samples):
    times = [Fraction(s["time_total"]) for s in samples if s.get("time_total") is not None]
    bad = [s for s in samples if s.get("code") != 200 or s.get("exit") != 0]
    return quantile(times, P95), len(samples), len(bad)


def judge_l4(seg1, seg2):
    result = {"pass": True, "reasons": [], "urls": {}}
    keys = list(L4_REQUIRED) + [k for k in L4_OPTIONAL if k in seg1["l4"] or k in seg2["l4"]]
    for key in keys:
        if key not in seg1["l4"] or key not in seg2["l4"]:
            result["pass"] = False
            result["reasons"].append("%s を読んでいない" % key)
            continue
        p1, n1, bad1 = l4_p95(seg1["l4"][key])
        p2, n2, bad2 = l4_p95(seg2["l4"][key])
        reasons = []
        expected = [seg["seconds"] // L4_INTERVAL_SECONDS for seg in (seg1, seg2)]
        if n1 < expected[0] or n2 < expected[1]:
            reasons.append("%s の本数 %d・%d が %d 秒ごとの %d・%d 本に届かない" % (
                key, n1, n2, L4_INTERVAL_SECONDS, expected[0], expected[1]))
        if bad1 or bad2:
            reasons.append("%s で 200 でない応答か失敗が %d 本" % (key, bad1 + bad2))
        if p1 is None or p2 is None:
            ratio = None
            reasons.append("%s の応答時間が無い" % key)
        elif p1 == 0:
            ratio = None if p2 else Fraction(1)
            if p2:
                reasons.append("%s の区間 1 の p95 が 0" % key)
        else:
            ratio = p2 / p1
            if ratio > L4_LIMIT:
                reasons.append("%s の比 %s が 1.5 倍を超える" % (key, fmt_frac(ratio, 3)))
        result["urls"][key] = {"p95_1": p1, "p95_2": p2, "n1": n1, "n2": n2, "ratio": ratio, "pass": not reasons}
        if reasons:
            result["pass"] = False
            result["reasons"].extend(reasons)
    return result


def judge_load(segments):
    """要求の接続が区間ごとの本数だけあり、どれも区間の終わりまで保てたか（実験が成り立つか）。"""
    reasons = []
    for seg, record in segments.items():
        streams = record["streams"]
        if len(streams) != STREAMS_PER_SEGMENT[seg]:
            reasons.append("区間 %d の要求の接続が %d 本で %d 本でない" % (seg, len(streams), STREAMS_PER_SEGMENT[seg]))
        broken = [s for s in streams if s.get("exit") != STREAM_HELD_EXIT or s.get("size_download") is None]
        if broken:
            reasons.append("区間 %d の要求の接続 %d 本が区間の終わりまで続かなかった（curl の終了コード %s）" % (
                seg, len(broken), sorted({s.get("exit") for s in broken}, key=str)))
    return {"pass": not reasons, "reasons": reasons}


def judge_l5(segment):
    return [
        {"screen": s["screen"], "bytes_per_second": Fraction(s["size_download"], segment["seconds"])}
        for s in segment["streams"]
        if s.get("size_download") is not None
    ]


def connections(segment):
    """要求の接続ごとの生の記録（記録だけで、合否に入らない）。終わりの時刻の無い記録は end が None。"""
    return {
        "start": segment["start"],
        "streams": [{key: s.get(key) for key in ("screen", "end", "exit", "size_download")}
                    for s in segment["streams"]],
    }


def evaluate(meta, segments, cycles):
    """回ごとの L1〜L5 と、どの回でも満たすかの総合を返す。"""
    rounds = sorted({r for r, _ in segments})
    results = []
    for r in rounds:
        segs = {s: segments.get((r, s)) for s in SEGMENTS}
        missing = [s for s, v in segs.items() if v is None]
        if missing:
            results.append({
                "round": r,
                "pass": False,
                "reasons": ["区間 %s が無い" % missing],
                "connections": {s: connections(v) for s, v in segs.items() if v is not None},
            })
            continue
        judged = {
            "L1": judge_l1(cycles, segs[2]),
            "L2": judge_l2(cycles, segs[2], segs[3]),
            "L3": judge_l3(segs[2]),
            "L4": judge_l4(segs[1], segs[2]),
            "負荷": judge_load(segs),
        }
        reasons = ["%s: %s" % (k, why) for k, v in judged.items() for why in v["reasons"]]
        results.append({
            "round": r,
            "pass": not reasons,
            "reasons": reasons,
            **judged,
            "L5": {2: judge_l5(segs[2]), 3: judge_l5(segs[3])},
            "connections": {s: connections(v) for s, v in segs.items()},
            "segments": {s: segment_summary(cycles, v) for s, v in segs.items()},
        })
    overall = []
    complete = [x for x in results if "L1" in x]
    if len(complete) < 2:
        overall.append("区間 1→2→3 の揃った回が %d 回で 2 回に届かない" % len(complete))
    short = sorted({v["seconds"] for v in segments.values() if v["seconds"] < SEGMENT_SECONDS})
    if short:
        overall.append("区間の長さ %s 秒が設計の %d 秒より短い（試しの実行）" % (short, SEGMENT_SECONDS))
    failed = [x["round"] for x in results if not x["pass"]]
    if failed:
        overall.append("外れた回: %s" % failed)
    return {"rounds": results, "pass": not overall, "reasons": overall}


def segment_summary(cycles, segment):
    inside = cycles_in(cycles, segment)
    cycle_ms = [c["cycle_ms"] for c in inside]
    l4 = {}
    for key, samples in segment["l4"].items():
        times = [Fraction(s["time_total"]) for s in samples if s.get("time_total") is not None]
        l4[key] = {"n": len(samples), "p50": quantile(times, P50), "p95": quantile(times, P95),
                   "max": max(times) if times else None}
    return {
        "start": segment["start"],
        "seconds": segment["seconds"],
        "cycles": len(inside),
        "tool_calls": sum(c["tool_calls"] for c in inside),
        "cycle_ms_p50": quantile(cycle_ms, P50),
        "cycle_ms_p95": quantile(cycle_ms, P95),
        "cycle_ms_max": max(cycle_ms) if cycle_ms else None,
        "l4": l4,
        "streams": len(segment["streams"]),
    }
