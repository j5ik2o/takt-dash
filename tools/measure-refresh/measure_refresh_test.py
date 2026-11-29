#!/usr/bin/env python3
"""measure_refresh.py の計算の口（report）と、run の --dry-run を確かめる。

使い方:
    python3 tools/measure-refresh/measure_refresh_test.py

設計: docs/design/issue-40.md の「負荷の合格線」。確かめる観点:
  1. 周期の行は backend/src/poller.rs の「定期読み取りの1サイクルを終えました」の INFO の行を
     本番のログのとおり（ANSI の色つき）に読む。cycle_ms の無い行（poller_stop.rs の debug）は入れない。
  2. 分位は下から floor(p·n)+1 本目。60 本の p95 は上から 3 本目、3 本の p50 は真ん中。
  3. L1: 区間 2 の周期が 300 本ちょうどなら数は満たし、299 本なら外れ。p50 1.5 秒・p95 3 秒ちょうどは合格。
  4. L2: 区間 2 と 3 の 1 秒あたりの呼び出しの差が 10% ちょうどなら合格、超えれば外れ。
     周期の開始が前の周期の行の時刻と同じ（重なる周期 1 つ）なら外れ。
  5. L3: 区間 2 の CPU 秒 ÷ 区間の秒数が takt-mcp 50%・backend 10% ちょうどなら合格。
  6. L4: 区間 2 と 1 の p95 の比 1.5 倍ちょうどは合格。p95 は 60 本の上から 3 本目なので、
     外れ値 2 本は効かず 3 本で効く。200 でない応答が 1 本でもあれば外れ。区間の長さ ÷ 10 秒の本数に
     届かなければ外れ。
  7. L5 は 1 接続あたり毎秒のバイト数を記録するだけで、合否に入らない。
  8. 総合は、どの回でも満たすこと。1 回だけ外れても不合格。回が 1 回だけでも不合格。
     要求の接続が区間の本数だけ無い、または区間の終わりまで続かなかった（curl の終了コードが 28 でない）回は外れ。
  9. run --dry-run は何も実行せず、設定の headers（秘密）を出さない。
  10. L4 の候補は tasks.yaml を project-status と同じ読み方（下げない並びも）で読む。
  11. run の区間は、L4 の読みが遅れても次の読みを決まった時刻に始め、CPU の終わりを区間の終わりの時刻に読む。
      区間が途中で失敗しても、要求の接続を残さない。
  12. report は読めない入力（ファイルが無い・JSON が壊れている・書き先が無い）で終了コード 2。
  13. run --dry-run は --backend-port を出す lsof に使う。
  14. run は要求の接続ごとに、curl が終わった時刻を終了コード・size_download と一緒に記録する（#483）。
  15. report は接続ごとの終わりの時刻・区間の始めからの秒数・終了コード・size_download を、外れた回と
      区間の欠けた回でも出す。終わりの時刻の無い記録も読める（#483）。

本物の本番のログ・設定は読まない。すべて一時ディレクトリと固定の例で完結する。
"""
import io
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from fractions import Fraction
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import measure_refresh as tool  # noqa: E402
import refresh_judge as mr  # noqa: E402

# 本番の backend-launchd.err.log の周期の行（2026-11-29）をそのまま写したもの。
REAL_CYCLE_LINE = (
    "\x1b[2m2026-11-29T00:22:57.150562Z\x1b[0m \x1b[32m INFO\x1b[0m \x1b[2mtakt_dash_backend::poller\x1b[0m"
    "\x1b[2m:\x1b[0m 定期読み取りの1サイクルを終えました。 \x1b[3mcycle_ms\x1b[0m\x1b[2m=\x1b[0m7824 "
    "\x1b[3mprojects\x1b[0m\x1b[2m=\x1b[0m5 \x1b[3mprojects_read\x1b[0m\x1b[2m=\x1b[0m5 "
    "\x1b[3mprojects_failed\x1b[0m\x1b[2m=\x1b[0m0 \x1b[3mevents_recorded\x1b[0m\x1b[2m=\x1b[0m0 "
    "\x1b[3mtool_calls\x1b[0m\x1b[2m=\x1b[0m77 \x1b[3mtool_failures\x1b[0m\x1b[2m=\x1b[0m3 "
    "\x1b[3mtool_timeouts\x1b[0m\x1b[2m=\x1b[0m0 \x1b[3mtools\x1b[0m\x1b[2m=\x1b[0m"
    "takt_get_goal(calls=21, failures=3, timeouts=0, total_ms=1679, max_ms=198, p95_ms=190), "
    "takt_list_goal_questions(calls=20, failures=0, timeouts=0, total_ms=70, max_ms=12, p95_ms=7), "
    "takt_list_goal_registration_proposals(calls=5, failures=0, timeouts=0, total_ms=546, max_ms=229, p95_ms=229), "
    "takt_list_goals(calls=15, failures=0, timeouts=0, total_ms=7446, max_ms=1149, p95_ms=1149), "
    "takt_list_standalone_inquiries(calls=5, failures=0, timeouts=0, total_ms=682, max_ms=201, p95_ms=201), "
    "takt_list_tasks(calls=11, failures=0, timeouts=0, total_ms=14511, max_ms=2095, p95_ms=2095)"
)
# poller_stop.rs の debug の行（同じ文言で cycle_ms が無い）。
DEBUG_CYCLE_LINE = (
    "2026-11-29T00:22:57.150600Z DEBUG takt_dash_backend::poller_stop: 定期読み取りの1サイクルを終えました。 "
    "projects_read=5 projects_failed=0 events_recorded=0"
)

T0 = mr.to_us("2026-11-29T01:00:00.000000Z")
SECOND = 1_000_000


def cycle_line(end_us, cycle_ms, tool_calls):
    """本番と同じ色つきの形の周期の行を作る。"""
    def field(key, value):
        return "\x1b[3m%s\x1b[0m\x1b[2m=\x1b[0m%s" % (key, value)

    return ("\x1b[2m%s\x1b[0m \x1b[32m INFO\x1b[0m \x1b[2mtakt_dash_backend::poller\x1b[0m\x1b[2m:\x1b[0m "
            "定期読み取りの1サイクルを終えました。 %s %s %s %s %s %s %s %s %s" % (
                mr.from_us(end_us), field("cycle_ms", cycle_ms), field("projects", 5),
                field("projects_read", 5), field("projects_failed", 0), field("events_recorded", 0),
                field("tool_calls", tool_calls), field("tool_failures", 0), field("tool_timeouts", 0),
                field("tools", "takt_list_tasks(calls=%d, failures=0, timeouts=0, total_ms=1, max_ms=1, p95_ms=1)"
                      % tool_calls)))


def steady_cycles(start_us, count, interval_us=SECOND, cycle_ms=900, tool_calls=10):
    """start_us から interval_us ごとに始まる周期 count 本の行。"""
    return [cycle_line(start_us + i * interval_us + cycle_ms * 1000, cycle_ms, tool_calls) for i in range(count)]


def l4_samples(times, code=200):
    return [{"at": "x", "exit": 0, "code": code, "time_total": t} for t in times]


def segment(round_no, seg, start_us, seconds=600, cpu=None, l4=None, streams=None):
    return {
        "type": "segment", "round": round_no, "segment": seg, "start": mr.from_us(start_us),
        "end": mr.from_us(start_us + seconds * SECOND), "seconds": seconds,
        "cpu": cpu or {"backend": {"start": "0:00.00", "end": "0:06.00"},
                       "takt_mcp": {"start": "0:00.00", "end": "1:00.00"}},
        "l4": l4 or {"tasks": l4_samples(["0.100"] * 60), "run_updates": l4_samples(["0.050"] * 60)},
        "streams": streams if streams is not None else [
            {"screen": "%032x" % i, "exit": 28, "size_download": 6000} for i in range(mr.STREAMS_PER_SEGMENT[seg])],
    }


def passing_round(round_no, start_us, tool_calls3=10):
    """L1〜L4 を満たす 1 回分（区間の記録と周期の行）。"""
    s1, s2, s3 = start_us, start_us + 600 * SECOND, start_us + 1200 * SECOND
    segs = [segment(round_no, 1, s1), segment(round_no, 2, s2), segment(round_no, 3, s3)]
    lines = steady_cycles(s2, 600) + steady_cycles(s3, 600, tool_calls=tool_calls3)
    return segs, lines


def meta():
    return {"type": "meta", "pids": {"backend": 1, "takt_mcp": 2}, "log_path": "unused",
            "target": {"project": "p", "task": "t", "run_slug": "r"}, "segment_seconds": 600}


def index(segs):
    return {(s["round"], s["segment"]): s for s in segs}


class ParseCycles(unittest.TestCase):
    def test_real_line_is_read(self):
        cycles = mr.parse_cycles(REAL_CYCLE_LINE + "\n")
        self.assertEqual(len(cycles), 1)
        c = cycles[0]
        self.assertEqual(c["cycle_ms"], 7824)
        self.assertEqual(c["tool_calls"], 77)
        self.assertEqual(c["end_us"], mr.to_us("2026-11-29T00:22:57.150562Z"))
        self.assertEqual(c["start_us"], c["end_us"] - 7_824_000)
        self.assertTrue(c["tools"].startswith("takt_get_goal(calls=21"))

    def test_e42_tier_counters_preserve_the_tools_suffix(self):
        prefix, marker, tools = REAL_CYCLE_LINE.partition("\x1b[3mtools\x1b[0m\x1b[2m=\x1b[0m")
        self.assertTrue(marker)
        line = (
            prefix + "full_projects=5 fast_projects=0 upgraded_projects=0 tool_skipped=0 stall_wait_ms=0 "
            "tasks_skipped=0 content_skipped=0 goals_upgraded=0 forced_tasks=0 local_mismatch=0 "
            + marker + tools
        )
        cycle, = mr.parse_cycles(line)
        self.assertEqual(cycle["cycle_ms"], 7824)
        self.assertEqual(cycle["tool_calls"], 77)
        self.assertEqual(cycle["tools"], tools)

    def test_line_without_cycle_ms_and_other_lines_are_skipped(self):
        text = "\n".join([
            DEBUG_CYCLE_LINE,
            "2026-11-29T00:22:58.000000Z  INFO takt_dash_backend::poller: 定期読み取りの1サイクルを終えました。 "
            "projects_read=5 projects_failed=0 events_recorded=0",
            "2026-11-29T00:22:59.000000Z  WARN takt_dash_backend: 道具の呼び出しが時間切れになりました tool=x",
            REAL_CYCLE_LINE,
        ])
        self.assertEqual([c["cycle_ms"] for c in mr.parse_cycles(text)], [7824])


class Quantile(unittest.TestCase):
    def test_p95_of_60_is_third_from_top(self):
        values = list(range(1, 61))
        self.assertEqual(mr.quantile(values, mr.P95), 58)

    def test_p50_of_3_is_middle(self):
        self.assertEqual(mr.quantile([Fraction("0.3"), Fraction("0.1"), Fraction("0.2")], mr.P50), Fraction("0.2"))

    def test_ps_time(self):
        self.assertEqual(mr.ps_seconds("11:19.53"), Fraction("679.53"))
        self.assertEqual(mr.ps_seconds("1:02:03.45"), Fraction("3723.45"))
        self.assertEqual(mr.ps_seconds(" 2-01:00:00.00\n"), Fraction(2 * 86400 + 3600))


class L1(unittest.TestCase):
    def seg2(self):
        return segment(1, 2, T0)

    def test_300_cycles_exactly_passes(self):
        result = mr.judge_l1(mr.parse_cycles("\n".join(steady_cycles(T0, 300, interval_us=1_500_000))), self.seg2())
        self.assertEqual(result["cycles"], 300)
        self.assertEqual(result["intervals"], 299)
        self.assertEqual(result["p50_us"], 1_500_000)
        self.assertTrue(result["pass"], result["reasons"])

    def test_299_cycles_fails(self):
        result = mr.judge_l1(mr.parse_cycles("\n".join(steady_cycles(T0, 299))), self.seg2())
        self.assertFalse(result["pass"])
        self.assertIn("周期が 299 本で 300 本に届かない", result["reasons"])

    def test_cycle_belongs_to_segment_by_its_start(self):
        # 区間の前に始まり区間の中で終わる周期と、区間の終わりちょうどに始まる周期は入らない。
        before = cycle_line(T0 + 500_000, 1000, 10)
        at_end = cycle_line(T0 + 600 * SECOND + 900_000, 900, 10)
        lines = [before] + steady_cycles(T0, 300) + [at_end]
        result = mr.judge_l1(mr.parse_cycles("\n".join(lines)), self.seg2())
        self.assertEqual(result["cycles"], 300)

    def test_p95_boundary(self):
        # 間隔 349 本: p95 は添字 floor(0.95·349)=331。上から 18 本を 3 秒ちょうどにすれば 331 は 3 秒。
        def with_tail(tail_us):
            starts, t = [], T0
            for i in range(350):
                starts.append(t)
                t += tail_us if i >= 350 - 1 - 18 else SECOND
            return mr.parse_cycles("\n".join(cycle_line(s + 900_000, 900, 10) for s in starts))

        ok = mr.judge_l1(with_tail(3_000_000), segment(1, 2, T0, seconds=1000))
        self.assertEqual(ok["p95_us"], 3_000_000)
        self.assertTrue(ok["pass"], ok["reasons"])
        ng = mr.judge_l1(with_tail(3_000_001), segment(1, 2, T0, seconds=1000))
        self.assertFalse(ng["pass"])

    def test_p50_just_over_fails(self):
        result = mr.judge_l1(mr.parse_cycles("\n".join(steady_cycles(T0, 300, interval_us=1_500_001))), self.seg2())
        self.assertFalse(result["pass"])


class L2(unittest.TestCase):
    def judge(self, calls2, calls3, extra=()):
        s2 = segment(1, 2, T0)
        s3 = segment(1, 3, T0 + 600 * SECOND)
        lines = steady_cycles(T0, 100, tool_calls=calls2) + steady_cycles(T0 + 600 * SECOND, 100, tool_calls=calls3)
        return mr.judge_l2(mr.parse_cycles("\n".join(list(lines) + list(extra))), s2, s3)

    def test_ten_percent_exactly_passes(self):
        result = self.judge(10, 11)
        self.assertEqual(result["diff"], Fraction(1, 10))
        self.assertTrue(result["pass"], result["reasons"])
        self.assertTrue(self.judge(10, 9)["pass"])

    def test_over_ten_percent_fails(self):
        # 区間 3 の 1 周期だけ 1 回多い: 差は (1001 − 1000·1.1 ではなく) 101/1000 で 10% を超える。
        s2 = segment(1, 2, T0)
        s3 = segment(1, 3, T0 + 600 * SECOND)
        lines = steady_cycles(T0, 100, tool_calls=10) + steady_cycles(T0 + 600 * SECOND, 100, tool_calls=11)
        lines.append(cycle_line(T0 + 700 * SECOND + 900_000, 900, 1))
        result = mr.judge_l2(mr.parse_cycles("\n".join(lines)), s2, s3)
        self.assertEqual(result["diff"], Fraction(101, 1000))
        self.assertFalse(result["pass"])

    def test_one_overlapping_cycle_fails(self):
        # 区間 2 の 2 本目の周期の後に、開始が前の行の時刻と同じ周期を 1 つ足す。
        prev_end = T0 + SECOND + 900_000
        overlap = cycle_line(prev_end + 50_000, 50, 0)
        result = self.judge(10, 10, [overlap])
        self.assertEqual(len(result["overlaps"]), 1)
        self.assertFalse(result["pass"])

    def test_start_just_after_previous_end_is_not_overlap(self):
        prev_end = T0 + SECOND + 900_000
        after = cycle_line(prev_end + 1 + 50_000, 50, 0)
        result = self.judge(10, 10, [after])
        self.assertEqual(result["overlaps"], [])
        self.assertTrue(result["pass"], result["reasons"])


class L3(unittest.TestCase):
    def judge(self, backend, mcp):
        return mr.judge_l3(segment(1, 2, T0, cpu={"backend": {"start": "1:00.00", "end": backend},
                                                    "takt_mcp": {"start": "10:00.00", "end": mcp}}))

    def test_limits_exactly_pass(self):
        # 600 秒の 10% は 60 秒、50% は 300 秒。
        result = self.judge("2:00.00", "15:00.00")
        self.assertEqual(result["processes"]["backend"]["share"], Fraction(1, 10))
        self.assertEqual(result["processes"]["takt_mcp"]["share"], Fraction(1, 2))
        self.assertTrue(result["pass"], result["reasons"])

    def test_over_limits_fail(self):
        self.assertFalse(self.judge("2:00.01", "15:00.00")["pass"])
        self.assertFalse(self.judge("2:00.00", "15:00.01")["pass"])


class L4(unittest.TestCase):
    def judge(self, tasks2, run_updates2=None, code2=200):
        s1 = segment(1, 1, T0)
        s2 = segment(1, 2, T0 + 600 * SECOND, l4={
            "tasks": l4_samples(tasks2, code=code2),
            "run_updates": l4_samples(run_updates2 or ["0.050"] * 60),
        })
        return mr.judge_l4(s1, s2)

    def test_two_outliers_do_not_count_third_does(self):
        # 区間 1 の p95 は 0.100。区間 2 は 0.150（比 1.5 ちょうど）に外れ値を足す。
        two = self.judge(["0.150"] * 58 + ["9.0", "10.0"])
        self.assertEqual(two["urls"]["tasks"]["p95_2"], Fraction("0.150"))
        self.assertEqual(two["urls"]["tasks"]["ratio"], Fraction(3, 2))
        self.assertTrue(two["pass"], two["reasons"])
        three = self.judge(["0.150"] * 57 + ["8.0", "9.0", "10.0"])
        self.assertEqual(three["urls"]["tasks"]["p95_2"], Fraction("8.0"))
        self.assertFalse(three["pass"])

    def test_each_url_is_judged(self):
        result = self.judge(["0.100"] * 60, run_updates2=["0.076"] * 60)
        self.assertEqual(result["urls"]["run_updates"]["ratio"], Fraction("0.076") / Fraction("0.050"))
        self.assertFalse(result["pass"])

    def test_non_200_fails(self):
        self.assertFalse(self.judge(["0.100"] * 60, code2=500)["pass"])

    def test_required_url_missing_fails(self):
        s1 = segment(1, 1, T0)
        s2 = segment(1, 2, T0 + 600 * SECOND, l4={"tasks": l4_samples(["0.1"] * 60)})
        result = mr.judge_l4(s1, s2)
        self.assertIn("run_updates を読んでいない", result["reasons"])

    def test_undersampled_fails(self):
        # 600 秒の区間に 1 本だけ（--l4-interval 600）では p95 を決めない。
        s1 = segment(1, 1, T0, l4={"tasks": l4_samples(["0.1"]), "run_updates": l4_samples(["0.1"])})
        s2 = segment(1, 2, T0 + 600 * SECOND, l4={"tasks": l4_samples(["0.1"]), "run_updates": l4_samples(["0.1"])})
        result = mr.judge_l4(s1, s2)
        self.assertFalse(result["pass"])
        self.assertIn("tasks の本数 1・1 が 10 秒ごとの 60・60 本に届かない", result["reasons"])

    def test_run_detail_is_judged_when_read(self):
        s1 = segment(1, 1, T0)
        s1["l4"]["run_detail"] = l4_samples(["0.2"] * 60)
        s2 = segment(1, 2, T0 + 600 * SECOND)
        s2["l4"]["run_detail"] = l4_samples(["0.4"] * 60)
        result = mr.judge_l4(s1, s2)
        self.assertEqual(result["urls"]["run_detail"]["ratio"], 2)
        self.assertFalse(result["pass"])


class Overall(unittest.TestCase):
    def evaluate(self, rounds):
        segs, lines = [], []
        for r, s, l in rounds:
            segs += s
            lines += l
        return mr.evaluate(meta(), index(segs), mr.parse_cycles("\n".join(lines)))

    def test_all_rounds_pass(self):
        r1 = passing_round(1, T0)
        r2 = passing_round(2, T0 + 1800 * SECOND)
        result = self.evaluate([(1, *r1), (2, *r2)])
        self.assertTrue(result["pass"], result["reasons"])
        self.assertEqual(result["rounds"][0]["L5"][3][0]["bytes_per_second"], 10)
        self.assertEqual(len(result["rounds"][0]["L5"][3]), 3)

    def test_one_round_out_fails(self):
        r1 = passing_round(1, T0)
        r2 = passing_round(2, T0 + 1800 * SECOND, tool_calls3=12)
        result = self.evaluate([(1, *r1), (2, *r2)])
        self.assertTrue(result["rounds"][0]["pass"])
        self.assertFalse(result["rounds"][1]["pass"])
        self.assertFalse(result["pass"])
        self.assertIn("外れた回: [2]", result["reasons"])

    def test_one_round_only_fails(self):
        result = self.evaluate([(1, *passing_round(1, T0))])
        self.assertFalse(result["pass"])

    def test_stream_that_did_not_last_fails_the_round(self):
        r1 = passing_round(1, T0)
        r2 = passing_round(2, T0 + 1800 * SECOND)
        r2[0][2]["streams"][1]["exit"] = 0
        result = self.evaluate([(1, *r1), (2, *r2)])
        self.assertFalse(result["rounds"][1]["pass"])
        self.assertIn("負荷: 区間 3 の要求の接続 1 本が区間の終わりまで続かなかった（curl の終了コード [0]）",
                      result["rounds"][1]["reasons"])
        self.assertFalse(result["pass"])

    def test_missing_stream_fails_the_round(self):
        r1 = passing_round(1, T0)
        r2 = passing_round(2, T0 + 1800 * SECOND)
        del r2[0][2]["streams"][2]
        result = self.evaluate([(1, *r1), (2, *r2)])
        self.assertIn("負荷: 区間 3 の要求の接続が 2 本で 3 本でない", result["rounds"][1]["reasons"])

    def test_l5_does_not_affect_pass(self):
        r1 = passing_round(1, T0)
        r2 = passing_round(2, T0 + 1800 * SECOND)
        for s in r1[0] + r2[0]:
            for stream in s["streams"]:
                stream["size_download"] = 10 ** 12
        self.assertTrue(self.evaluate([(1, *r1), (2, *r2)])["pass"])

    def test_report_command_writes_text_and_json(self):
        r1 = passing_round(1, T0)
        r2 = passing_round(2, T0 + 1800 * SECOND, tool_calls3=12)
        with tempfile.TemporaryDirectory() as tmp:
            raw = os.path.join(tmp, "raw.jsonl")
            log = os.path.join(tmp, "backend.log")
            out_json = os.path.join(tmp, "report.json")
            with open(raw, "w") as f:
                for record in [meta()] + r1[0] + r2[0]:
                    f.write(json.dumps(record) + "\n")
            with open(log, "w") as f:
                f.write("\n".join(r1[1] + r2[1]) + "\n")
            buffer = io.StringIO()
            with redirect_stdout(buffer):
                code = tool.main(["report", "--raw", raw, "--log", log, "--json", out_json])
            self.assertEqual(code, 1)
            text = buffer.getvalue()
            self.assertIn("## 回 1: 合格", text)
            self.assertIn("## 回 2: 不合格", text)
            self.assertIn("## 総合（どの回でも満たす）: 不合格", text)
            with open(out_json) as f:
                self.assertFalse(json.load(f)["pass"])


class Connections(unittest.TestCase):
    SCREEN = "ab" * 16

    def report(self, segs, lines):
        with tempfile.TemporaryDirectory() as tmp:
            raw = os.path.join(tmp, "raw.jsonl")
            log = os.path.join(tmp, "backend.log")
            out_json = os.path.join(tmp, "report.json")
            with open(raw, "w") as f:
                for record in [meta()] + segs:
                    f.write(json.dumps(record) + "\n")
            with open(log, "w") as f:
                f.write("\n".join(lines) + "\n")
            buffer = io.StringIO()
            with redirect_stdout(buffer):
                tool.main(["report", "--raw", raw, "--log", log, "--json", out_json])
            with open(out_json) as f:
                return buffer.getvalue(), json.load(f)

    def closed_stream(self, segment_record, after_us):
        end = mr.from_us(mr.to_us(segment_record["start"]) + after_us)
        return {"screen": self.SCREEN, "end": end, "exit": 0, "size_download": 193700}

    def connection_line(self, text):
        found = [line for line in text.splitlines() if self.SCREEN in line]
        self.assertEqual(len(found), 1, "閉じた接続の行が 1 本:\n%s" % text)
        return found[0]

    def test_report_shows_each_connection_of_a_failed_round(self):
        segs, lines = passing_round(1, T0)
        closed = self.closed_stream(segs[2], 16_200_000)
        segs[2]["streams"][1] = closed
        text, result = self.report(segs, lines)
        line = self.connection_line(text)
        for part in ("区間 3", closed["end"], "区間の始めから 16.200 秒", "curl の終了コード 0", "193700 B"):
            self.assertIn(part, line)
        self.assertEqual(result["rounds"][0]["connections"]["3"]["streams"][1], closed)
        self.assertEqual(len(result["rounds"][0]["connections"]["2"]["streams"]), 1)

    def test_report_shows_connections_of_a_round_with_a_missing_segment(self):
        segs, lines = passing_round(1, T0)
        closed = self.closed_stream(segs[2], 2_000_000)
        segs[2]["streams"][1] = closed
        text, result = self.report([segs[0], segs[2]], lines)
        self.assertIn(closed["end"], self.connection_line(text))
        self.assertEqual(result["rounds"][0]["connections"]["3"]["streams"][1], closed)

    def test_report_reads_a_record_without_end_times(self):
        segs, lines = passing_round(1, T0)
        segs[2]["streams"][1] = {"screen": self.SCREEN, "exit": 0, "size_download": 193700}
        text, result = self.report(segs, lines)
        line = self.connection_line(text)
        for part in ("終わり —", "curl の終了コード 0", "193700 B"):
            self.assertIn(part, line)
        self.assertIsNone(result["rounds"][0]["connections"]["3"]["streams"][1]["end"])


class Run(unittest.TestCase):
    def write_tasks(self, tmp, name, text):
        cwd = os.path.join(tmp, name)
        os.makedirs(os.path.join(cwd, ".takt"))
        with open(os.path.join(cwd, ".takt", "tasks.yaml"), "w") as f:
            f.write(text)
        return {"name": name, "server": "m", "cwd": cwd}

    def test_candidates_read_the_task_list_layouts_backend_accepts(self):
        # 2 つ下げた並び・下げない並び・引用符の値。run_slug の無いタスクは選ばない。
        with tempfile.TemporaryDirectory() as tmp:
            indented = self.write_tasks(tmp, "indented", "\n".join([
                "tasks:",
                "  - goal_id: g",
                "    name: older",
                "    run_slug: 20261113-163132-older-x",
                "    completion:",
                "      name: nested",
                "  - name: newer",
                "    status: completed",
                "    run_slug: '20261124-103658-newer-y'",
                "  - name: never-ran",
                "    status: pending",
            ]) + "\n")
            flat = self.write_tasks(tmp, "flat", "tasks:\n- name: newest\n  run_slug: 20261128-000000-newest-z\n"
                                                 "- name: old\n  run_slug: 20261101-000000-old-z\n")
            missing = {"name": "missing", "server": "m", "cwd": os.path.join(tmp, "nowhere")}
            found = tool.candidates({"projects": [indented, flat, missing]})
        self.assertEqual(found, [
            {"project": "indented", "task": "newer", "run_slug": "20261124-103658-newer-y"},
            {"project": "flat", "task": "newest", "run_slug": "20261128-000000-newest-z"},
        ])

    def test_l4_reads_stay_on_schedule_and_cpu_ends_at_the_deadline(self):
        # 読みが 1.5 秒かかっても、2 本目の読みは 1 秒の時刻に始まり、CPU の終わりは 2 秒の時刻に読む。
        events = []
        t0 = [None]

        def slow_read(url):
            events.append(("read", url, time.monotonic() - t0[0]))
            time.sleep(1.5)
            return {"at": "%f" % time.monotonic(), "exit": 0, "code": 200, "time_total": "1.5"}

        def ps(pid):
            if t0[0] is None:
                t0[0] = time.monotonic()
            events.append(("ps", pid, time.monotonic() - t0[0]))
            return "0:00.00"

        saved = (tool.read_once, tool.ps_time)
        tool.read_once, tool.ps_time = slow_read, ps
        try:
            args = tool.parse_args(["run", "--segment-seconds", "2", "--l4-interval", "1"])
            record = tool.run_segment(args, {"backend": 1}, {"tasks": "u1", "run_updates": "u2"}, 1, 1)
        finally:
            tool.read_once, tool.ps_time = saved
        reads = sorted(t for kind, _, t in events if kind == "read")
        self.assertEqual(len(reads), 4)
        self.assertLess(reads[-1], 1.4)
        ps_end = [t for kind, _, t in events if kind == "ps"][-1]
        self.assertGreaterEqual(ps_end, 2.0)
        self.assertLess(ps_end, 2.4)
        self.assertEqual([len(v) for v in record["l4"].values()], [2, 2])

    def test_streams_are_killed_when_the_segment_fails(self):
        # 区間の終わりの ps が失敗しても、要求の接続（ここでは sleep）を残さない。
        started = []
        real_popen = subprocess.Popen

        def popen(argv, **kwargs):
            proc = real_popen(["sleep", "30"], **kwargs)
            started.append(proc)
            return proc

        calls = []

        def ps(pid):
            calls.append(pid)
            if len(calls) > 1:
                raise tool.MeasureError("ps が読めない")
            return "0:00.00"

        saved = (subprocess.Popen, tool.ps_time)
        subprocess.Popen, tool.ps_time = popen, ps
        try:
            args = tool.parse_args(["run", "--segment-seconds", "1", "--l4-interval", "1"])
            with self.assertRaises(tool.MeasureError):
                tool.run_segment(args, {"backend": 1}, {}, 1, 3)
        finally:
            subprocess.Popen, tool.ps_time = saved
        self.assertEqual(len(started), 3)
        self.assertTrue(all(proc.poll() is not None for proc in started))

    def test_each_stream_records_when_its_curl_ended(self):
        # 区間の途中で閉じた接続は、curl が終わった時刻を残す。区間の後にまとめて読んだ時刻でも、
        # 前の接続を待ち終えた時刻でもない。
        plans = iter([("2.2", "28", "6000"), ("0.3", "0", "193700"), ("2.2", "28", "6001")])
        real_popen = subprocess.Popen

        def popen(argv, **kwargs):
            seconds, code, size = next(plans)
            return real_popen(["sh", "-c", 'sleep "$1"; echo "$3"; exit "$2"', "sh", seconds, code, size], **kwargs)

        saved = (subprocess.Popen, tool.ps_time)
        subprocess.Popen, tool.ps_time = popen, lambda pid: "0:00.00"
        try:
            args = tool.parse_args(["run", "--segment-seconds", "2", "--l4-interval", "2"])
            record = tool.run_segment(args, {"backend": 1}, {}, 1, 3)
        finally:
            subprocess.Popen, tool.ps_time = saved
        streams = record["streams"]
        self.assertEqual([(s["exit"], s["size_download"]) for s in streams], [(28, 6000), (0, 193700), (28, 6001)])
        self.assertTrue(all(s.get("end") for s in streams), "接続ごとの終わりの時刻がある: %s" % streams)
        after = [(mr.to_us(s["end"]) - mr.to_us(record["start"])) / SECOND for s in streams]
        self.assertGreaterEqual(after[1], 0.3)
        self.assertLess(after[1], 1.5)
        for held in (after[0], after[2]):
            self.assertGreaterEqual(held, 2.2)

    def test_report_with_unreadable_input_exits_2(self):
        with tempfile.TemporaryDirectory() as tmp:
            broken = os.path.join(tmp, "broken.jsonl")
            with open(broken, "w") as f:
                f.write("{not json\n")
            raw = os.path.join(tmp, "raw.jsonl")
            log = os.path.join(tmp, "backend.log")
            with open(raw, "w") as f:
                f.write(json.dumps(meta()) + "\n")
            with open(log, "w") as f:
                f.write("")
            cases = [
                ["report", "--raw", os.path.join(tmp, "missing.jsonl"), "--log", log],
                ["report", "--raw", broken, "--log", log],
                ["report", "--raw", raw, "--log", os.path.join(tmp, "missing.log")],
                ["report", "--raw", raw, "--log", log, "--json", os.path.join(tmp, "no", "dir", "r.json")],
            ]
            for argv in cases:
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                    self.assertEqual(tool.main(argv), 2, argv)

    def test_dry_run_executes_nothing_and_hides_headers(self):
        token = "".join(["sec", "ret-", "token-", "for-", "test"])
        with tempfile.TemporaryDirectory() as tmp:
            cwd = os.path.join(tmp, "proj")
            os.makedirs(os.path.join(cwd, ".takt"))
            with open(os.path.join(cwd, ".takt", "tasks.yaml"), "w") as f:
                f.write("tasks:\n  - name: t1\n    run_slug: 20261128-000000-t1-a\n")
            config = {
                "mcpServers": {"m": {"type": "http", "url": "http://127.0.0.1:43117/",
                                     "headers": {"Authorization": "Bearer " + token}}},
                "projects": [{"name": "proj", "server": "m", "cwd": cwd}],
            }
            config_path = os.path.join(tmp, "taktdash.config.json")
            with open(config_path, "w") as f:
                json.dump(config, f)

            def refuse(*args, **kwargs):
                raise AssertionError("dry-run が実行した: %r" % (args,))

            saved = (subprocess.run, subprocess.Popen)
            subprocess.run, subprocess.Popen = refuse, refuse
            buffer = io.StringIO()
            overridden = io.StringIO()
            try:
                with redirect_stdout(buffer):
                    code = tool.main(["run", "--dry-run", "--config", config_path, "--segment-seconds", "20"])
                with redirect_stdout(overridden):
                    tool.main(["run", "--dry-run", "--config", config_path, "--backend-port", "50099"])
            finally:
                subprocess.run, subprocess.Popen = saved
        self.assertIn("lsof -nP -iTCP:50099 -sTCP:LISTEN -t", overridden.getvalue())
        text = buffer.getvalue()
        self.assertEqual(code, 0)
        self.assertNotIn(token, text)
        self.assertIn("lsof -nP -iTCP:43117 -sTCP:LISTEN -t", text)
        self.assertIn("lsof -nP -iTCP:50051 -sTCP:LISTEN -t", text)
        self.assertIn("/api/tasks/proj?task=t1", text)
        self.assertIn("/api/runs/20261128-000000-t1-a/updates", text)
        self.assertIn("curl -sN --max-time 20 -o /dev/null -w '%{size_download}\\n' "
                      "'http://127.0.0.1:3000/api/state?refresh_ms=1000&screen=<32桁16進>&attempt=1'", text)
        self.assertEqual(text.count("回 1 区間"), 3)
        self.assertEqual(text.count("回 2 区間"), 3)


if __name__ == "__main__":
    unittest.main()
