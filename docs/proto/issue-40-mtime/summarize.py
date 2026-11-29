"""試作の測りのまとめ：raw-*.jsonl と backend のログから、区間ごとの L1・L3・1 周期の呼び出しを出す。"""
import json, re, sys, glob, os
from datetime import datetime, timezone
ANSI = re.compile(r"\x1b\[[0-9;]*m")
LINE = re.compile(r"^(\S+Z)\s+INFO\s+takt_dash_backend::poller:\s+定期読み取りの1サイクルを終えました。\s+(.*)$")
def us(iso): return int(datetime.fromisoformat(iso.replace("Z", "+00:00")).timestamp() * 1e6)
def q(v, p):
    v = sorted(v); return v[min(len(v) - 1, int(p * len(v)))] if v else None
def ps(t):
    t = t.strip(); parts = t.split(":"); s = 0.0
    for x in parts: s = s * 60 + float(x)
    return s
def field(rest, name):
    m = re.search(r"(?:^|\s)%s=\"?([^\s\"]+)\"?" % name, rest); return m.group(1) if m else None
def tool(rest, name, key):
    m = re.search(name + r"\(([^)]*)\)", rest)
    if not m: return 0
    m2 = re.search(key + r"=(\d+)", m.group(1)); return int(m2.group(1)) if m2 else 0
log, raws = sys.argv[1], sys.argv[2:]
cycles = []
for line in open(log, encoding="utf-8", errors="replace"):
    m = LINE.match(ANSI.sub("", line.rstrip("\n")))
    if not m: continue
    end = us(m.group(1)); rest = m.group(2); ms = int(field(rest, "cycle_ms"))
    cycles.append(dict(start=end - ms * 1000, end=end, ms=ms, calls=int(field(rest, "tool_calls")),
        mode=field(rest, "proto_mode"), full=int(field(rest, "full_projects") or 0), fast=int(field(rest, "fast_projects") or 0),
        up=int(field(rest, "upgraded_projects") or 0), skip=int(field(rest, "tasks_skipped") or 0),
        timeouts=int(field(rest, "tool_timeouts")), failed=int(field(rest, "projects_failed")),
        lt_calls=tool(rest, "takt_list_tasks", "calls"), lt_ms=tool(rest, "takt_list_tasks", "total_ms")))
rows = []
for raw in raws:
    name = os.path.basename(raw)[4:-6]
    for line in open(raw):
        d = json.loads(line)
        if d.get("type") != "segment": continue
        s0 = us(d["start"]); s1 = s0 + d["seconds"] * 1_000_000
        cs = [c for c in cycles if s0 <= c["start"] < s1]
        starts = [c["start"] for c in cs]; iv = [(b - a) / 1e6 for a, b in zip(starts, starts[1:])]
        cpu = {k: (ps(v["end"]) - ps(v["start"])) / d["seconds"] * 100 for k, v in d["cpu"].items()}
        modes = sorted({c["mode"] for c in cs})
        rows.append(dict(run=name, seg=d["segment"], cycles=len(cs), p50=q(iv, .5), p95=q(iv, .95), mx=max(iv) if iv else None,
            ms50=q([c["ms"] for c in cs], .5), calls50=q([c["calls"] for c in cs], .5), calls_sum=sum(c["calls"] for c in cs),
            lt_per_cycle=(sum(c["lt_calls"] for c in cs) / len(cs)) if cs else None,
            full=sum(c["full"] for c in cs), fast=sum(c["fast"] for c in cs), up=sum(c["up"] for c in cs), skip=sum(c["skip"] for c in cs),
            timeouts=sum(c["timeouts"] for c in cs), failed=sum(c["failed"] for c in cs), mcp=cpu["takt_mcp"], be=cpu["backend"], modes=",".join(m or "-" for m in modes)))
fmt = lambda x, n=2: "—" if x is None else ("%.*f" % (n, x))
print("| 回・読み方 | 区間 | 周期 | 間隔 p50 | 間隔 p95 | 間隔 最大 | cycle_ms p50 | 1 周期の呼び出し p50 | 1 周期の takt_list_tasks | 全部読み/速い段/上げた/省いた（プロジェクト・周期） | 時間切れ | 失敗 | takt-mcp CPU | backend CPU |")
print("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|")
for r in rows:
    print("| %s | %d | %d | %s | %s | %s | %s | %s | %s | %d/%d/%d/%d | %d | %d | %.1f%% | %.1f%% |" % (r["run"], r["seg"], r["cycles"], fmt(r["p50"]), fmt(r["p95"]), fmt(r["mx"], 1),
        r["ms50"], r["calls50"], fmt(r["lt_per_cycle"], 1), r["full"], r["fast"], r["up"], r["skip"], r["timeouts"], r["failed"], r["mcp"], r["be"]))
