#!/usr/bin/env python3
"""prod_check.py の書き込み境界の検査と別オリジン生成を確かめる。

使い方:
    python3 tools/prod-check/prod_check_test.py
    python3 -m unittest discover -s tools/prod-check -p '*_test.py'

`foreign_origin` は、書き込みの境界の検査で「通ってはならないオリジン」を作る。
受信側（`frontend/web/app/api/decisions/_shared.ts`）は Origin を `new URL()` で
解析し、解析できない値・ホストが一致しない値を 403 にする。解析に失敗する値でも
403 になるが、それはホスト比較に到達していないため、検査が求める「別ホストを
拒否する」確認にはならない。

そこで、以下を単体テストで確かめる。

  1. Node の `new URL()` で解析でき、正規化後のホストが接続先と異なること
  2. 接続先のスキーム・ポートを引き継ぎ、予約ホスト名 `.invalid` を使うこと
  3. 予約ホストと同一の接続先や不正 URL を `ValueError` で拒否すること
  4. 旧方式（IPv4 へ `other-` を前置）は Node の `new URL()` で解析に失敗すること
  5. `check_write_boundary` が 4 経路で同じオリジン 400・別オリジン 403・
     text/plain 415 を検証し、403/非 400/非 403/非 415/接続不能/不正 URL を
     正しく判定すること
"""
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest import mock
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent))

import prod_check  # noqa: E402
import prod_runs  # noqa: E402
from prod_check import (  # noqa: E402
    FAIL,
    PASS,
    UNKNOWN,
    WARN,
    WRITE_PATHS,
    check_write_boundary,
    foreign_origin,
)
from urlcheck.foreign_origin import FOREIGN_ORIGIN_HOST  # noqa: E402

# 受信側と同じ URL 解釈で、生成値を解析できるかと正規化後のホストを Node で確かめる。
# Node は Web の実行環境であり、`new URL()` の挙動が受信側と一致する。
NODE_SCRIPT = """
const origin = process.argv[1];
try {
  const url = new URL(origin);
  process.stdout.write(JSON.stringify({ ok: true, hostname: url.hostname, port: url.port, protocol: url.protocol }));
} catch (error) {
  process.stdout.write(JSON.stringify({ ok: false, code: error.code || "ERR_INVALID_URL" }));
}
"""


def node_parse(origin):
    """Node の `new URL()` で Origin を解析した結果を返す。"""
    result = subprocess.run(
        ["node", "-e", NODE_SCRIPT, origin],
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(result.stdout)


class ForeignOriginTest(unittest.TestCase):
    def assert_valid_foreign_origin(self, base_url):
        origin = foreign_origin(base_url)
        parsed = node_parse(origin)
        self.assertTrue(
            parsed["ok"],
            f"{base_url} の生成値 {origin} が URL として解析できません: {parsed}",
        )
        target = node_parse(base_url)
        self.assertNotEqual(
            parsed["hostname"],
            target["hostname"],
            f"{base_url} の生成値 {origin} のホストが接続先と同じです",
        )
        return origin, parsed

    def test_documented_ipv4_lan_target(self):
        origin, parsed = self.assert_valid_foreign_origin("http://10.0.1.143:3000")
        self.assertEqual(parsed["protocol"], "http:")
        self.assertEqual(parsed["port"], "3000")
        self.assertNotEqual(origin, "http://10.0.1.143:3000")

    def test_documented_ipv4_tailscale_target(self):
        _, parsed = self.assert_valid_foreign_origin("http://100.106.166.1:3000")
        self.assertEqual(parsed["protocol"], "http:")
        self.assertEqual(parsed["port"], "3000")

    def test_documented_ipv4_local_target(self):
        _, parsed = self.assert_valid_foreign_origin("http://127.0.0.1:3000")
        self.assertEqual(parsed["protocol"], "http:")
        self.assertEqual(parsed["port"], "3000")

    def test_ipv6_local_target(self):
        _, parsed = self.assert_valid_foreign_origin("http://[::1]:3000")
        self.assertEqual(parsed["protocol"], "http:")
        self.assertEqual(parsed["port"], "3000")

    def test_named_host_without_port_keeps_scheme_and_no_port(self):
        _, parsed = self.assert_valid_foreign_origin("https://dash.example.com")
        self.assertEqual(parsed["protocol"], "https:")
        self.assertEqual(parsed["port"], "")

    def test_origin_never_equals_the_target(self):
        for base_url in (
            "http://10.0.1.143:3000",
            "http://100.106.166.1:3000",
            "http://127.0.0.1:3000",
            "https://dash.example.com",
        ):
            self.assertNotEqual(foreign_origin(base_url), base_url)

    def test_reserved_host_is_used_and_never_resolves_to_the_target(self):
        origin = foreign_origin("http://10.0.1.143:3000")
        hostname = urlsplit(origin).hostname
        self.assertEqual(hostname, FOREIGN_ORIGIN_HOST)
        self.assertIsNotNone(hostname)
        self.assertTrue(hostname.endswith(".invalid"))

    def test_target_equal_to_reserved_host_is_refused(self):
        for base_url in (
            f"http://{FOREIGN_ORIGIN_HOST}:3000",
            f"https://{FOREIGN_ORIGIN_HOST.upper()}",
            f"http://{FOREIGN_ORIGIN_HOST}.:3000",
        ):
            with self.subTest(base_url=base_url):
                with self.assertRaises(ValueError):
                    foreign_origin(base_url)

    def test_invalid_base_urls_are_refused(self):
        for bad_url in (
            "",
            "   ",
            "not-a-url",
            "http://",
            "ftp://127.0.0.1:3000",
            "http://127.0.0.1:abc",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:0",
            "http://bad host:3000",
        ):
            with self.subTest(bad_url=bad_url):
                with self.assertRaises(ValueError):
                    foreign_origin(bad_url)

    def test_old_prefix_style_would_fail_parsing(self):
        """旧方式（IPv4 へ other- を前置）が解析に失敗することを固定する。"""
        for base_url in (
            "http://10.0.1.143:3000",
            "http://100.106.166.1:3000",
            "http://127.0.0.1:3000",
        ):
            parts = urlsplit(base_url)
            port = f":{parts.port}" if parts.port else ""
            old = f"http://other-{parts.hostname}{port}"
            self.assertFalse(node_parse(old)["ok"], f"旧方式の {old} が解析できてしまいました")
            self.assertTrue(
                node_parse(foreign_origin(base_url))["ok"],
                f"{base_url} の現行の生成値が解析できません",
            )


class CheckWriteBoundaryTest(unittest.TestCase):
    def test_pass_when_all_four_paths_enforce_boundary(self):
        base_url = "http://10.0.1.143:3000"
        expected_foreign = foreign_origin(base_url)
        calls = []

        def fake_http(method, url, timeout=15, headers=None, data=None):
            calls.append((method, url, headers, data))
            self.assertEqual(method, "POST")
            self.assertEqual(data, b"{}")
            if headers["Content-Type"] == "text/plain":
                self.assertEqual(headers["Origin"], base_url)
                return 415, b""
            if headers["Origin"] == base_url:
                return 400, b""
            if headers["Origin"] == expected_foreign:
                return 403, b""
            raise AssertionError(f"予期しない Origin: {headers['Origin']}")

        with mock.patch.object(prod_check, "http", side_effect=fake_http):
            result = check_write_boundary(base_url)

        self.assertEqual(result.status, PASS)
        self.assertEqual(len(calls), len(WRITE_PATHS) * 3)
        seen_urls = {url for _, url, _, _ in calls}
        self.assertEqual(seen_urls, {base_url + path for path in WRITE_PATHS})

    def test_fail_when_same_origin_returns_403(self):
        base_url = "http://127.0.0.1:3000"
        expected_foreign = foreign_origin(base_url)

        def fake_http(method, url, timeout=15, headers=None, data=None):
            if headers["Content-Type"] == "text/plain":
                return 415, b""
            if headers["Origin"] == expected_foreign:
                return 403, b""
            return 403, b""

        with mock.patch.object(prod_check, "http", side_effect=fake_http):
            result = check_write_boundary(base_url)

        self.assertEqual(result.status, FAIL)
        self.assertIn("同じオリジンで 403", result.detail)

    def test_fail_when_same_origin_returns_non_400(self):
        base_url = "http://127.0.0.1:3000"
        expected_foreign = foreign_origin(base_url)

        def fake_http(method, url, timeout=15, headers=None, data=None):
            if headers["Content-Type"] == "text/plain":
                return 415, b""
            if headers["Origin"] == expected_foreign:
                return 403, b""
            return 200, b""

        with mock.patch.object(prod_check, "http", side_effect=fake_http):
            result = check_write_boundary(base_url)

        self.assertEqual(result.status, FAIL)
        self.assertIn("同じオリジンで 200 です（期待は 400）", result.detail)

    def test_fail_when_foreign_origin_is_not_403(self):
        base_url = "http://127.0.0.1:3000"
        expected_foreign = foreign_origin(base_url)

        def fake_http(method, url, timeout=15, headers=None, data=None):
            if headers["Content-Type"] == "text/plain":
                return 415, b""
            if headers["Origin"] == expected_foreign:
                return 200, b""
            return 400, b""

        with mock.patch.object(prod_check, "http", side_effect=fake_http):
            result = check_write_boundary(base_url)

        self.assertEqual(result.status, FAIL)
        self.assertIn("別オリジンで 200 です（期待は 403）", result.detail)

    def test_fail_when_text_plain_is_not_415(self):
        base_url = "http://127.0.0.1:3000"
        expected_foreign = foreign_origin(base_url)

        def fake_http(method, url, timeout=15, headers=None, data=None):
            if headers["Content-Type"] == "text/plain":
                return 400, b""
            if headers["Origin"] == expected_foreign:
                return 403, b""
            return 400, b""

        with mock.patch.object(prod_check, "http", side_effect=fake_http):
            result = check_write_boundary(base_url)

        self.assertEqual(result.status, FAIL)
        self.assertIn("text/plain で 400 です（期待は 415）", result.detail)

    def test_unknown_on_connection_error_without_prior_problems(self):
        with mock.patch.object(prod_check, "http", side_effect=ConnectionError("refused")):
            result = check_write_boundary("http://127.0.0.1:3000")

        self.assertEqual(result.status, UNKNOWN)
        self.assertIn("接続できません", result.detail)

    def test_fail_on_connection_error_after_prior_problem(self):
        base_url = "http://127.0.0.1:3000"
        expected_foreign = foreign_origin(base_url)
        first_path = WRITE_PATHS[0]

        def fake_http(method, url, timeout=15, headers=None, data=None):
            if not url.endswith(first_path):
                raise ConnectionError("lost")
            if headers["Content-Type"] == "text/plain":
                return 415, b""
            if headers["Origin"] == expected_foreign:
                return 200, b""
            return 400, b""

        with mock.patch.object(prod_check, "http", side_effect=fake_http):
            result = check_write_boundary(base_url)

        self.assertEqual(result.status, FAIL)
        self.assertIn("別オリジンで 200 です", result.detail)
        self.assertIn("接続できませんでした", result.detail)

    def test_fail_when_base_url_cannot_build_foreign_origin(self):
        with mock.patch.object(prod_check, "http") as mock_http:
            result = check_write_boundary(f"http://{FOREIGN_ORIGIN_HOST}:3000")

        self.assertEqual(result.status, FAIL)
        self.assertIn("別オリジンを組み立てられません", result.detail)
        mock_http.assert_not_called()


GIT = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"]


def make_repo(root, n):
    """n 個のコミットを持つ一時のリポジトリを作り、古い順の SHA を返す。"""
    subprocess.run(GIT + ["init", "-q", "-b", "main", root], check=True)
    shas = []
    for i in range(n):
        Path(root, "f").write_text(str(i))
        subprocess.run(GIT + ["-C", root, "add", "f"], check=True)
        subprocess.run(GIT + ["-C", root, "commit", "-q", "-m", "c%d" % i], check=True)
        shas.append(subprocess.run(["git", "-C", root, "rev-parse", "HEAD"], capture_output=True,
                                   text=True, check=True).stdout.strip())
    return shas


class RecentRunTest(unittest.TestCase):
    """run 詳細は、出来事の記録の直近の run のうち読める最新のものを確かめる（prod_runs.py）。"""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prod-check-runs-")
        self.addCleanup(shutil.rmtree, self.tmp)
        os.makedirs(os.path.join(self.tmp, "data"))
        self.db = os.path.join(self.tmp, "data", "taktdash.sqlite")
        with sqlite3.connect(self.db) as db:
            db.execute("CREATE TABLE events (id INTEGER PRIMARY KEY AUTOINCREMENT, occurred_at TEXT NOT NULL, "
                       "server_id TEXT NOT NULL, project TEXT, kind TEXT NOT NULL, body TEXT NOT NULL, run_slug TEXT)")
        db.close()
        self.state = {"projects": [{"name": "takt-dash"}, {"name": "takt"}]}

    def add(self, slug, project, at):
        with sqlite3.connect(self.db) as db:
            db.execute("INSERT INTO events (occurred_at, server_id, project, kind, body, run_slug) "
                       "VALUES (?, 's', ?, 'run_started', 'b', ?)", (at, project, slug))
        db.close()

    def pages(self, readable, seen):
        def fake_http(method, url, timeout=30):
            seen.append(url)
            slug = url.rsplit("/", 1)[-1]
            if slug in readable:
                return 200, b"<main>run</main>"
            return 200, "backend に接続できません。".encode()
        return mock.patch("prod_runs.http", side_effect=fake_http)

    def test_newest_readable_run_passes_and_other_projects_are_ignored(self):
        self.add("r-old", "takt", "2026-11-24T07:00:00Z")
        self.add("r-gone", "takt-dash", "2026-11-24T11:00:00Z")
        self.add("r-trial", "trial-40", "2026-11-29T20:00:00Z")  # もう配信していないプロジェクト
        self.add("r-new", "takt", "2026-11-28T01:00:00Z")
        seen = []
        with self.pages({"r-new", "r-old"}, seen):
            result = prod_runs.check_recent_run("http://x", self.tmp, self.state)
        self.assertEqual(result.status, PASS)
        self.assertIn("r-new", result.detail)
        self.assertEqual(seen, ["http://x/runs/r-new"])

    def test_skips_unreadable_newer_runs(self):
        self.add("r-gone", "takt-dash", "2026-11-25T00:00:00Z")
        self.add("r-ok", "takt", "2026-11-24T00:00:00Z")
        seen = []
        with self.pages({"r-ok"}, seen):
            result = prod_runs.check_recent_run("http://x", self.tmp, self.state)
        self.assertEqual(result.status, PASS)
        self.assertEqual(seen, ["http://x/runs/r-gone", "http://x/runs/r-ok"])

    def test_fails_when_none_of_the_recent_runs_is_readable(self):
        for i in range(prod_runs.RECENT_RUNS):
            self.add("r-gone-%02d" % i, "takt-dash", "2026-11-25T00:%02d:00Z" % i)
        self.add("r-ok-but-21st", "takt", "2026-11-01T00:00:00Z")
        seen = []
        with self.pages({"r-ok-but-21st"}, seen):
            result = prod_runs.check_recent_run("http://x", self.tmp, self.state)
        self.assertEqual(result.status, FAIL)
        self.assertEqual(len(seen), prod_runs.RECENT_RUNS)
        self.assertNotIn("http://x/runs/r-ok-but-21st", seen)

    def test_no_candidates_or_no_db_fails_and_no_state_is_unknown(self):
        self.add("r-trial", "trial-40", "2026-11-29T20:00:00Z")
        self.assertEqual(prod_runs.check_recent_run("http://x", self.tmp, self.state).status, FAIL)
        self.assertEqual(prod_runs.check_recent_run("http://x", os.path.join(self.tmp, "none"), self.state).status,
                         FAIL)
        self.assertEqual(prod_runs.check_recent_run("http://x", self.tmp, None).status, UNKNOWN)

    def test_connection_error_is_unknown(self):
        self.add("r-new", "takt", "2026-11-28T01:00:00Z")
        with mock.patch("prod_runs.http", side_effect=ConnectionError("refused")):
            self.assertEqual(prod_runs.check_recent_run("http://x", self.tmp, self.state).status, UNKNOWN)

    def test_pages_no_longer_read_main_checkout_runs(self):
        os.makedirs(os.path.join(self.tmp, ".takt", "runs", "20261124-113741-b"))
        seen = []

        def fake_http(method, url, timeout=30):
            seen.append(url)
            return 200, b"ok"
        with mock.patch("prod_check.http", side_effect=fake_http):
            prod_check.check_pages("http://x", {}, self.tmp)
        self.assertFalse(any("/runs/" in u for u in seen))


class ExpectCommitTest(unittest.TestCase):
    """--expect-commit と --deploy-state（docs/design/issue-302.md §5.3）。"""

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prod-check-expect-")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.repo = os.path.join(self.tmp, "repo")
        self.shas = make_repo(self.repo, 3)

    def test_expected_head_passes_without_fetch(self):
        with mock.patch("prod_deploy.subprocess.run", wraps=subprocess.run) as run:
            result, head = prod_check.check_expected_deployed(self.repo, self.shas[2])
        self.assertEqual(result.status, PASS)
        self.assertEqual(head, self.shas[2][:7])
        self.assertFalse(any("fetch" in call.args[0] for call in run.call_args_list))

    def test_other_head_fails_and_missing_repo_is_unknown(self):
        result, _ = prod_check.check_expected_deployed(self.repo, self.shas[1])
        self.assertEqual(result.status, FAIL)
        result, _ = prod_check.check_expected_deployed(os.path.join(self.tmp, "none"), self.shas[1])
        self.assertEqual(result.status, UNKNOWN)

    def page(self, commit):
        html = "<aside>frontend <!-- -->%s backend <!-- -->%s</aside>" % (commit, commit)
        return mock.patch("prod_check.http", return_value=(200, html.encode())), mock.patch(
            "prod_check.fetch_state", return_value={"buildInfo": {"commit": commit}})

    def test_versions_must_match_the_expected_commit(self):
        page, state = self.page(self.shas[1][:7])
        with page, state:
            self.assertEqual(prod_check.check_versions("http://x", self.shas[1][:7], self.shas[1]).status, PASS)
            result = prod_check.check_versions("http://x", self.shas[1][:7], self.shas[2])
        self.assertEqual(result.status, FAIL)

    def test_deploy_state_note_names_rolled_back_commits(self):
        subprocess.run(["git", "-C", self.repo, "update-ref", "refs/remotes/origin/main", self.shas[2]], check=True)
        subprocess.run(["git", "-C", self.repo, "checkout", "-q", "--detach", self.shas[0]], check=True)
        state = os.path.join(self.tmp, "deploy-state.json")
        Path(state).write_text(json.dumps({"phase": "Idle", "current": self.shas[0], "rejected": [self.shas[2]]}))
        note = prod_check.deploy_state_note(self.repo, state)
        self.assertIn(self.shas[2][:7], note)
        self.assertIn("ほかの 1 件", note)
        self.assertIn("読めません", prod_check.deploy_state_note(self.repo, os.path.join(self.tmp, "none.json")))

    def test_main_uses_expected_check_instead_of_main_deployed(self):
        argv = ["prod_check.py", "--deploy-dir", self.repo, "--expect-commit", self.shas[2],
                "--out-dir", os.path.join(self.tmp, "out")]
        page, state = self.page(self.shas[2][:7])
        passing = prod_check.Result("x", PASS, "ok")
        with page, state, mock.patch.object(sys, "argv", argv), \
                mock.patch("prod_check.check_main_deployed") as main_deployed, \
                mock.patch("prod_check.check_freshness", return_value=(passing, {})), \
                mock.patch("prod_check.check_cycles", return_value=(passing, None)), \
                mock.patch("prod_check.check_pages", return_value=passing), \
                mock.patch("prod_check.check_recent_run", return_value=passing), \
                mock.patch("prod_check.check_write_boundary", return_value=passing), \
                mock.patch("prod_check.check_config", return_value=(passing, 30)), \
                mock.patch("builtins.print"):
            rc = prod_check.main()
        main_deployed.assert_not_called()
        self.assertEqual(rc, 0)

    def test_cycles_warning_keeps_exit_zero_and_runs_e2e(self):
        # 窓が合格で累計だけ 80% を割る WARN は見せるだけで、合否にも e2e の可否にも入らない（docs/design/issue-579.md §6 の 9）。
        argv = ["prod_check.py", "--deploy-dir", self.repo, "--expect-commit", self.shas[2], "--with-e2e",
                "--out-dir", os.path.join(self.tmp, "out")]
        passing = prod_check.Result("x", PASS, "ok")
        warning = prod_check.Result("読み取りサイクル", WARN, "累計は 80% を割っています")
        with mock.patch.object(sys, "argv", argv), \
                mock.patch("prod_check.check_expected_deployed", return_value=(passing, self.shas[2][:7])), \
                mock.patch("prod_check.check_versions", return_value=passing), \
                mock.patch("prod_check.check_freshness", return_value=(passing, {})), \
                mock.patch("prod_check.check_cycles", return_value=(warning, None)), \
                mock.patch("prod_check.check_pages", return_value=passing), \
                mock.patch("prod_check.check_recent_run", return_value=passing), \
                mock.patch("prod_check.check_write_boundary", return_value=passing), \
                mock.patch("prod_check.check_config", return_value=(passing, 30)), \
                mock.patch("prod_check.check_e2e", return_value=passing) as e2e, \
                mock.patch("builtins.print"):
            rc = prod_check.main()
        e2e.assert_called_once()
        self.assertEqual(rc, 0)


START_LINE = "2026-12-07T05:46:30.000000Z  INFO takt_dash_backend: gRPC サーバーを起動します addr=0.0.0.0:50051"


CYCLE_BASE = datetime(2026, 12, 7, 5, 0, tzinfo=timezone.utc)


def cycle_line(kind, index, simple=False, start=CYCLE_BASE, interval=60, stamped=True):
    """サイクルの行を1つ作る。S は成功、F は道具の時間切れで落ちたサイクル、P は道具を呼べなかったサイクル。

    行頭の時刻は start + index × interval 秒。stamped=False なら行頭の時刻を付けない。
    """
    failed = 0 if kind == "S" else 3
    calls = 0 if kind == "P" else 40
    timeouts = 3 if kind == "F" else 0
    at = start + timedelta(seconds=index * interval)
    head = at.strftime("%Y-%m-%dT%H:%M:%S.000000Z ") if stamped else ""
    stamp = head + " INFO takt_dash_backend: 定期読み取りの1サイクルを終えました。 "
    if simple:
        return stamp + "projects_read=%d projects_failed=%d events_recorded=0" % (20 - failed, failed)
    return stamp + (
        "cycle_ms=1000 projects=20 projects_read=%d projects_failed=%d events_recorded=0 "
        "tool_calls=%d tool_failures=%d tool_timeouts=%d tools=list_tasks(calls=%d, failures=0, timeouts=%d)"
    ) % (20 - failed, failed, calls, timeouts, timeouts, calls, timeouts)


class CycleLogMixin:
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="prod-check-cycles-")
        self.addCleanup(shutil.rmtree, self.tmp)
        os.makedirs(os.path.join(self.tmp, "data"))

    def check(self, kinds, simple=False, before="", interval=60, unstamped=(), shifted=None):
        lines = []
        if before:
            lines.append(START_LINE)
            lines.extend(cycle_line(k, 40 + i) for i, k in enumerate(before))
        lines.append(START_LINE)
        first = CYCLE_BASE + timedelta(minutes=47)
        shifted = shifted or {}
        lines.extend(cycle_line(k, i, simple, start=first + timedelta(seconds=shifted.get(i, 0)),
                                interval=interval, stamped=i not in unstamped)
                     for i, k in enumerate(kinds))
        Path(self.tmp, "data", "backend-launchd.err.log").write_text("\n".join(lines) + "\n")
        result, cycles = prod_check.check_cycles(self.tmp)
        return result, cycles


class CheckCyclesTest(CycleLogMixin, unittest.TestCase):
    """読み取りサイクルの検査は、起動後の最初の成功より前の失敗を数えない（docs/design/issue-573.md §4）。"""

    def test_leading_failures_before_the_first_success_are_not_counted(self):
        result, cycles = self.check("FFSSS")
        self.assertEqual(result.status, PASS, result.detail)
        self.assertIn("起動直後の失敗 2 件", result.detail)
        self.assertIn("3 サイクル中 3 件が成功（100%）", result.detail)
        self.assertEqual(len(cycles), 5)

    def test_two_failures_then_two_successes_is_unknown(self):
        result, _ = self.check("FFSS")
        self.assertEqual(result.status, UNKNOWN, result.detail)

    def test_never_succeeding_is_judged_on_all_cycles(self):
        result, _ = self.check("FFFFF")
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertNotIn("起動直後の失敗", result.detail)

    def test_never_succeeding_with_fewer_than_three_cycles_is_unknown(self):
        result, _ = self.check("FF")
        self.assertEqual(result.status, UNKNOWN, result.detail)

    def test_nothing_is_dropped_when_the_first_cycle_succeeds(self):
        result, _ = self.check("SFFSS")
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("5 サイクル中 3 件が成功（60%）", result.detail)

    def test_failures_after_the_first_success_are_counted(self):
        result, _ = self.check("FSFSS")
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("4 サイクル中 3 件が成功（75%）", result.detail)

    def test_leading_spawn_failure_is_not_counted(self):
        result, _ = self.check("PSSS")
        self.assertEqual(result.status, PASS, result.detail)

    def test_spawn_failure_after_a_success_still_fails(self):
        result, _ = self.check("SSSP")
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("起動・初期化の失敗が残っています", result.detail)

    def test_never_succeeding_spawn_failures_fail(self):
        result, _ = self.check("PPP")
        self.assertEqual(result.status, FAIL, result.detail)

    def test_leading_failures_are_dropped_for_lines_without_metrics(self):
        result, _ = self.check("FFSSS", simple=True)
        self.assertEqual(result.status, PASS, result.detail)
        self.assertIn("起動直後の失敗 2 件", result.detail)

    def test_failures_before_the_last_restart_are_ignored(self):
        result, _ = self.check("SSS", before="FFFF")
        self.assertEqual(result.status, PASS, result.detail)
        self.assertNotIn("起動直後の失敗", result.detail)


# docs/design/issue-579.md §2.4 の本番の列（2026-12-07 15:02 JST の起動から 163 件）。S は成功、F は失敗。
PROD_579 = (
    "SFFSSSSSSSSSSSSSSSSSFFSSSFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFSSSSS"
    "SSSSFSSSFFSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSS"
    "FFSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSFSSSSSSSSS"
)


class CycleWindowTest(CycleLogMixin, unittest.TestCase):
    """成功率は最初の成功からの直近の窓（40 サイクルか 60 分の多いほう）で数える（docs/design/issue-579.md §3・§7.1）。

    間隔の指定が無いものは 120 秒（60 分が 31 サイクルに当たり、窓は数の下限の 40 件で決まる）。
    """

    def window(self, kinds, interval=120, **kwargs):
        return self.check(kinds, interval=interval, **kwargs)

    def test_a_production_shape_of_579_warns_instead_of_failing(self):
        kinds = PROD_579[:152]
        self.assertEqual((len(kinds), kinds.count("S"), kinds[-40:].count("S")), (152, 113, 38))
        result, cycles = self.window(kinds)
        self.assertEqual(result.status, WARN, result.detail)
        self.assertIn("直近 40 サイクル", result.detail)
        self.assertIn("38 件が成功（95%）", result.detail)
        self.assertIn("起動後の累計は 152 サイクル中 113 件（74%）", result.detail)
        self.assertIn("累計は 80% を割っています", result.detail)
        self.assertEqual(len(cycles), 152)

    def test_b_failures_outside_the_window_do_not_warn_when_the_total_holds(self):
        result, _ = self.window("S" * 40 + "F" * 5 + "S" * 40)
        self.assertEqual(result.status, PASS, result.detail)
        self.assertIn("直近 40 サイクル", result.detail)
        self.assertIn("40 件が成功（100%）", result.detail)
        self.assertNotIn("80% を割っています", result.detail)

    def test_c_nine_recent_failures_fail_after_a_long_success(self):
        result, _ = self.window("S" * 100 + "F" * 9)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("31 件が成功（77%）", result.detail)

    def test_d_eight_recent_failures_are_on_the_boundary(self):
        result, _ = self.window("S" * 100 + "F" * 8)
        self.assertEqual(result.status, PASS, result.detail)
        self.assertIn("32 件が成功（80%）", result.detail)

    def test_e_spawn_failure_outside_the_window_still_fails(self):
        result, _ = self.window("S" * 5 + "P" + "S" * 80)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("起動・初期化の失敗が残っています", result.detail)

    def test_f_leading_spawn_failure_is_dropped_by_plan_b(self):
        result, _ = self.window("P" + "S" * 80)
        self.assertEqual(result.status, PASS, result.detail)

    def test_g_never_succeeding_fails_on_the_window(self):
        result, _ = self.window("F" * 60)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("0 件が成功（0%）", result.detail)

    def test_h_time_floor_keeps_fast_cycles_in_the_window(self):
        result, _ = self.window("S" + "F" * 30 + "S" * 60, interval=10)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("91 サイクル中 61 件が成功（67%）", result.detail)

    def test_i_count_floor_keeps_slow_cycles_in_the_window(self):
        result, _ = self.window("S" * 20 + "F" * 10 + "S" * 12, interval=300)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("直近 40 サイクル", result.detail)
        self.assertIn("30 件が成功（75%）", result.detail)

    def test_j_lines_without_metrics_use_the_same_window(self):
        result, _ = self.window("S" * 100 + "F" * 9, simple=True)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("31 件が成功（77%）", result.detail)

    def test_k_window_does_not_reach_into_the_previous_start(self):
        result, cycles = self.window("S" * 50, before="F" * 60)
        self.assertEqual(result.status, PASS, result.detail)
        self.assertEqual(len(cycles), 50)

    def test_l_unstamped_lines_do_not_pull_the_window_back_to_the_start(self):
        # 37 番目は 60 分の境目（38 番目）のすぐ外。時刻の無い行は飛ばし、36 番目で止まる。
        result, _ = self.window("S" * 60 + "F" * 9, unstamped={0, 37})
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("直近 40 サイクル", result.detail)
        self.assertIn("31 件が成功（77%）", result.detail)

    def test_m_time_floor_includes_the_cycle_exactly_sixty_minutes_back(self):
        result, _ = self.window("S" * 39 + "F" * 13 + "S" * 48, interval=60)
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("直近 61 サイクル", result.detail)
        self.assertIn("48 件が成功（78%）", result.detail)

    def test_n_unstamped_line_at_the_boundary_is_skipped_and_kept(self):
        result, _ = self.window("S" * 38 + "F" * 13 + "S" * 49, interval=60, unstamped={38})
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("直近 62 サイクル", result.detail)
        self.assertIn("49 件が成功（79%）", result.detail)

    def test_o_reference_time_is_the_last_readable_stamp(self):
        result, _ = self.window("S" * 39 + "F" * 13 + "S" * 48, interval=60, unstamped={99})
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("直近 62 サイクル", result.detail)
        self.assertIn("49 件が成功（79%）", result.detail)

    def test_r_clock_going_back_does_not_cut_cycles_inside_sixty_minutes(self):
        # M の 40 番目の時刻を 2 分戻し、60 分の境目より前に見せる。窓は 60 分の内の最も前の 39 番目から。
        result, _ = self.window("S" * 39 + "F" * 13 + "S" * 48, interval=60, shifted={40: -120})
        self.assertEqual(result.status, FAIL, result.detail)
        self.assertIn("直近 61 サイクル", result.detail)
        self.assertIn("48 件が成功（78%）", result.detail)

    def test_p_total_after_plan_b_excludes_leading_failures(self):
        result, _ = self.window("F" * 3 + "S" + "F" * 30 + "S" * 40)
        self.assertEqual(result.status, WARN, result.detail)
        self.assertIn("起動直後の失敗 3 件", result.detail)
        self.assertIn("最初の成功からの累計は 71 サイクル中 41 件（57%）", result.detail)


if __name__ == "__main__":
    unittest.main()
