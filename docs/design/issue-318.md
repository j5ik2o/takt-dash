# issue #318 の残り：アクティビティの保持期限、until の enum、.takt のパス、展開用ブランチのテスト差分

対象: [j5ik2o/takt-dash#318](https://github.com/j5ik2o/takt-dash/issues/318) の 4 件（A-12、A-13、R13、P1）。A-12 のうち「日付の条件で索引が効かない」は [j5ik2o/takt-dash#407](https://github.com/j5ik2o/takt-dash/pull/407)（7f986d3）で直した。設計は [issue-318-a12.md](issue-318-a12.md) にある。この文書は残りの件を扱う。

行番号は main 7d9083e のもの。issue の本文の行番号（50f4919 のもの）は古い。

## まとめ

| 指摘 | 残りの作業 | この設計の提案 | Quint |
| --- | --- | --- | --- |
| A-12 | 保持期限が無い | JST の暦日で 30 日分を残し、backend の起動時と 1 時間ごとに古い行を消す。各プロジェクトの最新の接続の出来事は消さない。出来事の一覧は期限内だけを出す | 要らない |
| A-13 | until が文字列 | 不採用。Buf の互換性検査の下では、その場で enum にできない | 要らない |
| R13 | .takt のパスが設定に無い | 要件 2.4 から「ログを読む .takt のパス」を外し、takt の既定の置き場だけを読むと書く | 要らない |
| P1 | 展開用ブランチだけのテスト差分 | 解消済み。2 ファイルは main の版に揃った（展開用ブランチの変更は捨てた）。作業は無い | 要らない |

実装は A-12 だけで、要件の文書の変更は A-12 と R13 の 2 か所。採否は加藤さんが決める。

## A-12：アクティビティの保持期限

### 現状

- events に書くのは `record`（`backend/src/activity.rs:199`）と `record_all`（218）だけで、消す処理は無い。
- events を読むのは次の 5 つ。

| 読み取り | 場所 | 読む範囲 | 使い道 |
| --- | --- | --- | --- |
| `daily_summaries` | `activity.rs:316` | `now` を含む JST の日から 7 日分 | アクティビティの日次集計（`grpc/mod.rs:473`） |
| `today_counts_by_server` | `activity.rs:335` | `now` を含む JST の日 | サーバー別の今日の件数（`grpc/mod.rs:483`） |
| `completed_tasks_since` | `activity.rs:358` | 直近 24 時間 | プロジェクトの完了タスク数（`grpc/assembly.rs:100`） |
| `recent_events` | `activity.rs:239` | 新しい順に 20 件または 100 件。時刻の範囲は無い | 出来事の一覧（`grpc/mod.rs:437`、`467`） |
| `last_connection_event` | `activity.rs:283` | プロジェクトごとの最新の接続の出来事 1 件。時刻の範囲は無い | 再起動の後に、復帰の対応していない切断が残っているかを確かめる（`poller.rs:519`） |

- 同じ SQLite に `project_snapshots` もある。events の id や時刻を参照する表は無い（`snapshot_store.rs` と、Next.js 側の `activity-views.sqlite` を確かめた）。

### 本番の写しで測った量

本番の `taktdash.sqlite` を読み取り専用で開き、`.backup` で写した（2026-12-06、JST）。

- events は 2022 行。最古は 2026-11-14T13:11Z、最新は 2026-12-05T23:34Z（22 日分）。
- JST の日ごとの件数は 2〜440 件。直近 7 日は 102 行、14 日は 486 行、30 日は 2022 行（全部）。
- ページの大きさ（`dbstat`）は、events が 1,179,648 バイト、索引 `events_occurred_at` が 122,880 バイト、`project_snapshots` が 3,637,248 バイト。ファイル全体は 4,952,064 バイトで、大半はスナップショットが占める。
- `auto_vacuum` は 0（無効）。

行は 1 日に平均 100 行ほど、ページで 60 KB ほど増える（22 日で 1.3 MB）。1 年で 20 MB 余りになる見込みで、急ぐ量ではない。読み取りは #407 で範囲を絞るようになったので、行が増えても重くならない。

### 何日残すか：JST の暦日で 30 日

`now` を含む JST の日と、その前の 29 日（合わせて 30 日）の出来事を残す。

- 7 日は短すぎる。`recent_events` の一覧は 100 件を出すが、直近 7 日の行は 102 行しかない。出来事の少ない週が続くと、一覧が 100 件に満たなくなる。
- 30 日なら、写しでは 2022 行あり、今の量なら一覧は 100 件で埋まる。ただし「いつも」ではない。量が減れば 30 日でも埋まらない。疎な合成の標本で期限内だけを数えると、100 件の一覧は 72 件から 45 件、別の標本では 100 件から 23 件に減った（項目 2069）。量が減ったときに一覧が 100 件に満たなくなることは認める。
- 日次集計（7 日）と完了タスク数（24 時間）は範囲の内側に余裕をもって入る。
- 障害を調べるとき、前の週や前の月の出来事を SQLite から直接引ける。A-12 の点検も本番の写しの 14 日分を使った。
- 日数は定数（`ACTIVITY_RETENTION_DAYS = 30`）で持ち、設定項目にはしない。変えたい人が今いないため。

境目は JST の 0 時に置く。`today` を `now` の JST の日として、`cutoff` は `today - 29` の JST 00:00:00.000 を UTC にした時刻（`jst_day_range(today - 29)` の始まり、`activity.rs:426`）。`occurred_at < cutoff` の行を消す。日次集計のいちばん古い日（`today - 6`）は `cutoff` より新しいので、その日の 0 時台の行も残る。

### 消さない行：各プロジェクトの最新の接続の出来事

`last_connection_event` には時刻の範囲が無い。ある (サーバー, プロジェクト) の最新の接続の出来事が 30 日より前の「切断」のとき（30 日以上つながらないまま）、それを消すと、再起動の後の `seed_connection_baseline`（`poller.rs:515`）が「履歴なし」と読み、同じ障害の切断をもう一度記録する。`specs/quint/poller-event-recording` の `atMostOnce`（切断を検出した回数より多く記録しない）に反する。

そこで、`(server_id, project)` ごとに、`kind IN ('connection_lost', 'connection_restored')` の行のうち `ORDER BY occurred_at DESC, id DESC` で先頭の 1 行は、古くても消さない。並べ方は `last_connection_event` と同じにする。最新が「復帰」の行も残す。復帰と「履歴なし」は `seed_connection_baseline` で同じ扱いだが、残すと「掃除の前後で `last_connection_event` の結果が変わらない」と一言で言え、テストもそれを直接見られる。残る行はプロジェクトあたり 1 行だけなので、量は増えない。

### 出来事の一覧：期限内だけを出す

`recent_events`（`activity.rs:239`）には時刻の範囲が無い。上の例外で残した期限外の接続の出来事も、`ORDER BY occurred_at DESC, id DESC LIMIT n` で並ぶ。出来事の少ない時期が続くと、10 月の切断や復帰が 30 日以内の行と並んで一覧に出る（レビューで、作業用の SQLite に設計の DELETE を流して確かめた）。今の本番の量では、上位 100 件に期限外の行は無い。

項目 2069 は「期限内だけを出す」と「最新 100 件も残して出す」の 2 つを比べた。この設計の形（期限内と、各組の最新の接続の出来事）は比べていない。表示の方針は項目 2067 で決めることになっている。選べる形は次の 2 つ。

| 形 | 一覧に出るもの | 変更 |
| --- | --- | --- |
| 期限内だけを出す（提案） | `cutoff` 以後の出来事だけ | `recent_events` に `now` を渡し、`occurred_at >= cutoff` を足す |
| 期限外の接続の出来事も出す | 期限内と、各組の最新の接続の出来事 | なし |

期限内だけを出す形を提案する。

- 一覧の中身が「30 日分」の一言で言える。期限外の接続の出来事は、再起動の後の照合（`last_connection_event`）のために残す内部の行で、一覧に見せるためのものではない。
- 一覧の結果が、掃除の前後で同じになる（下の R3）。掃除は 1 時間ごとなので、絞らないと、同じ時刻に引いた一覧が掃除の前か後かで変わる。
- 条件は `occurred_at` の範囲なので、索引 `events_occurred_at` で読める。

呼び手は `grpc/mod.rs:437`（`GetProjects`、20 件）と `467`（`GetActivity`、100 件）で、どちらも同じ関数の中に `now` がある。`cutoff` は掃除と同じ関数で作る。項目 2067 で「期限外の接続の出来事も出す」と決めた場合は、`recent_events` を変えず、R3 から一覧を外し、一覧の例のテストの期待を「出る」に変える。

### 消す処理の形

`ActivityStore` に、`now` を受け取って消した行の数を返す関数を 1 つ足す（名前は実装に任せる。以下では `purge_expired(now)`）。書き込み用の接続で、文を 1 つ流す。

```sql
DELETE FROM events
WHERE occurred_at < ?1
  AND id NOT IN (
    SELECT id FROM (
      SELECT id, ROW_NUMBER() OVER (
        PARTITION BY server_id, project ORDER BY occurred_at DESC, id DESC
      ) AS rank
      FROM events WHERE kind IN (?2, ?3)
    ) WHERE rank = 1
  )
```

- `?1` は `cutoff`、`?2` と `?3` は `connection_lost` と `connection_restored`（`EventKind::as_str`）。`cutoff` は `format_timestamp` で文字列にして束縛する。保存している値と同じ書式にするため（理由は [issue-318-a12.md](issue-318-a12.md) の「同じ結果になる理由」）。
- 窓関数は、同梱の SQLite（rusqlite 0.41 の `bundled`）で使える。文の形（窓関数か、`GROUP BY` と `MAX` か）は実装に任せる。テストは消えた行と残った行だけを見る。
- 本番の写しの複製で、`cutoff` を 2026-11-24T15:00:00.000Z（JST 11-25 の 0 時）にして流した。1784 行を消し、`cutoff` より古い行は 16 行（各組の最新の接続の出来事）だけ残った。`cutoff` 以後の行は 1 行も減らず、全組の `last_connection_event` に当たる行は前後で同じだった。外側の条件は `SEARCH events USING COVERING INDEX events_occurred_at (occurred_at<?)` で、索引で範囲を絞る。
- 接続の出来事を選ぶ内側の問い合わせは、kind の索引が無いので表を読む。残る行は 30 日分（写しで 2000 行ほど）で、1 時間に 1 回なので索引は足さない。
- `open`、`record`、`record_all` からは呼ばない。既存のテストは過去の日付の行を書いて読む（`activity_jst_day_test.rs` は 0001〜9999 年の時刻を作る）。書くたびに消すと、それらの前提が崩れる。

### いつ消すか：起動時と 1 時間ごと

`main.rs` で、状態ストアの復元の後、定期読み取りを始める前に、掃除の非同期の仕事を 1 つ起こす。

- `tokio::time::interval(1 時間)` の最初の刻みはすぐ来るので、起動の直後に 1 回消す。その後は 1 時間ごとに `purge_expired(Utc::now())` を呼ぶ。遅れた刻みは詰めない（`MissedTickBehavior::Delay`）。
- 停止の合図（`stop_rx`）を受けたら抜ける。消す文は 1 回でミリ秒の単位（1 日分、数百行）なので、停止の上限（`STOP_DEADLINE`）の計算には入れない。
- 失敗したら `tracing::warn!` を出して続ける。次の刻みでやり直す。掃除の失敗は、出来事の記録と定期読み取りを止めない。
- 定期読み取り（poller）の中には入れない。poller の記録の失敗と再試行は Quint のモデル（`poller-event-recording`、`activity-failure-events`）と MBT で守っている。掃除をその遷移に混ぜない。
- 1 時間ごとにするのは、JST の日が変わった後、遅くとも 1 時間で 30 日目の行が消えるようにするため。何回呼んでも、同じ `now` なら結果は同じ（冪等）。

最初の掃除で消える行は、今の本番では 0 行（最古が 22 日前）。12 月中旬から、毎日 1 日分ずつ消える。

### ファイルの大きさ

`auto_vacuum` が 0 なので、行を消してもファイルは縮まない。空いたページは次の書き込みで使い回すので、events と索引の分は 30 日分（今の量で 2 MB ほど）で頭打ちになる。`VACUUM` は流さない。書き込みの接続を長く握り、ファイル全体を書き直すため。ファイルの大半はスナップショットで、保持期限はその大きさを変えない。

### 守る不変条件

`purge_expired(now)` の前の行の集まりを `B`、後を `A`、`cutoff` を上のとおりとする。

- R1: `B` のうち `occurred_at >= cutoff` の行は、すべて `A` に同じ id と同じ内容で残る。
- R2: `B` のうち `occurred_at < cutoff` の行は、各 (サーバー, プロジェクト) の最新の接続の出来事を除いて、`A` に無い。最新の接続の出来事は残る。
- R3: どの (サーバー, プロジェクト) でも、`last_connection_event` の結果は前後で同じ。`daily_summaries(now)`、`today_counts_by_server(now)`、`completed_tasks_since(p, now - 24h)`、`recent_events(20, now)`、`recent_events(100, now)` の結果も前後で同じ（R1 と、一覧を `cutoff` で絞ることから従う）。
- R5: `recent_events(n, now)` は `occurred_at < cutoff` の行を返さない。期限外に残した接続の出来事も返さない。
- R4: 同じ `now` で 2 回呼ぶと、2 回目は 0 行を消す。`now1 <= now2` の順に呼んだ結果は、`now2` で 1 回呼んだ結果と同じ。

### 壊しうる入力

| 入力 | 扱い | テスト |
| --- | --- | --- |
| `cutoff` ちょうど（`today - 29` の JST 00:00:00.000） | 残る | 例のテスト、性質のテスト（境目に寄せて生成） |
| `cutoff` の 1 ms 前（`today - 30` の JST 23:59:59.999） | 消える | 同上 |
| 30 日より前の、復帰の対応していない切断 | 残る。再起動の後も切断を二重に記録しない | 例のテスト（掃除の後に `last_connection_event` が切断を返す） |
| 同じプロジェクトの古い接続の出来事が複数 | 最新の 1 行だけ残る | 性質のテスト |
| 同じ時刻の接続の出来事が 2 行 | id の大きい方が残る（`last_connection_event` と同じ） | 性質のテスト（同じ時刻を生成） |
| サーバーが空の出来事（backend の起動） | ほかの行と同じく、古ければ消える | 性質のテスト |
| `now` より新しい行（時計のずれ） | `cutoff` より新しいので残る | 性質のテスト |
| 期限外に残した接続の出来事と、期限内の行が少ないとき | 一覧に出ない（R5）。一覧は 100 件に満たない | 例のテスト、性質のテスト |
| 空のテーブル | 0 行を消す | 例のテスト |
| 時計が先へ跳ぶ | 跳んだ先の `now` で消す。戻せない | 扱わない。`Utc::now()` を信じる |

### テスト

- `backend/tests/activity_retention_test.rs`（新規）
  - 性質（proptest、256 件）: `now` と出来事の集まり（0〜60 件）を生成し、ファイルの SQLite に `record_all` で書く。時刻は `now` の 40 日前〜1 日後で、半分ほどを `cutoff` の前後（-1 ms、0、+1 ms）に寄せる。サーバーは空を含む 3 つ、プロジェクトは 2 つ、種類は接続の 2 種類を多めに 15 種類から選ぶ。別の接続で全行を読み、R1・R2 で期待する残りの行を Rust で計算する。`purge_expired(now)` の後の全行と比べ、消した行の数も比べる。続けて R3（`last_connection_event`、3 つの集計、`recent_events(20, now)` と `recent_events(100, now)` が前後で同じ）、R4（2 回目は 0 行）、R5（一覧に `cutoff` より前の行が無い）を確かめる。
  - 例のテスト: `cutoff` ちょうどは残り 1 ms 前は消える。30 日より前の切断が掃除の後も `last_connection_event` に出る。その切断は `recent_events(100, now)` に出ず、期限内の行が 3 行なら一覧は 3 件になる。空のテーブルで 0 行。
- 掃除の仕事のテスト（`tokio::time::pause` を使う）: 古い行を書いて仕事を始めると、すぐ消える。もう一度古い行を書いて 1 時間進めると消える。停止の合図で仕事が終わる。`purge_expired` が失敗しても、仕事は止まらず次の刻みで呼ぶ。
  - 失敗のさせ方は trigger にする。ファイルの store を開いた後、別の接続で `CREATE TRIGGER fail_purge BEFORE DELETE ON events BEGIN SELECT RAISE(ABORT, 'purge blocked'); END` を作ると、DELETE は必ず失敗する。古い行が残り、仕事が続いていることを確かめた後、`DROP TRIGGER fail_purge` で戻し、1 時間進めると消えることを確かめる。
  - 読み取り専用のファイルでは失敗させない。`ActivityStore::open`（`activity.rs:122`）は読み書きで開いた直後に本体のファイルの権限を 0600 に変え、WAL の設定とスキーマの用意を流す（`activity.rs:126-133`）ので、読み取り専用のファイルを渡しても `open` で失敗するか、権限が戻されて DELETE が通る。

### 要件の文書の変更

`docs/requirements.md` 2.4 の「アクティビティの履歴は…SQLite に永続化する」の段落の後に、次を足す。質問 16 の回答（「SQLite に永続化する」）に保持の期限は無かったので、要件の変更になる。実装の PR に入れる。

> 出来事は JST の暦日で 30 日分を残す。バックエンドは起動時と 1 時間ごとに、それより古い出来事を消す。ただし、サーバーとプロジェクトの組ごとに最新の接続の出来事は、再起動の後に切断を二重に記録しないため、古くても残す。

### Quint

要らない。理由は次のとおり。

- 掃除は 1 つの文で、冪等（R4）。反復、再試行、ロックの順序、並行の書き手の取り合いを新しく持ち込まない（書き込みの接続は既存の Mutex で 1 つに並ぶ）。
- 既存のモデルが前提にする記録先の状態のうち、掃除が触れうるのは `last_connection_event` だけで、R3 で前後の結果が変わらないことを性質のテストで確かめる。モデルの側から見ると、掃除は何もしない遷移と区別できない。
- `activity-failure-events` のモデルは、再起動の後に失敗を数え直さないことを扱うが、数え直しの防止は events の行ではなくスナップショットと差分の基準による（`poller.rs` で events を読むのは `last_connection_event` だけ）。

## A-13：ApproveGoalMergeRequest の until

### 現状

- `proto/taktdash.proto:902` が `string until = 5;` で、値は `"prepare"` か `"merge"`。
- backend は `grpc/writes.rs:226` で 2 つの値のほかを `invalid_argument` で断り、`writes.rs:239` で領域の型 `MergeUntil`（`backend/src/domain.rs:572`）に変える。境界で検証して型に変える形は、すでにできている。
- 呼び手は 2 つ。web の `frontend/web/app/api/decisions/merge/route.ts:33` は `"merge"` に固定し、テスト（`frontend/web/test/api/decisions-routes.test.ts:201`）が固定を守る。CLI の `frontend/cli/src/main.rs:391` は、CLI 側の `MergeUntil`（`frontend/cli/src/domain.rs:186`）の `as_str()` を送る。

### Buf の検査で試した結果

[j5ik2o/takt-dash#544](https://github.com/j5ik2o/takt-dash/pull/544)（9c4c270）で、CI が `buf breaking`（`buf.yaml` の `FILE`）を流すようになった。レビュー（50f4919）の後のことで、issue の「次に proto を変えるとき enum にする」はこれを前提にしていない。Buf 1.50.0（CI と同じ版）で 3 つの形を試した（作業用の写しで試し、リポジトリは変えていない）。

| 形 | 結果 |
| --- | --- |
| 番号 5 の型を `MergeUntil` の enum に変える | 落ちる。`Field "5" with name "until" on message "ApproveGoalMergeRequest" changed type from "string" to "enum".` |
| 番号 5 を `deprecated` で残し、番号 7 に enum の欄を足す | 通る |
| 番号 5 を消して `reserved 5; reserved "until";` にし、番号 7 に enum を足す | 落ちる。`Previously present field "5" with name "until" on message "ApproveGoalMergeRequest" was deleted.` |

enum にするには、番号 7 を足し、番号 5 をずっと残すしかない。

### 提案：不採用

文字列のままにする。

- enum にすると、同じ意味の欄が 2 つになる。backend は「7 だけ」「5 だけ」「両方で一致」「両方で食い違い」「どちらも空」を分けて扱うことになり、今より状態が増える。番号 5 は `FILE` の下では消せないので、この 2 本立ては終わらない。
- 得るものが小さい。値の誤りは backend が境界で断る（誤動作しない、と issue 自身が書いている）。web は 1 か所の固定の値をテストで守り、CLI は型から文字列を作る。enum で防げる綴りの誤りは、もう防げている。
- 番号 5 の型をその場で変えると、Buf が無くても壊れる。`string` はワイヤの上で長さ付き（wire type 2）、enum は varint（wire type 0）で、形式が違う。この要求を復号するのは backend（prost）だけで、prost は wire type の合わない欄を復号の失敗として扱う。web と backend の版がずれる間は、古い web が長さ付きで送っても、新しい web が varint で送っても、相手の版の backend が要求全体を断る。Buf の結果は、この壊れ方を CI で止めている。
- proto のコメント（`taktdash.proto:902`）に、取りうる値と意味が書いてある。

採る場合の形も書いておく。番号 7 に `MergeUntil until_kind`（`MERGE_UNTIL_UNSPECIFIED = 0`、`PREPARE = 1`、`MERGE = 2`）を足し、番号 5 に `[deprecated = true]` を付ける。backend は 7 が指定されていれば 7 を使い、無ければ 5 を読む。両方あって食い違えば `invalid_argument`。7 が `UNSPECIFIED` で 5 も空、または未知の値なら、今と同じく `invalid_argument`。展開の順は backend を先にする。古い web が 5 だけを送っても backend が読めるので、web と backend の版がずれる間も壊れない。web と CLI は 7 だけを送るよう変える。書き込みの台帳（`grpc/write_ledger.rs:147`）は要求の符号化をそのまま比べる。台帳は backend のメモリ上にあり、backend を動かしたまま web だけを展開すると残る。その間に、古い web が番号 5 で送った要求を、新しい web が同じ `idempotency_key` で番号 7 で再送すると、符号化が違うので「別の内容」として断られる。最初の書き込みが成功していた場合、利用者が新しい鍵で操作し直すと二重になるおそれがある。そこで、採る場合は、backend の `ApproveGoalMerge`（`grpc/mod.rs:994`）が台帳へ渡す前に要求を正規化する。5 と 7 から `MergeUntil` を決め、7 にその値を入れ、5 を空にした要求を台帳の `request` に渡す。こうすると、5 で送っても 7 で送っても、同じ鍵の同じ操作は同じ符号化になる。この正規化も、enum にすると増える仕事の 1 つになる。

### Quint

要らない。どちらの案でも、入力の検証が変わるだけで、状態遷移は変わらない。

## R13：ログを読む .takt のパス

### 現状

- 要件 `docs/requirements.md` 2.4 の最後の段落が、「ログを読む .takt のパス」を設定ファイルに持つと書く。設定には無い。
- .takt は `<cwd>/.takt` で決まる（`backend/src/run_log/mod.rs:806`、`811`）。takt 自身も .takt を `join(resolve(projectDir), '.takt')` で決め（takt の `src/infra/config/project/projectConfigPaths.ts`）、場所を変える設定を持たない。takt の中央の状態置き場（`~/.takt/state/projects/<id>`、web-ui の中央ワーカー用）は、本番の Mac mini には無かった。
- worktree の置き場は `<cwd>/../takt-worktrees` で決め打ちしている（`backend/src/run_progress/projects.rs:44`、`run_log_handles.rs:214`、`253`）。この値は run の場所を決めるのではない。run の場所は `.takt/tasks.yaml` の `worktree_path` から作り、置き場の値は、作ったパスが許された場所の内側にあるかの検査（`run_log/mod.rs:830`）にだけ使う。外側なら「許可された置き場の外にあります」で失敗する。

### takt の側の決め方

takt（`src/infra/task/clone.ts` の `resolveCloneBaseDir`）は worktree の置き場を次の順で決める。

1. 設定の `worktree_dir`（グローバルの設定、またはプロジェクトの `.takt/home/config.yaml`）。
2. `<cwd>/../takt-worktrees`。
3. 2 の親に書けないときは `<cwd>/.takt/worktrees`。

taktDash は 2 だけを許す。1 で別の場所を指したプロジェクトと、3 になったプロジェクトでは、worktree で動いた run が読めない（黙って誤るのではなく、失敗として出る）。

### 本番の 5 プロジェクトで確かめた結果

本番の設定の 5 プロジェクト（takt、takt-dash、modern-ddd-book、fraktor-ng-rs、ddd-principles）で、`.takt/config.yaml` と `.takt/home/config.yaml` を読んだ。`worktree_dir` を有効にしているのは modern-ddd-book だけで、値は `<cwd>/../takt-worktrees` と同じ場所だった。5 つとも `<cwd>/../takt-worktrees` があり、2 の置き場を使っている。

ただし、既定と違う置き場が使われた時期はあった。modern-ddd-book の `.takt/tasks.yaml` には、`worktree_path` が `/Users/j5ik2o/takt-worktrees/...` の完了したタスクが 3 件ある（2026-11-13〜14 に作ったもの）。そのディレクトリは今は無い。今の設定がすべて既定という結論は変わらないが、`worktree_dir` を一時的に変えることは実際に起きる。下の「必要になったら `worktreesRoot` を足す」は、これが繰り返されたときの判断材料にする。

### 提案：要件から「.takt のパス」を外す

設定項目は足さない。

- 今、既定と違う置き場を使うプロジェクトは無い。設定項目を足しても、使う人がいない。
- taktDash が takt の `worktree_dir` を読んで合わせることはできない。要件 2.4 が `config.yaml` を直接読むことを禁じているため。合わせるなら、taktDash の設定に同じ値を手で書く項目を足すことになり、takt の設定と二重に持つ。
- 必要になったら、プロジェクトの設定に任意の `worktreesRoot` を足す。既定は今と同じ `<cwd>/../takt-worktrees` にする。そのときに issue を起こす。

要件 2.4 の最後の段落を次のように改める（実装の PR で直す。コードは変えない）。

> プロジェクトとサーバーの対応・各プロジェクトの cwd・読み取り間隔・異常判定の閾値も同じ設定ファイルに持つ。.takt は各プロジェクトの cwd の直下の `.takt` とし、worktree の置き場は takt の既定（`<cwd>/../takt-worktrees`）とする。takt の `worktree_dir` で別の置き場を使うプロジェクトと、`<cwd>/..` に書けず takt が `<cwd>/.takt/worktrees` を使うプロジェクトでは、worktree で動いた run を読めない。

### Quint

要らない。要件の文書を直すだけで、コードの振る舞いは変わらない。

## P1：展開用ブランチのテスト差分

### 確かめた結果

- issue の時点（展開用ブランチ 887633d と main 50f4919）では、`frontend/web/test/components/live-provider-wiring.test.ts`（空行 1 つ）と `frontend/web/test/state/decision-actions.test.ts`（コメント 1 行と、マージの確認のテストの表明の書き方）が違っていた。どちらもテストの書き方だけで、アプリのコードは同じだった。
- main（7d9083e）の 2 ファイルは、50f4919 の書き方のままだった（`decision-actions.test.ts:123` のコメント、`382` の `target?.kind === "merge" ? target.prNumber : undefined`、`live-provider-wiring.test.ts:150` の空行）。展開用ブランチの変更は main に入っていない。
- 今の展開場所の HEAD は 20f4474（`deploy: main 0344442 を反映する`）。親は 40ef08b と main の 0344442。`git diff 0344442 20f4474 -- frontend/web/test` は空で、`.takt/` の外の差分も空だった。展開場所のファイルは書き換えていない（`git -C <展開場所> diff` で比べただけ）。

2 つのテストのファイルは main の版に揃っている。展開用ブランチの変更は、main に入れずに捨てたことになる。この件で残る作業は無い。

### 範囲の外として残すこと

展開用ブランチは今も main とは別のマージコミットで、`.takt/` の下の 35 ファイルが main と違う（takt のワークフロー、ファセット、`config.yaml` など）。issue の「本番は main と同じコミットから動かす」は、`.takt/` について満たしていない。これはアプリのコードでもテストでもなく、展開場所で takt を動かすための設定で、P1 の指摘（テスト 2 ファイル）とは別の問題になる。#318 では扱わない。直すなら、展開の手順（展開用ブランチを使い続けるか、main を直接展開するか）を決める別の issue で扱う。この別の issue は、#318 を閉じる前に起こし、#318 から参照する（下の「実装の PR の範囲」）。

### Quint

要らない。

## 実装の PR の範囲

- A-12: `ActivityStore::purge_expired`、`recent_events` への `now` と `cutoff` の条件の追加、`main.rs` の掃除の仕事、`backend/tests/activity_retention_test.rs`、`docs/requirements.md` 2.4 の段落の追加。
- A-12: `docs/rollback.md:9` の「`events` テーブルは削除も期限も持ちません。」を直す。実装の後は事実と違うため。直した文は「`events` テーブルは、JST の暦日で 30 日より古い行を消す（各組の最新の接続の出来事を除く）。新しい種類の行も、30 日を過ぎるまでは残る。」のように、戻すときに新しい種類の行を消す必要が今も残ることを保つ。
- R13: `docs/requirements.md` 2.4 の最後の段落の書き換え。
- A-13、P1: 変更なし。A-13 を採るとオーナーが決めた場合は、上の「採る場合の形」で別の PR にする。

A-12 の実装の PR は、#318 を閉じる（`Closes #318`）。A-13 を採らず、P1 が解消済みで、R13 が要件の文書の変更で終わるため。ただし、その前に、展開用ブランチの `.takt/` の差分を追う issue を起こし、#318 のコメントからリンクする。issue の「本番は main と同じコミットから動かす」はまだ満たしていないので、追う先の無いまま #318 を閉じない。

## 範囲の外

- `VACUUM` と `auto_vacuum` の切り替え（上の「ファイルの大きさ」）。
- `project_snapshots` の大きさ。保持期限は events だけを対象にする。
- 展開用ブランチの `.takt/` の差分（上の「範囲の外として残すこと」）。
