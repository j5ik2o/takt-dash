#!/usr/bin/env python3
"""Review Thread Resolution の起動条件に PR のイベントを流し、run とジョブができるかを確かめる。

issue_comment は既定のブランチで走るので、購読すると main に run ができる。
pull_request_review_comment は、スレッドへの返信1件で pull_request_review と2本目の run を作る。
ボットの本文の無いレビューも評価する。スレッドへの返信か、本文を省いて新しい指摘を付けた
レビューかは、イベントの中身では区別できない（ペイロードが同じ）。
直す前の定義と、本文の無いボットのレビューを飛ばす if を、負の対照として再生する。PyYAML は使わない。
"""

from __future__ import annotations

import re
import unittest
from pathlib import Path
from typing import Literal

WORKFLOW = (
    Path(__file__).resolve().parents[2]
    / ".github"
    / "workflows"
    / "review-thread-resolution.yml"
)

Outcome = Literal["evaluated", "skipped", "no run"]

# 直す前の定義（そのままの写し）。issue_comment と pull_request_review_comment を購読し、
# pull_request を購読せず、ジョブに if が無かった。
BEFORE = """\
name: Review Thread Resolution

on:
  pull_request_review:
    types: [submitted, edited, dismissed]
  pull_request_review_comment:
    types: [created, edited, deleted]
  issue_comment:
    types: [created, edited, deleted]
  schedule:
    - cron: "17 18 * * *"
  workflow_dispatch:
    inputs:
      pr_number:
        description: PR number to refresh. Leave empty to refresh all open main PRs.
        required: false
        type: string
      wait_for_other_checks:
        description: Wait for other PR checks before evaluating review threads.
        required: false
        default: true
        type: boolean

jobs:
  refresh:
    uses: j5ik2o/ci/.github/workflows/review-thread-resolution.yml@v2
    permissions:
      contents: read
      checks: write
      statuses: write
      issues: read
      pull-requests: read
    with:
      pr_number: ${{ inputs.pr_number }}
      wait_for_other_checks: ${{ format('{0}', inputs.wait_for_other_checks) }}
      base_branch: main
      required_context: Check unresolved comments
      extra_ignored_auto_report_author_patterns: |
        coderabbitai\tReview limit reached
        cursor\tBugbot couldn't run - usage limit reached
        chatgpt-codex-connector\tCodex Review Summary
      ci_ref: v2
"""

# j5ik2o/takt-dash#552 の定義（そのままの写し）。pull_request の edited を購読せず、
# base を main に付け替えた PR に status が付かなかった。
WITHOUT_EDITED = """\
name: Review Thread Resolution

on:
  # 新しい head にも必須の status を付ける。
  pull_request:
    branches: [main]
    types: [opened, synchronize, reopened]
  # スレッドへの返信は、1件でも pull_request_review の submitted として届く。
  # pull_request_review_comment は同じ返信で2本目の run を作るだけなので購読しない。
  pull_request_review:
    types: [submitted, edited, dismissed]
  # issue_comment は購読しない。既定のブランチで走るので、ボットの要約の編集の
  # たびに main で run ができていた。トップレベルの要約への「対応済み：」は
  # `gh pr review <N> --comment` で書けば pull_request_review で評価される。
  # トップレベルのコメントで書いたときは
  # `gh workflow run review-thread-resolution.yml -f pr_number=<N>` で評価する。
  schedule:
    - cron: "17 18 * * *"
  workflow_dispatch:
    inputs:
      pr_number:
        description: PR number to refresh. Leave empty to refresh all open main PRs.
        required: false
        type: string
      wait_for_other_checks:
        description: Wait for other PR checks before evaluating review threads.
        required: false
        default: true
        type: boolean

jobs:
  # ボットの本文の無いレビューも評価する（if で飛ばさない）。既存スレッドへの返信か、
  # 本文を省いて新しい指摘を付けたレビューかは、イベントの中身では区別できない。
  # マージキューが無く、飛ばした分を後で評価し直す run も無い。
  refresh:
    uses: j5ik2o/ci/.github/workflows/review-thread-resolution.yml@v2
    permissions:
      contents: read
      checks: write
      statuses: write
      issues: read
      pull-requests: read
    with:
      pr_number: ${{ inputs.pr_number }}
      wait_for_other_checks: ${{ format('{0}', inputs.wait_for_other_checks) }}
      base_branch: main
      required_context: Check unresolved comments
      extra_ignored_auto_report_author_patterns: |
        coderabbitai\tReview limit reached
        cursor\tBugbot couldn't run - usage limit reached
        chatgpt-codex-connector\tCodex Review Summary
      ci_ref: v2
"""

# ボットの本文の無いレビューを飛ばす if（ideo-plus/fraktor-rs#1381 の形）。マージキューの
# 無いリポジトリでは、本文を省いた新しい指摘のレビューを取りこぼす。
SKIP_BOT_NO_BODY_IF = (
    "!(github.event.sender.type == 'Bot' && github.event_name == 'pull_request_review'"
    " && github.event.action == 'submitted' && !github.event.review.body)"
)

TOKEN = re.compile(
    r"\s*(?:(?P<str>'(?:[^']|'')*')|(?P<op>&&|\|\||==|!=|[!().])|(?P<name>[A-Za-z_][A-Za-z0-9_-]*))"
)


class Expression:
    """起動条件で使う分だけの GitHub Actions の式（!、&&、||、==、!=、括弧、文字列、プロパティ）。"""

    def __init__(self, text: str, context: dict):
        text = text.strip()
        if text.startswith("${{") and text.endswith("}}"):
            text = text[3:-2]
        self.tokens = []
        pos, text = 0, text.strip()
        while pos < len(text):
            match = TOKEN.match(text, pos)
            if not match:
                raise ValueError(f"式を読めない: {text[pos : pos + 20]!r}")
            self.tokens.append((match.lastgroup, match.group(match.lastgroup)))
            pos = match.end()
        self.pos = 0
        self.context = context

    def peek(self) -> str | None:
        return self.tokens[self.pos][1] if self.pos < len(self.tokens) else None

    def take(self, expected: str | None = None) -> tuple[str, str]:
        token = self.tokens[self.pos]
        if expected is not None and token[1] != expected:
            raise ValueError(f"{expected!r} のはずが {token[1]!r}")
        self.pos += 1
        return token

    def value(self):
        result = self.disjunction()
        if self.pos != len(self.tokens):
            raise ValueError(f"余った字句 {self.peek()!r}")
        return result

    def disjunction(self):
        result = self.conjunction()
        while self.peek() == "||":
            self.take()
            right = self.conjunction()
            result = result if truthy(result) else right
        return result

    def conjunction(self):
        result = self.unary()
        while self.peek() == "&&":
            self.take()
            right = self.unary()
            result = right if truthy(result) else result
        return result

    def unary(self):
        if self.peek() == "!":
            self.take()
            return not truthy(self.unary())
        left = self.primary()
        if self.peek() in ("==", "!="):
            op = self.take()[1]
            equal = loose_equal(left, self.primary())
            return equal if op == "==" else not equal
        return left

    def primary(self):
        kind, text = self.take()
        if text == "(":
            result = self.disjunction()
            self.take(")")
            return result
        if kind == "str":
            return text[1:-1].replace("''", "'")
        if text in ("true", "false", "null"):
            return {"true": True, "false": False, "null": None}[text]
        result = self.context.get(text)
        while self.peek() == ".":
            self.take()
            key = self.take()[1]
            result = result.get(key) if isinstance(result, dict) else None
        return result


def truthy(value) -> bool:
    return value not in (None, False, 0, "")


def loose_equal(left, right) -> bool:
    if isinstance(left, str) and isinstance(right, str):
        return left.casefold() == right.casefold()
    return left == right


def evaluate(expression: str, context: dict):
    return Expression(expression, context).value()


def read_definition(text: str) -> tuple[dict[str, set[str] | None], str]:
    """ワークフローの on: の購読名とその types（無ければ None）、refresh ジョブの if を取り出す。"""
    on_block = re.search(r"^on:\n((?:[ #].*\n|\n)*)", text, re.MULTILINE).group(1)
    triggers = {}
    for match in re.finditer(r"^  ([a-z_]+):\n((?:    .*\n)*)", on_block, re.MULTILINE):
        types = re.search(r"^    types: \[(.*)\]$", match.group(2), re.MULTILINE)
        triggers[match.group(1)] = (
            {name.strip() for name in types.group(1).split(",")} if types else None
        )
    block = re.search(r"^  refresh:\n((?:    .*\n)*)", text, re.MULTILINE).group(1)
    folded = re.search(r"^    if: >-\n((?:      .*\n)+)", block, re.MULTILINE)
    job_if = (
        " ".join(line.strip() for line in folded.group(1).splitlines())
        if folded
        else "true"
    )
    return triggers, job_if


def sender(login: str) -> dict:
    return {"login": login, "type": "Bot" if login.endswith("[bot]") else "User"}


def pr_event(action: str, login: str, changes: dict | None = None) -> tuple[str, dict]:
    payload = {
        "action": action,
        "sender": sender(login),
        "pull_request": {"number": 42, "base": {"ref": "main"}},
    }
    if changes is not None:
        payload["changes"] = changes
    return "pull_request", payload


def review(action: str, login: str, body: str | None) -> tuple[str, dict]:
    payload = {"pull_request": {"number": 42}, "review": {"body": body}}
    return "pull_request_review", {"action": action, "sender": sender(login), **payload}


def review_comment(action: str, login: str) -> tuple[str, dict]:
    payload = {
        "pull_request": {"number": 42},
        "comment": {"user": {"login": login}, "body": "x"},
    }
    return "pull_request_review_comment", {
        "action": action,
        "sender": sender(login),
        **payload,
    }


def comment(action: str, login: str, body: str) -> tuple[str, dict]:
    payload = {
        "issue": {"number": 42, "pull_request": {"url": "u"}},
        "comment": {"user": {"login": login}, "body": body},
    }
    return "issue_comment", {"action": action, "sender": sender(login), **payload}


def other(event_name: str, login: str) -> tuple[str, dict]:
    return event_name, {"sender": sender(login)}


SUMMARY = "<!-- This is an auto-generated comment: summarize by coderabbit.ai -->\nWalkthrough"

# 期待が 2 つあるものは、どちらでも評価のジョブが動かない（run ができても job は skipped）。
EVENTS: list[tuple[str, tuple[str, dict], Outcome | tuple[Outcome, ...]]] = [
    ("人の push", pr_event("synchronize", "j5ik2o"), "evaluated"),
    ("ボットの push", pr_event("synchronize", "dependabot[bot]"), "evaluated"),
    ("PR を開く", pr_event("opened", "j5ik2o"), "evaluated"),
    (
        "base を main に付け替える",
        pr_event("edited", "j5ik2o", {"base": {"ref": {"from": "feature"}}}),
        "evaluated",
    ),
    (
        "PR の本文の編集",
        pr_event("edited", "cursor[bot]", {"body": {"from": "x"}}),
        ("skipped", "no run"),
    ),
    (
        "PR のタイトルの編集",
        pr_event("edited", "j5ik2o", {"title": {"from": "x"}}),
        ("skipped", "no run"),
    ),
    (
        "ボットの本文のあるレビュー",
        review("submitted", "coderabbitai[bot]", "Actionable comments posted: 2"),
        "evaluated",
    ),
    (
        "ボットのスレッドへの返信",
        review("submitted", "coderabbitai[bot]", None),
        "evaluated",
    ),
    (
        "ボットの本文を省いた新しい指摘のレビュー",
        review("submitted", "coderabbitai[bot]", None),
        "evaluated",
    ),
    (
        "ボットの本文が空のレビュー",
        review("submitted", "coderabbitai[bot]", ""),
        "evaluated",
    ),
    (
        "ボットのスレッドへの返信のコメント",
        review_comment("created", "coderabbitai[bot]"),
        "no run",
    ),
    (
        "人のスレッドへの返信のコメント",
        review_comment("created", "j5ik2o"),
        "no run",
    ),
    (
        "ボットのレビューの編集",
        review("edited", "coderabbitai[bot]", "Actionable comments posted: 2"),
        "evaluated",
    ),
    (
        "ボットの本文の無いレビューの却下",
        review("dismissed", "coderabbitai[bot]", None),
        "evaluated",
    ),
    ("人のスレッドへの返信", review("submitted", "j5ik2o", None), "evaluated"),
    (
        "人のレビューでの対応済み",
        review("submitted", "j5ik2o", "対応済み：直した"),
        "evaluated",
    ),
    (
        "人のトップレベルの対応済み",
        comment("created", "j5ik2o", "対応済み：直した"),
        "no run",
    ),
    (
        "CodeRabbit の要約の編集",
        comment("edited", "coderabbitai[bot]", SUMMARY),
        "no run",
    ),
    (
        "Codex のトップレベルのコメント",
        comment("created", "chatgpt-codex-connector[bot]", "Codex Review"),
        "no run",
    ),
    ("毎日の再評価", other("schedule", "j5ik2o"), "evaluated"),
    ("手で流す評価", other("workflow_dispatch", "j5ik2o"), "evaluated"),
]


def outcome(
    triggers: dict[str, set[str] | None], job_if: str, event: tuple[str, dict]
) -> Outcome:
    event_name, payload = event
    if event_name not in triggers:
        return "no run"
    types = triggers[event_name]
    if types is not None and payload.get("action") not in types:
        return "no run"
    context = {"github": {"event_name": event_name, "event": payload}, "inputs": {}}
    return "evaluated" if evaluate(job_if, context) else "skipped"


def violations(triggers: dict[str, set[str] | None], job_if: str) -> list[str]:
    found = []
    for name, event, expected in EVENTS:
        allowed = expected if isinstance(expected, tuple) else (expected,)
        actual = outcome(triggers, job_if, event)
        if actual not in allowed:
            found.append(f"{name}: {actual}（期待は {' か '.join(allowed)}）")
    return found


class ReviewThreadResolutionTriggers(unittest.TestCase):
    def test_runs_only_from_pr_events_and_evaluates_every_review(self):
        triggers, job_if = read_definition(WORKFLOW.read_text(encoding="utf-8"))
        self.assertEqual(violations(triggers, job_if), [])

    def test_before_the_fix_comments_ran_on_main_and_pushes_got_no_status(self):
        self.assertEqual(
            violations(*read_definition(BEFORE)),
            [
                "人の push: no run（期待は evaluated）",
                "ボットの push: no run（期待は evaluated）",
                "PR を開く: no run（期待は evaluated）",
                "base を main に付け替える: no run（期待は evaluated）",
                "ボットのスレッドへの返信のコメント: evaluated（期待は no run）",
                "人のスレッドへの返信のコメント: evaluated（期待は no run）",
                "人のトップレベルの対応済み: evaluated（期待は no run）",
                "CodeRabbit の要約の編集: evaluated（期待は no run）",
                "Codex のトップレベルのコメント: evaluated（期待は no run）",
            ],
        )

    def test_without_edited_a_retargeted_pr_got_no_status(self):
        self.assertEqual(
            violations(*read_definition(WITHOUT_EDITED)),
            ["base を main に付け替える: no run（期待は evaluated）"],
        )

    def test_edited_without_the_if_evaluates_every_body_and_title_edit(self):
        triggers, _ = read_definition(WORKFLOW.read_text(encoding="utf-8"))
        self.assertEqual(
            violations(triggers, "true"),
            [
                "PR の本文の編集: evaluated（期待は skipped か no run）",
                "PR のタイトルの編集: evaluated（期待は skipped か no run）",
            ],
        )

    def test_skipping_bot_reviews_with_no_body_misses_new_threads(self):
        triggers, job_if = read_definition(WORKFLOW.read_text(encoding="utf-8"))
        self.assertEqual(
            violations(triggers, f"({job_if}) && {SKIP_BOT_NO_BODY_IF}"),
            [
                "ボットのスレッドへの返信: skipped（期待は evaluated）",
                "ボットの本文を省いた新しい指摘のレビュー: skipped（期待は evaluated）",
                "ボットの本文が空のレビュー: skipped（期待は evaluated）",
            ],
        )


if __name__ == "__main__":
    unittest.main()
