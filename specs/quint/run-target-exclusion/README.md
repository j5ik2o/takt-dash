# run 間の排他（#336）

TAKT の run 間の排他を Quint で写したモデルです。3つの run が、2つのチェックアウトのどちらかから、キュー（`takt run`・`takt watch` の取り出し）か直接の `--pipeline` で、2つの PR のどちらかを対象に動きます。設計は `docs/design/issue-336.md` です。仕様と TAKT のコードは機械的にはつながっていません。今の振る舞いは `specs/takt-fixtures/issue-336/` の fixture で確かめています。

- `runTargetExclusion.qnt`：モデル。`current` は TAKT `46a13f26` の今の振る舞い（`concurrency: 1`）、`currentConcurrent` は同じで `concurrency: 2`、`fixed` は設計の案（対象のロック、`concurrency: 2`）です。違いは定数 `FIXED` と `CONCURRENCY` だけで、不変条件は同じです。
- `runTargetExclusion_test.qnt`：筋書きを固定したテスト。
- `mutants.sh`：不変条件と到達条件が恒真でないこと（I 変異 8 つ・W 変異 3 つ）と、11 個の action に届くことを確かめるスクリプト。

## モデルの範囲

run の状態は、待ち（`Pending`）・取り出しの途中（`Claiming`、修正後のキューだけ）・実行中（`Running`）・終わり（`Done`）・プロセスの異常終了（`Crashed`）・拒否（`Refused`、修正後の `--pipeline` だけ）の6つです。チェックアウトごとの実行のロックと取り出しの上限は `projectAllows` に畳みます（キューの取り出しの途中と実行中の run の数が `CONCURRENCY` 未満なら取り出せる。`--pipeline` は通らない）。

修正前は、キューの取り出しも `--pipeline` も `start` の1手で始まります。修正後は次のとおりです。

- `--pipeline` は `start` で対象のロック `targetLock` を取り、持ち主の記録（`lockState`）を `Holding`（設計の running）にします。
- キューは2手です。`claim` で対象のロックを取り、記録を `Starting`（設計の starting）にします。このときタスクストアではまだ pending です。続く `markRunning` でタスクを running にし、記録を `Holding` に書き換えます。`abandonClaim` は取り出しを途中でやめ、ロックを返します。
- `finish` は実行の終わりでロックを返します。`finishLeaked` は、キューのタスクの実行は終わったのにロックを返し忘れる（プロセスは生きている）場合です。`--pipeline` は1回の呼び出しが1つのプロセスなので、返し忘れず、終われば返すか、返す前に死にます。`crashLeaked` は、返し忘れたあとでそのプロセスが死ぬ場合です。
- 取り戻しは2つです。`recover` は (a) 持ち主のプロセスが死んだとき（`Crashed`、記録の状態は問わない）、`recoverStale` は (b) 持ち主がキューのタスクで、記録が `Holding` なのに、そのタスクがもう running でないとき（返し忘れ）です。`Starting` の持ち主と `--pipeline` の持ち主は (b) で取り戻しません。

## 条件

不変条件 `safety` は次の4つの論理積です。

- `noTargetOverlap`：同じ PR を、生きている2つの run が同時に操作しない。
- `runningHoldsLock`：修正後は、動いているか取り出しの途中の run は、自分の PR のロックを持つ。
- `lockHolderValid`：ロックの持ち主は、その PR の run で、動いているか、取り出しの途中か、死んで取り戻し待ちか、キューのタスクで返し忘れて (b) の取り戻し待ちである。
- `ownerStateMatches`：持ち主の記録の状態は、持ち主の run と合っている（取り出しの途中は `Starting`、動いていれば `Holding`）。

修正前の反例を経路ごとに見るため、`noTargetOverlap` を3つに分けた不変条件（`noOverlapViaPipeline`・`noOverlapAcrossCheckouts`・`noOverlapInOneCheckout`）もあります。

到達条件（witness）は、`twoTargetsConcurrently`（別々の PR の run が同時に動く）・`twoTargetsInOneCheckout`（同じチェックアウトのキューで別々の PR が同時に動く）・`reacquiredAfterCrash`（持ち主が死んだロックを取り戻し、別の run が動いた）・`pipelineRefused`（`--pipeline` が拒否された）・`queueWaitsForTarget`（キューの run が上限ではなく PR のロックだけで待たされている）・`staleLockRecovered`（返し忘れのロックを (b) で取り戻した）・`claimAbandonedReleased`（取り出しをやめてロックを返した）・`claimInProgressBlocksOthers`（取り出しの途中の持ち主がいて、同じ PR の別の run が待っている。(b) で奪ってはいけない状態）・`leakedThenCrashedRecovered`（返し忘れたあとプロセスが死んだロックを (a) で取り戻した）の9つです。安全の条件は、何も動かさない版でも満たせるので、到達条件で「止めすぎていない」ことを確かめます。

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
quint test runTargetExclusion_test.qnt --main fixedTest              # 10 passing
```

## 壊した版と action 到達（`mutants.sh`）

```sh
specs/quint/run-target-exclusion/mutants.sh   # リポジトリの根から
```

既定は `--max-steps=20 --max-samples=20000 --seed=0x336`、action 到達確認の跡は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず、9 つの到達条件のすべてに届きます（20,000 本中、`twoTargetsConcurrently` 4,329・`twoTargetsInOneCheckout` 207・`reacquiredAfterCrash` 9,681・`pipelineRefused` 7,158・`queueWaitsForTarget` 11,657・`staleLockRecovered` 3,457・`claimAbandonedReleased` 8,470・`claimInProgressBlocksOthers` 10,953・`leakedThenCrashedRecovered` 1,389）。筋書きテスト（3・1・10 件）はすべて通ります。修正前は `current` が `noOverlapViaPipeline`・`noOverlapAcrossCheckouts` に、`currentConcurrent` が `noOverlapInOneCheckout` に違反し、`current`（`concurrency: 1`）は `noOverlapInOneCheckout` には違反しません。
- **I 変異**：1 行だけ壊した版を `fixed` で流し、狙った不変条件が `[violation]` を返すことを確かめます。

| ID | 壊した箇所 | 狙う不変条件 | 再現 seed |
| --- | --- | --- | --- |
| I01 | `--pipeline` が対象のロックを見ない | `noTargetOverlap` | `0x336` |
| I02 | キューの取り出しが対象のロックを見ない | `noTargetOverlap` | `0x12b6` |
| I03 | (a) が持ち主のプロセスが生きていても取り戻す | `noTargetOverlap` | `0x7cb` |
| I04 | (b) が動いている持ち主からも取り戻す | `noTargetOverlap` | `0x1065` |
| I05 | `--pipeline` が始めるときにロックを取らない | `noTargetOverlap` | `0x336` |
| I06 | (b) が取り出しの途中（`Starting`）の持ち主からも取り戻す | `noTargetOverlap` | `0x66c3` |
| I07 | 取り出しをやめてもロックを返さない | `lockHolderValid` | `0x5d1` |
| I08 | `--pipeline` もロックを返し忘れる | `lockHolderValid` | `0x336` |

I06 は、PR のレビューで指摘された競合（取り出しの途中のタスクは pending なので、(b) を当てるとロックを奪える）です。持ち主の記録の状態で (b) を `Holding` の持ち主に限ると違反が消え、外すと違反が出ます。

- **W 変異**：安全の条件は止めすぎた版でも満たせるので、`safety` は通るのに狙った到達条件が 0 本になる版も流します。

| ID | 壊した箇所 | 0 本になる到達条件 |
| --- | --- | --- |
| W01 | ロックを PR ごとでなく1つにする（粗すぎる鍵） | `twoTargetsConcurrently` |
| W02 | 持ち主が死んだロックを取り戻さない | `reacquiredAfterCrash` |
| W03 | 返し忘れのロックを (b) で取り戻さない | `staleLockRecovered` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 20 手）で、11 個の action すべてが起きます。

| action | 回数 |
| --- | --- |
| `start` | 1,079 |
| `claim` | 2,261 |
| `markRunning` | 739 |
| `abandonClaim` | 754 |
| `refusePipeline` | 411 |
| `finish` | 786 |
| `finishLeaked` | 251 |
| `crash` | 1,545 |
| `crashLeaked` | 62 |
| `recover` | 1,606 |
| `recoverStale` | 189 |

## 本番対応表

`current` は TAKT `46a13f26` の今のコード、`fixed` はまだ無い修正の案です。

| モデルの要素 | 本番（今） | 修正の案（未実装） |
| --- | --- | --- |
| `projectAllows` | `src/infra/task/project-execution-lock.ts`（`.takt/execution.lock`）と `claimNextTasks` の `count` | 同じ |
| `start`（`Queue`、修正前だけ） | `src/infra/task/taskLifecycleService.ts` の `claimNextTasks`（照合なし） | — |
| `start`（`Pipeline`） | `src/features/pipeline/execute.ts` の `runPipeline`（ロックなし） | ブランチが決まった直後に対象のロックを取り、記録を running にする |
| `claim` | なし | ストアのロックの前に、pending の候補ごとに対象のロックを試す（記録は starting） |
| `markRunning` | なし | ストアのロックの中でタスクを running にし、記録を running に書き換える |
| `abandonClaim` | なし | running にしなかった候補のロックをすぐ返す |
| `refusePipeline` | なし | 対象のロックが取れない `--pipeline` の終了 |
| `finish`・`crash` | 1回の実行（キューのタスクか `--pipeline`）の終わり・異常終了 | 同じ所で対象のロックを返す・残す |
| `finishLeaked` | なし | キューのタスクの終わりの遷移でロックを返し忘れる（実装の誤りか、返す前の例外） |
| `crashLeaked` | なし | 返し忘れたロックを持つプロセスが、そのあと死ぬ |
| `recover` | `recoverOwner`（実行のロック） | (a) 持ち主のプロセスが死んだロックの取り戻し（PID と起動時刻） |
| `recoverStale` | なし | (b) 持ち主がキューのタスクで、記録が running なのに、そのタスクがストアでもう running でないロックの取り戻し |
| `targetLock`・`lockState` | なし | 利用者のホームディレクトリ（`os.userInfo().homedir`）の `.local/state/takt/target-locks/<鍵>/` と、その持ち主の記録の状態 |

## 検査の大きさと限界

- run 3 つ・チェックアウト 2 つ・PR 2 つの有限のモデルを、乱数の跡（20 手、20,000 本）で調べています。すべての状態を調べたわけではありません。
- 修正後の実装はまだ無いので、MBT はありません。
- 別のマシン・別の利用者・人の手の push・GitHub 側のボットは、ロックの外なのでモデルに入れていません。ロックの公開の細かい競合（`rename` の再試行）と、待つ run の公平さも入れていません。
- 1つの run は1回の実行（キューのタスクか `--pipeline`）で、異常終了も実行ごとです。本番の異常終了はプロセスごとで、1つのプロセスの複数の実行のロックが同時に残ります。取り戻しはロックごとなので結果は変わりませんが、同時に残ることはモデルにありません。
- (b) の「タスクがもう running でない」は、モデルでは持ち主の run の状態で見ています。本番では、持ち主の記録にあるタスクストアを読みます。ストアが読めない・消えた場合は入れていません。
