# run 間の排他（#336）

TAKT の run 間の排他を Quint で写したモデルです。3つの run が、2つのチェックアウトのどちらかから、キュー（`takt run`・`takt watch` の取り出し）か直接の `--pipeline` で、2つの PR のどちらかを対象に動きます。設計は `docs/design/issue-336.md` です。仕様と TAKT のコードは機械的にはつながっていません。今の振る舞いは `specs/takt-fixtures/issue-336/` の fixture で確かめています。

- `runTargetExclusion.qnt`：モデル。`current` は TAKT `46a13f26` の今の振る舞い（`concurrency: 1`）、`currentConcurrent` は同じで `concurrency: 2`、`fixed` は設計の案（対象のロック、`concurrency: 2`）です。違いは定数 `FIXED` と `CONCURRENCY` だけで、不変条件は同じです。
- `runTargetExclusion_test.qnt`：筋書きを固定したテスト。
- `mutants.sh`：不変条件と到達条件が恒真でないこと（I 変異 5 つ・W 変異 2 つ）と、5 個の action に届くことを確かめるスクリプト。

## モデルの範囲

run の状態は、待ち（`Pending`）・実行中（`Running`）・終わり（`Done`）・プロセスの異常終了（`Crashed`）・拒否（`Refused`、修正後の `--pipeline` だけ）の5つです。チェックアウトごとの実行のロックと取り出しの上限は `projectAllows` に畳みます（キューの実行中の run の数が `CONCURRENCY` 未満なら取り出せる。`--pipeline` は通らない）。修正後は、対象ごとのロック `targetLock` を、キューの取り出しと `--pipeline` の両方が始まりに取り、終わりに返します。持ち主が死んだロックは `recover` で取り戻します。

## 条件

不変条件 `safety` は次の3つの論理積です。

- `noTargetOverlap`：同じ PR を、生きている2つの run が同時に操作しない。
- `runningHoldsLock`：修正後は、生きている run は自分の PR のロックを持つ。
- `lockHolderValid`：ロックの持ち主は、その PR の run で、動いているか、死んで取り戻し待ちである。

修正前の反例を経路ごとに見るため、`noTargetOverlap` を3つに分けた不変条件（`noOverlapViaPipeline`・`noOverlapAcrossCheckouts`・`noOverlapInOneCheckout`）もあります。

到達条件（witness）は、`twoTargetsConcurrently`（別々の PR の run が同時に動く）・`twoTargetsInOneCheckout`（同じチェックアウトのキューで別々の PR が同時に動く）・`reacquiredAfterCrash`（持ち主が死んだロックを取り戻し、別の run が動いた）・`pipelineRefused`（`--pipeline` が拒否された）・`queueWaitsForTarget`（キューの run が上限ではなく PR のロックだけで待たされている）の5つです。安全の条件は、何も動かさない版でも満たせるので、到達条件で「止めすぎていない」ことを確かめます。

## 結果（quint 0.32.0）

修正後は反例なしです。

```
quint run runTargetExclusion.qnt --main fixed --invariant safety --max-steps 20 --max-samples 20000
```

修正前は、`concurrency: 1` でも `--pipeline` と別のチェックアウトで反例が出ます。`concurrency: 2` にすると、同じチェックアウトのキューでも反例が出ます。

```
quint run runTargetExclusion.qnt --main current --invariant noOverlapViaPipeline --max-steps 20 --max-samples 20000 --seed 0x336
quint run runTargetExclusion.qnt --main current --invariant noOverlapAcrossCheckouts --max-steps 20 --max-samples 20000 --seed 0x336
quint run runTargetExclusion.qnt --main currentConcurrent --invariant noOverlapInOneCheckout --max-steps 20 --max-samples 20000 --seed 0x336
```

テストは次のとおりです。

```
quint test runTargetExclusion_test.qnt --main currentTest            # 3 passing
quint test runTargetExclusion_test.qnt --main currentConcurrentTest  # 1 passing
quint test runTargetExclusion_test.qnt --main fixedTest              # 5 passing
```

## 壊した版と action 到達（`mutants.sh`）

```sh
specs/quint/run-target-exclusion/mutants.sh   # リポジトリの根から
```

既定は `--max-steps=20 --max-samples=20000 --seed=0x336`、action 到達確認の跡は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず、5 つの到達条件のすべてに届きます（`twoTargetsConcurrently` 10,192・`twoTargetsInOneCheckout` 1,534・`reacquiredAfterCrash` 8,624・`pipelineRefused` 6,234・`queueWaitsForTarget` 11,256、どれも 20,000 本中）。筋書きテスト（3・1・5 件）はすべて通ります。修正前は `current` が `noOverlapViaPipeline`・`noOverlapAcrossCheckouts` に、`currentConcurrent` が `noOverlapInOneCheckout` に違反し、`current`（`concurrency: 1`）は `noOverlapInOneCheckout` には違反しません。
- **I 変異**：1 行だけ壊した版を `fixed` で流し、狙った不変条件が `[violation]` を返すことを確かめます。

| ID | 壊した箇所 | 狙う不変条件 | 再現 seed |
| --- | --- | --- | --- |
| I01 | `--pipeline` が対象のロックを見ない | `noTargetOverlap` | `0x3a3` |
| I02 | キューの取り出しが対象のロックを見ない | `noTargetOverlap` | `0x3f6` |
| I03 | 持ち主が生きていてもロックを取り戻す | `noTargetOverlap` | `0x4f7` |
| I04 | 終わった run がロックを返さない | `lockHolderValid` | `0x336` |
| I05 | 始めるときにロックを取らない | `noTargetOverlap` | `0x390` |

- **W 変異**：安全の条件は止めすぎた版でも満たせるので、`safety` は通るのに狙った到達条件が 0 本になる版も流します。

| ID | 壊した箇所 | 0 本になる到達条件 |
| --- | --- | --- |
| W01 | ロックを PR ごとでなく1つにする（粗すぎる鍵） | `twoTargetsConcurrently` |
| W02 | 持ち主が死んだロックを取り戻さない | `reacquiredAfterCrash` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 20 手）で、5 個の action すべてが起きます。

| action | 回数 |
| --- | --- |
| `start` | 2,668 |
| `refusePipeline` | 332 |
| `finish` | 1,338 |
| `crash` | 1,330 |
| `recover` | 1,330 |

## 本番対応表

`current` は TAKT `46a13f26` の今のコード、`fixed` はまだ無い修正の案です。

| モデルの要素 | 本番（今） | 修正の案（未実装） |
| --- | --- | --- |
| `projectAllows` | `src/infra/task/project-execution-lock.ts`（`.takt/execution.lock`）と `claimNextTasks` の `count` | 同じ |
| `start`（`Queue`） | `src/infra/task/taskLifecycleService.ts` の `claimNextTasks`（照合なし） | 取り出しの中で対象のロックを試す |
| `start`（`Pipeline`） | `src/features/pipeline/execute.ts` の `runPipeline`（ロックなし） | ブランチが決まった直後に対象のロックを取る |
| `refusePipeline` | なし | 対象のロックが取れない `--pipeline` の終了 |
| `finish`・`crash` | 1回の実行（キューのタスクか `--pipeline`）の終わり・異常終了 | 同じ所で対象のロックを返す・残す |
| `recover` | `recoverOwner`（実行のロック） | 対象のロックの取り戻し（PID と起動時刻） |
| `targetLock` | なし | 利用者のホームディレクトリ（`os.userInfo().homedir`）の `.local/state/takt/target-locks/<鍵>/` |

## 検査の大きさと限界

- run 3 つ・チェックアウト 2 つ・PR 2 つの有限のモデルを、乱数の跡（20 手、20,000 本）で調べています。すべての状態を調べたわけではありません。
- 修正後の実装はまだ無いので、MBT はありません。
- 別のマシン・別の利用者・人の手の push・GitHub 側のボットは、ロックの外なのでモデルに入れていません。ロックの公開の細かい競合（`rename` の再試行）と、待つ run の公平さも入れていません。
- 1つの run は1回の実行（キューのタスクか `--pipeline`）で、異常終了も実行ごとです。本番の異常終了はプロセスごとで、1つのプロセスの複数の実行のロックが同時に残ります。実行が終わったのにロックを返さずプロセスが生きている場合（返し忘れ）も、モデルの `recover` には入っていません。
