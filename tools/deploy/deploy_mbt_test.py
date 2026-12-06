#!/usr/bin/env python3
"""Quint モデル specs/quint/deploy-rollback/deployRollback.qnt の跡を、反映のスクリプトの手順へ写す MBT
（docs/design/issue-302.md §8）。

`quint run --mbt --out-itf` で fixed の跡を書き出し、各 action を Engine の1つの段の手順（または
差し替えた環境の変化）へ写す。各手順のあとに、段・リンクの向き先・current・previous・候補・動いている版・
DB と退避の版・確認済みと戻した版・版のディレクトリを、モデルの状態と比べる。あわせて、どの状態でも
§7.3 の始めるときの確かめが通ること（途中で落ちても再開できる状態であること）を確かめる。

使い方（リポジトリの根から）:
    QUINT_BIN=node_modules/.bin/quint python3 tools/deploy/deploy_mbt_test.py
"""

import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from collections import Counter

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from deploy_ci import FAILURE, SUCCESS  # noqa: E402
from deploy_engine import Engine  # noqa: E402
from deploy_fakes import build_world, read_db, sha_of  # noqa: E402
from deploy_state import DB_NAMES, load_state  # noqa: E402

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SPEC = os.path.join(REPO_ROOT, "specs", "quint", "deploy-rollback", "deployRollback.qnt")
SEED = "0x302"
TRACES = 200
STEPS = 14
ENGINE_ACTIONS = ("pickCandidate", "buildOk", "buildFail", "preflight", "stopAndBackup", "switchOver",
                  "verify", "rollback", "rollbackCheck")
MUST_REACH = ENGINE_ACTIONS + ("pushMain", "ciFinish", "envChange")


def decode(value):
    """ITF の値を Python の値へ。"""
    if isinstance(value, dict):
        if "#bigint" in value:
            return int(value["#bigint"])
        if "#set" in value:
            return frozenset(decode(v) for v in value["#set"])
        if "#map" in value:
            return {decode(k): decode(v) for k, v in value["#map"]}
        if "#tup" in value:
            return tuple(decode(v) for v in value["#tup"])
        if "tag" in value:
            if value["tag"] == "Some":
                return decode(value["value"])
            if value["tag"] == "None":
                return None
            return value["tag"]
        return {k: decode(v) for k, v in value.items()}
    if isinstance(value, list):
        return [decode(v) for v in value]
    return value


def model_state(raw):
    return {k.rsplit("::", 1)[-1]: decode(v) for k, v in raw.items() if not k.startswith(("#", "mbt::"))}


def generate_traces(out_dir):
    quint = os.environ.get("QUINT_BIN") or os.path.join(REPO_ROOT, "node_modules", ".bin", "quint")
    os.makedirs(out_dir, exist_ok=True)
    r = subprocess.run([quint, "run", SPEC, "--main", "fixed", "--max-steps", str(STEPS),
                        "--max-samples", str(TRACES), "--n-traces", str(TRACES), "--mbt",
                        "--out-itf", os.path.join(out_dir, "t_{seq}.itf.json"), "--seed", SEED],
                       capture_output=True, text=True)
    if r.returncode != 0:
        raise AssertionError("quint run に失敗しました:\n%s%s" % (r.stdout[-2000:], r.stderr[-2000:]))
    return sorted(glob.glob(os.path.join(out_dir, "t_*.itf.json")))


class Replayer:
    def __init__(self, root):
        self.layout, self.host, _ = build_world(root, n_commits=4, current_index=0)
        self.host.tip = 0
        self.sha = [sha_of(i) for i in range(4)]
        self.index = {s: i for i, s in enumerate(self.sha)}

    def engine(self):
        return Engine(self.layout, self.host, load_state(self.layout.state_file), log=lambda line: None)

    def apply(self, action, picks, before):
        h = self.host
        if action == "pushMain":
            h.tip += 1
            h.healthy[self.sha[h.tip]] = picks["h"]
            h.ci.pop(self.sha[h.tip], None)
        elif action == "ciFinish":
            h.ci[self.sha[picks["c"]]] = SUCCESS if picks["ok"] else FAILURE
        elif action == "envChange":
            h.env_ok = not h.env_ok
        elif action in ENGINE_ACTIONS:
            if action in ("buildOk", "buildFail"):
                cand = self.sha[before["cand"]]
                (h.build_fail.discard if action == "buildOk" else h.build_fail.add)(cand)
            self.engine().step()
        else:
            raise AssertionError("知らない action %s" % action)

    def project(self):
        st = load_state(self.layout.state_file)
        jobs = set(self.host.jobs.values())
        if len(jobs) != 1:
            raise AssertionError("web と backend が別の版で動いています: %s" % self.host.jobs)
        serving = jobs.pop()
        rejected = {self.index[s] for s in st.rejected}
        backup = read_db(os.path.join(st.backup_dir, DB_NAMES[0])) if st.backup_dir else None
        return {
            "phase": st.phase,
            "link": self.index[self.layout.link_target_sha()],
            "current": self.index[st.current],
            "previous": self.index[st.previous] if st.previous else None,
            "cand": self.index[st.cand] if st.cand else None,
            "serving": -1 if serving is None else self.index[serving],
            "db": read_db(os.path.join(self.layout.shared_data, DB_NAMES[0])),
            "backup": backup,
            "verified": {self.index[s] for s in st.verified},
            "rejected": rejected,
            "releases": {self.index[n] for n in self.layout.release_names()} - rejected,
        }

    def compare(self, m):
        p = self.project()
        want = {
            "phase": m["phase"], "link": m["current"], "current": m["current"], "serving": m["serving"],
            "db": m["db"], "verified": set(m["verified"]), "rejected": set(m["rejected"]),
        }
        if m["phase"] != "Building":
            want["releases"] = set(m["releases"]) - set(m["rejected"])
        if m["phase"] in ("Verifying", "RollingBack", "RollbackVerifying", "Halted"):
            want["previous"] = m["previous"]
        if m["phase"] not in ("Idle", "Halted"):
            want["cand"] = m["cand"]
        if m["backup"] != -1:
            want["backup"] = m["backup"]
        diff = {k: (v, p[k]) for k, v in want.items() if p[k] != v}
        problems = self.engine().startup_problems()
        return diff, problems


class DeployRollbackMbtTest(unittest.TestCase):
    def test_traces_match_the_engine(self):
        work = tempfile.mkdtemp(prefix="deploy-mbt-")
        self.addCleanup(shutil.rmtree, work)
        traces = generate_traces(os.path.join(work, "itf"))
        self.assertEqual(len(traces), TRACES)
        reached = Counter()
        for n, path in enumerate(traces):
            with open(path, encoding="utf-8") as f:
                states = json.load(f)["states"]
            rep = Replayer(os.path.join(work, "w%d" % n))
            before = model_state(states[0])
            for i, raw in enumerate(states[1:], start=1):
                action = raw["mbt::actionTaken"]
                picks = decode(raw.get("mbt::nondetPicks") or {})
                after = model_state(raw)
                rep.apply(action, picks, before)
                reached[action] += 1
                diff, problems = rep.compare(after)
                where = "%s の %d 手目（%s）" % (os.path.basename(path), i, action)
                self.assertEqual(diff, {}, "モデル（左）と実装（右）が食い違いました: " + where)
                self.assertEqual(problems, [], "始めるときの確かめが通りません: " + where)
                before = after
            shutil.rmtree(os.path.join(work, "w%d" % n))
        for action in MUST_REACH:
            self.assertGreater(reached[action], 0, "action %s に届きませんでした" % action)
        print("deploy-rollback MBT: %d 本、action の回数 %s" % (len(traces), dict(sorted(reached.items()))))


if __name__ == "__main__":
    unittest.main()
