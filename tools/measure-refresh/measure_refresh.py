#!/usr/bin/env python3
"""#40 PR 1b の負荷の合格線（#130）を測る道具。

設計: docs/design/issue-40.md の「負荷の合格線」。

使い方:
    python3 tools/measure-refresh/measure_refresh.py run --dry-run
    python3 tools/measure-refresh/measure_refresh.py run --out target/measure-refresh/raw.jsonl
    python3 tools/measure-refresh/measure_refresh.py report --raw target/measure-refresh/raw.jsonl

run は区間 1（要求なし）→ 2（1 秒の要求 1 本）→ 3（1 秒の要求 3 本）を交互に回し、
回ごと・区間ごとの生の記録を JSONL に書く。本番の設定とログは読むだけで変えない。
backend への要求は読みだけ（/api/state・/api/tasks・/api/runs）。

report は生の記録と backend のログの周期の行から L1〜L5 を出す。設計が数で決めて
いないところは、次のように決めた（PR の本文の対応表にも書く）:
  - 区間の窓は [区間の始め, 区間の始め + 区間の長さ)。分母の秒数は区間の長さ（本番は 600）。
  - 周期が区間に入るのは、周期の開始（行の時刻 − cycle_ms）が窓の中にあるとき。
  - 分位は下から floor(p·n)+1 本目（n 本を小さい順に並べた添字 floor(p·n)）。60 本の p95 は
    上から 3 本目、3 本の p50 は真ん中。L1 の p50・p95 も同じ規則。
  - L2 の差は区間 2 の 1 秒あたりの呼び出し数を基にした比（|区間3 − 区間2| ÷ 区間2）。
  - L4 は 200 でない応答・curl の失敗が 1 本でもあればその URL を外れとする（落とさない）。
    本数が区間の長さ ÷ 10 秒に届かなければ外れ。読みは決まった時刻に別のスレッドで始める。
  - 要求の接続が区間の本数だけ無いか、区間の終わりまで続かなかった（curl の終了コードが 28 でない）回は外れ。
  - CPU の終わりは区間の終わりの時刻に読む。
"""
import argparse
import json
import os
import secrets
import shlex
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone
from fractions import Fraction
from urllib.parse import quote, urlparse

from refresh_judge import (
    L4_INTERVAL_SECONDS, P50, SEGMENT_SECONDS, SEGMENTS, STREAMS_PER_SEGMENT, MeasureError, fmt_frac, now_iso, quantile,
)
from refresh_report import cmd_report

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "project-status"))
import task_context  # noqa: E402

DEFAULT_DEPLOY_DIR = "/Users/j5ik2o/local/takt-dash-app"
DEFAULT_BASE_URL = "http://127.0.0.1:3000"
# backend/src/config.rs の DEFAULT_LISTEN と同じ。
DEFAULT_LISTEN = "127.0.0.1:50051"

ROUNDS = 2
SELECTION_READS = 3


# ---------------------------------------------------------------- 設定と対象の決め方


def load_config(path):
    with open(path) as f:
        return json.load(f)


def listen_port(config):
    return int(config.get("listen", DEFAULT_LISTEN).rsplit(":", 1)[1])


def mcp_ports(config):
    """プロジェクトが読む mcpServers の url のポート。headers は読まない。"""
    servers = config.get("mcpServers", {})
    used = {p.get("server") for p in config.get("projects", [])}
    ports = set()
    for name, server in servers.items():
        if name in used and server.get("url"):
            parsed = urlparse(server["url"])
            ports.add(parsed.port or (443 if parsed.scheme == "https" else 80))
    return sorted(ports)


def latest_task(entries):
    """tasks.yaml のエントリから run_slug がいちばん新しいもの（name, run_slug）を返す。

    run_slug は開始時刻（YYYYMMDD-HHMMSS）で始まるので、文字の順が新しさの順になる。
    """
    entries = [e for e in entries if e.get("name") and e.get("run_slug")]
    if not entries:
        return None
    best = max(entries, key=lambda e: e["run_slug"])
    return best["name"], best["run_slug"]


def candidates(config):
    """各プロジェクトの .takt/tasks.yaml（project-status の読み方と同じ）から L4 の候補を作る。"""
    found = []
    for project in config.get("projects", []):
        path = os.path.join(project.get("cwd", ""), ".takt", "tasks.yaml")
        try:
            latest = latest_task(task_context.parse_tasks_yaml(path))
        except task_context.ContextError:
            latest = None
        if latest:
            found.append({"project": project["name"], "task": latest[0], "run_slug": latest[1]})
    return found


def l4_urls(base_url, target, with_run_detail):
    slug = quote(target["run_slug"], safe="")
    urls = {
        "tasks": "%s/api/tasks/%s?task=%s" % (base_url, quote(target["project"], safe=""),
                                               quote(target["task"], safe="")),
        "run_updates": "%s/api/runs/%s/updates" % (base_url, slug),
    }
    if with_run_detail:
        urls["run_detail"] = "%s/api/runs/%s" % (base_url, slug)
    return urls


def state_url(base_url, screen):
    return "%s/api/state?refresh_ms=1000&screen=%s&attempt=1" % (base_url, screen)


def stream_command(base_url, screen, seconds):
    return ["curl", "-sN", "--max-time", str(seconds), "-o", "/dev/null", "-w", r"%{size_download}\n",
            state_url(base_url, screen)]


def read_command(url):
    return ["curl", "-s", "--max-time", "60", "-o", "/dev/null", "-w", r"%{http_code} %{time_total}\n", url]


def lsof_command(port):
    return ["lsof", "-nP", "-iTCP:%d" % port, "-sTCP:LISTEN", "-t"]


def ps_command(pid):
    return ["ps", "-o", "time=", "-p", str(pid)]


# ---------------------------------------------------------------- 実行


def run_out(argv, timeout=120):
    done = subprocess.run(argv, capture_output=True, text=True, timeout=timeout)
    return done.returncode, done.stdout


def find_pid(port):
    code, out = run_out(lsof_command(port))
    pids = sorted({int(x) for x in out.split()})
    if len(pids) != 1:
        raise MeasureError("ポート %d で待ち受けるプロセスが 1 つではありません: %s" % (port, pids))
    return pids[0]


def ps_time(pid):
    code, out = run_out(ps_command(pid))
    if code != 0 or not out.strip():
        raise MeasureError("ps -o time= -p %d が読めません（プロセスが終わった？）" % pid)
    return out.strip()


def read_once(url):
    at = now_iso()
    code, out = run_out(read_command(url))
    parts = out.split()
    http_code = int(parts[0]) if len(parts) == 2 and parts[0].isdigit() else None
    time_total = parts[1] if len(parts) == 2 else None
    return {"at": at, "exit": code, "code": http_code, "time_total": time_total}


def read_build_info(base_url):
    """要求なしの /api/state を 1 回だけ読み、最初の状態の buildInfo を返す。"""
    try:
        proc = subprocess.Popen(["curl", "-sN", "--max-time", "10", base_url + "/api/state"],
                                stdout=subprocess.PIPE, text=True)
        info = None
        for line in proc.stdout:
            if line.startswith("data: "):
                info = json.loads(line[len("data: "):]).get("buildInfo")
                break
        proc.kill()
        proc.wait()
        return info
    except (OSError, ValueError):
        return None


def choose_target(args, config, log):
    if args.project and args.task and args.run_slug:
        return {"project": args.project, "task": args.task, "run_slug": args.run_slug}, []
    found = candidates(config)
    if args.project:
        found = [c for c in found if c["project"] == args.project]
    if not found:
        raise MeasureError("L4 で読むタスクを tasks.yaml から決められません。--project・--task・--run-slug で渡してください")
    selection = []
    for c in found:
        url = l4_urls(args.base_url, c, False)["tasks"]
        reads = [read_once(url) for _ in range(SELECTION_READS)]
        ok = all(r["code"] == 200 and r["exit"] == 0 for r in reads)
        p50 = quantile([Fraction(r["time_total"]) for r in reads], P50) if ok else None
        selection.append({**c, "reads": reads, "p50": None if p50 is None else str(p50)})
        log("選び: %s タスク %s の p50 %s" % (c["project"], c["task"], "—" if p50 is None else fmt_frac(p50, 3)))
    usable = [s for s in selection if s["p50"] is not None]
    if not usable:
        raise MeasureError("どのプロジェクトの /api/tasks も 200 で読めません")
    best = max(usable, key=lambda s: Fraction(s["p50"]))
    target = {"project": best["project"], "task": args.task or best["task"], "run_slug": args.run_slug or best["run_slug"]}
    return target, selection


def preflight(urls):
    for key, url in urls.items():
        r = read_once(url)
        if r["code"] != 200 or r["exit"] != 0:
            raise MeasureError("%s（%s）が 200 で読めません: %s" % (key, url, r))


def sleep_until(deadline):
    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            return
        time.sleep(min(left, 1.0))


def stamp_end(proc, ends, index):
    """curl が終わるのを待ち、終わった時刻を ends[index] に置く。"""
    proc.wait()
    ends[index] = now_iso()


def run_segment(args, pids, urls, round_no, segment):
    """1 区間を回す。L4 の読みは決まった時刻に別のスレッドで始め、前の読みの遅れで後ろへずらさない。

    CPU の終わりは区間の終わりの時刻に読み、終わった後の読みの待ちと後始末を L3 に入れない。
    """
    seconds = args.segment_seconds
    start = now_iso()
    t0 = time.monotonic()
    cpu = {name: {"start": ps_time(pid)} for name, pid in pids.items()}
    screens = [secrets.token_hex(16) for _ in range(STREAMS_PER_SEGMENT[segment])]
    streams = []
    ends = [None] * len(screens)
    watchers = []
    try:
        for index, screen in enumerate(screens):
            proc = subprocess.Popen(stream_command(args.base_url, screen, seconds),
                                    stdout=subprocess.PIPE, text=True)
            streams.append(proc)
            # 区間の途中で閉じた接続の時刻を残すので、区間の終わりを待たずに接続ごとに待つ。
            watcher = threading.Thread(target=stamp_end, args=(proc, ends, index), daemon=True)
            watcher.start()
            watchers.append(watcher)
        l4 = {key: [] for key in urls}
        readers = []
        for tick in range(seconds // args.l4_interval):
            sleep_until(t0 + tick * args.l4_interval)
            for key, url in urls.items():
                reader = threading.Thread(target=lambda k=key, u=url: l4[k].append(read_once(u)), daemon=True)
                reader.start()
                readers.append(reader)
        sleep_until(t0 + seconds)
        for name, pid in pids.items():
            cpu[name]["end"] = ps_time(pid)
        end = now_iso()
        for reader in readers:
            reader.join()
        stream_records = []
        for index, (screen, proc) in enumerate(zip(screens, streams)):
            out, _ = proc.communicate(timeout=60)
            watchers[index].join()
            text = out.strip()
            stream_records.append({"screen": screen, "end": ends[index], "exit": proc.returncode,
                                   "size_download": int(text) if text.isdigit() else None})
    finally:
        # 途中で止まっても（例外・Ctrl-C）、本番への 1 秒の要求の接続を残さない。
        for proc in streams:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
                proc.stdout.close()
    for samples in l4.values():
        samples.sort(key=lambda sample: sample["at"])
    return {"type": "segment", "round": round_no, "segment": segment, "start": start, "end": end,
            "seconds": seconds, "cpu": cpu, "l4": l4, "streams": stream_records}


def plan_lines(args, config_path, config, log_path):
    lines = ["# 実行の予定（--dry-run。何も実行しない）"]
    lines.append("設定（読むだけ）: %s" % config_path)
    lines.append("backend のログ（読むだけ）: %s" % log_path)
    ports = mcp_ports(config)
    mcp_port = args.mcp_port or (ports[0] if len(ports) == 1 else None)
    lines.append("PID: backend %s / takt-mcp %s" % (
        shlex.join(lsof_command(args.backend_port or listen_port(config))),
        shlex.join(lsof_command(mcp_port)) if mcp_port else "（--mcp-port が要る: %s）" % ports))
    if args.project and args.task and args.run_slug:
        target = {"project": args.project, "task": args.task, "run_slug": args.run_slug}
        lines.append("L4 の対象（引数）: %s" % target)
    else:
        lines.append("L4 の対象の選び（各 %d 回読み、p50 がいちばん遅いもの）:" % SELECTION_READS)
        found = candidates(config)
        for c in found:
            lines.append("  %s" % shlex.join(read_command(l4_urls(args.base_url, c, False)["tasks"])))
        target = found[0] if found else {"project": "<project>", "task": "<task>", "run_slug": "<run_slug>"}
        lines.append("  （以下は仮に %s を選んだときの形）" % target["project"])
    urls = l4_urls(args.base_url, target, args.with_run_detail)
    lines.append("区間の長さ %d 秒、%d 回、L4 は %d 秒ごと（区間あたり %d 本）" % (
        args.segment_seconds, args.rounds, args.l4_interval, args.segment_seconds // args.l4_interval))
    for r in range(1, args.rounds + 1):
        for s in SEGMENTS:
            lines.append("回 %d 区間 %d:" % (r, s))
            lines.append("  始めと終わり: ps -o time= -p <backend>、ps -o time= -p <takt-mcp>")
            for _ in range(STREAMS_PER_SEGMENT[s]):
                lines.append("  " + shlex.join(stream_command(args.base_url, "<32桁16進>", args.segment_seconds)))
            for url in urls.values():
                lines.append("  %d 秒ごと: %s" % (args.l4_interval, shlex.join(read_command(url))))
    lines.append("記録: %s" % args.out)
    return lines


def cmd_run(args):
    config_path = args.config or os.path.join(args.deploy_dir, "taktdash.config.json")
    log_path = args.log or os.path.join(args.deploy_dir, "data", "backend-launchd.err.log")
    config = load_config(config_path)
    if args.dry_run:
        print("\n".join(plan_lines(args, config_path, config, log_path)))
        return 0

    def log(message):
        print("[%s] %s" % (now_iso(), message), file=sys.stderr, flush=True)

    ports = mcp_ports(config)
    mcp_port = args.mcp_port or (ports[0] if len(ports) == 1 else None)
    if mcp_port is None:
        raise MeasureError("takt-mcp のポートが 1 つに決まりません: %s。--mcp-port で渡してください" % ports)
    backend_port = args.backend_port or listen_port(config)
    pids = {"backend": find_pid(backend_port), "takt_mcp": find_pid(mcp_port)}
    log("PID: %s" % pids)
    target, selection = choose_target(args, config, log)
    urls = l4_urls(args.base_url, target, args.with_run_detail)
    preflight(urls)
    log("L4 の対象: %s" % target)
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    meta = {
        "type": "meta", "started_at": now_iso(), "base_url": args.base_url, "config_path": config_path,
        "log_path": log_path, "ports": {"backend": backend_port, "takt_mcp": mcp_port}, "pids": pids,
        "target": target, "selection": selection, "urls": urls, "segment_seconds": args.segment_seconds,
        "rounds": args.rounds, "l4_interval": args.l4_interval, "build_info": read_build_info(args.base_url),
    }
    with open(args.out, "w") as f:
        f.write(json.dumps(meta, ensure_ascii=False) + "\n")
        f.flush()
        for r in range(1, args.rounds + 1):
            for s in SEGMENTS:
                log("回 %d 区間 %d を始めます（%d 秒）" % (r, s, args.segment_seconds))
                f.write(json.dumps(run_segment(args, pids, urls, r, s), ensure_ascii=False) + "\n")
                f.flush()
    log("記録: %s" % args.out)
    return 0


def parse_args(argv):
    parser = argparse.ArgumentParser(description="#40 PR 1b の負荷の合格線（#130）を測る")
    sub = parser.add_subparsers(dest="command", required=True)
    run = sub.add_parser("run", help="区間を回して生の記録を書く")
    run.add_argument("--deploy-dir", default=DEFAULT_DEPLOY_DIR)
    run.add_argument("--config", help="backend の設定（既定は <deploy-dir>/taktdash.config.json）")
    run.add_argument("--log", help="backend のログの周期の行の場所（既定は <deploy-dir>/data/backend-launchd.err.log）")
    run.add_argument("--base-url", default=DEFAULT_BASE_URL)
    run.add_argument("--mcp-port", type=int)
    run.add_argument("--backend-port", type=int)
    run.add_argument("--project")
    run.add_argument("--task")
    run.add_argument("--run-slug")
    run.add_argument("--with-run-detail", action="store_true", help="/api/runs/[slug] も L4 で読む（PR 2a の後）")
    run.add_argument("--segment-seconds", type=int, default=SEGMENT_SECONDS, help="区間の長さ（試しで短くする）")
    run.add_argument("--rounds", type=int, default=ROUNDS)
    run.add_argument("--l4-interval", type=int, default=L4_INTERVAL_SECONDS)
    run.add_argument("--out", default="target/measure-refresh/raw-%s.jsonl" % datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
    run.add_argument("--dry-run", action="store_true")
    report = sub.add_parser("report", help="生の記録とログから L1〜L5 を出す")
    report.add_argument("--raw", required=True)
    report.add_argument("--log", help="backend のログ（既定は記録の log_path）")
    report.add_argument("--json", help="計算の結果を JSON で書く場所")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        return cmd_run(args) if args.command == "run" else cmd_report(args)
    except (MeasureError, OSError, ValueError, KeyError) as error:
        # 読めない入力（ファイルが無い・JSON が壊れている・項目が無い）は 2。1 は不合格だけ。
        print("measure-refresh: %s: %s" % (type(error).__name__, error), file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
