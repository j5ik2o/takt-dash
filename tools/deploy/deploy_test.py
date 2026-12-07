#!/usr/bin/env python3
"""tools/deploy の単体の試験（docs/design/issue-302.md §9.2 の 1）。

launchd・git・build・GitHub・prod-check は deploy_fakes.FakeHost で差し替え、
リンク・状態ファイル・SQLite は一時ディレクトリの中の本物を使う。

使い方:
    python3 tools/deploy/deploy_test.py
"""

import inspect
import json
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(1, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "prod-check"))

from deploy_ci import (  # noqa: E402
    FAILURE,
    PENDING,
    SUCCESS,
    UNKNOWN,
    judge_runs,
    record_versions,
    record_versions_compatible,
    select_candidate,
)
from deploy_engine import DEFAULT_DEADLINE_SEC, Engine, NeedsHuman, sha256_file  # noqa: E402
from deploy import command, parse_args  # noqa: E402
from deploy_fakes import Crash, HostFailure, build_world, read_db, sha_of, write_db  # noqa: E402
from deploy_migrate import migrate  # noqa: E402
from deploy_state import DB_NAMES, Lock, LockBusy, State, load_state, save_state  # noqa: E402
from prod_cycles import CYCLE_WINDOW_SEC  # noqa: E402

# §2.3 の実際の応答（2026-12-07）を、判定に要るキーだけに写したもの。
RUNS_43B = {"workflow_runs": [{"id": 47605629284, "run_number": 1, "run_attempt": 1, "event": "push",
                               "head_branch": "main", "head_sha": "43b", "status": "completed",
                               "conclusion": "failure"}]}
JOBS_43B = {"jobs": [{"name": "takt-dash required CI", "status": "completed", "conclusion": "failure"}]}
RUNS_C6F = {"workflow_runs": [{"id": 46857849141, "run_number": 1, "run_attempt": 1, "event": "push",
                               "head_branch": "main", "head_sha": "c6f", "status": "completed",
                               "conclusion": "cancelled"}]}
JOBS_C6F = {"jobs": [{"name": "takt-dash required CI", "status": "completed", "conclusion": "failure"}]}
RUNS_608 = {"workflow_runs": [{"id": 47609662748, "run_number": 1, "run_attempt": 1, "event": "push",
                               "head_branch": "main", "head_sha": "608", "status": "completed",
                               "conclusion": "success"}]}
JOBS_608 = {"jobs": [{"name": "done", "status": "completed", "conclusion": "success"},
                     {"name": "takt-dash required CI", "status": "completed", "conclusion": "success"}]}


class JudgeRunsTest(unittest.TestCase):
    def test_real_responses(self):
        self.assertEqual(judge_runs("43b", RUNS_43B, lambda i, a: JOBS_43B), FAILURE)
        self.assertEqual(judge_runs("c6f", RUNS_C6F, lambda i, a: JOBS_C6F), FAILURE)
        self.assertEqual(judge_runs("608", RUNS_608, lambda i, a: JOBS_608), SUCCESS)

    def test_pending_and_unknown_are_not_green(self):
        self.assertEqual(judge_runs("608", {"workflow_runs": []}, lambda i, a: JOBS_608), PENDING)
        running = {"jobs": [{"name": "takt-dash required CI", "status": "in_progress", "conclusion": None}]}
        self.assertEqual(judge_runs("608", RUNS_608, lambda i, a: running), PENDING)
        self.assertEqual(judge_runs("608", None, lambda i, a: JOBS_608), UNKNOWN)
        self.assertEqual(judge_runs("608", RUNS_608, lambda i, a: None), UNKNOWN)

    def test_malformed_responses_are_unknown(self):
        no_attempt = {"workflow_runs": [{k: v for k, v in RUNS_608["workflow_runs"][0].items() if k != "run_attempt"}]}
        self.assertEqual(judge_runs("608", no_attempt, lambda i, a: JOBS_608), UNKNOWN)
        self.assertEqual(judge_runs("608", {}, lambda i, a: JOBS_608), UNKNOWN)
        self.assertEqual(judge_runs("608", RUNS_608, lambda i, a: {}), UNKNOWN)
        self.assertEqual(judge_runs("608", RUNS_608, lambda i, a: {"jobs": []}), PENDING)

    def test_only_push_runs_on_main_for_the_same_sha_count(self):
        dispatch = {"workflow_runs": [dict(RUNS_608["workflow_runs"][0], event="workflow_dispatch")]}
        self.assertEqual(judge_runs("608", dispatch, lambda i, a: JOBS_608), PENDING)
        other = {"workflow_runs": [dict(RUNS_608["workflow_runs"][0], head_sha="999")]}
        self.assertEqual(judge_runs("608", other, lambda i, a: JOBS_608), PENDING)

    def test_latest_attempt_is_used(self):
        runs = {"workflow_runs": [dict(RUNS_608["workflow_runs"][0], run_attempt=2)]}
        seen = []

        def jobs(run_id, attempt):
            seen.append(attempt)
            return JOBS_43B if attempt == 2 else JOBS_608
        self.assertEqual(judge_runs("608", runs, jobs), FAILURE)
        self.assertEqual(seen, [2])


class WorldTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="deploy-test-")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.layout, self.host, self.state = build_world(self.tmp, n_commits=4)
        self.c = [sha_of(i) for i in range(4)]
        self.logs = []

    def engine(self, **kw):
        state = load_state(self.layout.state_file)
        return Engine(self.layout, self.host, state, log=self.logs.append, **kw)

    def run_to_end(self, **kw):
        """落ちたら新しい起動として流し直し、落ちなくなるまで続ける。"""
        for _ in range(20):
            try:
                return self.engine(**kw).run()
            except Crash:
                continue
        self.fail("収束しませんでした")

    def db_version(self):
        return read_db(os.path.join(self.layout.shared_data, DB_NAMES[0]))


class SelectCandidateTest(WorldTest):
    def test_skips_red_and_pending_and_picks_newest_green(self):
        self.host.ci.update({self.c[1]: SUCCESS, self.c[2]: FAILURE, self.c[3]: PENDING})
        cand, skipped, undecided = select_candidate(self.host, self.state)
        self.assertEqual((cand, undecided), (self.c[1], False))
        self.assertEqual([s for s, _ in skipped], [self.c[3], self.c[2]])

    def test_unknown_stops_this_round(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.ci_unknown = True
        cand, _, undecided = select_candidate(self.host, self.state)
        self.assertEqual((cand, undecided), (None, True))
        self.assertEqual(self.engine().run(), "aborted")  # 終了コード 2。「反映する版が無い」の 0 と分ける

    def test_rejected_is_skipped_and_require_tip_waits(self):
        self.host.ci.update({self.c[1]: SUCCESS, self.c[2]: SUCCESS, self.c[3]: PENDING})
        self.state.rejected = [self.c[2]]
        self.assertEqual(select_candidate(self.host, self.state)[0], self.c[1])
        self.assertIsNone(select_candidate(self.host, self.state, require_tip=True)[0])

    def test_record_versions_ignore_comments_and_need_one_declaration(self):
        texts = {
            "backend/src/authority.rs": "// const RECORD_VERSION: u8 = 9;\nconst RECORD_VERSION: u8 = 1;\n",
            "frontend/web/src/server/activity-authority.ts":
                "/*\nconst RECORD_VERSION = 1;\n*/\nconst RECORD_VERSION = 2;\n",
        }
        host = unittest.mock.Mock()
        host.show_file.side_effect = lambda sha, path: texts[path]
        self.assertEqual(record_versions(host, "x"), (1, 2))
        texts["backend/src/authority.rs"] = "const RECORD_VERSION: u8 = 1;\nconst RECORD_VERSION: u8 = 2;\n"
        self.assertEqual(record_versions(host, "x")[0], None)

    def test_record_versions(self):
        self.assertTrue(record_versions_compatible(self.host, self.c[0], self.c[1])[0])
        self.host.versions[self.c[1]] = (2, 1)
        self.assertFalse(record_versions_compatible(self.host, self.c[0], self.c[1])[0])
        self.host.versions[self.c[1]] = (None, 1)
        self.assertFalse(record_versions_compatible(self.host, self.c[0], self.c[1])[0])


class DeployTest(WorldTest):
    def test_happy_path(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.assertEqual(self.engine().run(), "done")
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.current, st.previous), ("Idle", self.c[2], self.c[0]))
        self.assertIn(self.c[2], st.verified)
        self.assertEqual(self.layout.link_target_sha(), self.c[2])
        self.assertEqual(self.host.jobs, {"web": self.c[2], "backend": self.c[2]})
        self.assertEqual(self.db_version(), 2)
        with open(os.path.join(st.backup_dir, "manifest.json"), encoding="utf-8") as f:
            manifest = json.load(f)
        self.assertEqual(sorted(manifest), sorted(DB_NAMES))
        self.assertEqual(self.host.calls.count("bootout"), 2)

    def test_nothing_to_deploy(self):
        self.assertEqual(self.engine().run(), "idle")
        self.assertEqual(self.host.calls, ["fetch"])

    def test_rollback_restores_link_and_db(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        self.assertEqual(self.engine().run(), "rolled_back")
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.current), ("Idle", self.c[0]))
        self.assertIn(self.c[2], st.rejected)
        self.assertTrue(st.restored)
        self.assertEqual(self.layout.link_target_sha(), self.c[0])
        self.assertEqual(self.db_version(), 0)
        with open(os.path.join(st.backup_dir, "manifest.json"), encoding="utf-8") as f:
            manifest = json.load(f)
        for name in DB_NAMES:
            self.assertEqual(sha256_file(os.path.join(self.layout.shared_data, name)), manifest[name])
        self.assertEqual(self.engine().run(), "idle")  # 戻した版は選び直さない

    def test_halt_when_rollback_check_fails(self):
        self.host.ci[self.c[2]] = SUCCESS
        eng = self.engine()
        while eng.state.phase != "Verifying":
            eng.step()
        self.host.env_ok = False  # 確認の窓の間に環境が崩れ、戻したあとも直らない
        while eng.state.phase not in ("Idle", "Halted"):
            eng.step()
        self.assertEqual(eng.state.phase, "Halted")
        self.assertEqual(self.layout.link_target_sha(), self.c[0])
        self.assertEqual(load_state(self.layout.state_file).phase, "Halted")
        self.assertEqual(self.engine().run(), "halted")

    def test_preflight_failure_does_not_touch_jobs(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.env_ok = False
        self.assertEqual(self.engine().run(), "aborted")
        self.assertNotIn("bootout", self.host.calls)
        self.assertFalse(os.path.exists(self.layout.release(self.c[1])))
        self.assertEqual(load_state(self.layout.state_file).phase, "Idle")

    def test_build_failure_discards_the_directory(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.build_fail.add(self.c[1])
        self.assertEqual(self.engine().run(), "aborted")
        self.assertFalse(os.path.exists(self.layout.release(self.c[1])))
        self.assertNotIn("bootout", self.host.calls)

    def test_record_version_mismatch_is_refused_before_build(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.versions[self.c[1]] = (2, 2)
        self.assertEqual(self.engine().run(), "aborted")
        self.assertNotIn("build_release", self.host.calls)
        st = load_state(self.layout.state_file)
        self.assertEqual(st.rejected, [])
        self.assertEqual(st.phase, "Idle")

    def test_candidate_that_does_not_start_is_rolled_back(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.start_fail.add(self.c[2])
        self.assertEqual(self.engine().run(), "rolled_back")
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.current, st.rejected), ("Idle", self.c[0], [self.c[2]]))
        self.assertEqual(self.host.jobs, {"web": self.c[0], "backend": self.c[0]})
        self.assertEqual(self.db_version(), 0)

    def test_previous_that_does_not_start_halts(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.start_fail.update({self.c[2], self.c[0]})
        self.assertEqual(self.engine().run(), "halted")
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.current), ("Halted", self.c[0]))
        self.assertEqual(self.layout.link_target_sha(), self.c[0])

    def test_fallback_to_previous_that_does_not_start_halts(self):
        self.host.ci[self.c[1]] = SUCCESS
        eng = self.engine()
        while eng.state.phase != "Stopped":
            eng.step()
        os.remove(os.path.join(self.layout.release(self.c[1]), "data"))
        self.host.start_fail.add(self.c[0])
        self.assertEqual(eng.step(), "halted")
        self.assertEqual(self.engine().startup_problems(), [])

    def test_backup_and_restored_dbs_are_owner_only(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        self.assertEqual(self.engine().run(), "rolled_back")
        st = load_state(self.layout.state_file)
        for name in DB_NAMES:
            self.assertEqual(os.stat(os.path.join(st.backup_dir, name)).st_mode & 0o777, 0o600)
            self.assertEqual(os.stat(os.path.join(self.layout.shared_data, name)).st_mode & 0o777, 0o600)
        self.assertEqual(os.stat(st.backup_dir).st_mode & 0o777, 0o700)

    def test_wal_and_shm_are_moved_before_restore(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        eng = self.engine()
        while eng.state.phase != "RollingBack":
            eng.step()
        for name in DB_NAMES:
            for side in ("-wal", "-shm"):
                with open(os.path.join(self.layout.shared_data, name + side), "w") as f:
                    f.write("x")
        eng.step()
        left = [n for n in os.listdir(self.layout.shared_data) if n.endswith(("-wal", "-shm"))]
        self.assertEqual(left, [])
        failed = [d for d in os.listdir(self.layout.backups_dir) if "-failed-" in d]
        self.assertEqual(len(failed), 1)
        moved = os.listdir(os.path.join(self.layout.backups_dir, failed[0]))
        self.assertIn(DB_NAMES[0] + "-wal", moved)

    def test_missing_data_link_fails_before_switch(self):
        self.host.ci[self.c[1]] = SUCCESS
        eng = self.engine()
        while eng.state.phase != "Stopped":
            eng.step()
        os.remove(os.path.join(self.layout.release(self.c[1]), "data"))
        self.assertEqual(eng.step(), "aborted")
        self.assertEqual(self.layout.link_target_sha(), self.c[0])
        self.assertEqual(self.host.jobs, {"web": self.c[0], "backend": self.c[0]})
        self.assertEqual(load_state(self.layout.state_file).phase, "Idle")

    def assert_back_on_previous(self):
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.cand, st.current), ("Idle", "", self.c[0]))
        self.assertEqual(st.rejected, [])  # 落ちたのは候補のせいではない
        self.assertEqual(self.layout.link_target_sha(), self.c[0])
        self.assertEqual(self.host.jobs, {"web": self.c[0], "backend": self.c[0]})
        self.assertFalse(os.path.exists(self.layout.release(self.c[1])))

    def test_failure_before_swap_restarts_the_previous_version(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.fail_at["bootout"] = 2  # Web を止め、backend の止めで失敗する
        self.assertEqual(self.engine().run(), "aborted")
        self.assert_back_on_previous()
        self.assertTrue(any("付け替えの前に失敗しました" in line for line in self.logs))

    def test_failure_before_swap_is_saved_as_idle_even_if_the_candidate_cannot_be_removed(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.fail_at["bootout"] = 2
        self.host.fail_at["remove_release"] = 1  # 候補の版のディレクトリの片づけに失敗する
        self.assertEqual(self.engine().run(), "aborted")
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.cand), ("Idle", ""))  # 次の run が本番をもう一度止めない
        self.assertEqual(self.host.jobs, {"web": self.c[0], "backend": self.c[0]})
        self.assertEqual(self.host.calls.count("bootout"), 2)

    def test_failed_backup_before_swap_restarts_the_previous_version(self):
        self.host.ci[self.c[1]] = SUCCESS
        with unittest.mock.patch.object(Engine, "backup_dbs", side_effect=OSError("容量不足")):
            self.assertEqual(self.engine().run(), "aborted")
        self.assert_back_on_previous()

    def test_failure_at_stopped_before_swap_restarts_the_previous_version(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.advance("Stopped")
        self.assertEqual(self.host.jobs, {"web": None, "backend": None})
        with unittest.mock.patch("deploy_engine.swap_link", side_effect=OSError("付け替えに失敗")):
            self.assertEqual(self.engine().run(), "aborted")
        self.assert_back_on_previous()

    def test_failure_before_swap_halts_when_the_previous_version_does_not_start(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.fail_at["bootout"] = 2
        self.host.start_fail.add(self.c[0])
        self.assertEqual(self.engine().run(), "halted")
        self.assertEqual(load_state(self.layout.state_file).phase, "Halted")
        self.assertEqual(self.layout.link_target_sha(), self.c[0])

    def test_job_that_does_not_stop_is_not_restarted(self):
        from deploy_host import JobStopFailed
        self.host.ci[self.c[1]] = SUCCESS
        real_bootout = self.host.bootout

        def bootout(job):
            if job == "backend":
                raise JobStopFailed("消えません")
            real_bootout(job)
        self.host.bootout = bootout
        with self.assertRaises(JobStopFailed):
            self.engine().run()
        self.assertNotIn("restart_backend", self.host.calls)
        self.assertEqual(load_state(self.layout.state_file).phase, "Ready")

    def test_missing_e2e_deps_stops_before_touching_production(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.e2e_ok = False
        self.assertEqual(self.engine().run(), "aborted")
        self.assertNotIn("bootout", self.host.calls)
        self.assertEqual(load_state(self.layout.state_file).phase, "Idle")
        self.assertFalse(os.path.exists(self.layout.release(self.c[1])))

    def advance(self, phase):
        eng = self.engine()
        while eng.state.phase != phase:
            eng.step()
        return eng

    def test_missing_db_stops_before_start(self):
        self.host.ci[self.c[1]] = SUCCESS
        eng = self.engine()
        while eng.state.phase != "Stopped":
            eng.step()
        os.remove(os.path.join(self.layout.shared_data, DB_NAMES[1]))
        with self.assertRaises(NeedsHuman):
            eng.step()
        self.assertEqual(self.host.jobs, {"web": None, "backend": None})
        self.assertEqual(load_state(self.layout.state_file).phase, "Stopped")


class ResumeTest(WorldTest):
    CRASH_POINTS = [("create_release", 1), ("build_release", 1), ("prod_check", 1), ("bootout", 1),
                    ("bootout", 2), ("restart_backend", 1), ("restart_web", 1), ("prod_check", 2),
                    ("prod_check", 3)]

    def test_crash_anywhere_on_success_converges(self):
        for name, nth in self.CRASH_POINTS:
            with self.subTest(crash=(name, nth)):
                self.setUp()
                self.host.ci[self.c[1]] = SUCCESS
                self.host.crash_at[name] = nth
                self.assertEqual(self.run_to_end(), "done")
                st = load_state(self.layout.state_file)
                self.assertEqual((st.phase, st.current), ("Idle", self.c[1]))
                self.assertEqual(self.host.jobs, {"web": self.c[1], "backend": self.c[1]})

    def test_crash_anywhere_on_rollback_converges(self):
        for name, nth in self.CRASH_POINTS + [("bootout", 3), ("bootout", 4), ("restart_backend", 2),
                                              ("restart_web", 2)]:
            with self.subTest(crash=(name, nth)):
                self.setUp()
                self.host.ci[self.c[2]] = SUCCESS
                self.host.healthy[self.c[2]] = False
                self.host.crash_at[name] = nth
                self.assertEqual(self.run_to_end(), "rolled_back")
                st = load_state(self.layout.state_file)
                self.assertEqual((st.phase, st.current), ("Idle", self.c[0]))
                self.assertEqual(self.db_version(), 0)

    def advance_to(self, phase):
        eng = self.engine()
        while eng.state.phase != phase:
            eng.step()
        return eng

    def test_reboot_at_stopped_before_swap_retakes_backup(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.advance_to("Stopped")
        first = load_state(self.layout.state_file).backup_dir
        self.host.jobs = {"web": self.c[0], "backend": self.c[0]}  # RunAtLoad が前の版を起こした
        self.host.clock += 60
        eng = self.engine()
        self.assertEqual(eng.step(), "continue")
        self.assertEqual(eng.state.phase, "Ready")
        eng.step()
        self.assertNotEqual(eng.state.backup_dir, first)
        self.assertEqual(self.engine().run(), "done")

    def test_stopped_with_link_at_cand_keeps_backup(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.crash_at["restart_web"] = 1  # 候補の backend を起こしたあとで落ちる
        with self.assertRaises(Crash):
            self.engine().run()
        st = load_state(self.layout.state_file)
        self.assertEqual(st.phase, "Stopped")
        self.assertEqual(self.layout.link_target_sha(), self.c[2])
        digest = sha256_file(os.path.join(st.backup_dir, DB_NAMES[0]))
        eng = self.engine()
        eng.step()
        self.assertEqual(eng.state.phase, "Verifying")
        self.assertEqual(eng.state.backup_dir, st.backup_dir)
        self.assertEqual(sha256_file(os.path.join(st.backup_dir, DB_NAMES[0])), digest)
        self.assertEqual(read_db(os.path.join(st.backup_dir, DB_NAMES[0])), 0)

    def test_reboot_at_rolling_back_restarts_from_stop(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        self.advance_to("RollingBack")
        self.host.jobs = {"web": self.c[2], "backend": self.c[2]}
        self.assertEqual(self.engine().run(), "rolled_back")
        self.assertEqual(self.db_version(), 0)

    def crash_after_move(self):
        """DB を failed へ移したあと、退避を写し戻す前に落ちる。"""
        original = Engine.restore_dbs

        def boom(engine):
            Engine.restore_dbs = original
            raise Crash("restore_dbs")
        Engine.restore_dbs = boom
        self.addCleanup(setattr, Engine, "restore_dbs", original)

    def test_resume_after_move_before_restore(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        self.advance_to("RollingBack")
        self.crash_after_move()
        with self.assertRaises(Crash):
            self.engine().run()
        self.assertEqual(self.engine().startup_problems(), [])
        self.assertEqual(self.engine().run(), "rolled_back")

    def test_stale_restored_from_previous_rollback_is_reset(self):
        self.host.ci[self.c[1]] = SUCCESS
        self.host.healthy[self.c[1]] = False
        self.assertEqual(self.engine().run(), "rolled_back")
        self.assertTrue(load_state(self.layout.state_file).restored)
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        self.advance_to("RollingBack")
        self.assertFalse(load_state(self.layout.state_file).restored)
        self.crash_after_move()
        with self.assertRaises(Crash):
            self.engine().run()
        self.assertEqual(self.engine().run(), "rolled_back")

    def test_restored_true_with_link_at_cand(self):
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        eng = self.advance_to("RollingBack")
        st = eng.state
        st.restored = True  # 手順 5 のあと、手順 6 の付け替えの前に落ちた
        save_state(self.layout.state_file, st)
        self.assertEqual(self.layout.link_target_sha(), self.c[2])
        self.crash_after_move()
        with self.assertRaises(Crash):
            self.engine().run()
        self.assertFalse(load_state(self.layout.state_file).restored)
        self.assertEqual(self.engine().run(), "rolled_back")
        self.assertEqual(self.db_version(), 0)


class StartupCheckTest(WorldTest):
    def test_link_to_unexpected_release_stops(self):
        d = self.layout.release(self.c[3])
        self.host.create_release(self.c[3], d, None)
        os.remove(self.layout.app_link)
        os.symlink(d, self.layout.app_link)
        with self.assertRaises(NeedsHuman):
            self.engine().run()

    def test_dirty_worktree_and_non_link_stop(self):
        self.host.dirty.add(self.c[0])
        with self.assertRaises(NeedsHuman):
            self.engine().run()
        self.host.dirty.clear()
        os.remove(self.layout.app_link)
        os.mkdir(self.layout.app_link)
        with self.assertRaises(NeedsHuman):
            self.engine().run()

    def test_accepted_targets_per_phase(self):
        s = State(phase="Idle", current="cur", previous="prev", cand="cand")
        eng = Engine(self.layout, self.host, s)
        table = {"Idle": {"cur"}, "Ready": {"prev"}, "Stopped": {"prev", "cand"}, "Verifying": {"cand"},
                 "RollingBack": {"cand", "prev"}, "RollbackVerifying": {"prev"}, "Halted": {"prev"}}
        for phase, want in table.items():
            s.phase = phase
            self.assertEqual(eng.accepted_link_targets(), want, phase)


class MigrateTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="deploy-migrate-")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.layout, self.host, _ = build_world(os.path.join(self.tmp, "w"))
        # build_world の置き場を捨て、いまの形（チェックアウトの中に data と設定がある）を作り直す。
        shutil.rmtree(self.layout.root)
        os.remove(self.layout.app_link)
        old = self.layout.app_link
        os.makedirs(os.path.join(old, "data"))
        for name in DB_NAMES:
            write_db(os.path.join(old, "data", name), 0)
        with open(os.path.join(old, "taktdash.config.json"), "w") as f:
            f.write("{}\n")
        with open(os.path.join(old, ".fake-head"), "w") as f:
            f.write("deploy-merge")
        self.host.jobs = {"web": "deploy-merge", "backend": "deploy-merge"}
        self.sha = self.host.commits[0]

    def test_success_creates_state_and_link(self):
        self.assertTrue(migrate(self.layout, self.host, self.sha, log=lambda line: None))
        self.assertEqual(self.layout.link_target_sha(), self.sha)
        st = load_state(self.layout.state_file)
        self.assertEqual((st.phase, st.current, st.verified), ("Idle", self.sha, [self.sha]))
        self.assertTrue(os.path.isfile(os.path.join(self.layout.shared_data, DB_NAMES[0])))
        self.assertTrue(os.path.isdir(self.layout.app_link + ".pre-302"))
        backups = [n for n in os.listdir(os.path.dirname(self.layout.app_link)) if "-backup-" in n]
        self.assertEqual(len(backups), 1)
        self.assertEqual(Engine(self.layout, self.host, st).startup_problems(), [])
        with self.assertRaises(NeedsHuman):
            migrate(self.layout, self.host, self.sha, log=lambda line: None)

    def test_failure_puts_everything_back(self):
        self.host.healthy[self.sha] = False
        self.assertFalse(migrate(self.layout, self.host, self.sha, deadline_sec=60, log=lambda line: None))
        self.assertFalse(os.path.islink(self.layout.app_link))
        self.assertTrue(os.path.isfile(os.path.join(self.layout.app_link, "data", DB_NAMES[0])))
        self.assertTrue(os.path.isfile(os.path.join(self.layout.app_link, "taktdash.config.json")))
        self.assertFalse(os.path.exists(self.layout.state_file))
        self.assertTrue(self.host.job_running("backend"))

    def test_short_sha_is_resolved_to_the_full_sha(self):
        self.assertTrue(migrate(self.layout, self.host, self.sha[:7], log=lambda line: None))
        self.assertEqual(load_state(self.layout.state_file).current, self.sha)
        self.assertEqual(self.layout.link_target_sha(), self.sha)
        self.assertIsNone(self.host.resolve_sha("zzzzzzz"))

    def test_exception_midway_is_undone(self):
        self.host.fail_at["restart_backend"] = 1
        self.assertFalse(migrate(self.layout, self.host, self.sha, log=lambda line: None))
        self.assertFalse(os.path.islink(self.layout.app_link))
        self.assertTrue(os.path.isfile(os.path.join(self.layout.app_link, "data", DB_NAMES[0])))
        self.assertFalse(os.path.exists(self.layout.app_link + ".pre-302"))
        self.assertEqual(self.host.jobs, {"web": "deploy-merge", "backend": "deploy-merge"})

    def test_failed_state_save_is_undone(self):
        with unittest.mock.patch("deploy_migrate.save_state", side_effect=OSError("容量不足")):
            self.assertFalse(migrate(self.layout, self.host, self.sha, log=lambda line: None))
        self.assertFalse(os.path.islink(self.layout.app_link))
        self.assertFalse(os.path.exists(self.layout.state_file))
        self.assertTrue(os.path.isfile(os.path.join(self.layout.app_link, "data", DB_NAMES[0])))

    def test_db_written_by_the_new_version_is_restored(self):
        sha = self.host.commits[2]  # 起動で DB のスキーマを 2 へ進める版
        self.host.healthy[sha] = False
        lines = []
        self.assertFalse(migrate(self.layout, self.host, sha, deadline_sec=60, log=lines.append))
        self.assertEqual(read_db(os.path.join(self.layout.app_link, "data", DB_NAMES[0])), 0)
        self.assertEqual(sum("sha256 は退避と一致しました" in line for line in lines), len(DB_NAMES))
        failed = [n for n in os.listdir(self.layout.backups_dir) if "-failed-" in n]
        self.assertEqual(len(failed), 1)

    def test_failed_bootout_is_undone(self):
        self.host.fail_at["bootout"] = 2  # web は止まり、backend の bootout で失敗する
        self.assertFalse(migrate(self.layout, self.host, self.sha, log=lambda line: None))
        self.assertEqual(self.host.jobs, {"web": "deploy-merge", "backend": "deploy-merge"})
        self.assertFalse(os.path.islink(self.layout.app_link))

    def test_release_check_failure_is_undone_before_the_link(self):
        self.host.bad_codesign.add(self.sha)
        self.assertFalse(migrate(self.layout, self.host, self.sha, log=lambda line: None))
        self.assertEqual(self.host.calls.count("restart_backend"), 1)  # 元へ戻すときの1回だけ
        self.assertEqual(self.host.jobs, {"web": "deploy-merge", "backend": "deploy-merge"})
        self.assertTrue(os.path.isfile(os.path.join(self.layout.app_link, "taktdash.config.json")))
        self.assertFalse(os.path.exists(self.layout.state_file))

    def test_build_failure_does_not_touch_production(self):
        self.host.build_fail.add(self.sha)
        with self.assertRaises(NeedsHuman):
            migrate(self.layout, self.host, self.sha, log=lambda line: None)
        self.assertNotIn("bootout", self.host.calls)
        self.assertTrue(os.path.isdir(os.path.join(self.layout.app_link, "data")))


class CommandTest(WorldTest):
    def args(self, *argv):
        return parse_args(["--root", self.layout.root, "--app-link", self.layout.app_link] + list(argv))

    def test_labels_and_plist_dir_can_be_overridden(self):
        from deploy import make_host
        args = self.args("--label-backend", "x.backend", "--label-web", "x.web", "--plist-dir", "/p", "status")
        host = make_host(args, self.layout, self.logs.append)
        self.assertEqual(host.labels, {"backend": "x.backend", "web": "x.web"})
        self.assertEqual(host.plists, {"backend": "/p/x.backend.plist", "web": "/p/x.web.plist"})
        default = make_host(self.args("status"), self.layout, self.logs.append)
        self.assertEqual(default.labels["backend"], "com.ideoplus.taktdash-backend")

    def test_plist_dir_is_made_absolute_and_missing_plists_are_refused(self):
        from deploy import make_host
        cwd = os.getcwd()
        self.addCleanup(os.chdir, cwd)
        os.chdir(self.tmp)
        host = make_host(self.args("--plist-dir", "agents", "status"), self.layout, self.logs.append)
        self.assertEqual(host.plists["web"], os.path.join(os.path.realpath(self.tmp), "agents",
                                                          "com.ideoplus.taktdash-web.plist"))
        self.host.plists = {"web": os.path.join(self.tmp, "none.plist")}
        args = self.args("--base-url", "http://127.0.0.1:3000", "run")
        self.assertEqual(command(args, self.layout, self.host, self.logs.append), 3)
        self.assertNotIn("bootout", self.host.calls)

    def test_resume_with_other_jobs_is_refused(self):
        args = self.args("--base-url", "http://127.0.0.1:3000", "run")
        self.assertEqual(command(args, self.layout, self.host, self.logs.append), 0)
        stored = load_state(self.layout.state_file).jobs
        self.assertEqual(stored["labels"], {"web": "fake.web", "backend": "fake.backend"})
        self.host.labels = {"web": "com.ideoplus.taktdash-web", "backend": "com.ideoplus.taktdash-backend"}
        self.host.ci[self.c[1]] = SUCCESS
        self.assertEqual(command(args, self.layout, self.host, self.logs.append), 3)
        self.assertNotIn("bootout", self.host.calls)

    def test_run_without_base_url_needs_human(self):
        self.assertEqual(command(self.args("run"), self.layout, self.host, self.logs.append), 3)
        self.assertEqual(command(self.args("migrate", "--sha", self.c[1]), self.layout, self.host,
                                 self.logs.append), 3)
        self.assertNotIn("bootout", self.host.calls)

    def test_run_exit_codes(self):
        self.host.ci[self.c[1]] = SUCCESS
        args = self.args("--base-url", "http://127.0.0.1:3000", "run")
        self.assertEqual(command(args, self.layout, self.host, self.logs.append), 0)
        self.host.ci[self.c[2]] = SUCCESS
        self.host.healthy[self.c[2]] = False
        self.assertEqual(command(args, self.layout, self.host, self.logs.append), 1)
        self.host.ci[self.c[3]] = SUCCESS
        self.host.env_ok = False
        self.assertEqual(command(args, self.layout, self.host, self.logs.append), 2)

    def run_command(self):
        lines = []
        rc = command(self.args("--base-url", "http://127.0.0.1:3000", "run"), self.layout, self.host, lines.append)
        return rc, lines

    def test_run_reports_a_fresh_deploy_from_idle_first(self):
        rc, lines = self.run_command()
        self.assertEqual(rc, 0)
        self.assertIn("段 Idle から新しい反映を始めます", lines[0])
        self.assertIn(self.c[0], lines[0])

    def test_run_reports_a_continuation_first(self):
        self.host.ci[self.c[1]] = SUCCESS
        eng = self.engine()
        while eng.state.phase != "Ready":
            eng.step()
        rc, lines = self.run_command()
        self.assertEqual(rc, 0)
        self.assertIn("前の反映の続きを、段 Ready から行います", lines[0])
        self.assertIn("新しい反映ではありません", lines[0])
        self.assertIn("候補 %s" % self.c[1], lines[0])
        self.assertNotIn("候補: ", "".join(lines))  # 候補を選び直さない

    def halt(self):
        st = load_state(self.layout.state_file)
        st.phase = "Halted"
        st.previous = self.c[0]
        save_state(self.layout.state_file, st)

    def test_run_in_halted_points_to_resolve(self):
        self.halt()
        rc, lines = self.run_command()
        self.assertEqual(rc, 3)
        self.assertIn("段 Halted です", lines[0])
        self.assertIn("resolve", lines[0])
        self.assertNotIn("bootout", self.host.calls)
        self.assertEqual(load_state(self.layout.state_file).phase, "Halted")

    def test_run_in_halted_points_to_resolve_before_the_startup_check(self):
        self.halt()
        os.remove(os.path.join(self.layout.shared_data, DB_NAMES[1]))
        lines = []
        with self.assertRaises(NeedsHuman):
            command(self.args("--base-url", "http://127.0.0.1:3000", "run"), self.layout, self.host, lines.append)
        self.assertIn("resolve", lines[0])

    def test_unreject_and_resolve(self):
        st = load_state(self.layout.state_file)
        st.rejected = [self.c[1]]
        st.phase = "Halted"
        st.previous = self.c[0]
        save_state(self.layout.state_file, st)
        self.assertEqual(command(self.args("unreject", "0000000"), self.layout, self.host, self.logs.append), 3)
        self.assertEqual(command(self.args("unreject", self.c[1][:7]), self.layout, self.host, self.logs.append), 0)
        self.assertEqual(load_state(self.layout.state_file).rejected, [])
        resolve = self.args("--base-url", "http://127.0.0.1:3000", "--deadline", "60", "resolve")
        self.host.env_ok = False
        self.assertEqual(command(resolve, self.layout, self.host, self.logs.append), 3)
        self.host.env_ok = True
        self.assertEqual(command(resolve, self.layout, self.host, self.logs.append), 0)
        self.assertEqual(load_state(self.layout.state_file).phase, "Idle")


class RealHostTest(unittest.TestCase):
    """本物の host の、外のコマンドを呼ばない部分（結果の束ね方・問い合わせ・launchctl の読み方）。"""

    def host(self, urls):
        from deploy_host import RealHost
        layout, _, _ = build_world(tempfile.mkdtemp(prefix="deploy-real-"))
        self.addCleanup(shutil.rmtree, os.path.dirname(layout.root))
        return RealHost(layout, origin_url="x", labels={"web": "w", "backend": "b"}, plists={},
                        prod_check_cmd=["prod_check"], base_urls=urls, log=lambda line: None)

    def run_codes(self, host, codes, **kw):
        results = iter(codes)
        seen = []

        def fake_run(args, **_):
            seen.append(args)
            return subprocess.CompletedProcess(args, next(results), stdout="report", stderr="")
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=fake_run):
            return host.prod_check("f" * 40, **kw), seen

    def test_prod_check_takes_the_worst_result(self):
        host = self.host(["http://127.0.0.1:3000", "http://10.0.0.2:3000", "http://100.64.0.1:3000"])
        self.assertEqual(self.run_codes(host, [0, 0, 0])[0], 0)
        self.assertEqual(self.run_codes(host, [0, 2, 0])[0], 2)
        self.assertEqual(self.run_codes(host, [2, 1, 0])[0], 1)
        rc, seen = self.run_codes(host, [0], with_e2e=True)
        self.assertEqual((rc, len(seen)), (0, 1))
        self.assertIn("--with-e2e", seen[0])
        self.assertIn("--expect-commit", seen[0])
        self.assertEqual(self.host([]).prod_check("f" * 40), 2)

    def test_ci_status_uses_push_runs_and_fails_closed(self):
        host = self.host([])
        with unittest.mock.patch.object(host, "_gh_json", side_effect=[RUNS_608, JOBS_608]) as gh:
            self.assertEqual(host.ci_status("608"), SUCCESS)
        self.assertIn("event=push&branch=main", gh.call_args_list[0].args[0])
        self.assertIn("/attempts/1/jobs", gh.call_args_list[1].args[0])
        with unittest.mock.patch.object(host, "_gh_json", return_value=None):
            self.assertEqual(host.ci_status("608"), UNKNOWN)

    def restart_web(self, printed, bootstrap_codes):
        host = self.host([])
        host.plists = {"web": "/p/web.plist"}
        codes = iter(bootstrap_codes)
        calls = []

        def fake_run(args, **_):
            if args[0] == "plutil":
                return subprocess.CompletedProcess(args, 0, stdout=self.plist_label, stderr="")
            calls.append(args[:2])
            rc = next(codes) if args[1] == "bootstrap" else 0
            return subprocess.CompletedProcess(args, rc, stdout="", stderr="")
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=fake_run), \
                unittest.mock.patch("deploy_host.time.sleep"), \
                unittest.mock.patch.object(host, "_print", side_effect=printed):
            return host.restart_web(), calls

    RUNNING = "\tpid = 10\n\tlast exit code = (never exited)\n"
    plist_label = "w"

    def test_restart_web_refuses_a_plist_with_another_label(self):
        self.plist_label = "com.ideoplus.taktdash-web"
        ok, calls = self.restart_web(["loaded"], [0])
        self.assertFalse(ok)
        self.assertEqual(calls, [])  # 止めも起こしもしない

    def test_restart_web_boots_out_a_loaded_job_first(self):
        ok, calls = self.restart_web(["loaded", None, self.RUNNING, self.RUNNING], [0])
        self.assertTrue(ok)
        self.assertEqual(calls, [["launchctl", "bootout"], ["launchctl", "bootstrap"]])

    def test_restart_web_retries_bootstrap(self):
        ok, calls = self.restart_web([None, self.RUNNING, self.RUNNING], [5, 5, 0])
        self.assertTrue(ok)
        self.assertEqual(calls.count(["launchctl", "bootstrap"]), 3)
        ok, _ = self.restart_web([None], [5] * 10)
        self.assertFalse(ok)

    def test_restart_web_rejects_a_changed_pid_or_an_exit(self):
        changed = "\tpid = 11\n\tlast exit code = (never exited)\n"
        self.assertFalse(self.restart_web([None, self.RUNNING, changed], [0])[0])
        exited = "\tpid = 10\n\tlast exit code = 78\n"
        self.assertFalse(self.restart_web([None, self.RUNNING, exited], [0])[0])

    SIGTERMED = "\tstate = SIGTERMed\n\tpid = 10\n"

    def bootout(self, printed, rc):
        """launchctl bootout が rc を返す（check=True なら本物と同じく例外にする）。_print の呼び出しの数と sleep の数を返す。"""
        host = self.host([])
        calls = []

        def fake_run(args, check=False, **_):
            calls.append(args[:2])
            code = rc if args[:2] == ["launchctl", "bootout"] else 0
            if check and code != 0:
                raise subprocess.CalledProcessError(code, args)
            return subprocess.CompletedProcess(args, code, stdout="", stderr="")
        printer = unittest.mock.Mock(side_effect=printed)
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=fake_run), \
                unittest.mock.patch("deploy_host.time.sleep") as sleep, \
                unittest.mock.patch.object(host, "_print", printer):
            host.bootout("backend")
        return printer.call_count, sleep.call_count, calls

    def test_bootout_that_returns_no_such_process_after_the_job_is_gone(self):
        prints, _, calls = self.bootout(["loaded", None], 3)
        self.assertEqual(calls, [["launchctl", "bootout"]])
        self.assertEqual(prints, 2)

    def test_bootout_waits_until_the_job_is_gone(self):
        prints, sleeps, _ = self.bootout(["loaded", self.SIGTERMED, self.SIGTERMED, None], 0)
        self.assertEqual((prints, sleeps), (4, 2))

    def test_bootout_of_a_job_that_is_not_loaded_does_nothing(self):
        prints, sleeps, calls = self.bootout([None], 0)
        self.assertEqual((prints, sleeps, calls), (1, 0, []))

    def test_bootout_that_never_goes_away_raises(self):
        from deploy_host import BOOTOUT_POLLS, JobStopFailed
        host = self.host([])
        with unittest.mock.patch("deploy_host.subprocess.run",
                                 side_effect=lambda args, **_: subprocess.CompletedProcess(args, 0)), \
                unittest.mock.patch("deploy_host.time.sleep") as sleep, \
                unittest.mock.patch.object(host, "_print", return_value=self.SIGTERMED):
            with self.assertRaises(JobStopFailed):
                host.bootout("backend")
        self.assertEqual(sleep.call_count, BOOTOUT_POLLS)

    BACKEND_LABEL = "b"

    def restart_backend(self, printed, label=BACKEND_LABEL, program="BINARY", program_arguments=None, codesign_rc=0):
        """plutil・codesign・launchctl・スクリプトを差し替えて restart_backend を流す。呼び出しの並びを返す。"""
        host = self.host([])
        host.plists = {"backend": "/p/backend.plist"}
        binary = os.path.join(host.layout.app_link, "target", "debug", "takt-dash-backend")
        os.makedirs(os.path.dirname(binary), exist_ok=True)
        with open(binary, "w") as f:
            f.write("bin")
        def resolve(v):
            return v.replace("BINARY", binary) if isinstance(v, str) else v
        values = {"Label": label, "Program": resolve(program), "ProgramArguments.0": resolve(program_arguments)}
        calls = []
        printer = unittest.mock.Mock(side_effect=printed)

        def fake_run(args, check=False, **_):
            if args[0] == "plutil":
                key = args[2]
                calls.append("plutil:" + key)
                value = values[key]
                return subprocess.CompletedProcess(args, 0 if value is not None else 1, stdout=value or "", stderr="")
            if args[0] == "codesign":
                calls.append("codesign")
                return subprocess.CompletedProcess(args, codesign_rc, stdout="", stderr="")
            if args[:2] == ["launchctl", "bootout"]:
                calls.append("bootout")
            elif args[0].endswith("deploy-backend.sh"):
                calls.append("script after %d prints" % printer.call_count)
            else:
                calls.append(" ".join(args[:2]))
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=fake_run), \
                unittest.mock.patch("deploy_host.time.sleep"), \
                unittest.mock.patch.object(host, "_print", printer):
            return host.restart_backend(), calls

    def test_restart_backend_boots_out_a_loaded_backend_before_the_script(self):
        ok, calls = self.restart_backend(["loaded", self.SIGTERMED, None])
        self.assertTrue(ok)
        self.assertEqual(calls, ["plutil:Label", "plutil:Program", "codesign", "bootout", "script after 3 prints"])

    def test_restart_backend_reads_program_arguments_when_program_is_absent(self):
        ok, calls = self.restart_backend([None], program=None, program_arguments="BINARY")
        self.assertTrue(ok)
        self.assertEqual(calls, ["plutil:Label", "plutil:Program", "plutil:ProgramArguments.0", "codesign",
                                 "script after 1 prints"])

    def test_restart_backend_refuses_a_plist_with_another_label(self):
        ok, calls = self.restart_backend(["loaded"], label="com.ideoplus.taktdash-backend")
        self.assertFalse(ok)
        self.assertEqual(calls, ["plutil:Label"])  # 止めも起こしもしない

    def test_restart_backend_compares_plist_values_as_the_script_does(self):
        # スクリプトの $(...) は終わりの改行だけを落とし、Program を読めたときは ProgramArguments へ進まない。
        # 確かめをそれより緩くすると、bootout のあとでスクリプトが断り、backend が止まったまま残る。
        for kw in ({"label": "b "}, {"program": "BINARY "}, {"program": " ", "program_arguments": "BINARY"}):
            with self.subTest(**kw):
                ok, calls = self.restart_backend(["loaded", None], **kw)
                self.assertFalse(ok)
                self.assertNotIn("bootout", calls)
        ok, calls = self.restart_backend([None], label="b\n", program="BINARY\n")
        self.assertTrue(ok)  # 終わりの改行は、スクリプトの $(...) と同じく落とす

    def test_restart_backend_refuses_a_plist_with_another_program_or_bad_signature(self):
        for kw in ({"program": "/elsewhere/takt-dash-backend"}, {"codesign_rc": 1},
                   {"program": None, "program_arguments": None}):
            with self.subTest(**kw):
                ok, calls = self.restart_backend(["loaded"], **kw)
                self.assertFalse(ok)
                self.assertNotIn("bootout", calls)
                self.assertFalse([c for c in calls if c.startswith("script")])

    def test_job_running_reads_the_pid(self):
        host = self.host([])
        with unittest.mock.patch.object(host, "_print", return_value="\tstate = running\n\tpid = 4242\n"):
            self.assertTrue(host.job_running("web"))
        with unittest.mock.patch.object(host, "_print", return_value="\tstate = waiting\n"):
            self.assertFalse(host.job_running("web"))
        with unittest.mock.patch.object(host, "_print", return_value=None):
            self.assertFalse(host.job_running("web"))


class AlignPlistKeysTest(unittest.TestCase):
    """plist の鍵を揃える処理（docs/design/issue-576.md §2.2・§2.5）。一時ディレクトリの plist だけを使う。"""

    LABEL = "com.example.taktdash-web"
    KEYS = {"ProcessType": "Standard"}

    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="deploy-plist-")
        self.addCleanup(shutil.rmtree, self.dir)
        self.agents = os.path.join(self.dir, "LaunchAgents")
        os.makedirs(self.agents)
        self.backup_dir = os.path.join(self.dir, "state", "backups", "launchd")
        self.path = os.path.join(self.agents, self.LABEL + ".plist")
        # 試験の作り物の値も文字のまま置かず、実行時につなぐ。
        self.secret = "-".join(["dummy", "env", "value", str(os.getpid())])
        self.logs = []

    def write(self, fmt=plistlib.FMT_XML, **overrides):
        data = {"Label": self.LABEL, "ProgramArguments": ["/bin/web", "--port", "3000"],
                "EnvironmentVariables": {"TAKTDASH_DUMMY": self.secret}, "KeepAlive": True,
                "ProcessType": "Background", "WorkingDirectory": "/srv/app"}
        data.update(overrides)
        with open(self.path, "wb") as f:
            plistlib.dump(data, f, fmt=fmt, sort_keys=False)
        os.chmod(self.path, 0o600)

    def read_bytes(self, path):
        with open(path, "rb") as f:
            return f.read()

    def align(self, label=LABEL):
        from deploy_host import align_plist_keys
        return align_plist_keys(self.path, label, self.KEYS, self.backup_dir, self.logs.append)

    def backups(self):
        return sorted(os.listdir(self.backup_dir)) if os.path.isdir(self.backup_dir) else []

    def assert_secret_not_logged(self):
        self.assertTrue(self.logs)
        self.assertFalse([line for line in self.logs if self.secret in line])

    def test_only_the_job_plist_keys_change_and_the_original_is_backed_up(self):
        from deploy_host import JOB_PLIST_KEYS, PLIST_CHANGED
        self.assertEqual(self.KEYS, JOB_PLIST_KEYS["web"])
        self.write()
        original = self.read_bytes(self.path)
        before = plistlib.loads(original)
        self.assertEqual(self.align(), PLIST_CHANGED)
        after = plistlib.loads(self.read_bytes(self.path))
        self.assertEqual(set(after), set(before))  # 足されも消されもしない
        changed = {k for k in before if before[k] != after[k]}
        self.assertEqual(changed, set(JOB_PLIST_KEYS["web"]))
        self.assertEqual(after["ProcessType"], "Standard")
        self.assertEqual(after["EnvironmentVariables"], {"TAKTDASH_DUMMY": self.secret})
        self.assertTrue(self.read_bytes(self.path).startswith(b"<?xml"))
        self.assertEqual(os.stat(self.path).st_mode & 0o777, 0o600)
        [name] = self.backups()
        self.assertRegex(name, r"^\d{8}T\d{6}Z-" + self.LABEL.replace(".", r"\.") + r"\.plist$")
        backup = os.path.join(self.backup_dir, name)
        self.assertEqual(self.read_bytes(backup), original)
        self.assertEqual(os.stat(backup).st_mode & 0o777, 0o600)
        self.assertEqual(os.stat(self.backup_dir).st_mode & 0o777, 0o700)
        self.assertEqual(sorted(os.listdir(self.agents)), [self.LABEL + ".plist"])
        self.assert_secret_not_logged()
        self.assertTrue(any("Background" in line and "Standard" in line for line in self.logs))

    def test_binary_plist_stays_binary(self):
        from deploy_host import PLIST_CHANGED
        self.write(fmt=plistlib.FMT_BINARY)
        self.assertEqual(self.align(), PLIST_CHANGED)
        raw = self.read_bytes(self.path)
        self.assertEqual(raw[:8], b"bplist00")
        self.assertEqual(plistlib.loads(raw)["ProcessType"], "Standard")

    def test_already_aligned_plist_is_left_untouched(self):
        from deploy_host import PLIST_UNCHANGED
        self.write(ProcessType="Standard")
        os.utime(self.path, (1_000_000_000, 1_000_000_000))
        self.assertEqual(self.align(), PLIST_UNCHANGED)
        self.assertEqual(os.stat(self.path).st_mtime, 1_000_000_000)
        self.assertEqual(self.backups(), [])

    def test_missing_key_is_added(self):
        from deploy_host import PLIST_CHANGED
        self.write()
        data = plistlib.loads(self.read_bytes(self.path))
        del data["ProcessType"]
        with open(self.path, "wb") as f:
            plistlib.dump(data, f, sort_keys=False)
        self.assertEqual(self.align(), PLIST_CHANGED)
        self.assertEqual(plistlib.loads(self.read_bytes(self.path))["ProcessType"], "Standard")

    def test_second_run_is_unchanged(self):
        from deploy_host import PLIST_CHANGED, PLIST_UNCHANGED
        self.write()
        self.assertEqual(self.align(), PLIST_CHANGED)
        aligned = self.read_bytes(self.path)
        self.assertEqual(self.align(), PLIST_UNCHANGED)
        self.assertEqual(self.read_bytes(self.path), aligned)
        self.assertEqual(len(self.backups()), 1)

    def test_unreadable_plist_is_left_as_is(self):
        for broken in [b"not a plist", b'<?xml version="1.0"?><plist><dict><key>Label</key>']:
            with self.subTest(broken=broken):
                with open(self.path, "wb") as f:
                    f.write(broken)
                self.assertIsNone(self.align())
                self.assertEqual(self.read_bytes(self.path), broken)
                self.assertEqual(sorted(os.listdir(self.agents)), [self.LABEL + ".plist"])
                self.assertEqual(self.backups(), [])
        os.remove(self.path)
        self.assertIsNone(self.align())
        self.assertEqual(os.listdir(self.agents), [])

    def test_plist_with_another_label_is_not_written(self):
        self.write()
        original = self.read_bytes(self.path)
        self.assertIsNone(self.align(label="com.example.other"))
        self.assertEqual(self.read_bytes(self.path), original)
        self.assertEqual(self.backups(), [])
        self.assert_secret_not_logged()

    def failing_replace_of(self, target, sources):
        real_replace = os.replace

        def replace(src, dst):
            if dst != target:
                return real_replace(src, dst)
            sources.append(src)
            self.assertTrue(os.path.exists(src))
            raise PermissionError(13, "Permission denied")
        return unittest.mock.patch("deploy_host.os.replace", side_effect=replace)

    def test_failed_write_leaves_the_original_and_no_temp_file(self):
        self.write()
        original = self.read_bytes(self.path)
        sources = []
        with self.failing_replace_of(self.path, sources):
            self.assertIsNone(self.align())
        [tmp] = sources
        self.assertEqual(os.path.dirname(tmp), self.agents)
        self.assertFalse(tmp.endswith(".plist"))  # 残っても launchd がログインで読み込まない名前
        self.assertFalse(os.path.exists(tmp))
        self.assertEqual(self.read_bytes(self.path), original)
        self.assertEqual(sorted(os.listdir(self.agents)), [self.LABEL + ".plist"])
        self.assert_secret_not_logged()

    def test_failed_backup_leaves_no_partial_backup_and_does_not_write(self):
        self.write()
        original = self.read_bytes(self.path)
        sources = []
        with unittest.mock.patch("deploy_host.time.strftime", return_value="20261207T000000Z"):
            target = os.path.join(self.backup_dir, "20261207T000000Z-%s.plist" % self.LABEL)
            with self.failing_replace_of(target, sources):
                self.assertIsNone(self.align())
        self.assertEqual(len(sources), 1)
        self.assertEqual(os.listdir(self.backup_dir), [])  # 途中の退避も一時ファイルも残らない
        self.assertEqual(self.read_bytes(self.path), original)
        self.assertEqual(sorted(os.listdir(self.agents)), [self.LABEL + ".plist"])

    def test_temp_files_are_owner_only_before_the_mode_is_copied(self):
        self.write()
        modes = []
        real_copystat, real_copymode = shutil.copystat, shutil.copymode

        def record(real):
            def inner(src, dst):
                modes.append(os.stat(dst).st_mode & 0o777)
                return real(src, dst)
            return inner
        old_umask = os.umask(0o022)
        self.addCleanup(os.umask, old_umask)
        with unittest.mock.patch("deploy_host.shutil.copystat", side_effect=record(real_copystat)), \
                unittest.mock.patch("deploy_host.shutil.copymode", side_effect=record(real_copymode)):
            self.align()
        self.assertEqual(modes, [0o600, 0o600])  # 退避と plist の一時ファイル


class RestartAlignsPlistTest(unittest.TestCase):
    """起こし直しの頭で plist の鍵を揃え、揃えられなくても起こし直しを続ける（issue-576 §2.4）。"""

    def setUp(self):
        from deploy_host import RealHost
        layout, _, _ = build_world(tempfile.mkdtemp(prefix="deploy-restart-"))
        self.addCleanup(shutil.rmtree, os.path.dirname(layout.root))
        self.agents = os.path.join(os.path.dirname(layout.root), "LaunchAgents")
        os.makedirs(self.agents)
        labels = {"web": "com.example.web", "backend": "com.example.backend"}
        plists = {job: os.path.join(self.agents, label + ".plist") for job, label in labels.items()}
        for label, path in zip(labels.values(), plists.values()):
            with open(path, "wb") as f:
                plistlib.dump({"Label": label, "ProcessType": "Background"}, f)
        self.host = RealHost(layout, origin_url="x", labels=labels, plists=plists, prod_check_cmd=[],
                             base_urls=[], log=lambda line: None)
        self.binary = os.path.join(layout.app_link, "target", "debug", "takt-dash-backend")
        os.makedirs(os.path.dirname(self.binary), exist_ok=True)
        with open(self.binary, "w") as f:
            f.write("bin")
        self.seen = []

    def process_type(self, job):
        with open(self.host.plists[job], "rb") as f:
            return plistlib.load(f).get("ProcessType")

    def answer(self, args):
        """plutil（Label・Program）と codesign の答え。ほかのコマンドなら None。"""
        if args[0] == "plutil":
            job = "web" if args[-1] == self.host.plists["web"] else "backend"
            value = {"Label": self.host.labels[job], "Program": self.binary}[args[2]]
            return subprocess.CompletedProcess(args, 0, stdout=value, stderr="")
        if args[0] == "codesign":
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")
        return None

    def fake_run(self, args, **_):
        answered = self.answer(args)
        if answered:
            return answered
        self.seen.append((args[:2], self.process_type("web"), self.process_type("backend")))
        return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

    def test_restart_web_aligns_before_bootstrap(self):
        running = "\tpid = 10\n\tlast exit code = (never exited)\n"
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=self.fake_run), \
                unittest.mock.patch("deploy_host.time.sleep"), \
                unittest.mock.patch.object(self.host, "_print", side_effect=[None, running, running]):
            self.assertTrue(self.host.restart_web())
        self.assertEqual(self.seen, [(["launchctl", "bootstrap"], "Standard", "Background")])
        self.assertEqual(len(os.listdir(os.path.join(self.host.layout.backups_dir, "launchd"))), 1)

    def test_restart_backend_aligns_before_the_script(self):
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=self.fake_run), \
                unittest.mock.patch.object(self.host, "_print", return_value=None):
            self.assertTrue(self.host.restart_backend())
        [(args, web, backend)] = self.seen
        self.assertTrue(args[0].endswith("deploy-backend.sh"))
        self.assertEqual((web, backend), ("Background", "Standard"))

    def test_restart_continues_when_the_plist_cannot_be_aligned(self):
        with open(self.host.plists["backend"], "wb") as f:
            f.write(b"not a plist")
        with unittest.mock.patch("deploy_host.subprocess.run", side_effect=lambda args, **_: self.answer(args) or (
                self.seen.append(args), subprocess.CompletedProcess(args, 0))[1]), \
                unittest.mock.patch.object(self.host, "_print", return_value=None):
            self.assertTrue(self.host.restart_backend())
        self.assertEqual(len(self.seen), 1)
        self.assertTrue(self.seen[0][0].endswith("deploy-backend.sh"))


class DefaultDeadlineTest(unittest.TestCase):
    """後の確認の期限の既定は1か所で決め、run・migrate・resolve で同じ値を使う（docs/design/issue-573.md §4.3）。"""

    def test_cli_engine_and_migrate_share_one_default(self):
        self.assertEqual(parse_args(["run"]).deadline, DEFAULT_DEADLINE_SEC)
        self.assertEqual(inspect.signature(Engine).parameters["deadline_sec"].default, DEFAULT_DEADLINE_SEC)
        self.assertEqual(inspect.signature(migrate).parameters["deadline_sec"].default, DEFAULT_DEADLINE_SEC)

    def test_default_leaves_room_for_three_leading_failures_at_a_90_second_interval(self):
        # 案B で先頭の失敗 k 件は (k + 3) サイクル目で合格する。k = 3 を 90 秒の間隔で、
        # 最初のサイクルと流し直しと e2e に 3 分を足しても期限に収まること。
        # 後の確認の間は読み取りサイクルの窓が何も切らないので、案B の (k + 3) サイクル目の合格は
        # そのまま成り立つ（docs/design/issue-579.md §5）。
        self.assertGreaterEqual(DEFAULT_DEADLINE_SEC, 180 + (3 + 2) * 90 + 180)

    def test_cycle_window_outlasts_the_checks_after_a_deploy(self):
        # 期限のあと最後に check_cycles が流れるまでを 600 秒と見積もる。窓の時間の下限がそれより長ければ、
        # 期限の内の後の確認の間は窓が何も切らず、判定は #573 のまま（docs/design/issue-579.md §7.2）。
        self.assertGreaterEqual(CYCLE_WINDOW_SEC, DEFAULT_DEADLINE_SEC + 600)


class LockTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="deploy-lock-")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.path = os.path.join(self.tmp, "state", "lock")

    def test_second_run_is_busy_until_release(self):
        first = Lock(self.path)
        first.acquire()
        with self.assertRaises(LockBusy) as busy:
            Lock(self.path).acquire()
        self.assertIn(str(os.getpid()), str(busy.exception))
        first.release()
        second = Lock(self.path)
        second.acquire()
        second.release()
        self.assertTrue(os.path.isfile(self.path))  # ロックのファイルは消さない

    def test_lock_of_a_process_that_died_is_free(self):
        code = ("import sys; sys.path.insert(0, %r); from deploy_state import Lock; "
                "Lock(%r).acquire(); import os; os._exit(9)") % (os.path.dirname(os.path.abspath(__file__)), self.path)
        self.assertEqual(subprocess.run([sys.executable, "-c", code]).returncode, 9)
        lock = Lock(self.path)
        lock.acquire()
        lock.release()


class StateFileTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="deploy-state-")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.path = os.path.join(self.tmp, "deploy-state.json")

    def write(self, raw):
        with open(self.path, "w", encoding="utf-8") as f:
            json.dump(raw, f)

    def test_phase_is_required_in_the_file(self):
        self.write({"current": sha_of(0)})
        with self.assertRaises(ValueError):
            load_state(self.path)

    def test_each_phase_needs_its_shas(self):
        self.write({"phase": "Building", "current": sha_of(0)})
        with self.assertRaises(ValueError):
            load_state(self.path)  # cand が無いまま Building を再開すると releases/ を消しうる
        self.write({"phase": "Building", "current": sha_of(0), "cand": sha_of(0)})
        with self.assertRaises(ValueError):
            load_state(self.path)
        self.write({"phase": "Stopped", "current": sha_of(0), "cand": sha_of(1), "previous": sha_of(0)})
        with self.assertRaises(ValueError):
            load_state(self.path)  # 退避の場所が無い
        self.write({"phase": "Idle", "current": sha_of(0)})
        self.assertEqual(load_state(self.path).phase, "Idle")
        self.write({"phase": "RollingBack", "current": sha_of(1), "cand": sha_of(1), "previous": sha_of(0),
                    "backup_dir": "/b"})
        self.assertEqual(load_state(self.path).phase, "RollingBack")


class RealGitExcludeTest(unittest.TestCase):
    """新しく作った版のディレクトリで git status --porcelain が空になること（§4.2 の手順 5）。"""

    def test_links_are_excluded_in_a_real_worktree(self):
        from deploy_host import RealHost
        tmp = tempfile.mkdtemp(prefix="deploy-git-")
        self.addCleanup(shutil.rmtree, tmp)
        src = os.path.join(tmp, "src")
        os.makedirs(src)
        git = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"]
        subprocess.run(git + ["init", "-q", "-b", "main", src], check=True)
        with open(os.path.join(src, "README"), "w") as f:
            f.write("x\n")
        subprocess.run(git + ["-C", src, "add", "README"], check=True)
        subprocess.run(git + ["-C", src, "commit", "-q", "-m", "init"], check=True)
        layout, _, _ = build_world(os.path.join(tmp, "w"))
        host = RealHost(layout, origin_url=src, labels={}, plists={}, prod_check_cmd=[], base_urls=[])
        host.init_repo()
        host.fetch()
        sha = host.first_parent(1)[0]
        d = layout.release(sha)
        host.create_release(sha, d, None)
        eng = Engine(layout, host, State(current=sha))
        eng.make_links(d)
        self.assertEqual(host.release_head(d), sha)
        self.assertTrue(host.worktree_clean(d))
        with open(os.path.join(layout.repo, "info", "exclude"), encoding="utf-8") as f:
            self.assertEqual([x for x in f.read().splitlines() if x.startswith("/")],
                             ["/data", "/taktdash.config.json"])


if __name__ == "__main__":
    unittest.main()
