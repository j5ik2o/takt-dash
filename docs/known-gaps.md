# 既知の課題

直す範囲の外で見つけた中・軽の穴を1行ずつ置く。issue にせず、次にその箇所を触る PR で直す。直したら行を消す。

- 〔中〕`backend/src/mcp/tools/scoped.rs:353-389,415-434`・`backend/src/mcp/tools/mod.rs:303-322`・`backend/src/mcp/http.rs:744-753` では、許可が1つのとき、最初のタスクページの応答待ちで補助の読みが並ぶと、次のページや時間切れ後の再読がその後ろに並ぶ。本番では1つの takt-mcp を5プロジェクトで読み、許可は5つ。中心の読みの許可を周期の間持ち続ける。（#488 の読み直し3回目）
- 〔中〕`backend/src/poller_cycle.rs:332-368`・`backend/src/store.rs:169-183,224-229,377-398` では、snapshot と PR の状態を別々のロックで書くため、`GetPendingDecisions` が新しい snapshot と古い `CLOSED` を読みうる。同じロックで一度に書く。（#488 の読み直し3回目）
- 〔中〕`backend/src/mcp/tools/scoped.rs:460-473,488-524` では、ゴールの鍵で昇格してタスクを省いた周期で、通知を読んだ後に補助が時間切れになり、強制で読んだタスクがゴールの配下を変えると、通知が前回値に戻る。この周期で読めた通知を保つ。（#488 の読み直し3回目）
- 〔中〕`backend/src/mcp/tools/scoped.rs:500-518`・`backend/src/store.rs:443-459` では、強制の昇格で消えたゴールの未回答が、次の周期まで判断待ちに残る。採用する質問を新しい一覧にあるゴールに絞る。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662061)
- 〔中〕`backend/src/poller_cycle.rs:144-156,266-276,359-362,381-411` では、Fast の始めに外した workflow のキャッシュを道具の誤りのときだけ戻す。SQLite の記録失敗、通し番号での棄却、読み取りタスクの `JoinError`、周期の破棄の後は、次の Fast で期限前でも workflow を読み直す。キャッシュを取り出す時点を周期の終わりまで遅らせる。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662064)
- 〔中〕`backend/src/mcp/tools/scoped.rs:44-53,285-293`・`backend/src/mcp/http.rs:437-438,751-763` では、`HttpReadHandle::set_budget` にも同じ予算を設定した場合、scoped の読みが終わっても HTTP 側に予算が残る。本番は周期ごとに fork を捨てる。`BudgetGuard` で HTTP 側の予算も外す。（#488 の読み直し3回目）
- 〔軽〕`backend/src/mcp/tools/previous.rs:89-105`・`backend/src/mcp/tools/goal.rs:59-67` では、通知件数を保ったまま `AwaitingMerge` から `Completed` に変わると、通知の実時刻より遅い前回の投影時刻が公開の `awaiting_merge_at` に残る。従来の全部読みは通知の実時刻を使っていた。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662052)
- 〔軽〕`backend/src/mcp/http.rs:507-529` では、要求を送った後に再送を見送ると、送った試行も `tool_skipped` だけに数えられる。影響は計測値に限る。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662042)
- 〔軽〕`backend/src/mcp/http.rs:522-525` では、404 の後に予算が尽きていると `forget` の前に戻るため、次の中心の要求が古いセッション ID で一度 404 を受ける。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662047)
- 〔軽〕`backend/src/mcp/tools/mod.rs:410-424,438-451` の説明で、`Missing` は前回値を使い、`NotListed`・`Unreadable` から `takt_get_run` に進んだときは一部の輸送エラーが伝わって snapshot の更新を止めることを明記する。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662051)
- 〔軽〕`backend/src/mcp/tools/scoped.rs:439-445` では、枝のない Fast（stdio）で、タスクの解析エラーが確定しても、単独の問い合わせが終わるまでエラーを返さない。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662057)
- 〔中〕`backend/src/poller_gh.rs:38-75` では、同じゴールで PR 番号が替わっても、新しい PR の確認が間引きの期限（読み取り間隔）まで遅れることがある。確認時刻と終了の記録は PR 番号と組にして持つ。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732662069)
- 〔軽〕`backend/src/mcp/tools/read_keys.rs:60-69` では、`symlink_metadata` の後に同じパスが FIFO に替わると、`File::open` が待ち続け、poller の周期が終わらない。差し替えられるのはローカルのユーザーだけ。`O_NONBLOCK`・`O_NOFOLLOW` で開き、fd の種類と `dev`・`ino` を最初の観測と照合する。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732398660)
- 〔軽〕`backend/src/mcp/tools/read_keys.rs:119-147`・`backend/src/mcp/tools/scoped.rs:568-602` では、HTTP が返したゴールの一部にローカルの `goal.json` がなくても、鍵の集まりを使えると判定することがある。速い段は次の全部読みまで前回の値を使う。追えないゴールがあれば全部読みを選ぶ。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732398683)
- 〔軽〕このリポジトリの CI（`.github/workflows/ci.yml:76-87`）では `npm run test:aislop` を実行していない。正本のテストは `j5ik2o/ci` で実行しており、受け入れの一覧（`scripts/aislop-accepted.json:15,27`）の `maxLines` が正本の期待値と食い違う。[Issue #475](https://github.com/j5ik2o/takt-dash/issues/475)
