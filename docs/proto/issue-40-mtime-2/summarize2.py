"""試作の測りのまとめ（2 回目）：raw-*.jsonl・backend のログ・試しのプロジェクトの書き込みの記録から、
区間ごとの L1・L3・1 周期の呼び出し・省き方の数・試しのプロジェクトの書き込みの数を出す。
使い方: summarize2.py <backend の周期の行のログ> <watch.jsonl> <raw...>"""
import json, re, sys, os
from datetime import datetime
ANSI = re.compile(r"\x1b\[[0-9;]*m")
LINE = re.compile(r"^(\S+Z)\s+INFO\s+takt_dash_backend::poller:\s+定期読み取りの1サイクルを終えました。\s+(.*)$")
def us(iso): return int(datetime.fromisoformat(iso.replace("Z", "+00:00")).timestamp() * 1e6)
def q(v, p):
    v = sorted(v); return v[min(len(v) - 1, int(p * len(v)))] if v else None
def ps(t):
    s = 0.0
    for x in t.strip().split(":"): s = s * 60 + float(x)
    return s
def field(rest, name):
    m = re.search(r"(?:^|\s)%s=\"?([^\s\",]+)\"?" % name, rest.split(" tools=")[0]); return m.group(1) if m else None
def tool(rest, name, key):
    m = re.search(name + r"\(([^)]*)\)", rest)
    if not m: return 0
    m2 = re.search(key + r"=(\d+)", m.group(1)); return int(m2.group(1)) if m2 else 0
log, watch, raws = sys.argv[1], sys.argv[2], sys.argv[3:]
cycles = []
for line in open(log, encoding="utf-8", errors="replace"):
    m = LINE.match(ANSI.sub("", line.rstrip("\n")))
    if not m: continue
    end = us(m.group(1)); rest = m.group(2); ms = int(field(rest, "cycle_ms"))
    g = lambda n: int(field(rest, n) or 0)
    cycles.append(dict(start=end - ms * 1000, ms=ms, calls=g("tool_calls"), full=g("full_projects"), fast=g("fast_projects"),
        up=g("upgraded_projects"), skip=g("tasks_skipped"), cskip=g("content_skipped"), gup=g("goals_upgraded"),
        forced=g("forced_tasks"), mism=g("local_mismatch"), timeouts=g("tool_timeouts"), failed=g("projects_failed"),
        lt=tool(rest, "takt_list_tasks", "calls"), wf=tool(rest, "takt_get_workflow", "calls"), gr=tool(rest, "takt_get_run", "calls")))
writes = [json.loads(l) for l in open(watch)] if os.path.exists(watch) else []
fmt = lambda x, n=2: "—" if x is None else ("%.*f" % (n, x))
print("| 回・読み方 | 区間 | 周期 | 間隔 p50 | 間隔 p95 | 間隔の最大 | 1 周期の呼び出し p50 | 1 周期の takt_list_tasks | 1 周期の takt_get_workflow | 全部読み/速い段/上げた（うち goal.json）| 省いた（うち中身で） | 読み直し | 不一致 | 時間切れ | 失敗 | 試しの tasks.yaml の書き込み（中身の変化） | 試しの goal.json の書き込み | takt-mcp CPU | backend CPU |")
print("|" + "---|" * 19)
for raw in raws:
    name = os.path.basename(raw)[4:-6]
    for line in open(raw):
        d = json.loads(line)
        if d.get("type") != "segment": continue
        s0 = us(d["start"]); s1 = s0 + d["seconds"] * 1_000_000
        cs = [c for c in cycles if s0 <= c["start"] < s1]
        st = [c["start"] for c in cs]; iv = [(b - a) / 1e6 for a, b in zip(st, st[1:])]
        cpu = {k: (ps(v["end"]) - ps(v["start"])) / d["seconds"] * 100 for k, v in d["cpu"].items()}
        ws = [w for w in writes if s0 / 1e6 <= w["t"] < s1 / 1e6]
        tw = [w for w in ws if w["file"] == "tasks.yaml"]; gw = [w for w in ws if w["file"] != "tasks.yaml"]
        S = lambda k: sum(c[k] for c in cs)
        n = len(cs) or 1
        print("| %s | %d | %d | %s | %s | %s | %s | %s | %s | %d/%d/%d（%d） | %d（%d） | %d | %d | %d | %d | %d（%d） | %d | %.1f%% | %.1f%% |" % (
            name, d["segment"], len(cs), fmt(q(iv, .5)), fmt(q(iv, .95)), fmt(max(iv) if iv else None, 1),
            q([c["calls"] for c in cs], .5), fmt(S("lt") / n, 1), fmt(S("wf") / n, 1), S("full"), S("fast"), S("up"), S("gup"),
            S("skip"), S("cskip"), S("forced"), S("mism"), S("timeouts"), S("failed"),
            len(tw), sum(1 for w in tw if w["content_changed"]), len(gw), cpu["takt_mcp"], cpu["backend"]))
