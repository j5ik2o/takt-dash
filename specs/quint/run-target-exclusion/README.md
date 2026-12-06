# run 間の排他（#336）

TAKT の run 間の排他を Quint で写したモデルです。3つの run が、2つのチェックアウトのどちらかから、キュー（`takt run`・`takt watch` の取り出し）か直接の `--pipeline` で、2つの PR のどちらかを対象に動きます。設計は `docs/design/issue-336.md` です。仕様と TAKT のコードは機械的にはつながっていません。今の振る舞いは `specs/takt-fixtures/issue-336/` の fixture で確かめています。

- `runTargetExclusion.qnt`：モデル。`current` は TAKT `46a13f26` の今の振る舞い（`concurrency: 1`）、`currentConcurrent` は同じで `concurrency: 2`、`fixed` は設計の案（対象のロック、`concurrency: 2`）です。違いは定数 `FIXED` と `CONCURRENCY` だけで、不変条件は同じです。
- `runTargetExclusion_test.qnt`：筋書きを固定したテスト。
- `mutants.sh`：不変条件と到達条件が恒真でないこと（I 変異 10 個・W 変異 3 個）、14 個の action に届くこと、跡で見た状態と遷移の数を確かめるスクリプト。

## モデルの範囲

run の状態は、待ち（`Pending`）・取り出しの途中（`Claiming`、修正後のキューだけ）・実行中（`Running`）・終わり（`Done`）・親のプロセスが死んで子が残りうる間（`Orphaned`）・親と記録した子がすべて死んだあと（`Crashed`）・拒否（`Refused`、修正後の `--pipeline` だけ）の7つです。run はもう1つ、タスクストアの見え方 `storeFailed`（`takt list` の force-fail で failed にされたか）を持ちます。チェックアウトごとの実行のロックと取り出しの上限は `projectAllows` に畳みます（キューの取り出しの途中と実行中の run の数が `CONCURRENCY` 未満なら取り出せる。`--pipeline` は通らない）。

修正前は、キューの取り出しも `--pipeline` も `start` の1手で始まります。修正後は次のとおりです。

- `--pipeline` は `start` で対象のロック `targetLock` を取り、持ち主の記録（`lockState`）を `Holding`（設計の running）にします。
- キューは2手です。`claim` で対象のロックを取り、記録を `Starting`（設計の starting）にします。このときタスクストアではまだ pending です。続く `markRunning` でタスクを running にし、記録を `Holding` に書き換えます。`abandonClaim` は取り出しを途中でやめ、ロックを返します。
- `finish` は、記録を `Finished`（設計の finished）に書いてからロックを消す返し方を1手にしたものです。`finishLeaked` は、`Finished` を書いたが消し残した場合です（キューも `--pipeline` も）。
- `forceFail` は `takt list` の force-fail で、ストアのタスクを failed にするだけで、実行は動き続けます。
- `crash` は親のプロセスの死で、run は `Orphaned` になります（git の子は自分のプロセスグループで push を続けうる）。`reapOrphans` で子がすべて終わり、`Crashed` になります。`crashLeaked` は、消し残したあとでプロセスが死ぬ場合です。
- 取り戻しは2つです。`recover` は (a) 持ち主の親と記録した子がすべて死んだとき（`Crashed`）です。`readStale` と `commitStale` は (b) の2手で、記録が `Finished` なら持ち主を覚え（`staleSeen`）、消す前に同じ持ち主の `Finished` のままかを確かめ直してから消します。(b) はストアの `storeFailed` を見ません。

## 条件

不変条件 `safety` は次の4つの論理積です。

- `noTargetOverlap`：同じ PR に、2つの run が同時に書き込みうる状態にならない（`Running` と `Orphaned` を書き込みうる run として数える）。
- `runningHoldsLock`：修正後は、取り出しの途中・実行中・親が死んで子が残る run は、自分の PR のロックを持つ。
- `lockHolderValid`：ロックの持ち主は、その PR の run で、取り出しの途中・実行中・`Orphaned`・`Crashed`（(a) の取り戻し待ち）か、`Finished` を書いて終わった run（(b) の取り戻し待ち）である。
- `ownerStateMatches`：持ち主の記録の状態は、持ち主の run と合っている（取り出しの途中は `Starting`、実行中は `Holding`、終わったのにロックが残っていれば `Finished`）。

修正前の反例を経路ごとに見るため、`noTargetOverlap` を3つに分けた不変条件（`noOverlapViaPipeline`・`noOverlapAcrossCheckouts`・`noOverlapInOneCheckout`）と、親が生きている run どうしに限った `noLiveOverlapInOneCheckout` もあります。

到達条件（witness）は次の12個です。安全の条件は、何も動かさない版でも満たせるので、到達条件で「止めすぎていない」ことと、設計で守る場面に実際に届くことを確かめます。

- `twoTargetsConcurrently`・`twoTargetsInOneCheckout`：別々の PR の run が同時に動く（同じチェックアウトのキューでも）。
- `reacquiredAfterCrash`：持ち主が死んだロックを (a) で取り戻し、別の run が動いた。
- `leakedThenCrashedRecovered`：消し残したあとプロセスが死んだロックを (a) で取り戻した。
- `staleLockRecovered`：消し残しのロックを (b) で取り戻した。
- `staleReadOutdated`：(b) が読んだあと、消す前に持ち主が替わった（確かめ直しが要る場面）。
- `forceFailedHolderKept`：force-fail でストアは failed なのに、実行は動いていてロックを持っている（ストアを読む取り戻しなら奪える場面）。
- `orphansBlockRecovery`：親が死んで子が残る持ち主のロックがあり、(a) ではまだ取り戻せない。
- `claimAbandonedReleased`：取り出しをやめてロックを返した。
- `claimInProgressBlocksOthers`：取り出しの途中の持ち主がいて、同じ PR の別の run が待っている。
- `pipelineRefused`：`--pipeline` が拒否された（持ち主が生きているときと、親が死んで子が残るとき）。
- `queueWaitsForTarget`：キューの run が、上限ではなく PR のロックだけで待たされている。

## 結果（quint 0.32.0）

修正後は反例なしです。

```
quint run runTargetExclusion.qnt --main fixed --invariant safety --max-steps 20 --max-samples 20000
```

修正前は、`concurrency: 1` でも `--pipeline`・別のチェックアウト・親が死んで子の git が残る run で反例が出ます。`concurrency: 2` にすると、同じチェックアウトのキューでも反例が出ます。

```
quint run runTargetExclusion.qnt --main current --invariant noOverlapViaPipeline --max-steps 20 --max-samples 20000 --seed 0x336
quint run runTargetExclusion.qnt --main current --invariant noOverlapAcrossCheckouts --max-steps 20 --max-samples 20000 --seed 0x336
quint run runTargetExclusion.qnt --main current --invariant noOverlapInOneCheckout --max-steps 20 --max-samples 20000 --seed 0x336
quint run runTargetExclusion.qnt --main currentConcurrent --invariant noOverlapInOneCheckout --max-steps 20 --max-samples 20000 --seed 0x336
```

3つ目は、TAKT の親のプロセスが死んでも、リモートへ書く git の子（キューと `--pipeline` の同期の `execFileSync` の push も、`runGitCommandAbortable` の `detached: true` の git も）が親を失ったまま push を続けうるのに、今の実行のロックは親の PID だけで取り戻すためです（筋書きテスト `orphanOverlapsInOneCheckoutTest`）。親が生きている run どうしなら、`concurrency: 1` で重なりません（`noLiveOverlapInOneCheckout` は修正前でも違反しない）。

テストは次のとおりです。

```
quint test runTargetExclusion_test.qnt --main currentTest            # 4 passing
quint test runTargetExclusion_test.qnt --main currentConcurrentTest  # 1 passing
quint test runTargetExclusion_test.qnt --main fixedTest              # 13 passing
```

## 壊した版・action 到達・検査の大きさ（`mutants.sh`）

```sh
specs/quint/run-target-exclusion/mutants.sh   # リポジトリの根から
```

既定は `--max-steps=20 --max-samples=20000 --seed=0x336`、action 到達確認の跡は 1,000 本、状態の数え上げは 1,000 本と 5,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES`・`COUNT_TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず、12 個の到達条件のすべてに届きます（20,000 本中、`twoTargetsConcurrently` 4,170・`twoTargetsInOneCheckout` 226・`reacquiredAfterCrash` 8,586・`pipelineRefused` 8,067・`queueWaitsForTarget` 11,706・`staleLockRecovered` 6,629・`claimAbandonedReleased` 8,489・`claimInProgressBlocksOthers` 11,012・`leakedThenCrashedRecovered` 6,033・`forceFailedHolderKept` 3,484・`orphansBlockRecovery` 16,832・`staleReadOutdated` 2,342）。筋書きテスト（4・1・13 件）はすべて通ります。修正前は上の4つの run がどれも違反し、`current` は `noLiveOverlapInOneCheckout` には違反しません。
- **I 変異**：1 行だけ壊した版を `fixed` で流し、狙った不変条件が `[violation]` を返すことを確かめます。

| ID | 壊した箇所 | 設計の判断 | 狙う不変条件 | 再現 seed |
| --- | --- | --- | --- | --- |
| I01 | `--pipeline` が対象のロックを見ない | 入口の表 | `noTargetOverlap` | `0x336` |
| I02 | キューの取り出しが対象のロックを見ない | 入口の表 | `noTargetOverlap` | `0x336` |
| I03 | (a) が持ち主のプロセスが生きていても取り戻す | (a) | `noTargetOverlap` | `0x336` |
| I04 | (b) が記録 running の持ち主からも取り戻す | (b) は finished だけ | `noTargetOverlap` | `0x4e3` |
| I05 | `--pipeline` が始めるときにロックを取らない | 入口の表 | `noTargetOverlap` | `0x1b75` |
| I06 | (b) が記録 starting（取り出しの途中）の持ち主からも取り戻す | (b) は finished だけ | `noTargetOverlap` | `0x135d` |
| I07 | 取り出しをやめてもロックを返さない | 取り出しの途中 | `lockHolderValid` | `0x4d0` |
| I08 | (b) がタスクストアを読み、force-fail のタスクの持ち主からも取り戻す | (b) はストアを読まない | `noTargetOverlap` | `0x1248f` |
| I09 | (b) が消す前に確かめ直さない | (b) の読む順 | `runningHoldsLock` | `0x176c9` |
| I10 | (a) が親の死だけを見て、子が残るうちに取り戻す | (a) は記録した子まで見る | `noTargetOverlap` | `0x2508` |

- **W 変異**：`safety` は通るのに、狙った到達条件が 0 本になる版です。

| ID | 壊した箇所 | 0 本になる到達条件 |
| --- | --- | --- |
| W01 | ロックを PR ごとでなく1つにする（粗すぎる鍵） | `twoTargetsConcurrently` |
| W02 | 持ち主が死んだロックを取り戻さない | `reacquiredAfterCrash` |
| W03 | 消し残しのロックを (b) で取り戻さない | `staleLockRecovered` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 20 手）で、14 個の action すべてが起きます。

| action | 回数 | action | 回数 |
| --- | --- | --- | --- |
| `start` | 1,032 | `forceFail` | 199 |
| `claim` | 2,305 | `crash` | 1,332 |
| `markRunning` | 745 | `reapOrphans` | 1,329 |
| `abandonClaim` | 783 | `crashLeaked` | 356 |
| `refusePipeline` | 442 | `recover` | 1,548 |
| `finish` | 600 | `readStale` | 902 |
| `finishLeaked` | 609 | `commitStale` | 370 |

- **検査の大きさ**：跡で見た異なる状態と遷移の数（`count_itf_states.py`。状態は `mbt::` と ITF の meta を除いた変数の値で比べる）は、1,000 本で 11,521 状態・11,416 遷移、5,000 本で 49,150 状態・51,405 遷移です。本数を増やすと伸び続けるので、到達しうる状態をすべて見たわけではありません（下限）。初めの状態だけで 512 通り（入口 2 × チェックアウト 2 × PR 2 = 8 通りの run が 3 つで、8³）あります。

## 有界のモデル検査（`quint verify`）

`specs/quint/quint-verify.json` に入れ、CI の Quint Verify（PR では `max_steps` 3、週1回の全体では 4）で流します。Apalache が、初めの 512 通りすべてから、その手数までのすべての経路で `safety` が保たれることを確かめます。手元（Apalache 0.62.4）では、3 手が 17 秒、4 手が 92 秒で違反なし、5 手は 300 秒で終わりませんでした。

```sh
quint verify specs/quint/run-target-exclusion/runTargetExclusion.qnt --main=fixed --invariant=safety --max-steps=4
```

4 手までのすべての経路は確かめましたが、それより長い経路で初めて起きる場面（force-fail のあとの取り戻し、(b) の読みと消すの間の持ち主の入れ替わり、子が残る間の取り戻し）は、乱数の跡（20 手）と筋書きテストで見ます。

## 本番対応表

`current` は TAKT `46a13f26` の今のコード、`fixed` はまだ無い修正の案です。

| モデルの要素 | 本番（今） | 修正の案（未実装） |
| --- | --- | --- |
| `projectAllows` | `src/infra/task/project-execution-lock.ts`（`.takt/execution.lock`）と `claimNextTasks` の `count` | 同じ |
| `start`（`Queue`、修正前だけ） | `src/infra/task/taskLifecycleService.ts` の `claimNextTasks`（照合なし） | — |
| `start`（`Pipeline`） | `src/features/pipeline/execute.ts` の `runPipeline`（ロックなし） | ブランチが決まった直後に対象のロックを取り、記録を running にする。`takt merge`・`takt list` の push・central worker も同じ形 |
| `claim`・`markRunning`・`abandonClaim` | なし | ストアのロックの前に対象のロックを試し（記録は starting）、ストアのロックの中でタスクを running にして記録を running に書き換える。running にしなかった候補はすぐ返す |
| `refusePipeline` | なし | 対象のロックが取れない入口の終了 |
| `finish` | 実行の終わり | 終わりのフックのあとで、記録を finished に書いてからロックを消す |
| `finishLeaked` | なし | finished を書いたあと、消す前の例外や中断で消し残す |
| `forceFail` | `takt list` の force-fail（`taskForceFailActions.ts` → `forceFailRunningTask`） | 同じ。ロックには触れない |
| `crash`・`reapOrphans` | 親のプロセスの死と、親を失ったリモートへ書く子（同期の `execFileSync` の git push も、detached の git も）の終わり | リモートへ書く git をすべて非同期の spawn に変え、spawn の前に「起こしかけ」を、直後に子の PID と起動時刻を記録に残し、それで子の終わりを確かめる（「起こしかけ」が残れば人が確かめる） |
| `crashLeaked` | なし | 消し残したあとのプロセスの死 |
| `recover` | `recoverOwner`（実行のロック。親の PID と起動時刻だけ） | (a) 親と記録した子がすべて死んだロックの取り戻し（「起こしかけ」が残れば `takt lock release` で人が返す） |
| `readStale`・`commitStale` | なし | (b) 記録を読み、ディレクトリの識別子・`ownerId`・状態 finished を確かめ直してから消す |
| `targetLock`・`lockState`・`staleSeen` | なし | ホームディレクトリの `.local/state/takt/target-locks/<鍵>/`、持ち主の記録の状態、(b) が読んだ持ち主 |

## 見えないもの

- run 3 つ・チェックアウト 2 つ・PR 2 つの有限のモデルです。乱数の跡は 20 手、有界のモデル検査は 4 手までで、すべての状態を調べたわけではありません。
- 修正後の実装はまだ無いので、MBT はありません。
- 入口はキューと `--pipeline` の2つだけです。`takt merge`・`takt list` の push・central worker は `--pipeline` と同じ形（取れなければ拒否）として畳み、ブランチが後で決まるタスク（2つの鍵を順に取る）と worker pool の remote claim（別のマシン）は入れていません。
- 別のマシン・別の利用者・人の手の push・GitHub 側のボットは、ロックの外です。
- `finish` は、記録に finished を書くことと消すことを1手にしています。その間で死んだ場合は、`finishLeaked` と `crashLeaked` の組で写します。
- (b) の確かめ直しは、ディレクトリの識別子と `ownerId` と状態を1手で比べます。本番の比べる順（識別子 → 記録 → 消す直前の確かめ直し）と、`rename` の失敗・再試行は入れていません。
- 子のプロセスは「残っているか、すべて終わったか」の2つに畳んでいます。「起こしかけ」のまま親が死んだ場合（人が確かめて手で返す）と、記録した子がさらに spawn して子より長く生きる孫は入れていません。
- 1つの run は1回の実行で、異常終了も実行ごとです。本番の異常終了はプロセスごとで、`takt watch` の1つのプロセスの複数の実行のロックが同時に残ります。
