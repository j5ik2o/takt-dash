"""本物の launchd・git・build・GitHub・prod-check（docs/design/issue-302.md §3.2・§4.2・§4.3・§5）。

試験では deploy_fakes.FakeHost に差し替える。ここにあるのは外のコマンドを呼ぶ薄い層だけにする。
"""

import contextlib
import json
import os
import plistlib
import re
import shutil
import subprocess
import time

from deploy_ci import UNKNOWN, judge_runs

REPO_SLUG = "j5ik2o/takt-dash"
DEFAULT_LABELS = {"web": "com.ideoplus.taktdash-web", "backend": "com.ideoplus.taktdash-backend"}
# launchd の plist で、反映のたびに揃える鍵（#576）。ほかの鍵には触らない。
JOB_PLIST_KEYS = {
    "backend": {"ProcessType": "Standard"},
    "web": {"ProcessType": "Standard"},
}
PLIST_CHANGED = "changed"
PLIST_UNCHANGED = "unchanged"
# bootout のあと、ジョブが launchd から消えるまで待つ間隔と回数（docs/design/issue-583.md §3.2）。
# 60 秒。backend の ExitTimeOut（25 秒、issue-302.md §4.3）を過ぎれば launchd が SIGKILL する。
BOOTOUT_POLL_SEC = 0.5
BOOTOUT_POLLS = 120


class JobStopFailed(Exception):
    """bootout のあとも、ジョブが launchd から消えない。"""


def default_plists(labels, plist_dir=None):
    agents = plist_dir or os.path.expanduser("~/Library/LaunchAgents")
    return {job: os.path.join(agents, label + ".plist") for job, label in labels.items()}


class RealHost:
    def __init__(self, layout, origin_url, labels, plists, prod_check_cmd, base_urls, wrap=(), log=print):
        self.layout = layout
        self.origin_url = origin_url
        self.labels = labels
        self.plists = plists
        self.prod_check_cmd = list(prod_check_cmd)
        self.base_urls = list(base_urls)
        self.wrap = list(wrap)
        self.log = log


    def _git(self, *args, cwd=None, check=False):
        return subprocess.run(["git"] + list(args), cwd=cwd, capture_output=True, text=True, check=check)

    def _repo_git(self, *args, check=False):
        return self._git("-C", self.layout.repo, *args, check=check)

    def _heavy(self, args, cwd=None):
        """重い処理を、引数で渡した包み（heavy-queue run -- など）で流す。"""
        self.log("$ " + " ".join(args))
        return subprocess.run(self.wrap + list(args), cwd=cwd).returncode == 0


    def init_repo(self):
        """git clone --bare は origin/main を作らないので、init --bare に取得の refspec を足す（§4.2）。"""
        if os.path.isdir(self.layout.repo):
            return
        subprocess.run(["git", "init", "-q", "--bare", self.layout.repo], check=True)
        self._repo_git("remote", "add", "origin", self.origin_url, check=True)
        self._repo_git("config", "remote.origin.fetch", "+refs/heads/main:refs/remotes/origin/main", check=True)

    def fetch(self):
        self._repo_git("fetch", "-q", "origin", check=True)

    def first_parent(self, limit):
        r = self._repo_git("rev-list", "--first-parent", "--max-count=%d" % limit, "refs/remotes/origin/main",
                           check=True)
        return r.stdout.split()

    def resolve_sha(self, sha):
        """短い SHA も、origin/main に含まれるコミットの 40 桁の SHA にする。読めなければ None。"""
        r = self._repo_git("rev-parse", "--verify", "--quiet", sha + "^{commit}")
        full = r.stdout.strip()
        if r.returncode != 0 or not full or not self.is_ancestor(full, "refs/remotes/origin/main"):
            return None
        return full

    def is_ancestor(self, a, b):
        return self._repo_git("merge-base", "--is-ancestor", a, b).returncode == 0

    def show_file(self, sha, path):
        r = self._repo_git("show", "%s:%s" % (sha, path))
        return r.stdout if r.returncode == 0 else None

    def _gh_json(self, path):
        try:
            r = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60)
        except (OSError, subprocess.TimeoutExpired):
            return None
        if r.returncode != 0:
            return None
        try:
            return json.loads(r.stdout)
        except ValueError:
            return None

    def ci_status(self, sha):
        runs = self._gh_json("repos/%s/actions/workflows/ci.yml/runs?head_sha=%s&event=push&branch=main"
                             % (REPO_SLUG, sha))
        if runs is None:
            return UNKNOWN
        return judge_runs(sha, runs, lambda run_id, attempt: self._gh_json(
            "repos/%s/actions/runs/%s/attempts/%s/jobs?per_page=100" % (REPO_SLUG, run_id, attempt)))


    def create_release(self, sha, d, seed):
        os.makedirs(os.path.dirname(d), exist_ok=True)
        self._repo_git("worktree", "add", "--detach", d, sha, check=True)
        seed_target = os.path.join(seed, "target") if seed else None
        if seed_target and os.path.isdir(seed_target):
            # APFS の複製。中身の同じブロックを共有するので、増分の build で済む。
            # GNU の cp には -c が無いので、macOS の /bin/cp を名指しする。
            subprocess.run(["/bin/cp", "-c", "-R", seed_target, os.path.join(d, "target")], check=False)

    def build_release(self, d):
        web = os.path.join(d, "frontend", "web")
        steps = [
            (["cargo", "build", "--locked", "-p", "takt-dash-backend", "--target-dir", os.path.join(d, "target")], d),
            (["npm", "--prefix", web, "ci"], d),
            (["npm", "--prefix", web, "run", "build"], d),
        ]
        return all(self._heavy(args, cwd) for args, cwd in steps)

    def remove_release(self, d):
        self._repo_git("worktree", "remove", "--force", d)
        if os.path.isdir(d):
            shutil.rmtree(d)
        self._repo_git("worktree", "prune")

    def release_head(self, d):
        r = self._git("-C", d, "rev-parse", "HEAD")
        return r.stdout.strip() if r.returncode == 0 else None

    def worktree_clean(self, d):
        r = self._git("-C", d, "status", "--porcelain")
        return r.returncode == 0 and r.stdout.strip() == ""

    def codesign_ok(self, d):
        binary = os.path.join(d, "target", "debug", "takt-dash-backend")
        return os.path.isfile(binary) and subprocess.run(
            ["codesign", "-v", binary], capture_output=True).returncode == 0

    def _align_plist(self, job):
        """揃えるのに失敗しても起こし直しは続ける（docs/design/issue-576.md §2.4）。"""
        align_plist_keys(self.plists[job], self.labels[job], JOB_PLIST_KEYS[job],
                         os.path.join(self.layout.backups_dir, "launchd"), self.log)

    def _service(self, job):
        return "gui/%d/%s" % (os.getuid(), self.labels[job])

    def _print(self, job):
        r = subprocess.run(["launchctl", "print", self._service(job)], capture_output=True, text=True)
        return r.stdout if r.returncode == 0 else None

    @staticmethod
    def _field(text, pattern):
        m = re.search(pattern, text or "", re.M)
        return m.group(1).strip() if m else None

    def job_running(self, job):
        return self._field(self._print(job), r"^\s*pid = (\d+)") is not None

    def bootout(self, job):
        """ジョブを止め、launchd から消えるまで待つ。読み込まれていなければ何もしない。

        bootout はジョブが終わるのを待たずに戻る（docs/design/issue-583.md §2.1.2）。成否は終了コードでなく、
        後の launchctl print で決める。止まりかけのジョブへの bootout は 0、消えたあとは 3 を返す。
        """
        if self._print(job) is None:
            return
        r = subprocess.run(["launchctl", "bootout", self._service(job)], capture_output=True, text=True)
        for _ in range(BOOTOUT_POLLS):
            if self._print(job) is None:
                break
            time.sleep(BOOTOUT_POLL_SEC)
        else:
            # 最後の待機のあとに消えた場合も、止まったとみなす。
            if self._print(job) is not None:
                raise JobStopFailed("%s が %g 秒たっても launchd から消えません（bootout の終了コード %d）"
                                    % (self.labels[job], BOOTOUT_POLLS * BOOTOUT_POLL_SEC, r.returncode))
        if r.returncode != 0:
            self.log("%s の bootout は %d を返しましたが、ジョブは消えています（止まったとみなします）"
                     % (self.labels[job], r.returncode))

    def _plist_value(self, job, key):
        """plist の key の値。読めなければ None。

        deploy-backend.sh の $(plutil ...) と同じく、終わりの改行だけを落とす。前後の空白まで落とすと、
        スクリプトより緩い確かめになり、bootout のあとでスクリプトが断って backend が止まったまま残る。
        """
        r = subprocess.run(["plutil", "-extract", key, "raw", "-o", "-", self.plists[job]],
                           capture_output=True, text=True)
        return (r.stdout or "").rstrip("\n") if r.returncode == 0 else None

    def restart_backend(self):
        self._align_plist("backend")
        # スクリプトが停止の前に行う確かめ（Label・Program・codesign）を、待つ bootout の前にこちらでも行う。
        # どれかに落ちたら backend を止めずにやめる（止めたまま確かめに落ちると、本番が止まったまま残る）。
        if self._plist_value("backend", "Label") != self.labels["backend"]:
            self.log("backend の plist %s の Label が %s ではないので、起こし直しません"
                     % (self.plists["backend"], self.labels["backend"]))
            return False
        binary = os.path.join(self.layout.app_link, "target", "debug", "takt-dash-backend")
        # launchd は Program があればそれを、無ければ ProgramArguments の先頭を起こす（スクリプトの || と同じく、
        # Program を読めなかったときだけ ProgramArguments へ進む）。
        program = self._plist_value("backend", "Program")
        if program is None:
            program = self._plist_value("backend", "ProgramArguments.0")
        if program != binary or not self.codesign_ok(self.layout.app_link):
            self.log("backend の plist の実行ファイル %s か署名が、このチェックアウトのバイナリ %s と合いません。起こし直しません"
                     % ("（読めません）" if program is None else program, binary))
            return False
        # スクリプトの bootout は待たない（リンクの先が直す前の版のスクリプトかもしれない）。先に待つ bootout で消しておく。
        self.bootout("backend")
        script = os.path.join(self.layout.app_link, "scripts", "deploy-backend.sh")
        r = subprocess.run([script, "--label", self.labels["backend"], "--plist", self.plists["backend"],
                            "--skip-build"])
        return r.returncode == 0

    def restart_web(self):
        """読み込み済みでもそうでなくても同じ結果になる起こし直し（§4.3）。kickstart -k は使わない。"""
        self._align_plist("web")
        # bootout と pid の確かめはラベルで、bootstrap は plist の Label で動く。違えば別のジョブを扱うので、止めずにやめる。
        if self._plist_value("web", "Label") != self.labels["web"]:
            self.log("Web の plist %s の Label が %s ではないので、起こし直しません" % (self.plists["web"], self.labels["web"]))
            return False
        self.bootout("web")
        domain = "gui/%d" % os.getuid()
        for attempt in range(10):
            if subprocess.run(["launchctl", "bootstrap", domain, self.plists["web"]]).returncode == 0:
                break
            if attempt == 9:
                return False
            time.sleep(1)
        time.sleep(1)
        first = self._field(self._print("web"), r"^\s*pid = (\d+)")
        time.sleep(3)
        text = self._print("web")
        pid = self._field(text, r"^\s*pid = (\d+)")
        last_exit = self._field(text, r"last exit code = (.*)$")
        return bool(first) and pid == first and last_exit == "(never exited)"


    def prod_check(self, sha, with_e2e=False):
        """接続先ごとに prod_check.py を直接流す（make を通すと 1 と 2 を区別できない）。e2e は最初の接続先だけ。"""
        worst = 0
        for i, url in enumerate(self.base_urls):
            args = self.prod_check_cmd + ["--base-url", url, "--deploy-dir", self.layout.app_link,
                                          "--expect-commit", sha]
            if with_e2e:
                if i > 0:
                    continue
                args.append("--with-e2e")
            r = subprocess.run(args, capture_output=True, text=True)
            rc = r.returncode
            # 最後の prod-check の報告（失敗のときはログの抜粋を含む）を、反映の報告へ残す（§5.2）。
            self.log("prod-check %s（期待 %s、e2e %s）: 終了コード %d\n%s" % (
                url, sha[:7], "あり" if with_e2e else "なし", rc, (r.stdout or "").strip()))
            if rc == 1 or (rc != 0 and worst == 0):
                worst = rc
        return worst if self.base_urls else 2

    def now(self):
        return time.time()

    def sleep(self, seconds):
        time.sleep(seconds)


def align_plist_keys(plist_path, label, keys, backup_dir, log):
    """plist の keys の鍵だけを揃える（docs/design/issue-576.md §2.2）。何度流しても同じ結果になる。

    揃えたら PLIST_CHANGED、すでに揃っていれば PLIST_UNCHANGED、失敗したら None を返し、plist は触る前のままにする。
    ログにはラベル・鍵の名前・前と後の値だけを書く。ほかの鍵の値（環境変数を含む）は出さない。
    """
    temps = []
    try:
        with open(plist_path, "rb") as f:
            raw = f.read()
        fmt = plistlib.FMT_BINARY if raw.startswith(b"bplist00") else plistlib.FMT_XML
        data = plistlib.loads(raw)
        if not isinstance(data, dict):
            log("警告: plist %s の形が辞書ではないので、鍵を揃えません" % plist_path)
            return None
        # 取り違えた別のジョブの plist を書き換えないよう、書く前に Label を照合する。
        if data.get("Label") != label:
            log("警告: plist %s の Label が %s ではないので、鍵を揃えません" % (plist_path, label))
            return None
        diffs = [(k, data.get(k), v) for k, v in keys.items() if data.get(k) != v]
        if not diffs:
            return PLIST_UNCHANGED
        os.makedirs(backup_dir, mode=0o700, exist_ok=True)
        backup = os.path.join(backup_dir, "%s-%s.plist" % (time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()), label))
        _replace_with(backup, raw, temps, lambda tmp: shutil.copystat(plist_path, tmp))  # copy2 と同じく権限と時刻も写す
        for k, _, v in diffs:
            data[k] = v
        _replace_with(plist_path, plistlib.dumps(data, fmt=fmt, sort_keys=False), temps,
                      lambda tmp: shutil.copymode(plist_path, tmp))
    except Exception as e:  # 起こし直しを止めないため、どの失敗も警告にして続ける（§2.4）
        log("警告: plist %s の鍵を揃えられませんでした（%s%s）。plist は触る前のままです" % (
            plist_path, type(e).__name__, "、" + e.strerror if isinstance(e, OSError) and e.strerror else ""))
        return None
    finally:
        for tmp in temps:
            with contextlib.suppress(OSError):
                os.remove(tmp)
    for k, before, after in diffs:
        log("%s の plist の %s を %s から %s に揃えました（退避 %s）" % (
            label, k, "なし" if before is None else before, after, backup))
    return PLIST_CHANGED


def _replace_with(path, content, temps, finish):
    """content を同じディレクトリの一時ファイルに書き、finish(一時ファイル) で権限などを合わせてから path と置き換える。

    一時ファイルは書く前から 0600 で作る（plist には環境変数が入る）。名前を .plist で終わらせないのは、
    途中で落ちて ~/Library/LaunchAgents に残ったときに、ログインで launchd が読み込まないようにするため。
    """
    directory, name = os.path.split(path)
    tmp = os.path.join(directory, ".%s.tmp-%d" % (name, os.getpid()))
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    temps.append(tmp)
    with os.fdopen(fd, "wb") as f:
        f.write(content)
    finish(tmp)
    os.replace(tmp, path)
    temps.remove(tmp)
