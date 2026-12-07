"""prod-check の run 詳細の検査（docs/design/issue-302.md §5.3）。

本番の takt-mcp から読める（本体が残っている）run のうち、最新のものの詳細を確かめる。
候補は、展開先の backend が記録した出来事（data/taktdash.sqlite の events）から、状態配信に
載っているプロジェクトの run を、出来事の新しい順に RECENT_RUNS 件とる。main のチェックアウトの
.takt/runs は使わない（本体の消えた run と、もう配信していないプロジェクトの run が残るため）。
各候補の詳細ページを、Web → backend → takt-mcp の本番の経路で開き、200 でエラーの文言が無い
最初の run を合格とする。読める run が1つも無いときは不合格にする（run を1つも読めない本番を通さない）。
"""

import os
import sqlite3

from prod_http import http
from prod_result import FAIL, PASS, UNKNOWN, Result

RECENT_RUNS = 20
ERROR_WORDS = ("backend に接続できません", "応答なし", "コミットが不一致です")


def recent_run_slugs(deploy_dir, projects, limit=RECENT_RUNS):
    """出来事の新しい順に、projects の run の slug を limit 件返す。DB を読めなければ OSError を投げる。"""
    path = os.path.join(deploy_dir, "data", "taktdash.sqlite")
    if not os.path.isfile(path) or not projects:
        return []
    marks = ",".join("?" * len(projects))
    query = ("SELECT run_slug, MAX(occurred_at) AS last FROM events "
             "WHERE run_slug IS NOT NULL AND run_slug != '' AND project IN (%s) "
             "GROUP BY run_slug ORDER BY last DESC LIMIT ?" % marks)
    try:
        db = sqlite3.connect("file:%s?mode=ro" % path, uri=True)
        try:
            return [row[0] for row in db.execute(query, list(projects) + [limit])]
        finally:
            db.close()
    except sqlite3.Error as e:
        raise OSError(str(e)) from e


def check_recent_run(base_url, deploy_dir, state, limit=RECENT_RUNS):
    name = "run 詳細"
    if not state:
        return Result(name, UNKNOWN, "状態配信を読めないため、run の候補を決められません")
    projects = [p.get("name", "") for p in state.get("projects", []) if p.get("name")]
    try:
        slugs = recent_run_slugs(deploy_dir, projects, limit)
    except OSError as e:
        return Result(name, FAIL, "出来事の記録を読めず、run の候補を得られません: %s" % e)
    if not slugs:
        return Result(name, FAIL, "出来事の記録に、配信中のプロジェクトの run が1件もありません")
    unreadable = []
    for slug in slugs:
        try:
            status, body = http("GET", base_url + "/runs/" + slug, timeout=30)
        except ConnectionError as e:
            return Result(name, UNKNOWN, "run 詳細 %s へ接続できません（%s）" % (slug, e))
        text = body.decode("utf-8", errors="replace")
        hit = [w for w in ERROR_WORDS if w in text]
        if status == 200 and not hit:
            skipped = "（新しい %d 件は読めませんでした）" % len(unreadable) if unreadable else ""
            return Result(name, PASS, "直近の読める run %s の詳細が 200 でエラーの文言がありません%s" % (slug, skipped))
        unreadable.append("%s（%s）" % (slug, hit[0] if hit else status))
    return Result(name, FAIL, "直近 %d 件の run がどれも読めません: %s" % (len(slugs), "、".join(unreadable[:3])
                                                                       + ("ほか" if len(unreadable) > 3 else "")))
