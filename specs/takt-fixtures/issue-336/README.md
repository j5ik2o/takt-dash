# issue #336 の TAKT の fixture

TAKT の run 間の排他と Caccia の反復の今の振る舞いを、TAKT のソースの上で確かめる vitest の fixture です。設計は `docs/design/issue-336.md` です。TAKT の内部を import するので、takt-dash の CI では流しません。

- `runOverlap.fixture.test.ts`：実行のロックがチェックアウトごとであること、登録の照合が一部の経路だけであること、取り出し（`claimNextTasks`）が照合しないこと、`--pipeline` がロックもタスクストアも通らないことを確かめます。
- `cacciaStall.fixture.test.ts`：CodeRabbit・git・ワークフローをスタブにし、同じ指摘が push のたびに新しいスレッド ID で出直すと、Caccia が上限まで回ることを確かめます。
- `run.sh`：TAKT のコミットを `git archive` で一時ディレクトリへ出し、fixture を `src/__tests__/` に写して流します。TAKT の作業ツリーには触れません。

```sh
# リポジトリの根から。TAKT_REPO で TAKT のクローンを変えられる（既定 ~/Sources/github.com/j5ik2o/takt）
specs/takt-fixtures/issue-336/run.sh 46a13f26e571b85850e9bacba79064084981c324
specs/takt-fixtures/issue-336/run.sh f7bb769239cec051f2eca20dc275e76f79c4082b
```

一時ディレクトリで `npm ci` を流します。配った TAKT（`~/local/takt-custom`）の node_modules は借りません。vitest が `node_modules/.vite` にキャッシュを書くためです。

fixture が通ることは、設計書に書いた「今の振る舞い」がそのとおりであることを意味します。フォークに対象のロックと停滞の判定が入ったら、期待が逆になります（設計書の「フォークに求めること」）。
