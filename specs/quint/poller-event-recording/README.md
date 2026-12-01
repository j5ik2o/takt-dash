# 接続断の出来事の記録と比較基準（#26）

`backend/src/poller.rs` の、接続断の出来事の記録と比較基準の進め方を Quint で写したモデルです。仕様とコードは機械的にはつながっていません。コードの回帰テストは `backend/tests/poller_test.rs` にあります。

- `pollerEventRecording.qnt`: モデル。`current` が修正前、`fixed` が修正後の遷移です。違いは定数 `HOLD_UNRECORDED_LOST` だけで、不変条件は同じです。
- `pollerEventRecording_test.qnt`: 筋書きを固定したテスト。
- `mutants.sh`: 3 つの不変条件が恒真でないこと（7 変異）と、到達条件・6 個の action に届くことを確かめるスクリプト。

## モデルの範囲

1プロジェクトだけを扱います。遅延（Delayed）としきい値は省き、読み取りの失敗はすぐ応答なしへ跨ぎます。記録の照会の保留（`seed_pending`、`deferred_lost`）とプロセスの再起動は扱いません。

## 条件

不変条件 `safety` は次の3つの論理積です。

- `atMostOnce`: 接続断を、検出した回数より多く記録しない。読取先を作り直すと勘定を0へ戻すため、前の世代の接続断を次の世代で記録するとこの条件に反します。
- `restoredIsPaired`: 復帰は、記録済みの接続断に対応する分だけ記録する。
- `noLoss`: 未記録の接続断があるなら、保持している出来事か、再検出できる差分（基準が接続中で状態が応答なし）が残っている。

進行は `--witnesses recoveredAndRecorded` と、筋書きを固定したテストで確かめます。`quint run` は時相の性質を検査しないため、「復旧と再試行が進めば必ず1回記録される」ことの網羅的な確認ではありません。

## 結果（quint 0.32.0）

修正前は反例が出ます。

```
quint run pollerEventRecording.qnt --main current --invariant safety --max-samples 10000 --max-steps 30 --seed 26
[violation] Found an issue
```

反例の末尾は、コードで再現した不具合と同じ形です。記録先が失敗している間に接続断を検出し（`detected: 1`、`notified: Connected`、`store: Unresponsive`）、その後 takt-mcp が復旧した周期で `store: Connected` になります。記録する出来事が空なので記録は成功し、`recordedLost: 0`、`held: false` のまま、記録する手がかりが無くなります（`noLoss` に反する）。

修正後は、同じ不変条件と同じ引数で、10000 サンプル、max-steps 30、seed 26 で反例なしです。

```
quint run pollerEventRecording.qnt --main fixed --invariant safety --max-samples 10000 --max-steps 30 --seed 26 --witnesses recoveredAndRecorded held
[ok] No violation found
recoveredAndRecorded was witnessed in 1196 trace(s) out of 10000 explored (11.96%)
held was witnessed in 5604 trace(s) out of 10000 explored (56.04%)
```

テストは次のとおりです。

```
quint test pollerEventRecording_test.qnt --main currentTest   # 1 passing（修正前に0件で失われる筋書き）
quint test pollerEventRecording_test.qnt --main fixedTest     # 3 passing
```

## 壊した版と action 到達（`mutants.sh`）

```sh
specs/quint/poller-event-recording/mutants.sh   # リポジトリの根から。約 5 秒
```

既定は `--max-steps=30 --max-samples=10000 --seed=26`、action 到達確認の跡は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず `recoveredAndRecorded`（1,196 / 10,000）・`held`（5,604 / 10,000）の両方に届くこと、筋書きテスト（`currentTest` 1 件・`fixedTest` 3 件）がすべて通ること、修正前の `current` は `noLoss` に違反する（再現 seed `0x1a`）ことを確認します。
- **壊した版（7 変異）**：`pollerEventRecording.qnt` の 1 行だけを壊した版を `fixed` で流し、3 つの不変条件（`noLoss`・`atMostOnce`・`restoredIsPaired`）すべてで狙った不変条件が `[violation]`（exit 非 0）を返すことを確認します。

| ID | 壊した箇所 | 狙う不変条件 | 再現 seed（`SEED=26` 時） |
| --- | --- | --- | --- |
| P01 | `failedCycle` で記録失敗時に未記録の接続断を保持しない（`held' = false`） | `noLoss` | `0x1a` |
| P02 | `succeededCycle` で保持中の接続断の再試行（`retried`）を外す（`val retried = false`） | `noLoss` | `0x1a` |
| P03 | `succeededCycle` で記録失敗時に保持（`held`）を消してしまう（`held' = false`） | `noLoss` | `0x67d` |
| P04 | `failedCycle` で `hasLost` を見ずに記録成功のたび `recordedLost` を増やす | `atMostOnce` | `0x1a` |
| P05 | `succeededCycle` で `retried` を見ずに記録成功のたび `recordedLost` を増やす | `atMostOnce` | `0x1a` |
| P06 | `succeededCycle` で再試行の接続断を記録せず復帰だけ記録する（`recordedLost' = recordedLost`） | `restoredIsPaired` | `0x67d` |
| P07 | `succeededCycle` で `restored` を見ずに記録成功のたび `recordedRestored` を増やす | `restoredIsPaired` | `0x1a` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 30 手、`SEED=26`）で、6 個の action すべてが 1 回以上起きることを確認します。

| action | 回数（1,000 本・30 手） |
| --- | ---: |
| `init` | 1,000 |
| `setMcp` | 7,503 |
| `setDb` | 7,293 |
| `failedCycle` | 3,195 |
| `succeededCycle` | 4,374 |
| `rebuild` | 7,635 |

## 本番対応表

| モデルの要素 | 本番コードの対応先 |
| --- | --- |
| `notified` | `backend/src/poller.rs` の `Poller::notified`（最後に記録へ成功した接続状態） |
| `held` | `backend/src/poller.rs` の `Poller::unrecorded_lost`（記録失敗時に保持する接続断イベント） |
| `failedCycle` | `backend/src/poller.rs` の `Poller::apply_failure` |
| `succeededCycle` | `backend/src/poller_cycle.rs` の `Poller::read_cycle_once_at`（成功側） |
| `rebuild` | `backend/src/poller.rs` の `Poller::reset_project_baseline` |

## 検査規模と限界

- **検査規模**：1 プロジェクト・2 状態（`Connected` / `Unresponsive`）のモデルを、ランダムシミュレーション（`--max-steps=30 --max-samples=10000 --seed=26`）で探索しています。全状態網羅（モデル検査器による完全探索）ではないため、30 手超や極端に稀な経路での反例がないことの数学的証明ではありません。
- **モデル化の限界**：
  - 仕様と Rust コードは機械的には結合していません（実装側の回帰は `backend/tests/poller_test.rs` が担います）。
  - 遅延（`Delayed`）としきい値、記録照会の保留（`seed_pending`・`deferred_lost`）、複数プロジェクトの同時巡回、およびプロセスの再起動はモデルに含めていません。
