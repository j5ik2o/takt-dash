# poller の 2 段の読みと、詰まりの後の待ち（issue #40 の「読みを減らす PR」）

backend の poller（`backend/src/poller.rs` の `read_cycle_once_at`、`backend/src/poller_stop.rs` の `run_until_stopped`）が、画面の要求がある間はゴールの一覧と通知を `intervalSeconds` に 1 回だけ読み（それ以外の周期は速い段）、書き込みの後とゴールに属すタスクが変わった周期は全部読み、通知は件数が変わったときだけ読み、takt-mcp の時間切れの後は待ちを空けることを Quint で確かめた記録です。設計は `docs/design/issue-40.md` の「読みを減らす PR」の節です。

仕様とコードは機械的にはつながっていません。実装の挙動は、設計の「読みを減らす PR」の「テストの観点」にある `backend/tests/poller_test.rs`、`backend/tests/poller_tiers_test.rs`（予定）が確かめます。登録簿・送信の間隔・寿命は `specs/quint/refresh-demand/` の範囲で、この仕様は要求を「有る・無い」だけで表します。

## ファイル

| ファイル | 内容 |
| --- | --- |
| `pollerTiers.qnt` | 1 プロジェクトの poller の状態機械、6 の安全不変条件（`safety`）、10 の遷移の発火と 10 の意味のある到達の記録（witness） |
| `pollerTiers_test.qnt` | 設計の案と変異の筋書きをたどる 21 件のテスト |
| `mutants.sh` | 変異を流し直す道具（下の「変異」）。CI には載せず、仕様を直したときに手元で流す |

遷移は 9 つの定数で切り替えます。`fixed` はすべて `true`、ほかのモジュールは 1 つだけ `false` にした変異です。

| モジュール | `false` にした定数 | 表すもの |
| --- | --- | --- |
| `fixed` | なし | 設計の案 |
| `oneTier` | `TWO_TIERS` | 毎周期全部読む（今の読み方） |
| `noSlowDeadline` | `SLOW_DEADLINE` | 要求がある間はずっと速い段で、ゴールの一覧を読まない |
| `noWriteForce` | `WRITE_FORCES_FULL` | 書き込みの後も速い段のまま（承認したゴールが `intervalSeconds` の間古いまま） |
| `statusSkip` | `COUNT_DIFF` | 通知を、件数ではなく「一度読めたか」で省く（終端のゴールの省き方をすべてのゴールに広げる） |
| `recordOnFailure` | `RECORD_ONLY_ON_SUCCESS` | 通知の読みに失敗しても件数を記録し、次から読まない |
| `noBackoff` | `STALL_BACKOFF` | 時間切れの周期の後も休まず次の周期を始める（今の `run_until_stopped`） |
| `uncappedBackoff` | `BACKOFF_CAPPED` | 詰まりの後の待ちに上限が無い |
| `wakeCutsBackoff` | `BACKOFF_SURVIVES_WAKE` | 要求の変化で起きると、詰まりの後の待ちを捨てる |
| `noUpgrade` | `UPGRADE_ON_GOAL_TASK` | ゴールに属すタスクが変わっても速い段のまま採用する（古いゴールの状態と新しいタスクが混ざる） |

## モデルの範囲と前提

- 1 目盛り = 1 秒。本番の数を縮めて、`intervalSeconds` = 10、要求があるときの実効間隔 = 1、詰まりの後の待ちの最初の値 = 3（3・6・10・10…）、道具 1 回の時間切れ = 3、時刻は 80 まで。式は本番と同じで、数だけが違います（本番は 90 秒・1 秒・5 秒・15 秒）。
- 1 プロジェクトだけを表します。全部読みが要るかはプロジェクトごとに決まり（前の全部読みの時刻と書き込みの通し番号がプロジェクトごと）、プロジェクトどうしは同じ規則を独立に満たすので、1 つで代表させました。
- 周期は 1 つずつで重なりません（`begin` は `Idle` のときだけ）。所要は任意で、読み中は時計がいくらでも進みます。時間切れのあった周期（`finishStalled`）は、始めから `TIMEOUT` 以上かかったときだけ終わり、読みを採用しません。
- 待ちの間は、poller の期限を時計が素通りしません（`tick` は期限で止まる）。本番の `sleep_until` を表します。
- 要求は `demandChange` で有る・無いが入れ替わります。登録・置き換え・寿命は `refresh-demand` の範囲です。
- 通知は追記だけです（takt の `appendGoalNotification`：同じ ID を拒み、配列の末尾に足すだけ）。一覧の `notificationCount` は全部読みの始めの件数で、読みはその件数を得ます。
- 読み中に書き込みがあると、結果を捨てます（`read_result_is_stale`）。
- ゴールに属すタスクの変化（`taskChange`、3 回まで）は「有った・無かった」だけを表します。周期の始めの読みがそれを見て、速い段なら終わりで全部読みに上げます。時間切れや書き込みで捨てた周期は、変化を読んでいないものとして残します。
- 含めていないもの：速い段の中身（タスク・判断待ち・run・登録案）、出来事の検出、`gh` の PR の確かめ、並べた呼び出しの数と上限、時間切れの後の道具ごとの縮退。設計の「テストの観点」が受け持ちます。

## 条件

不変条件（安全性）

- `noMixedSnapshot`：ゴールに属すタスクの変化を読んだ周期は、ゴールも読んでから採用する。
- `noFastWhenFullDue`：全部読みが要るとき（初回、要求なし、前の全部読みの開始から `intervalSeconds` 以上、前の全部読みの後の書き込み）に速い段を始めない。
- `goalsNotOverRead`：全部読みが要らないときに全部読みを始めない（要求がある間、ゴールは `intervalSeconds` に 1 回まで読む。書き込みの後を除く）。
- `notificationsCurrent`：通知の読みに失敗した周期を除き、全部読みを終えた時点で、一覧が示した件数の通知を持つ。
- `backoffRespected`：時間切れのあった周期の後は、`min(intervalSeconds, 3 × 2^(n-1))` が過ぎるまで次の周期を始めない。
- `notLate`：待ちの間の時刻は、前の開始 + 実効間隔、詰まりの後の待ちの明け、要求が最後に変わった時刻のいちばん遅いものを越えない。
- `safety`：上の 6 をすべて満たす。

到達条件（`--witnesses` で数えます）

- `firedBegin` … `firedTick`：10 の遷移（`begin`、`finish` の速い段と全部読み、`finishStalled`、要求が現れる・消える、`write`、`notify`、`taskChange`、`tick`）がそれぞれ少なくとも 1 回起きる。
- `witnessFastCycles`（速い段が 3 回以上）、`witnessFullByDeadline`、`witnessFullByWrite`、`witnessDiscardByWrite`、`witnessNotifSkipped`、`witnessNotifReadFailed`、`witnessNotifReread`、`witnessWaitedAfterStall`、`witnessCappedWait`（待ちが上限の 10 で止まる）、`witnessUpgraded`（速い段を全部読みに上げた）。

## 結果

quint 0.32.0 で実行しました。

```sh
cd specs/quint/poller-tiers
quint typecheck pollerTiers.qnt
quint typecheck pollerTiers_test.qnt
quint test pollerTiers_test.qnt --main=pollerTiers_test
```

- `quint typecheck`：2 ファイルともエラーなし。
- `quint test`：21 件すべて成功。

設計の案は反例なし:

```sh
quint run pollerTiers.qnt --main=fixed --invariant=safety --max-steps=100 --max-samples=10000
```

`--seed=0x40` で 10,000 サンプル・100 ステップで反例なし（「Trace length statistics」は max=101・min=101）。seed を固定しない 50,000 サンプル × 2 回でも反例なし。手元で約 10 秒（witness つき。witness なしは約 2 秒）。同じ条件で `--witnesses` に 20 の到達条件を渡すと、すべて 1% を超えて到達しました（いちばん薄いのは `witnessCappedWait` 339 件（3.39%）、次が `witnessUpgraded` 1,380 件、`witnessNotifReread` 2,818 件）。`taskChange` に回数の上限を置かないと、その遷移が手数を食って `witnessCappedWait` が 1.35% まで薄くなったので、3 回までにしました。

詰まりの後の待ちの最初の値は、本番の 5 秒を縮めると 2 になりますが、2 では上限に届くのが 4 回目の詰まりで、`witnessCappedWait` が 100 ステップで 0.5% を切りました。3 にすると 3 回目で上限に届きます。式は同じなので 3 にしました。

### 変異

リポジトリの根から流します（上の `cd specs/quint/poller-tiers` の後なら、先に `cd ../../..` で戻ります）。

```sh
specs/quint/poller-tiers/mutants.sh           # 下の表の 9 組と原本の safety
specs/quint/poller-tiers/mutants.sh --matrix  # 変異 9 × 不変条件 6 の 54 回。表に無い違反が出ても失敗する
```

既定は `--max-steps=100 --max-samples=10000 --seed=0x40`（`STEPS`・`SAMPLES`・`SEED` で変えられます）。

`--matrix` の結果（手元で約 6 分半）：違反した組は次の表と過不足なく一致し、表に無い違反はありませんでした。6 の不変条件は、どれも少なくとも 1 つの変異で違反し、9 の変異は、どれもちょうど 1 つの不変条件に違反します。原本の `safety` は違反なし。

| モジュール | 違反する不変条件 | 再現の seed |
| --- | --- | --- |
| `oneTier` | `goalsNotOverRead` | `0x40` |
| `noSlowDeadline` | `noFastWhenFullDue` | `0x40` |
| `noWriteForce` | `noFastWhenFullDue` | `0x40` |
| `statusSkip` | `notificationsCurrent` | `0x810` |
| `recordOnFailure` | `notificationsCurrent` | `0x40` |
| `noBackoff` | `backoffRespected` | `0x40` |
| `uncappedBackoff` | `notLate` | `0x69b8` |
| `wakeCutsBackoff` | `backoffRespected` | `0x40` |
| `noUpgrade` | `noMixedSnapshot` | `0xbf8` |

`pollerTiers_test.qnt` の 21 件のうち 9 件は、変異が違反に至る筋書きです（`oneTierReadsGoalsEveryCycleTest`、`noSlowDeadlineNeverReadsGoalsTest`、`noWriteForceStaysFastAfterWriteTest`、`statusSkipMissesNotificationTest`、`recordOnFailureMissesNotificationTest`、`noBackoffHammersTest`、`uncappedBackoffSleepsPastIntervalTest`、`wakeCutsBackoffHammersTest`、`noUpgradeMixesTheSnapshotTest`）。

### 4 つの確かめ

- (a) 不変条件が恒真でない：上の「変異」。
- (b) 各 action が少なくとも 1 回起きる：上の witness。
- (c) 状態・action と本番のコードの対応：設計の「読みを減らす PR」の Quint の対応表。
- (d) 検査の大きさと、それで見られないもの：上の「モデルの範囲と前提」と、設計の同じ節の一覧。「反例が見つからなかった」のは上の大きさでサンプルした跡の中だけで、「成り立つ」とは言えません。

## 仕様を直すとき

周期の種類の決め方、通知の差分読み、詰まりの後の待ちのどれかを変えるときは、先にこの仕様を直して `quint test` と `quint run` と `mutants.sh --matrix` を流し、そのあとでコードを変えます。
