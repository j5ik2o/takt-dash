# タスクの失敗と backend の起動の記録（#151）

`backend/src/poller.rs` と `backend/src/events.rs` の、タスクの失敗と backend の起動を出来事として記録する遷移を Quint で写したモデルです。仕様とコードは機械的にはつながっていません。コードの回帰テストは `backend/tests/events_test.rs`、`backend/tests/poller_test.rs`、`backend/tests/backend_startup_test.rs` にあります。

- `activityFailureEvents.qnt`: モデル。`current` が修正前、`fixed` が修正後の遷移です。違いは定数 `RECORD_FAILURES_AND_STARTS` だけで、不変条件は同じです。
- `activityFailureEvents_test.qnt`: 筋書きを固定したテスト。
- `mutants.sh`: 3 つの不変条件が恒真でないこと（7 変異）と、到達条件・6 個の action に届くことを確かめるスクリプト。

## モデルの範囲

1プロジェクトの1タスクだけを扱います。タスクの状態は「失敗でない」と「失敗」の2値に畳みます。失敗の種類（失敗、上限超過、PR 失敗）と run の失敗・中断は、同じ形の遷移として1つにまとめます。読み取りの失敗と接続の出来事は扱いません（`specs/quint/poller-event-recording` が扱います）。プロセスの再起動は、差分の基準（`Poller::previous`）が消え、記録先（SQLite）が残る遷移として扱います。

## 条件

不変条件 `safety` は次の3つの論理積です。

- `noOverRecord`: 実際に起きた失敗より多く記録しない。再起動のたびに過去の失敗を数え直すと、この条件に反します。
- `baseAdvancesOnlyWhenRecorded`: 差分の基準を失敗へ進めるのは、その失敗を記録できた周期だけ（#26 の決まり）。起動の直後の基準化は、進めた回数に数えません。
- `startAccounted`: いまの起動は、記録済みか、記録を持ち越している。起動より多くは記録しない。

進行は `--witnesses recordedAfterRecovery restartedWithoutRecount` と、筋書きを固定したテストで確かめます。`quint run` は時相の性質を検査しないため、「記録先が復旧すれば必ず1回記録される」ことの網羅的な確認ではありません。

`recordedAfterRecovery` は `heldBackFailures > 0` を要求します。`heldBackFailures` は、失敗を検出したが記録先が落ちていて記録できず、持ち越した回数です。この項が無いと、記録先を一度も止めずに失敗を1回記録しただけの状態でも witness が成立し、witness の件数が復旧の経路を通った証拠になりません。記録先を止めない筋書きが witness に届かないことは、`plainFailureIsNotARecoveryWitnessTest` が固定します。

## 結果（quint 0.32.0）

修正前は反例が出ます。

```
quint run activityFailureEvents.qnt --main current --invariant safety --max-samples 10000 --max-steps 30 --seed 151
[violation] Found an issue
```

`safety` の反例は初期状態です。起動を記録しておらず、持ち越してもいません（`startAccounted` に反する）。失敗の側は、条件を分けると出ます。

```
quint run activityFailureEvents.qnt --main current --invariant baseAdvancesOnlyWhenRecorded --max-samples 10000 --max-steps 30 --seed 151
[violation] Found an issue
```

反例の末尾は、本番の記録（11/16 に失敗が21件、失敗の出来事が0件）と同じ形です。基準が失敗でない状態でタスクが失敗し、その周期で基準だけが失敗へ進み、記録は0件のままです。`noOverRecord` は修正前でも反例なしです（何も記録しないため）。

修正後は、同じ不変条件と同じ引数で、10000 サンプル、max-steps 30、seed 151 で反例なしです。

```
quint run activityFailureEvents.qnt --main fixed --invariant safety --max-samples 10000 --max-steps 30 --seed 151 --witnesses recordedAfterRecovery restartedWithoutRecount detectedThenRetried
[ok] No violation found
recordedAfterRecovery was witnessed in 22 trace(s) out of 10000 explored (0.22%)
restartedWithoutRecount was witnessed in 98 trace(s) out of 10000 explored (0.98%)
detectedThenRetried was witnessed in 863 trace(s) out of 10000 explored (8.63%)
```

テストは次のとおりです。

```
quint test activityFailureEvents_test.qnt --main currentTest   # 1 passing（修正前に失敗も起動も0件のまま残る筋書き）
quint test activityFailureEvents_test.qnt --main fixedTest     # 5 passing
```

## 残る取りこぼし

`detectedThenRetried` は、修正後も届く状態です。失敗を検出した周期で記録に失敗し、記録先が復旧する前にそのタスクが再実行されると、基準も今回の状態も失敗でなくなり、差分からは失敗を再検出できません。この失敗は記録されません。記録先の失敗と再実行が重なったときだけ起きます。接続断のように検出した出来事を保持する仕組み（`Poller::unrecorded_lost`）は、失敗には入れていません。

backend が止まっているあいだに起きた失敗も記録しません。起動の直後は基準が無く、止まる前の状態と比べられないためです（#181 が扱います）。

## 壊した版と action 到達（`mutants.sh`）

```sh
specs/quint/activity-failure-events/mutants.sh   # リポジトリの根から。約 7 秒
```

既定は `--max-steps=30 --max-samples=10000 --seed=151`、action 到達確認の跡は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず `recordedAfterRecovery`（22 / 10,000）・`restartedWithoutRecount`（98 / 10,000）・`detectedThenRetried`（863 / 10,000）の 3 つすべてに届くこと、筋書きテスト（`currentTest` 1 件・`fixedTest` 5 件）がすべて通ること、修正前の `current` は `startAccounted`（`0x97`）・`baseAdvancesOnlyWhenRecorded`（`0x26d`）の両方に違反することを確認します。
- **壊した版（7 変異）**：`activityFailureEvents.qnt` の `cycle` を 1 行だけ壊した版を `fixed` で流し、3 つの不変条件すべてで狙った不変条件が `[violation]`（exit 非 0）を返すことを確認します。

| ID | 壊した箇所 | 狙う不変条件 | 再現 seed（`SEED=151` 時） |
| --- | --- | --- | --- |
| M01 | `cycle` で `detected` の基準確認（`base == BaseNotFailed`）を外し失敗を再計上する | `noOverRecord` | `0x30b` |
| M02 | `cycle` で検出・記録成否を見ずに毎周期 `recordedFailures` を増やす | `noOverRecord` | `0x97` |
| M03 | `cycle` で `recordOk` を待たずに基準の失敗吸収（`absorbedFailures`）を進める | `baseAdvancesOnlyWhenRecorded` | `0x26d` |
| M04 | `cycle` で `detected` を常に `false` にして失敗を記録せずに基準だけ進める | `baseAdvancesOnlyWhenRecorded` | `0x26d` |
| M05 | `cycle` で記録先が落ちていても `startPending` を持ち越さず `false` にする | `startAccounted` | `0x97` |
| M06 | `cycle` で起動を記録できても `startRecorded` を `true` にしない | `startAccounted` | `0x97` |
| M07 | `cycle` で `startOk` を見ずに毎周期 `recordedStarts` を増やす | `startAccounted` | `0x97` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 30 手、`SEED=151`）で、`init` と `step` の 5 つを含む 6 個の action すべてが 1 回以上起きることを確認します。

| action | 回数（1,000 本・30 手） |
| --- | --- |
| `init` | 1,000 |
| `failTask` | 4,034 |
| `retryTask` | 3,535 |
| `setDb` | 7,563 |
| `restart` | 7,398 |
| `cycle` | 7,470 |
