-- 保持期限を過ぎた出来事を消す。ActivityStore::purge_expired（include_str!）と
-- scripts/activity-retention-dry-run.sh が同じ文を流す。
-- 期限の外でも、組ごとの最新の接続の出来事と、全種別の最新 :keep_recent 件は残す。
DELETE FROM events
WHERE occurred_at < :cutoff
  AND id NOT IN (
    SELECT id FROM (
      SELECT id, ROW_NUMBER() OVER (
        PARTITION BY server_id, project ORDER BY occurred_at DESC, id DESC
      ) AS rank
      FROM events WHERE kind IN (:connection_lost, :connection_restored)
    ) WHERE rank = 1
  )
  AND id NOT IN (
    SELECT id FROM events ORDER BY occurred_at DESC, id DESC LIMIT :keep_recent
  );
