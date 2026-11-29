# 既知の課題

直す範囲の外で見つけた中・軽の穴を1行ずつ置く。issue にせず、次にその箇所を触る PR で直す。直したら行を消す。

- 〔軽〕`backend/src/mcp/tools/read_keys.rs` では、`symlink_metadata` の後に同じパスが FIFO に替わると、`File::open` が待ち続け、poller の周期が終わらない。差し替えられるのはローカルのユーザーだけで、通常の使い方では起きない。`O_NONBLOCK`・`O_NOFOLLOW` で開き、開いた fd の種類と `dev`・`ino` を最初の観測と照合する。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732398660)
- 〔軽〕HTTP が返したゴールの一部にローカルの `goal.json` がなくても、鍵の集まりを使えると判定し、速い段が前回の値を使う。遅れは従来と同じく次の全部読み（`intervalSeconds` 以内）まで。追跡できないゴールが1件でもあれば全部読みを選ぶ。[PR #488 の指摘](https://github.com/j5ik2o/takt-dash/pull/488#discussion_r4732398683)
- 〔軽〕このリポジトリの CI では `npm run test:aislop` を実行していない。正本のテストは `j5ik2o/ci` で実行しており、受け入れの一覧にある `maxLines` の値が正本の期待値と食い違う。[Issue #475](https://github.com/j5ik2o/takt-dash/issues/475)
