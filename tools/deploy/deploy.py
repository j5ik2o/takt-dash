#!/usr/bin/env python3
"""taktDash の本番へ、CI が緑の main の版だけを反映し、後の確認に落ちたら前の版へ戻す。

設計: docs/design/issue-302.md

使い方（共通の引数は、サブコマンドより前に書く）:
    python3 tools/deploy/deploy.py --base-url http://127.0.0.1:3000 \\
        --base-url http://<LAN の IP>:3000 --base-url http://<VPN の IP>:3000 run
    python3 tools/deploy/deploy.py status
    python3 tools/deploy/deploy.py --base-url ... resolve      # Halted を確かめてから Idle に戻す
    python3 tools/deploy/deploy.py unreject <SHA>              # 戻した版をもう一度候補にする
    python3 tools/deploy/deploy.py --base-url ... migrate --sha <SHA>   # §10 の移行（1回だけ）

終了コード: 0 = 反映した、または反映する版が無い。1 = 後の確認に落ちて前の版へ戻した。
2 = 反映をやめた（前の確認・build・権威の記録の形式・付け替えの前の失敗）。本番の稼働状態は経路による
    （付け替えの前の失敗で起こし直した経路なら前の版で動く、前の確認の失敗ならジョブに触れていない）。
    どの経路かは報告に残る。いまジョブが動いているかは、launchctl print gui/<uid>/<ラベル> に
    pid = の行があるかで別途確かめる（status は段と版だけを出し、ジョブは見ない）。
3 = 人が要る（Halted、手で直した本番、途中で止まった、別の反映が動いている）。
"""

import argparse
import os
import shlex
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from deploy_engine import DEFAULT_DEADLINE_SEC, Engine, NeedsHuman, wait_until_pass  # noqa: E402
from deploy_host import DEFAULT_LABELS, RealHost, default_plists  # noqa: E402
from deploy_migrate import migrate  # noqa: E402
from deploy_state import Layout, Lock, LockBusy, load_state, save_state  # noqa: E402

EXIT = {"done": 0, "idle": 0, "rolled_back": 1, "aborted": 2, "halted": 3}
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def parse_args(argv):
    p = argparse.ArgumentParser(description="taktDash の本番の反映と戻し（docs/design/issue-302.md）")
    p.add_argument("--root", default=os.path.expanduser("~/local/takt-dash-releases"))
    p.add_argument("--app-link", default=os.path.expanduser("~/local/takt-dash-app"))
    p.add_argument("--origin", default="git@github.com:j5ik2o/takt-dash.git")
    p.add_argument("--base-url", action="append", default=[],
                   help="prod-check の接続先。127.0.0.1・LAN の IP・VPN の IP の3つを渡す（§5.1）")
    p.add_argument("--deadline", type=int, default=DEFAULT_DEADLINE_SEC, help="後の確認と戻したあとの確認の期限（秒）")
    p.add_argument("--interval", type=int, default=30, help="後の確認を流し直す間隔（秒）")
    p.add_argument("--require-tip", action="store_true", help="main の先端が緑になるまで待つ")
    p.add_argument("--wrap", default="", help="重い build を包むコマンド（例: '/Users/j5ik2o/.local/bin/heavy-queue run --'）")
    p.add_argument("--prod-check", default=os.path.join(REPO_ROOT, "tools", "prod-check", "prod_check.py"))
    p.add_argument("--label-backend", default=DEFAULT_LABELS["backend"], help="backend の launchd のラベル")
    p.add_argument("--label-web", default=DEFAULT_LABELS["web"], help="Web の launchd のラベル")
    p.add_argument("--plist-dir", default=os.path.expanduser("~/Library/LaunchAgents"),
                   help="plist の置き場。plist の名前は <ラベル>.plist")
    sub = p.add_subparsers(dest="command", required=True)
    sub.add_parser("run")
    sub.add_parser("status")
    sub.add_parser("resolve")
    unreject = sub.add_parser("unreject")
    unreject.add_argument("sha")
    mig = sub.add_parser("migrate")
    mig.add_argument("--sha", required=True)
    return p.parse_args(argv)


def make_host(args, layout, log):
    labels = {"backend": args.label_backend, "web": args.label_web}
    return RealHost(layout, origin_url=args.origin, labels=labels, plists=default_plists(labels, os.path.abspath(os.path.expanduser(args.plist_dir))),
                    prod_check_cmd=[sys.executable, args.prod_check], base_urls=args.base_url,
                    wrap=shlex.split(args.wrap), log=log)


class Report:
    def __init__(self, layout):
        self.layout = layout
        self.lines = []

    def __call__(self, line):
        stamped = "%s %s" % (time.strftime("%Y-%m-%dT%H:%M:%S%z"), line)
        print(stamped, flush=True)
        self.lines.append(stamped)

    def write(self):
        if not self.lines:
            return
        os.makedirs(self.layout.reports_dir, exist_ok=True)
        path = os.path.join(self.layout.reports_dir, time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()) + ".md")
        with open(path, "a", encoding="utf-8") as f:
            f.write("".join("- %s\n" % line for line in self.lines))
        print("報告: %s" % path)


def command(args, layout, host, report):
    """ロックの中で1つのサブコマンドを流し、終了コードを返す。"""
    if args.command in ("run", "resolve", "migrate") and not args.base_url:
        report("--base-url を少なくとも1つ渡してください（127.0.0.1・LAN の IP・VPN の IP）")
        return 3
    jobs = {"labels": dict(host.labels), "plists": dict(host.plists)}
    if args.command == "migrate":
        return 0 if migrate(layout, host, args.sha, deadline_sec=args.deadline, interval_sec=args.interval,
                            extra_backup_files=list(host.plists.values()), log=report, jobs=jobs) else 3
    state = load_state(layout.state_file)
    if args.command in ("run", "resolve"):
        if state.jobs and state.jobs != jobs:
            # 別のジョブ（staging と本番など）へ取り違えて再開すると、違うジョブを止めて違う DB を退避する。
            report("状態ファイルのジョブ %s と、引数のジョブ %s が違います。ラベルと plist の置き場を合わせてください"
                   % (state.jobs.get("labels"), jobs["labels"]))
            return 3
        missing = [p for p in jobs["plists"].values() if not os.path.isfile(p)]
        if missing:
            report("plist がありません: %s" % "、".join(missing))
            return 3
        if not state.jobs:
            state.jobs = jobs
            save_state(layout.state_file, state)
    if args.command == "status":
        print("段: %s、current: %s、previous: %s、候補: %s、戻した版: %s" % (
            state.phase, state.current, state.previous or "-", state.cand or "-", ", ".join(state.rejected) or "-"))
        return 0
    if args.command == "unreject":
        hits = [s for s in state.rejected if len(args.sha) >= 7 and s.startswith(args.sha)]
        if len(hits) != 1:
            report("戻した版の一覧に %s に当たる版が %d 件あります（1件だけ当たる SHA を渡してください）"
                   % (args.sha, len(hits)))
            return 3
        state.rejected = [s for s in state.rejected if s != hits[0]]
        save_state(layout.state_file, state)
        report("戻した版の一覧から外しました: %s" % hits[0])
        return 0
    if args.command == "resolve":
        if state.phase != "Halted":
            report("段が Halted ではありません（%s）" % state.phase)
            return 3
        if not wait_until_pass(host, state.current, host.now() + args.deadline, args.interval):
            report("いまの版 %s は、まだ prod-check に合格しません" % state.current)
            return 3
        state.phase = "Idle"
        save_state(layout.state_file, state)
        report("Halted を解き、Idle に戻しました")
        return 0
    engine = Engine(layout, host, state, deadline_sec=args.deadline, interval_sec=args.interval,
                    require_tip=args.require_tip, log=report)
    return EXIT[engine.run()]


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    layout = Layout(args.root, args.app_link)
    report = Report(layout)
    host = make_host(args, layout, report)
    if args.command == "status":
        return command(args, layout, host, report)
    lock = Lock(layout.lock_file)
    try:
        lock.acquire()
        return command(args, layout, host, report)
    except LockBusy as e:
        report(str(e))
        return 3
    except NeedsHuman as e:
        report("人へ渡します: %s" % e)
        return 3
    except Exception as e:  # noqa: BLE001  終了コード 1（戻した）と取り違えないよう 3 にする
        report("予期しない失敗で止まりました。段はそのままです: %r" % (e,))
        return 3
    finally:
        lock.release()
        report.write()


if __name__ == "__main__":
    sys.exit(main())
