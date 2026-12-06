"""いまの配置先（チェックアウト）から §4.1 の形へ1回だけ移す（docs/design/issue-302.md §10）。"""

import os
import shutil
import time

from deploy_engine import JOBS_START_ORDER, JOBS_STOP_ORDER, NeedsHuman, make_release_links, wait_until_pass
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


def migrate(layout, host, sha, old_dir=None, deadline_sec=300, interval_sec=30, extra_backup_files=(), log=print):
    """移行する。合格すれば状態ファイルを current = sha で作り True を返す。落ちたら元へ戻して False を返す。"""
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
    d = layout.release(sha)
    if not os.path.isdir(d):
        host.create_release(sha, d, old_dir)
        if not host.build_release(d):
            host.remove_release(d)
            raise NeedsHuman("移行する版 %s の build に落ちました。本番には触っていません" % sha)
    os.makedirs(layout.shared, exist_ok=True)
    os.makedirs(layout.state_dir, exist_ok=True)

    for job in JOBS_STOP_ORDER:
        host.bootout(job)
    moves = [(os.path.join(old_dir, "data"), layout.shared_data),
             (os.path.join(old_dir, CONFIG_NAME), layout.shared_config)]
    for src, dst in moves:
        os.rename(src, dst)
    make_release_links(layout, d)
    os.rename(old_dir, pre)
    os.symlink(d, layout.app_link)

    ok = all(os.path.isfile(os.path.join(layout.shared_data, n)) for n in DB_NAMES)
    if ok:
        ok = host.restart_backend() and host.restart_web()
    if ok:
        ok = wait_until_pass(host, sha, host.now() + deadline_sec, interval_sec)
    if ok:
        save_state(layout.state_file, State(phase="Idle", current=sha, verified=[sha]))
        log("移行しました: %s（前の配置先は %s）" % (sha, pre))
        return True

    log("移行のあとの確認に落ちたので、元の配置先へ戻します")
    for job in JOBS_STOP_ORDER:
        host.bootout(job)
    os.remove(layout.app_link)
    os.rename(pre, old_dir)
    for src, dst in moves:
        os.rename(dst, src)
    for job in JOBS_START_ORDER:
        (host.restart_backend if job == "backend" else host.restart_web)()
    return False
