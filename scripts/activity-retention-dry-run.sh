#!/bin/sh
# 本番の出来事を初めて消す前に、消える行の数と、一覧・集計への影響を読み取りだけで確かめる
# （設計: docs/design/issue-318.md の「本番で初めて消す前の確かめ」）。
#
# 使い方: scripts/activity-retention-dry-run.sh <SQLite のパス> [now]
#   now は RFC3339（例 2026-12-14T00:00:00Z、2026-12-14T09:00:00+09:00）。省くと今の時刻を使い、消える行が 0 行なら、
#   最古の行が期限の外に出る日（最古の行の JST の日 + 30 日）の JST 0 時でも数える。
#
# 元のファイルは読み取り専用で開き、mktemp -d の一時ディレクトリへ写す。掃除の文
# （backend/src/activity_purge.sql、backend と同じファイル）は写しにだけ流し、終わるときに
# 一時ディレクトリを消す。残す日数（30）と件数（100）は backend/src/activity.rs の
# ACTIVITY_RETENTION_DAYS と RETAINED_RECENT_EVENTS に合わせる。
set -eu

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  echo "使い方: $0 <SQLite のパス> [now]" >&2
  exit 2
fi
source_db=$1
purge_sql="$(cd "$(dirname "$0")/.." && pwd)/backend/src/activity_purge.sql"
if [ ! -f "$source_db" ]; then
  echo "SQLite のファイルがありません: $source_db" >&2
  exit 2
fi

work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

if [ -e "${source_db}-wal" ] || [ -e "${source_db}-shm" ]; then
  # URI（file:...?mode=ro）にしない。パスの # や ? が URI の区切りとして読まれ、別のファイルを開くため。
  sqlite3 -readonly "$source_db" ".backup '${work}/base.sqlite'"
else
  # -wal と -shm が無ければ、本体のファイルだけで完結している。読み取り専用の接続は、WAL の
  # データベースで -shm を作れず開けないため、ファイルをそのまま写す。
  cp "$source_db" "$work/base.sqlite"
fi

# 写しの複製に掃除の文を流し、前後の数を出す。引数は now（RFC3339。UTC に直して使う）。
dry_run() {
  cp "$work/base.sqlite" "$work/copy.sqlite"
  sqlite3 -bail "$work/copy.sqlite" <<SQL
.parameter init
.parameter set :now "'$1'"
CREATE TABLE dry_run_params AS
  SELECT strftime('%Y-%m-%dT%H:%M:%fZ', :now) AS now,
         strftime('%Y-%m-%dT%H:%M:%fZ', date(:now, '+9 hours', '-29 days'), '-9 hours') AS cutoff;

CREATE TEMP VIEW ranked AS
  SELECT id, ROW_NUMBER() OVER (ORDER BY occurred_at DESC, id DESC) AS position FROM events;
CREATE TEMP VIEW latest_connection AS
  SELECT server_id, project, id FROM (
    SELECT server_id, project, id,
           ROW_NUMBER() OVER (PARTITION BY server_id, project ORDER BY occurred_at DESC, id DESC) AS rank
    FROM events WHERE kind IN ('connection_lost', 'connection_restored')
  ) WHERE rank = 1;
CREATE TEMP VIEW days AS
  WITH RECURSIVE back(k) AS (SELECT 0 UNION ALL SELECT k + 1 FROM back WHERE k < 6)
  SELECT k,
         strftime('%Y-%m-%dT%H:%M:%fZ', date(now, '+9 hours', '-' || k || ' days'), '-9 hours') AS start,
         strftime('%Y-%m-%dT%H:%M:%fZ', date(now, '+9 hours', '-' || k || ' days', '+1 day'), '-9 hours') AS end
  FROM back, dry_run_params;
CREATE TEMP VIEW summary AS SELECT
  (SELECT group_concat(id, ',') FROM (SELECT id FROM ranked WHERE position <= 20 ORDER BY position)) AS top20,
  (SELECT group_concat(id, ',') FROM (SELECT id FROM ranked WHERE position <= 100 ORDER BY position)) AS top100,
  (SELECT group_concat(k || ':' || total || ':' || attention, ',') FROM (
    SELECT k,
           (SELECT COUNT(*) FROM events WHERE occurred_at >= start AND occurred_at < end) AS total,
           (SELECT COUNT(*) FROM events WHERE occurred_at >= start AND occurred_at < end
              AND kind IN ('inquiry', 'awaiting_merge')) AS attention
    FROM days ORDER BY k)) AS daily,
  (SELECT group_concat(server_id || ':' || count, ',') FROM (
    SELECT server_id, COUNT(*) AS count FROM events, days
    WHERE k = 0 AND occurred_at >= start AND occurred_at < end AND server_id != ''
    GROUP BY server_id ORDER BY count DESC, server_id)) AS today_by_server,
  (SELECT group_concat(quote(server_id) || ':' || quote(project) || ':' || id, ',') FROM (
    SELECT * FROM latest_connection ORDER BY server_id, project)) AS latest_connection,
  (SELECT COUNT(*) FROM events, dry_run_params WHERE occurred_at >= cutoff) AS within;

CREATE TABLE dry_run_before AS SELECT *, (SELECT COUNT(*) FROM events) AS total FROM summary;
CREATE TABLE dry_run_old AS
  SELECT id,
         id IN (SELECT id FROM latest_connection) AS connection,
         id IN (SELECT id FROM ranked WHERE position <= 100) AS recent
  FROM events, dry_run_params WHERE occurred_at < cutoff;

.parameter set :cutoff "(SELECT cutoff FROM dry_run_params)"
.parameter set :connection_lost "'connection_lost'"
.parameter set :connection_restored "'connection_restored'"
.parameter set :keep_recent 100
.read '$purge_sql'

SELECT 'now: ' || now FROM dry_run_params;
SELECT 'cutoff: ' || cutoff FROM dry_run_params;
SELECT 'rows_total: ' || total FROM dry_run_before;
SELECT 'rows_within: ' || within FROM dry_run_before;
SELECT 'rows_before_cutoff: ' || COUNT(*) FROM dry_run_old;
SELECT 'deleted: ' || (total - (SELECT COUNT(*) FROM events)) FROM dry_run_before;
SELECT 'kept_before_cutoff: ' || COUNT(*) FROM events, dry_run_params WHERE occurred_at < cutoff;
SELECT 'kept_latest_connection_only: ' || COUNT(*) FROM dry_run_old WHERE connection AND NOT recent;
SELECT 'kept_recent_only: ' || COUNT(*) FROM dry_run_old WHERE recent AND NOT connection;
SELECT 'kept_both: ' || COUNT(*) FROM dry_run_old WHERE connection AND recent;
SELECT 'within_unchanged: ' || CASE WHEN b.within = s.within THEN 'yes' ELSE 'NO' END FROM dry_run_before b, summary s;
SELECT 'top20_same: ' || CASE WHEN b.top20 IS s.top20 THEN 'yes' ELSE 'NO' END FROM dry_run_before b, summary s;
SELECT 'top100_same: ' || CASE WHEN b.top100 IS s.top100 THEN 'yes' ELSE 'NO' END FROM dry_run_before b, summary s;
SELECT 'daily_same: ' || CASE WHEN b.daily IS s.daily THEN 'yes' ELSE 'NO' END FROM dry_run_before b, summary s;
SELECT 'today_by_server_same: ' || CASE WHEN b.today_by_server IS s.today_by_server THEN 'yes' ELSE 'NO' END
  FROM dry_run_before b, summary s;
SELECT 'latest_connection_same: ' || CASE WHEN b.latest_connection IS s.latest_connection THEN 'yes' ELSE 'NO' END
  FROM dry_run_before b, summary s;
SQL
}

case ${2-} in
  '')
    now=$(date -u +%Y-%m-%dT%H:%M:%SZ)
    explicit=no
    ;;
  *)
    now=$2
    explicit=yes
    ;;
esac
case $now in
  *[!0-9TZ:.+-]*)
    echo "now は RFC3339 で渡してください: $now" >&2
    exit 2
    ;;
esac

if [ -z "$(sqlite3 :memory: "SELECT strftime('%s', '$now')")" ]; then
  echo "now を解釈できません: $now" >&2
  exit 2
fi

report=$(dry_run "$now")
echo "$report"
if [ "$explicit" = no ] && echo "$report" | grep -qx 'deleted: 0'; then
  first_purge=$(sqlite3 "$work/base.sqlite" \
    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', date(MIN(occurred_at), '+9 hours', '+30 days'), '-9 hours') FROM events")
  if [ -n "$first_purge" ]; then
    echo
    echo "# 今は 0 行。最古の行が期限の外に出る日の JST 0 時で数える。"
    dry_run "$first_purge"
  fi
fi
