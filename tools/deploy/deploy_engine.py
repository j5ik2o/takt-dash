"""反映と戻しの段の遷移（docs/design/issue-302.md §4.2〜§7.3）。

host は launchd・git・build・GitHub・prod-check を受け持つ（本物は deploy_host.RealHost、試験は差し替え）。
リンク・状態ファイル・DB の退避と戻しは、このモジュールがファイルを直接扱う。
"""

import hashlib
import json
import os
import shutil
import sqlite3
import time

from deploy_ci import record_versions_compatible, select_candidate
from deploy_host import JobStopFailed
from deploy_state import AUTHORITY_NAME, CONFIG_NAME, DB_NAMES, DB_SIDECARS, save_state

# 後の確認（と戻したあとの確認）の期限の既定（秒）。起動直後の失敗を除いても、合格には最初の成功から
# 3 サイクル要る。本番の約 90 秒の間隔で先頭の失敗 3〜5 件まで耐える値にする（docs/design/issue-573.md §4.3）。
DEFAULT_DEADLINE_SEC = 900

JOBS_STOP_ORDER = ("web", "backend")
JOBS_START_ORDER = ("backend", "web")


class NeedsHuman(Exception):
    """段を変えずに止まり、人へ渡す。"""


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def swap_link(link, target):
    """一時のリンクを作ってから os.replace で置き換える（§4.1。ln -sfn は使わない）。"""
    tmp = "%s.tmp-%d" % (link, os.getpid())
    if os.path.lexists(tmp):
        os.remove(tmp)
    os.symlink(target, tmp)
    os.replace(tmp, link)


def utc_stamp(now):
    return time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(now))


def make_release_links(layout, d):
    """版のディレクトリに data と設定のリンクを作り、info/exclude に足す（§4.2 の手順 5）。"""
    for name, target in (("data", layout.shared_data), (CONFIG_NAME, layout.shared_config)):
        p = os.path.join(d, name)
        if os.path.lexists(p):
            os.remove(p)
        os.symlink(target, p)
    exclude = os.path.join(layout.repo, "info", "exclude")
    os.makedirs(os.path.dirname(exclude), exist_ok=True)
    lines = []
    if os.path.exists(exclude):
        with open(exclude, encoding="utf-8") as f:
            lines = f.read().splitlines()
    missing = [p for p in ("/data", "/" + CONFIG_NAME) if p not in lines]
    if missing:
        with open(exclude, "a", encoding="utf-8") as f:
            f.write("".join(p + "\n" for p in missing))


def passes_once(host, sha):
    """軽い検査に合格したら e2e も1回流す（§5.2）。反映の前の確認と後の確認で同じ判定を使う。"""
    return host.prod_check(sha, with_e2e=False) == 0 and host.prod_check(sha, with_e2e=True) == 0


def wait_until_pass(host, sha, deadline, interval):
    """期限まで prod-check を流し直す。1回ごとの判定は passes_once。"""
    while True:
        if passes_once(host, sha):
            return True
        if host.now() >= deadline:
            return False
        host.sleep(interval)


class Engine:
    def __init__(self, layout, host, state, deadline_sec=DEFAULT_DEADLINE_SEC, interval_sec=30, require_tip=False, log=print):
        self.layout = layout
        self.host = host
        self.state = state
        self.deadline_sec = deadline_sec
        self.interval_sec = interval_sec
        self.require_tip = require_tip
        self.log = log


    def save(self, **changes):
        for key, value in changes.items():
            setattr(self.state, key, value)
        save_state(self.layout.state_file, self.state)


    def release_dir_problems(self, sha):
        """版のディレクトリの確かめ。欠けたものの一覧を返す（空なら通る）。"""
        d = self.layout.release(sha)
        if not os.path.isdir(d):
            return ["版のディレクトリ %s がありません" % d]
        problems = []
        if self.host.release_head(d) != sha:
            problems.append("%s の HEAD が %s ではありません" % (d, sha))
        if not self.host.codesign_ok(d):
            problems.append("%s のバイナリの署名を確かめられません" % d)
        if not os.path.isfile(os.path.join(d, "frontend", "web", ".next", "BUILD_ID")):
            problems.append("%s に .next/BUILD_ID がありません" % d)
        for name, want in (("data", self.layout.shared_data), (CONFIG_NAME, self.layout.shared_config)):
            p = os.path.join(d, name)
            if not os.path.islink(p) or os.path.realpath(p) != os.path.realpath(want):
                problems.append("%s が %s を指すリンクではありません" % (p, want))
        if not os.path.isfile(self.layout.shared_config):
            problems.append("%s がありません" % self.layout.shared_config)
        return problems

    def db_problems(self):
        """DB の本体の確かめ。"""
        return ["%s がありません" % os.path.join(self.layout.shared_data, n)
                for n in DB_NAMES if not os.path.isfile(os.path.join(self.layout.shared_data, n))]

    def accepted_link_targets(self):
        s = self.state
        table = {
            "Idle": {s.current}, "Building": {s.current}, "Built": {s.current},
            "Ready": {s.previous}, "Stopped": {s.previous, s.cand}, "Verifying": {s.cand},
            "RollingBack": {s.cand, s.previous}, "RollbackVerifying": {s.previous}, "Halted": {s.previous},
        }
        return {sha for sha in table[s.phase] if sha}

    def startup_problems(self):
        """§7.3 の始めるときの確かめ。"""
        target = self.layout.link_target_sha()
        if target is None:
            return ["%s が版のディレクトリへのリンクではありません" % self.layout.app_link]
        if target not in self.accepted_link_targets():
            return ["リンクの向き先 %s は、段 %s で受け入れる版ではありません" % (target, self.state.phase)]
        d = self.layout.release(target)
        problems = self.release_dir_problems(target)
        if not problems and not self.host.worktree_clean(d):
            problems.append("%s の作業ツリーに変更があります" % d)
        if not (self.state.phase == "RollingBack" and not self.state.restored):
            problems += self.db_problems()
        return problems


    def step(self):
        """段に応じて1つ進める。返り値は 'continue'・'done'・'idle'・'rolled_back'・'aborted'・'halted'。"""
        handler = getattr(self, "on_" + self.state.phase)
        return handler()

    def run(self):
        # 始めるときの確かめで止まっても段が報告に残るよう、確かめより前に書く（docs/design/issue-583.md §5.2）。
        self.log(self.opening_line())
        problems = self.startup_problems()
        if problems:
            raise NeedsHuman("手で直した本番か、途中の状態が表と合いません: " + "；".join(problems))
        outcome = "continue"
        while outcome == "continue":
            try:
                outcome = self.step()
            except (NeedsHuman, JobStopFailed):
                # NeedsHuman はわざと出す人への知らせ。JobStopFailed は起こし直しても止められないジョブ。
                raise
            except Exception as e:  # 付け替えの前なら、本番を止めたままにしない（docs/design/issue-583.md §3.3）
                if not self.before_swap():
                    raise
                outcome = self.restore_previous_before_swap(e)
        return outcome

    def opening_line(self):
        s = self.state
        if s.phase == "Idle":
            return "段 Idle から新しい反映を始めます（いまの版 %s）" % s.current
        if s.phase == "Halted":
            return ("段 Halted です（戻し先 %s で止まっています）。新しい反映は始めません。"
                    "原因を直してから `deploy.py --base-url … resolve` で Idle に戻し、run を流し直してください"
                    % s.previous)
        # previous は Ready に入るまで埋まらないので、どの段でも正しい cand だけを書く。
        return "前の反映の続きを、段 %s から行います（新しい反映ではありません。候補 %s）" % (s.phase, s.cand)

    def before_swap(self):
        """付け替えの前（Ready と、リンクがまだ previous を指す Stopped）か。"""
        s = self.state
        return s.phase in ("Ready", "Stopped") and self.layout.link_target_sha() == s.previous != s.cand

    def restore_previous_before_swap(self, error):
        self.log("付け替えの前に失敗しました（段 %s: %r）。前の版 %s を起こし直して、反映をやめます"
                 % (self.state.phase, error, self.state.previous))
        # 起こし直しの restart_backend・restart_web は、どちらも頭で待つ bootout を呼ぶ。
        return self.fall_back_to_previous()


    def on_Idle(self):
        self.host.fetch()
        cand, skipped, undecided = select_candidate(self.host, self.state, self.require_tip)
        for sha, why in skipped:
            self.log("飛ばした版: %s（%s）" % (sha, why))
        if undecided:
            self.log("CI を判定できなかったので、この回の反映をやめます")
            return "aborted"
        if not cand:
            self.log("反映する版はありません")
            return "idle"
        ok, why = record_versions_compatible(self.host, self.state.current, cand)
        if not ok:
            self.log("自動の反映を断りました（%s）: %s" % (cand, why))
            return "aborted"
        self.log("候補: %s" % cand)
        self.save(phase="Building", cand=cand)
        return "continue"

    def on_Building(self):
        cand = self.state.cand
        d = self.layout.release(cand)
        if os.path.isdir(d):
            self.host.remove_release(d)
        seed = self.layout.release(self.state.current)
        self.host.create_release(cand, d, seed if os.path.isdir(seed) else None)
        ok = self.host.build_release(d)
        if ok:
            self.make_links(d)
            problems = self.release_dir_problems(cand)
            if problems:
                self.log("版のディレクトリの確かめに落ちました: " + "；".join(problems))
                ok = False
        if not ok:
            self.log("build に落ちました（%s）。動いている版には触りません" % cand)
            self.host.remove_release(d)
            self.save(phase="Idle", cand="")
            return "aborted"
        self.save(phase="Built")
        return "continue"

    def make_links(self, d):
        make_release_links(self.layout, d)

    def on_Built(self):
        cand = self.state.cand
        problems = self.release_dir_problems(cand)
        if problems or not passes_once(self.host, self.state.current):
            why = "；".join(problems) if problems else "いまの版の prod-check（e2e を含む）に合格しませんでした"
            self.log("反映の前の確認に落ちたので、反映をやめます: " + why)
            self.host.remove_release(self.layout.release(cand))
            self.save(phase="Idle", cand="")
            return "aborted"
        self.save(phase="Ready", previous=self.state.current)
        return "continue"

    def on_Ready(self):
        problems = self.db_problems()
        if problems:
            raise NeedsHuman("退避する DB がありません: " + "；".join(problems))
        for job in JOBS_STOP_ORDER:
            self.host.bootout(job)
        backup = os.path.join(self.layout.backups_dir, "%s-%s" % (utc_stamp(self.host.now()), self.state.previous))
        self.backup_dbs(backup)
        self.save(phase="Stopped", backup_dir=backup)
        return "continue"

    def backup_dbs(self, backup):
        os.makedirs(backup, mode=0o700, exist_ok=True)
        manifest = {}
        for name in DB_NAMES:
            src = os.path.join(self.layout.shared_data, name)
            dst = os.path.join(backup, name)
            if os.path.exists(dst):
                os.remove(dst)
            source = sqlite3.connect(src)
            target = sqlite3.connect(dst)
            try:
                source.backup(target)
            finally:
                target.close()
                source.close()
            os.chmod(dst, 0o600)  # backend は DB の本体を 0600 にする（backend/src/activity.rs）
            manifest[name] = sha256_file(dst)
        authority = os.path.join(self.layout.shared_data, AUTHORITY_NAME)
        if os.path.exists(authority):
            shutil.copy2(authority, os.path.join(backup, AUTHORITY_NAME))
            os.chmod(os.path.join(backup, AUTHORITY_NAME), 0o600)
        with open(os.path.join(backup, "manifest.json"), "w", encoding="utf-8") as f:
            json.dump(manifest, f, indent=2, sort_keys=True)

    def any_job_running(self):
        return any(self.host.job_running(job) for job in JOBS_START_ORDER)

    def all_jobs_running(self):
        return all(self.host.job_running(job) for job in JOBS_START_ORDER)

    def start_jobs(self):
        """DB の本体を確かめてから、backend・Web の順に起こす。起きなければ偽を返す。

        DB の本体が無いときは、空の DB で起きるのを防ぐため、段を変えずに人へ渡す（§4.3 の手順 5）。
        """
        problems = self.db_problems()
        if problems:
            raise NeedsHuman("DB の本体の確かめに落ちました: " + "；".join(problems))
        for job, restart in (("backend", self.host.restart_backend), ("web", self.host.restart_web)):
            if not restart():
                self.log("%s を起こせませんでした" % job)
                return False
        return True

    def on_Stopped(self):
        s = self.state
        target = self.layout.link_target_sha()
        if target == s.previous and s.previous != s.cand:
            if self.any_job_running():
                self.log("Stopped で前の版が動いているので、止めて退避するところからやり直します")
                self.save(phase="Ready")
                return "continue"
            problems = self.release_dir_problems(s.cand)
            if problems:
                self.log("候補の版のディレクトリの確かめに落ちました: " + "；".join(problems))
                return self.fall_back_to_previous()
            swap_link(self.layout.app_link, self.layout.release(s.cand))
        if not self.all_jobs_running() and not self.start_jobs():
            # 起動で落ちる候補は、後の確認の期限を待たずに戻す。
            self.log("候補 %s が起動しないので、前の版 %s へ戻します" % (s.cand, s.previous))
            rejected = s.rejected + ([s.cand] if s.cand not in s.rejected else [])
            self.save(phase="RollingBack", current=s.cand, rejected=rejected, restored=False)
            return "continue"
        self.save(phase="Verifying", current=s.cand, deadline=self.host.now() + self.deadline_sec)
        return "continue"

    def fall_back_to_previous(self):
        """付け替えの前に反映をやめ、前の版を起こし直す。候補は rejected に入れない（候補のせいではない）。"""
        prev = self.state.previous
        prev_problems = self.release_dir_problems(prev) + self.db_problems()
        if prev_problems:
            raise NeedsHuman("戻し先の確かめにも落ちました: " + "；".join(prev_problems))
        if not self.start_jobs():
            self.log("戻し先の版 %s も起動しません。人へ渡します" % prev)
            self.save(phase="Halted")
            return "halted"
        cand_dir = self.layout.release(self.state.cand)
        # 前の版が動いたので、片づけより先に Idle を書く。片づけに落ちて段が残ると、次の run が本番をもう一度止める。
        self.save(phase="Idle", cand="")
        try:
            self.host.remove_release(cand_dir)
        except Exception as e:  # 残ったディレクトリは、次の build（on_Building）か片づけ（clean_releases）が消す
            self.log("候補の版のディレクトリ %s を消せませんでした（%r）。反映はやめています" % (cand_dir, e))
        return "aborted"

    def check_until_deadline(self, sha):
        return wait_until_pass(self.host, sha, self.state.deadline, self.interval_sec)

    def on_Verifying(self):
        s = self.state
        if self.check_until_deadline(s.cand):
            self.log("後の確認に合格しました: %s" % s.cand)
            verified = s.verified + ([s.cand] if s.cand not in s.verified else [])
            self.save(phase="Idle", current=s.cand, verified=verified, cand="", deadline=0.0)
            self.clean_releases()
            return "done"
        self.log("後の確認が期限までに合格しませんでした。前の版 %s へ戻します" % s.previous)
        rejected = s.rejected + ([s.cand] if s.cand not in s.rejected else [])
        self.save(phase="RollingBack", rejected=rejected, restored=False)
        return "continue"

    def clean_releases(self):
        s = self.state
        keep = {s.current, s.previous}
        if s.rejected:
            keep.add(s.rejected[-1])
        for name in self.layout.release_names():
            if name not in keep:
                self.host.remove_release(self.layout.release(name))

    def on_RollingBack(self):
        s = self.state
        target = self.layout.link_target_sha()
        if not (s.restored and target == s.previous):
            self.save(restored=False)
            for job in JOBS_STOP_ORDER:
                self.host.bootout(job)
            self.move_failed_dbs()
            self.restore_dbs()
            self.save(restored=True)
            swap_link(self.layout.app_link, self.layout.release(s.previous))
        if not self.start_jobs():
            self.log("戻し先の版 %s が起動しません。人へ渡します" % s.previous)
            self.save(phase="Halted", current=s.previous)
            return "halted"
        self.save(phase="RollbackVerifying", current=s.previous, deadline=self.host.now() + self.deadline_sec)
        return "continue"

    def move_failed_dbs(self):
        base = os.path.join(self.layout.backups_dir, "%s-failed-%s" % (utc_stamp(self.host.now()), self.state.cand))
        failed = base
        n = 1
        while os.path.exists(failed):
            n += 1
            failed = "%s-%d" % (base, n)
        names = [name + side for name in DB_NAMES for side in ("",) + DB_SIDECARS]
        present = [n for n in names if os.path.lexists(os.path.join(self.layout.shared_data, n))]
        if present:
            os.makedirs(failed)
            for n in present:
                os.replace(os.path.join(self.layout.shared_data, n), os.path.join(failed, n))
        left = [n for n in names if os.path.lexists(os.path.join(self.layout.shared_data, n))]
        if left:
            raise NeedsHuman("shared/data に DB が残っています: " + "、".join(left))

    def restore_dbs(self):
        backup = self.state.backup_dir
        with open(os.path.join(backup, "manifest.json"), encoding="utf-8") as f:
            manifest = json.load(f)
        for name in DB_NAMES:
            dst = os.path.join(self.layout.shared_data, name)
            tmp = dst + ".restore"
            shutil.copy2(os.path.join(backup, name), tmp)
            os.chmod(tmp, 0o600)
            os.replace(tmp, dst)
            digest = sha256_file(dst)
            if digest != manifest.get(name):
                raise NeedsHuman("戻した %s の sha256 が退避と一致しません" % name)
            self.log("戻した %s の sha256 は退避と一致しました: %s" % (name, digest))

    def on_RollbackVerifying(self):
        s = self.state
        if self.check_until_deadline(s.previous):
            self.log("前の版 %s へ戻し、確認に合格しました" % s.previous)
            self.save(phase="Idle", cand="", deadline=0.0)
            return "rolled_back"
        self.log("戻したあとの確認にも合格しませんでした。人へ渡します")
        self.save(phase="Halted")
        return "halted"

    def on_Halted(self):
        return "halted"
