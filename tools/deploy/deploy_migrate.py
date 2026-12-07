"""いまの配置先（チェックアウト）から §4.1 の形へ1回だけ移す（docs/design/issue-302.md §10）。"""

import os
import shutil
import time
from types import SimpleNamespace

from deploy_engine import (
    DEFAULT_DEADLINE_SEC,
    JOBS_START_ORDER,
    JOBS_STOP_ORDER,
    Engine,
    NeedsHuman,
    make_release_links,
    utc_stamp,
    wait_until_pass,
)
from deploy_state import CONFIG_NAME, DB_NAMES, State, save_state


def control_backup(host, old_dir, now, extra_files=()):
    """手での反映と同じ控え（~/local/takt-dash-app-backup-<UTC>/）を作る（§10 の手順 1）。"""
    dest = "%s-backup-%s" % (old_dir.rstrip("/"), time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(now)))
    os.makedirs(dest)
    head = host.release_head(old_dir) or ""
    with open(os.path.join(dest, "HEAD.txt"), "w", encoding="utf-8") as f:
        f.write(head + "\n")
    copies = [(os.path.join(old_dir, CONFIG_NAME), CONFIG_NAME),
              (os.path.join(old_dir, "target", "debug", "takt-dash-backend"), "takt-dash-backend")]
    copies += [(p, os.path.basename(p)) for p in extra_files]
    for src, name in copies:
        if os.path.isfile(src):
            shutil.copy2(src, os.path.join(dest, name))
    next_dir = os.path.join(old_dir, "frontend", "web", ".next")
    if os.path.isdir(next_dir):
        shutil.copytree(next_dir, os.path.join(dest, "next"), symlinks=True)
    return dest


def migrate(layout, host, sha, old_dir=None, deadline_sec=DEFAULT_DEADLINE_SEC, interval_sec=30, extra_backup_files=(), log=print,
            jobs=None):
    """移行する。合格すれば状態ファイルを current = 40 桁の SHA で作り True を返す。落ちたら元へ戻して False を返す。"""
    old_dir = os.path.abspath(old_dir or layout.app_link)
    pre = old_dir + ".pre-302"
    if os.path.exists(layout.state_file):
        raise NeedsHuman("状態ファイル %s がすでにあります。移行は済んでいます" % layout.state_file)
    if os.path.islink(old_dir) or not os.path.isdir(old_dir):
        raise NeedsHuman("%s はいまの配置先（ディレクトリ）ではありません" % old_dir)
    if os.path.lexists(pre):
        raise NeedsHuman("%s がすでにあります" % pre)
    if old_dir != layout.app_link:
        raise NeedsHuman("移行元 %s は、付け替えるリンク %s と同じパスでなければなりません" % (old_dir, layout.app_link))

    backup = control_backup(host, old_dir, host.now(), extra_backup_files)
    log("控え: %s" % backup)

    host.init_repo()
    host.fetch()
    full = host.resolve_sha(sha)
    if not full:
        raise NeedsHuman("%s を main のコミットとして読めません" % sha)
    sha = full
    d = layout.release(sha)
    if not os.path.isdir(d):
        host.create_release(sha, d, old_dir)
        if not host.build_release(d):
            host.remove_release(d)
            raise NeedsHuman("移行する版 %s の build に落ちました。本番には触っていません" % sha)
    os.makedirs(layout.shared, exist_ok=True)
    os.makedirs(layout.state_dir, exist_ok=True)

    moves = [(os.path.join(old_dir, "data"), layout.shared_data),
             (os.path.join(old_dir, CONFIG_NAME), layout.shared_config)]
    plan = SimpleNamespace(sha=sha, release=d, old_dir=old_dir, pre=pre, moves=moves, started=False,
                           backup=os.path.join(layout.backups_dir, "%s-migrate" % utc_stamp(host.now())),
                           deadline_sec=deadline_sec, interval_sec=interval_sec)
    try:
        for job in JOBS_STOP_ORDER:
            host.bootout(job)
        if switch_to_release(layout, host, plan, log):
            # 状態ファイルを書けたときだけ、移行を確定する。
            save_state(layout.state_file, State(phase="Idle", current=sha, verified=[sha], jobs=jobs or {}))
            log("移行しました: %s（前の配置先は %s）" % (sha, pre))
            return True
    except Exception as e:
        log("移行の途中で失敗しました（%r）。元の配置先へ戻します" % (e,))
    if os.path.exists(layout.state_file):
        os.remove(layout.state_file)
    undo(layout, host, plan, log)
    return False


def switch_to_release(layout, host, plan, log):
    """data と設定を shared へ移し、版のディレクトリの確かめを通ったらリンクへ替えて起こし、確かめる。"""
    for src, dst in plan.moves:
        os.rename(src, dst)
    make_release_links(layout, plan.release)
    problems = Engine(layout, host, State(current=plan.sha)).release_dir_problems(plan.sha)
    problems += [n for n in DB_NAMES if not os.path.isfile(os.path.join(layout.shared_data, n))]
    if problems:
        log("版のディレクトリの確かめに落ちました: " + "；".join(problems))
        return False
    # 新しい版は起動で DB を進めるので、起こす前の DB を退避する（落ちたら undo が写し戻す）。
    Engine(layout, host, State(current=plan.sha)).backup_dbs(plan.backup)
    os.rename(plan.old_dir, plan.pre)
    os.symlink(plan.release, layout.app_link)
    plan.started = True
    if not (host.restart_backend() and host.restart_web()):
        return False
    return wait_until_pass(host, plan.sha, host.now() + plan.deadline_sec, plan.interval_sec)


def undo(layout, host, plan, log=print):
    """どこまで進んだかによらず、元の配置先へ戻して起こす。"""
    for job in JOBS_STOP_ORDER:
        host.bootout(job)
    if plan.started:
        engine = Engine(layout, host, State(current=plan.sha, cand=plan.sha, backup_dir=plan.backup), log=log)
        engine.move_failed_dbs()
        engine.restore_dbs()
    if os.path.islink(layout.app_link):
        os.remove(layout.app_link)
    if os.path.isdir(plan.pre) and not os.path.exists(plan.old_dir):
        os.rename(plan.pre, plan.old_dir)
    for src, dst in plan.moves:
        if os.path.lexists(dst) and not os.path.lexists(src):
            os.rename(dst, src)
    for job in JOBS_START_ORDER:
        (host.restart_backend if job == "backend" else host.restart_web)()
