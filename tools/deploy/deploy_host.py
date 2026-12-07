"""本物の launchd・git・build・GitHub・prod-check（docs/design/issue-302.md §3.2・§4.2・§4.3・§5）。

試験では deploy_fakes.FakeHost に差し替える。ここにあるのは外のコマンドを呼ぶ薄い層だけにする。
"""

import json
import os
import re
import shutil
import subprocess
import time

from deploy_ci import UNKNOWN, judge_runs

REPO_SLUG = "j5ik2o/takt-dash"
DEFAULT_LABELS = {"web": "com.ideoplus.taktdash-web", "backend": "com.ideoplus.taktdash-backend"}


def default_plists(labels, plist_dir=None):
    agents = plist_dir or os.path.expanduser("~/Library/LaunchAgents")
    return {job: os.path.join(agents, label + ".plist") for job, label in labels.items()}


class RealHost:
    def __init__(self, layout, origin_url, labels, plists, prod_check_cmd, base_urls, wrap=(), with_e2e_deps=False,
                 log=print):
        self.layout = layout
        self.origin_url = origin_url
        self.labels = labels
        self.plists = plists
        self.prod_check_cmd = list(prod_check_cmd)
        self.base_urls = list(base_urls)
        self.wrap = list(wrap)
        self.with_e2e_deps = with_e2e_deps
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
        if self.with_e2e_deps:
            steps.append((["npm", "--prefix", os.path.join(d, "e2e"), "ci"], d))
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
        if self._print(job) is not None:
            subprocess.run(["launchctl", "bootout", self._service(job)], check=True)

    def restart_backend(self):
        script = os.path.join(self.layout.app_link, "scripts", "deploy-backend.sh")
        r = subprocess.run([script, "--label", self.labels["backend"], "--plist", self.plists["backend"],
                            "--skip-build"])
        return r.returncode == 0

    def restart_web(self):
        """読み込み済みでもそうでなくても同じ結果になる起こし直し（§4.3）。kickstart -k は使わない。"""
        # bootout と pid の確かめはラベルで、bootstrap は plist の Label で動く。違えば別のジョブを扱うので、止めずにやめる。
        r = subprocess.run(["plutil", "-extract", "Label", "raw", "-o", "-", self.plists["web"]],
                           capture_output=True, text=True)
        if r.returncode != 0 or r.stdout.strip() != self.labels["web"]:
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
