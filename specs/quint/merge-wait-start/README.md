# マージ待ちの起点の確定（#90）

`backend/src/mcp/tools/goal.rs` の `resolve_awaiting_merge_at` が、ゴールのマージ待ちの起点（`awaiting_merge_at`）を読み取りごとに決める遷移を Quint で写したモデルです。仕様とコードは機械的にはつながっていません。コードの回帰テストは `backend/tests/mcp_client_test.rs` と、`backend/src/mcp/tools/goal.rs` の性質のテストにあります。設計は `docs/design/issue-90.md` です。

- `mergeWaitStart.qnt`: モデル。`current` が修正前、`fixed` が修正後の規則です。違いは定数 `FIXED` だけで、不変条件は同じです。
- `mergeWaitStart_test.qnt`: 筋書きを固定したテスト。
- `mutants.sh`: 5 つの不変条件が恒真でないこと（7 変異）と、到達条件・9 個の有効 action に届くことを確かめるスクリプト。

## モデルの範囲

1ゴールと、そのゴールの仕上げタスク1件を扱います。仕上げタスクは、無い・未着手・実行中・完了（`completedAt` あり）・完了（`completedAt` なし）の5つに畳みます。完了には失敗・上限超過・PR 失敗を含めます（どれも pending/running でない終わりの状態で、`is_human_merge_wait` は人のマージ待ちに数えます）。takt はゴールが awaiting_merge に入った時点で awaiting_merge 通知を記録します（仕上げタスクの投入より前）。backend の再起動は、前回 snapshot の起点が消える遷移です。通知の読み取りの失敗（前回の起点を引き継ぐ）は、前回の起点と同じ値なのでモデルに入れていません。

## 条件

不変条件 `safety` は次の5つの論理積です。

- `notBeforeWait`: 人の待ちが実際に始まる前の時刻を起点にしない。backend が待ちの開始以後の時刻を何も持っていない読み取りは除きます（下の「残る取りこぼし」）。
- `noStartWhileFinishing`: awaiting_merge でも、仕上げタスクが pending/running のあいだは起点を持たない。
- `noReset`: 既存の滞留防止。人の待ちが続き、そのあいだに takt の側の変化も backend の再起動も無ければ、観測時刻が進んでも起点は変わらない。
- `neverMovesBack`: 同じ待ちのあいだ、再起動が無ければ起点は前へ戻らない（仕上げタスクが一覧から消えても戻らない）。
- `notInFuture`: 起点は観測時刻より後にならない。

## 結果（quint 0.32.0）

修正前は反例が出ます。

```
quint run mergeWaitStart.qnt --main current --invariant safety --max-samples 20000 --max-steps 30 --seed 90
[violation] Found an issue
```

条件を分けると、`notBeforeWait` と `noStartWhileFinishing` が反例になり、`noReset`・`neverMovesBack`・`notInFuture` は反例なしです。awaiting_merge に入った時点の通知の時刻を起点にするため、仕上げタスクの実行中も起点を持ち、仕上げタスクが終わって人が待ち始めた時点で起点がすでに古くなります。

修正後は、同じ不変条件で、50000 サンプル、max-steps 30、seed 90 で反例なしです。

```
quint run mergeWaitStart.qnt --main fixed --invariant safety --max-samples 50000 --max-steps 30 --seed 90 --witnesses waitedAfterFinishTask evidenceLost
[ok] No violation found
waitedAfterFinishTask was witnessed in 1764 trace(s) out of 50000 explored (3.53%)
evidenceLost was witnessed in 4596 trace(s) out of 50000 explored (9.19%)
```

テストは次のとおりです。

```
quint test mergeWaitStart_test.qnt --main currentTest   # 1 passing（起点が仕上げタスクより前に確定する筋書き）
quint test mergeWaitStart_test.qnt --main fixedTest     # 6 passing
```

`waitedAfterFinishTask` は、仕上げタスクが終わって始まった待ちで、起点が待ちの開始と一致し、そのあと時刻が進んだ読み取りです。`afterFinish`（仕上げタスクが pending/running から終わったことで始まった待ち）を要求します。この項が無いと、awaiting_merge に入っただけの待ちでも witness が成立し、件数が仕上げタスクを経た経路を通った証拠になりません。awaiting_merge に入っただけの筋書きが witness に届かないことは、`enteringAwaitingMergeIsNotAFinishWitnessTest` が固定します。

## 残る取りこぼし

`evidenceLost` は、修正後も届く状態です。待ちの開始以後の時刻（仕上げタスクの `completedAt`、それを起点に確定した前回の起点）が backend に何も残っていない読み取りで、起点は通知の時刻（仕上げタスクより前）に戻ります。仕上げタスクが一覧から外れた（`takt_cleanup_tasks` など）あとに backend が再起動したときなどに起きます。`completedAt` の無い完了が、読み取りのあいだに前の待ちの起点を持ったまま起きたときも同じです（いまの takt は終わりの状態で `completedAt` を必ず入れます）。どちらも、stale の表示が早まる向きの誤りで、修正前と同じ値です。

## 壊した版と action 到達（`mutants.sh`）

```sh
specs/quint/merge-wait-start/mutants.sh   # リポジトリの根から。約 20 秒
```

既定は `--max-steps=30 --max-samples=50000 --seed=90`、action 到達確認の跡は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず `waitedAfterFinishTask`（1,764 / 50,000）・`evidenceLost`（4,596 / 50,000）の両方に届くこと、筋書きテスト（`currentTest` 1 件・`fixedTest` 6 件）がすべて通ること、修正前の `current` は `notBeforeWait`・`noStartWhileFinishing` の両方に違反することを確認します。
- **壊した版（7 変異）**：`mergeWaitStart.qnt` の `fixedRule` を 1 行だけ壊した版を `fixed` で流し、5 つの不変条件すべてで狙った不変条件が `[violation]`（exit 非 0）を返すことを確認します。

| ID | 壊した箇所 | 狙う不変条件 | 再現 seed（`SEED=90` 時） |
| --- | --- | --- | --- |
| M01 | `completedAt(task)` を起点の候補に入れない | `notBeforeWait` | `0xaf2` |
| M02 | `DoneNoTime` かつ `prevStart == NoStart` で観測時刻を候補に入れない | `notBeforeWait` | `0xd11` |
| M03 | 仕上げタスク実行中（`pending`/`running`）に `NoStart` ではなく `notif` を返す | `noStartWhileFinishing` | `0x5a` |
| M04 | 読み取りのたびに起点を現在時刻 `At(clock)` で上書きする | `noReset` | `0x9e2` |
| M05 | `DoneNoTime` のとき `prevStart == NoStart` を見ずに毎回観測時刻を候補に入れる | `noReset` | `0x4433` |
| M06 | 前回の起点 `prevStart` を候補に入れない | `neverMovesBack` | `0x17a8` |
| M07 | `DoneNoTime` かつ `prevStart == NoStart` で未来時刻 `At(clock + 1)` を候補に入れる | `notInFuture` | `0xd11` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 30 手、`SEED=90`）で、9 個の有効 action すべてが 1 回以上起きることを確認します。

| action | 回数（1,000 本・30 手） |
| --- | --- |
| `tick` | 5,526 |
| `enterAwaitingMerge` | 2,606 |
| `enqueueMergeTask` | 1,831 |
| `startMergeTask` | 1,593 |
| `finishMergeTask` | 1,375 |
| `cleanupTasks` | 722 |
| `reopen` | 1,819 |
| `restart` | 7,186 |
| `read` | 7,342 |

## 本番対応表

| モデルの要素 | 本番コードの対応先 |
| --- | --- |
| `fixedRule` | `backend/src/mcp/tools/goal.rs` の `resolve_awaiting_merge_at` |
| `isActive(task)` | `backend/src/model.rs` の `TaskEntry::is_active_merge_task_of`（`Pending` / `Running`） |
| `humanWait` | `backend/src/store.rs` の `is_human_merge_wait` |
| `read`（`prevStart` 更新） | `backend/src/mcp/tools/mod.rs`・`backend/src/mcp/tools/scoped.rs` の snapshot 組み立てから呼ばれる `resolve_awaiting_merge_at` |
| `notif` | `takt` の `awaiting_merge` 通知（`recordedAt`） |
| `completedAt(task)` / `DoneNoTime` | `TaskEntry.completed_at`（`Some` / `None`） |
| `restart` | backend 再起動による前回 `ProjectSnapshot`（`prev`）の消失 |

## 検査規模と限界

- **検査規模**：`MAX_TIME = 6`、1 ゴール・仕上げタスク 1 件の有限モデルを、ランダムシミュレーション（`--max-steps=30 --max-samples=50000`）で探索しています。全状態網羅（モデル検査器による完全探索）ではないため、30 手超や極端に稀な経路での反例がないことの数学的証明ではありません。
- **モデル化の限界**：
  - 仕様と Rust コードは機械的には結合していません（`backend/src/mcp/tools/goal.rs` の性質テストと `backend/tests/mcp_client_test.rs` が実装側の回帰を担います）。
  - 同一ゴールに複数の仕上げタスクが同時に履歴として並ぶケース（本番では `merge_tasks` 全件の `completed_at` の最大値を取る）、通知読み取り失敗時に前回起点を引き継ぐ経路、時計の逆行やサブ秒精度の差はモデルに含めていません。
  - `evidenceLost` が示す通り、仕上げタスクが一覧から消えたあとに backend が再起動したケースなど、待ち開始以後の時刻手がかりがすべて失われた読み取りは仕様上も通知時刻へフォールバックします。
