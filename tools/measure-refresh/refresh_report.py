"""#40 PR 1b の負荷の合格線（#130）の報告: 生の記録を読み、回ごと・区間ごとの分位と本数、合否を書く。"""
import json
import sys
from fractions import Fraction

from refresh_judge import (
    MeasureError, evaluate, fmt_frac, fmt_us, parse_cycles, to_us,
)


def load_raw(path):
    meta = None
    segments = {}
    with open(path) as f:
        for line in f:
            if not line.strip():
                continue
            record = json.loads(line)
            if record["type"] == "meta":
                meta = record
            elif record["type"] == "segment":
                segments[(record["round"], record["segment"])] = record
    if meta is None:
        raise MeasureError("%s に meta の行がありません" % path)
    return meta, segments


def render(meta, evaluation):
    out = []
    out.append("# #40 PR 1b の負荷の合格線（#130）")
    out.append("対象: backend PID %s、takt-mcp PID %s、L4 のプロジェクト %s・タスク %s・run %s" % (
        meta["pids"]["backend"], meta["pids"]["takt_mcp"], meta["target"]["project"],
        meta["target"]["task"], meta["target"]["run_slug"]))
    if meta.get("build_info"):
        out.append("buildInfo: %s" % json.dumps(meta["build_info"], ensure_ascii=False))
    for x in evaluation["rounds"]:
        out.append("")
        out.append("## 回 %d: %s" % (x["round"], "合格" if x["pass"] else "不合格"))
        if "L1" not in x:
            out.extend("- " + r for r in x["reasons"])
            out.extend(connection_lines(x["connections"]))
            continue
        for s, v in x["segments"].items():
            l4 = "、".join("%s n=%d p50=%s p95=%s 最大=%s" % (
                k, d["n"], fmt_frac(d["p50"], 3), fmt_frac(d["p95"], 3), fmt_frac(d["max"], 3))
                for k, d in v["l4"].items())
            out.append("- 区間 %d（%s から %d 秒、接続 %d）: 周期 %d 本、呼び出し %d、cycle_ms p50=%s p95=%s 最大=%s。L4: %s" % (
                s, v["start"], v["seconds"], v["streams"], v["cycles"], v["tool_calls"],
                v["cycle_ms_p50"], v["cycle_ms_p95"], v["cycle_ms_max"], l4 or "—"))
        l1 = x["L1"]
        out.append("- L1 %s: 周期 %d 本（間隔 %d 本）、間隔 p50 %s・p95 %s" % (
            mark(l1), l1["cycles"], l1["intervals"], fmt_us(l1["p50_us"]), fmt_us(l1["p95_us"])))
        l2 = x["L2"]
        out.append("- L2 %s: 1 秒あたりの呼び出し 区間 2 %s・区間 3 %s、差 %s、重なる周期 %d 本" % (
            mark(l2), fmt_frac(l2["calls_per_second_2"]), fmt_frac(l2["calls_per_second_3"]),
            "—" if l2["diff"] is None else fmt_frac(l2["diff"] * 100, 2) + "%", len(l2["overlaps"])))
        l3 = x["L3"]
        out.append("- L3 %s: %s" % (mark(l3), "、".join("%s %s 秒（1 コアの %s%%、線 %s%%）" % (
            k, fmt_frac(v["cpu_seconds"], 2), fmt_frac(v["share"] * 100, 2), fmt_frac(v["limit"] * 100, 0))
            for k, v in l3["processes"].items())))
        l4 = x["L4"]
        out.append("- L4 %s: %s" % (mark(l4), "、".join("%s p95 区間 1 %s 秒（%d 本）・区間 2 %s 秒（%d 本）、比 %s" % (
            k, fmt_frac(v["p95_1"], 3), v["n1"], fmt_frac(v["p95_2"], 3), v["n2"], fmt_frac(v["ratio"], 3))
            for k, v in l4["urls"].items()) or "—"))
        for s in (2, 3):
            out.append("- L5（記録だけ）区間 %d: %s" % (s, "、".join(
                "%s… %s B/s" % (v["screen"][:8], fmt_frac(v["bytes_per_second"], 1)) for v in x["L5"][s]) or "—"))
        out.extend("  - " + r for r in x["reasons"])
        out.extend(connection_lines(x["connections"]))
    out.append("")
    out.append("## 総合（どの回でも満たす）: %s" % ("合格" if evaluation["pass"] else "不合格"))
    out.extend("- " + r for r in evaluation["reasons"])
    return "\n".join(out) + "\n"


def connection_lines(connections):
    """要求の接続ごとの 1 行。screen は backend と web のログと突き合わせるので全部を出す。"""
    lines = []
    for segment, record in connections.items():
        for stream in record["streams"]:
            end = "—"
            if stream["end"] is not None:
                after = Fraction(to_us(stream["end"]) - to_us(record["start"]), 1_000_000)
                end = "%s（区間の始めから %s 秒）" % (stream["end"], fmt_frac(after, 3))
            size = "—" if stream["size_download"] is None else "%d B" % stream["size_download"]
            lines.append("- 接続（記録だけ）区間 %d %s: 終わり %s、curl の終了コード %s、%s" % (
                segment, stream["screen"], end, "—" if stream["exit"] is None else stream["exit"], size))
    return lines


def mark(result):
    return "合格" if result["pass"] else "不合格"


def to_jsonable(value):
    if isinstance(value, Fraction):
        return str(value) if value.denominator != 1 else value.numerator
    if isinstance(value, dict):
        return {str(k): to_jsonable(v) for k, v in value.items()}
    if isinstance(value, list):
        return [to_jsonable(v) for v in value]
    return value


def cmd_report(args):
    meta, segments = load_raw(args.raw)
    log_path = args.log or meta["log_path"]
    with open(log_path, errors="replace") as f:
        cycles = parse_cycles(f.read())
    evaluation = evaluate(meta, segments, cycles)
    sys.stdout.write(render(meta, evaluation))
    if args.json:
        with open(args.json, "w") as f:
            json.dump(to_jsonable(evaluation), f, ensure_ascii=False, indent=2)
    return 0 if evaluation["pass"] else 1
