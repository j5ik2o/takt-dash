"""反映のスクリプトの置き場・状態ファイル・排他（docs/design/issue-302.md §4.1・§7.1・§7.2）。"""

import json
import os
import shutil
from dataclasses import asdict, dataclass, field

PHASES = (
    "Idle",
    "Building",
    "Built",
    "Ready",
    "Stopped",
    "Verifying",
    "RollingBack",
    "RollbackVerifying",
    "Halted",
)

# 退避と戻しの対象の SQLite（§4.3 の手順 3、§6.1）。
DB_NAMES = ("taktdash.sqlite", "activity-views.sqlite")
DB_SIDECARS = ("-wal", "-shm")
AUTHORITY_NAME = "activity-authority.json"
CONFIG_NAME = "taktdash.config.json"


class Layout:
    """§4.1 の置き場。root は ~/local/takt-dash-releases、app_link は ~/local/takt-dash-app。"""

    def __init__(self, root, app_link):
        self.root = os.path.abspath(root)
        self.app_link = os.path.abspath(app_link)

    @property
    def repo(self):
        return os.path.join(self.root, "repo.git")

    @property
    def releases_dir(self):
        return os.path.join(self.root, "releases")

    @property
    def shared(self):
        return os.path.join(self.root, "shared")

    @property
    def shared_data(self):
        return os.path.join(self.shared, "data")

    @property
    def shared_config(self):
        return os.path.join(self.shared, CONFIG_NAME)

    @property
    def state_dir(self):
        return os.path.join(self.root, "state")

    @property
    def state_file(self):
        return os.path.join(self.state_dir, "deploy-state.json")

    @property
    def lock_dir(self):
        return os.path.join(self.state_dir, "lock")

    @property
    def backups_dir(self):
        return os.path.join(self.state_dir, "backups")

    @property
    def reports_dir(self):
        return os.path.join(self.state_dir, "reports")

    def release(self, sha):
        return os.path.join(self.releases_dir, sha)

    def release_names(self):
        if not os.path.isdir(self.releases_dir):
            return []
        return sorted(n for n in os.listdir(self.releases_dir)
                      if os.path.isdir(os.path.join(self.releases_dir, n)))

    def link_target_sha(self):
        """app_link が版のディレクトリを指していればその SHA、リンクでなければ None。"""
        if not os.path.islink(self.app_link):
            return None
        target = os.path.realpath(self.app_link)
        if os.path.dirname(target) != os.path.realpath(self.releases_dir):
            return None
        return os.path.basename(target)


@dataclass
class State:
    phase: str = "Idle"
    current: str = ""
    previous: str = ""
    cand: str = ""
    verified: list = field(default_factory=list)
    rejected: list = field(default_factory=list)
    backup_dir: str = ""
    deadline: float = 0.0
    restored: bool = False

    def validate(self):
        if self.phase not in PHASES:
            raise ValueError("状態ファイルの段 %r は知らない値です" % self.phase)
        if not self.current:
            raise ValueError("状態ファイルに current がありません")


def load_state(path):
    with open(path, encoding="utf-8") as f:
        raw = json.load(f)
    known = {k: raw[k] for k in State.__dataclass_fields__ if k in raw}
    state = State(**known)
    state.validate()
    return state


def save_state(path, state):
    """一時ファイルに書いてから os.replace で置き換える（§7.1）。"""
    state.validate()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(asdict(state), f, ensure_ascii=False, indent=2, sort_keys=True)
        f.write("\n")
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, path)


def pid_alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


class LockBusy(Exception):
    pass


class Lock:
    """state/lock を原子的に作れたときだけ進む（§7.2）。持ち主の pid が動いていなければ引き継ぐ。

    pid を書いた一時のディレクトリを rename で lock へ置くので、lock は作られた時点で持ち主の pid を持つ。
    引き継ぐときは、古い lock を rename でどかしてから作り直す。どかせるのは1つの起動だけなので、
    2つの起動が同時に引き継ぐことはない。
    """

    def __init__(self, lock_dir, pid=None, alive=pid_alive):
        self.lock_dir = lock_dir
        self.pid = os.getpid() if pid is None else pid
        self.alive = alive
        self.held = False

    def _pid_file(self, d=None):
        return os.path.join(d or self.lock_dir, "pid")

    def acquire(self):
        parent = os.path.dirname(self.lock_dir)
        os.makedirs(parent, exist_ok=True)
        for _ in range(10):
            tmp = "%s.new-%d" % (self.lock_dir, self.pid)
            if os.path.isdir(tmp):
                shutil.rmtree(tmp)
            os.mkdir(tmp)
            with open(self._pid_file(tmp), "w", encoding="utf-8") as f:
                f.write("%d\n" % self.pid)
            try:
                os.rename(tmp, self.lock_dir)
                self.held = True
                return
            except OSError:
                shutil.rmtree(tmp)
            owner = self._read_owner()
            if owner is not None and owner != self.pid and self.alive(owner):
                raise LockBusy("別の反映（pid %d）が動いています" % owner)
            stale = "%s.stale-%d" % (self.lock_dir, self.pid)
            try:
                os.rename(self.lock_dir, stale)
            except FileNotFoundError:
                continue  # 別の起動が先にどかした。作り直しを試す
            shutil.rmtree(stale)
        raise LockBusy("ロック %s を取れませんでした" % self.lock_dir)

    def _read_owner(self):
        try:
            with open(self._pid_file(), encoding="utf-8") as f:
                return int(f.read().strip())
        except (OSError, ValueError):
            return None

    def release(self):
        """自分が持つときだけ消す。"""
        if not self.held:
            return
        if self._read_owner() == self.pid:
            os.remove(self._pid_file())
            os.rmdir(self.lock_dir)
        self.held = False
