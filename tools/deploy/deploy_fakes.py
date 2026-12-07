"""試験と MBT のための差し替え（launchd・git・build・GitHub・prod-check）。本番では使わない。

ファイル（版のディレクトリ・リンク・SQLite）は一時ディレクトリの中の本物を使う。
"""

import os
import shutil
import sqlite3

from deploy_ci import FAILURE, PENDING, SUCCESS
from deploy_state import CONFIG_NAME, DB_NAMES, Layout, State, save_state


class Crash(BaseException):
    """手順の途中でプロセスが死んだこと（kill・再起動）を写す。

    except Exception では受けられないので、プロセスの中の手当ては走らない（docs/design/issue-583.md §3.3）。
    """


class HostFailure(Exception):
    """外のコマンドが失敗したことを写す。プロセスの中の手当て（except Exception）が受ける。"""


def sha_of(i):
    return ("%x" % (0xa + i)) * 40


def write_db(path, version):
    with sqlite3.connect(path) as db:
        db.execute("CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v INTEGER)")
        db.execute("INSERT OR REPLACE INTO meta (k, v) VALUES ('schema', ?)", (version,))
    db.close()


def read_db(path):
    if not os.path.exists(path):
        return None
    with sqlite3.connect(path) as db:
        row = db.execute("SELECT v FROM meta WHERE k = 'schema'").fetchone()
    db.close()
    return row[0] if row else None


class FakeHost:
    def __init__(self, layout, commits):
        self.layout = layout
        self.commits = list(commits)  # 古い順
        self.tip = len(self.commits) - 1  # main の先端の位置（MBT で push を写す）
        self.ci = {}
        self.healthy = {}
        self.env_ok = True
        self.versions = {}
        self.build_fail = set()
        self.bad_codesign = set()
        self.dirty = set()
        self.jobs = {"web": None, "backend": None}
        self.loaded = {"web": False, "backend": False}
        self.clock = 1_800_000_000.0
        self.calls = []
        self.crash_at = {}  # 名前 → 何回目の呼び出しで Crash を投げるか
        self.fail_at = {}  # 名前 → 何回目の呼び出しで HostFailure を投げるか
        self.e2e_ok = True  # 偽なら e2e ありの prod-check だけが 2（確認できず）を返す
        self.ci_unknown = False
        self.start_fail = set()  # 起動で落ちる版
        self.plists = {}
        self.labels = {"web": "fake.web", "backend": "fake.backend"}


    def _call(self, name):
        self.calls.append(name)
        for counts, error in ((self.crash_at, Crash), (self.fail_at, HostFailure)):
            left = counts.get(name)
            if left is None:
                continue
            if left <= 1:
                del counts[name]
                raise error(name)
            counts[name] = left - 1

    def rank(self, sha):
        return self.commits.index(sha)


    def init_repo(self):
        self._call("init_repo")

    def fetch(self):
        self._call("fetch")

    def first_parent(self, limit):
        return list(reversed(self.commits[:self.tip + 1]))[:limit]

    def resolve_sha(self, sha):
        found = [c for c in self.commits[:self.tip + 1] if c.startswith(sha)]
        return found[0] if len(found) == 1 else None

    def is_ancestor(self, a, b):
        return a in self.commits and b in self.commits and self.rank(a) <= self.rank(b)

    def show_file(self, sha, path):
        rs, ts = self.versions.get(sha, (1, 1))
        if path.endswith(".rs"):
            return None if rs is None else "const RECORD_VERSION: u8 = %d;\n" % rs
        return None if ts is None else "const RECORD_VERSION = %d;\n" % ts

    def ci_status(self, sha):
        if self.ci_unknown:
            return "unknown"
        return self.ci.get(sha, PENDING)


    def create_release(self, sha, d, seed):
        self._call("create_release")
        os.makedirs(d)
        with open(os.path.join(d, ".fake-head"), "w", encoding="utf-8") as f:
            f.write(sha)

    def build_release(self, d):
        self._call("build_release")
        sha = self.release_head(d)
        if sha in self.build_fail:
            return False
        next_dir = os.path.join(d, "frontend", "web", ".next")
        os.makedirs(next_dir, exist_ok=True)
        with open(os.path.join(next_dir, "BUILD_ID"), "w", encoding="utf-8") as f:
            f.write(sha)
        return True

    def remove_release(self, d):
        self._call("remove_release")
        if os.path.isdir(d):
            shutil.rmtree(d)

    def release_head(self, d):
        try:
            with open(os.path.join(d, ".fake-head"), encoding="utf-8") as f:
                return f.read().strip()
        except OSError:
            return None

    def worktree_clean(self, d):
        return self.release_head(d) not in self.dirty

    def codesign_ok(self, d):
        return self.release_head(d) not in self.bad_codesign


    def job_running(self, job):
        return self.jobs[job] is not None

    def bootout(self, job):
        self._call("bootout")
        self.jobs[job] = None
        self.loaded[job] = False

    def _start(self, job):
        version = self.layout.link_target_sha() or self.release_head(self.layout.app_link)
        if version in self.start_fail:
            self.jobs[job] = None
            return False
        self.jobs[job] = version
        self.loaded[job] = True
        if job == "backend" and version in self.commits:
            db = os.path.join(self.layout.shared_data, DB_NAMES[0])
            current = read_db(db)
            if current is None or self.rank(version) > current:
                write_db(db, self.rank(version))  # 新しい版は起動のときにスキーマを進める
        return True

    def restart_backend(self):
        self._call("restart_backend")
        return self._start("backend")

    def restart_web(self):
        self._call("restart_web")
        return self._start("web")


    def prod_check(self, sha, with_e2e=False):
        self._call("prod_check")
        serving = {self.jobs["web"], self.jobs["backend"]}
        ok = self.env_ok and self.healthy.get(sha, True) and serving == {sha}
        if not ok:
            return 1
        return 2 if with_e2e and not self.e2e_ok else 0

    def now(self):
        return self.clock

    def sleep(self, seconds):
        self.clock += seconds


def build_world(root, n_commits=3, current_index=0):
    """一時ディレクトリに、current の版が動いている置き場を作る。返り値は (layout, host, state)。"""
    layout = Layout(os.path.join(root, "releases-root"), os.path.join(root, "takt-dash-app"))
    commits = [sha_of(i) for i in range(n_commits)]
    host = FakeHost(layout, commits)
    current = commits[current_index]
    os.makedirs(layout.shared_data)
    with open(layout.shared_config, "w", encoding="utf-8") as f:
        f.write("{}\n")
    write_db(os.path.join(layout.shared_data, DB_NAMES[0]), current_index)
    write_db(os.path.join(layout.shared_data, DB_NAMES[1]), 0)
    d = layout.release(current)
    host.create_release(current, d, None)
    host.build_release(d)
    for name, target in (("data", layout.shared_data), (CONFIG_NAME, layout.shared_config)):
        os.symlink(target, os.path.join(d, name))
    os.symlink(d, layout.app_link)
    host.ci[current] = SUCCESS
    host.jobs = {"web": current, "backend": current}
    host.loaded = {"web": True, "backend": True}
    host.calls.clear()
    state = State(phase="Idle", current=current, verified=[current])
    save_state(layout.state_file, state)
    return layout, host, state


__all__ = ["Crash", "FakeHost", "HostFailure", "build_world", "read_db", "sha_of", "write_db", "FAILURE", "SUCCESS", "PENDING"]
