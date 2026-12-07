"""反映のスクリプトの置き場・状態ファイル・排他（docs/design/issue-302.md §4.1・§7.1・§7.2）。"""

import fcntl
import json
import os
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
    def lock_file(self):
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
    # 対象のジョブ（launchd のラベルと plist）。再開のときに、引数が別のジョブを指していないかを照らす。
    jobs: dict = field(default_factory=dict)

    def validate(self):
        """段ごとに、その段の手順が使う SHA と退避の場所がそろっていることを確かめる。"""
        if self.phase not in PHASES:
            raise ValueError("状態ファイルの段 %r は知らない値です" % self.phase)
        problems = []
        if not is_full_sha(self.current):
            problems.append("current")
        if self.phase in NEEDS_CAND:
            if not is_full_sha(self.cand) or (self.cand == self.current and self.phase not in CAND_MAY_BE_CURRENT):
                problems.append("cand")
        if self.phase in NEEDS_PREVIOUS and not is_full_sha(self.previous):
            problems.append("previous")
        if self.phase in NEEDS_BACKUP and not self.backup_dir:
            problems.append("backup_dir")
        if problems:
            raise ValueError("段 %s の状態ファイルに、正しい %s がありません" % (self.phase, "・".join(problems)))


# 段ごとに要る値。Verifying 以降は current が候補に書き換わるので、cand == current を許す。
NEEDS_CAND = ("Building", "Built", "Ready", "Stopped", "Verifying", "RollingBack")
CAND_MAY_BE_CURRENT = ("Verifying", "RollingBack")
NEEDS_PREVIOUS = ("Ready", "Stopped", "Verifying", "RollingBack", "RollbackVerifying", "Halted")
NEEDS_BACKUP = ("Stopped", "Verifying", "RollingBack", "RollbackVerifying")


def is_full_sha(value):
    return isinstance(value, str) and len(value) == 40 and all(c in "0123456789abcdef" for c in value)


def load_state(path):
    with open(path, encoding="utf-8") as f:
        raw = json.load(f)
    if not isinstance(raw, dict) or "phase" not in raw or "current" not in raw:
        raise ValueError("状態ファイル %s に phase か current がありません" % path)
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


class LockBusy(Exception):
    pass


class Lock:
    """state/lock に OS の排他ロック（flock）を取れたときだけ進む（§7.2）。

    ロックはファイルを開いている間だけ持ち、プロセスが正常に終わっても落ちても OS が外す。
    ファイルは消さないので、古いロックを回収する手順は要らない。中身の pid は、断るときの表示のためだけに書く。
    """

    def __init__(self, path):
        self.path = path
        self.fd = None

    def acquire(self):
        os.makedirs(os.path.dirname(self.path), exist_ok=True)
        fd = os.open(self.path, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            owner = os.read(fd, 64).decode("ascii", "replace").strip()
            os.close(fd)
            raise LockBusy("別の反映（pid %s）が動いています" % (owner or "不明"))
        os.ftruncate(fd, 0)
        os.write(fd, ("%d\n" % os.getpid()).encode("ascii"))
        self.fd = fd

    def release(self):
        if self.fd is None:
            return
        fcntl.flock(self.fd, fcntl.LOCK_UN)
        os.close(self.fd)
        self.fd = None
