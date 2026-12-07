# poller の 2 段の読み、鍵で省く・上げる読み、詰まりの後の待ち（issue #40 の「読みを減らす PR」）

backend の poller（`backend/src/poller.rs` の `read_cycle_once_at`、`backend/src/poller_stop.rs` の `run_until_stopped`）が、画面の要求がある間は次のように読むことを Quint で確かめた記録です。設計は `docs/design/issue-40.md` の「読みを減らす PR」の節です。

- ゴールの一覧と通知は全部読みで読む。全部読みは、要求が無いとき・前の全部読みの開始から `intervalSeconds` 以上・画面からの書き込みの後・goal.json の鍵が変わったとき・ゴールに属すタスクが変わったとき。
- 速い段は、tasks.yaml の stat の鍵が落ち着いた記録と同じか、中身が記録と同じなら `takt_list_tasks` を省く。全部読みは省かない（逃げ道）。
- 通知は件数が変わったときだけ読む。
- takt-mcp の時間切れの後は待ちを空ける。要求が無いときは、今の本番（前の開始 + `intervalSeconds`、アイドル時は `idleIntervalSeconds`）より遅く始めない。
- 全プロジェクトで稼働タスクと判断待ちが 0 件かつ障害・タイムアウト無しのアイドル状態で要求が無いときは、`idleIntervalSeconds`（モデル上 `IDLE_CONFIG = 20`）で待機する。画面の要求が到着すれば即座に起床する。

仕様とコードは機械的にはつながっていません。実装の挙動は、設計の「読みを減らす PR」の「テストの観点」にある `backend/tests/poller_test.rs`、`backend/tests/poller_tiers_test.rs`（予定）が確かめます。登録簿・送信の間隔・寿命は `specs/quint/refresh-demand/` の範囲で、この仕様は要求を「有る・無い」だけで表します。

## ファイル

| ファイル | 内容 |
| --- | --- |
| `pollerTiers.qnt` | 1 プロジェクトの poller と takt の状態機械、10 の安全不変条件（`safety`）、13 の遷移の発火と 18 の意味のある到達の記録（witness） |
| `pollerTiers_test.qnt` | 設計の案と変異の筋書きをたどる 36 件のテスト |
| `mutants.sh` | 変異を流し直す道具（下の「変異」）。CI には載せず、仕様を直したときに手元で流す |

状態は 3 つに分けます。10 の不変条件のうち 6 つ（`tasksFresh`・`goalsFresh`・`noMixedSnapshot`・`notificationsCurrent`・`outsideBounded`・`writeReflected`）は world と view を比べます（判断の式が使う keys とは別の変数で書きます）。2 つ（`backoffRespected`・`neverLaterThanToday`）は待ちの式と別に書いた時刻の境、2 つ（`goalsNotOverRead`・`tasksNotOverRead`）は負荷の性質で、判断と近い条件です。

- world（takt の実の状態）：tasks.yaml の中身と stat、ゴールに属すタスクの版、goal.json の中身と stat（通知の追記を含む）、鍵に出ない tasks.yaml の外の欄（`currentStep` など）、画面からの書き込みの効き目、通知の件数。
- view（backend が見せている状態）：採用した snapshot の各版。
- keys（判断に使う記録）：記録した tasks.yaml の stat の鍵・落ち着いたか・中身、goal.json の鍵、期限の起点（`takt_list_tasks` を読んだ全部読みの開始）、書き込みの通し番号、詰まりの数。

変異は定数 `MUTANT` の名前で 1 つだけ入れます。`fixed` は `"none"` です。

| モジュール | 壊したもの |
| --- | --- |
| `fixed` | なし（設計の案） |
| `oneTier` | 毎周期全部読む（今の読み方） |
| `noSlowDeadline` | 要求がある間はずっと速い段（期限なし） |
| `noWriteForce` | 書き込みの後も速い段のまま |
| `statusSkip` | 通知を、件数ではなく「一度読めたか」で省く |
| `recordOnFailure` | 通知の読みに失敗しても件数を記録する |
| `noBackoff` | 時間切れの周期の後も休まず次の周期を始める（今の `run_until_stopped`） |
| `uncappedBackoff` | 詰まりの後の待ちに上限が無い |
| `noStartCap` | 要求が無いときも、前の終わりから待つ（f8b67b7 の版の式） |
| `wakeCutsBackoff` | 要求の変化で起きると、詰まりの後の待ちを捨てる |
| `noUpgrade` | ゴールに属すタスクが変わっても速い段のまま採用する |
| `noGoalsKey` | goal.json の鍵で上げない（f8b67b7 の版の振る舞い） |
| `noSettle` | 落ち着く前に取った stat の鍵も信じる |
| `noContentCompare` | 中身を比べず、stat の鍵だけで省く（試作の 1 回目の形） |
| `recordAtEnd` | 読みの前後を比べず、読みの後の鍵と中身を記録する |
| `skipInFull` | 全部読みでも省く |
| `upgradeResetsDeadline` | tasks を省いて上げた周期でも期限の起点を進める |
| `stallDropsTaskChange` | 時間切れの周期の後に、読んだゴールに属すタスクの変化の印を戻さない |
| `staleDropsTaskChange` | 書き込みで捨てた周期の後に、読んだゴールに属すタスクの変化の印を戻さない（書き込みの規則で守られ、違反しない） |
| `noGoalsSettle` | 落ち着く前の goal.json の記録でも stat だけを信じる |
| `goalsReupgrade` | 落ち着く前の goal.json の記録では、中身が同じでも必ず上げる（410592b の版の振る舞い） |
| `idleWhileBusy` | 非アイドル状態（稼働タスク・判断待ちあり）でも `IDLE_CONFIG` で待つ |

## モデルの範囲と前提

- 1 目盛り = 1 秒。本番の数を縮めて、`intervalSeconds` = 10、要求があるときの実効間隔 = 1、詰まりの後の待ちの最初の値 = 3（3・6・10・10…）、道具 1 回の時間切れ = 3、鍵の落ち着き = 2、粗い刻みのファイルシステムの刻み = 2、時刻は 80 まで。式は本番と同じで、数だけが違います（本番は 90 秒・1 秒・5 秒・15 秒・2 秒）。
- 1 プロジェクトだけを表します。全部読みが要るかはプロジェクトごとに決まり、プロジェクトどうしは同じ規則を独立に満たすので、1 つで代表させました。
- 周期は 1 つずつで重なりません（`begin` は `Idle` のときだけ）。所要は任意で、読み中は時計がいくらでも進みます。読みは周期の始めの world を写し、採用は終わりです。時間切れのあった周期（`finishStalled`）は、始めから `TIMEOUT` 以上かかったときだけ終わり、読みを採用しません。
- 待ちの間は、poller の期限を時計が素通りしません（`tick` は期限で止まる）。本番の `sleep_until` を表します。
- takt の書き込み：tasks.yaml は `tasksWrite(changes, sameGrain)`（`changes = false` は空の claim の書き直し。`sameGrain` は粗い刻みのファイルシステムで、前の書き込みから刻みの中に同じ inode へ上書きして stat が変わらない場合）と `taskChange`（ゴールに属すタスクの変化）。goal.json は `goalWrite(sameGrain)`（`sameGrain` は粗い刻みの同じ inode への上書き）と `notify`。落ち着く前の goal.json の記録は中身（`recGoalsContent`）を持ち、次の周期に stat と中身が同じなら上げ直しません。通知の読みが縮退した周期は goal.json の鍵を記録しません。world を変える遷移は、それぞれ 4 回までです（上限が無いと手数を食い、待ちが上限に届く跡が薄くなります）。
- 読み中に書き込みがあると、結果を捨てます（`read_result_is_stale`）。
- 含めていないもの：速い段の中身（どの道具を呼ぶか）、出来事の検出、`gh` の PR の確かめ、並べた呼び出しの数と上限、時間切れの後の道具ごとの縮退、省いた周期で補助の読みが時間切れになったときの `takt_list_tasks` の読み直しの中身、ローカルの写しの確かめ、workflow の覚え。設計の「テストの観点」が受け持ちます。
- 再起動も含めていません。再起動は、見せている snapshot と件数の記録（`terminal_reads.notification_counts`）を同じ行から戻し、鍵（`recTasks`・`recGoals`）と期限の起点（`lastFullStart`）を空にします（#576。設計：`docs/design/issue-576.md` §4）。最初の周期は全部読みで、通知を省く条件（記録した件数 = 一覧の件数）は普段の全部読みと同じなので、`notificationsCurrent` が守られるかは、件数の記録と見せている通知が同じ snapshot から来ることだけで決まります。それは 1 つの行を 1 回で書く作り（設計 #576 §4.3）で守り、`backend/src/snapshot_store_tests.rs` で確かめます。終わったゴールの省き（状態で省く質問と通知）も、モデルの外のままです。#576 は「仕様を直すとき」に当たりません。通知の差分読みの規則（件数が同じなら省く）は変えず、再起動の後にも同じ規則が使えるよう記録を残すだけだからです。

## 条件

不変条件（安全性）

- `tasksFresh`：採用したタスクは、周期の始めの tasks.yaml の中身と同じ。
- `goalsFresh`：採用したゴールは、周期の始めの goal.json の中身と同じ。
- `noMixedSnapshot`：見せているタスクが含むゴールに属すタスクの版は、見せているゴールを読んだ周期の始めの版より新しくない（時間切れの周期の後も、次の周期で上げる）。
- `notificationsCurrent`：通知の読みに失敗した周期を除き、ゴールを読んだ周期は、一覧が示した件数の通知を持つ。
- `outsideBounded`：鍵に出ない外の欄の変化から `intervalSeconds` 以上たってから、`takt_list_tasks` を読まない周期を始めない。
- `writeReflected`：画面からの書き込みの後に始めた周期は、その効き目を見せてから採用する。
- `backoffRespected`：時間切れの周期の後、`min(前の終わり + 3, 前の開始 + intervalSeconds)` より前に次の周期を始めない。
- `neverLaterThanToday`：待ちの間の時刻は、前の開始 + 実効間隔、前の終わり（要求があって詰まった後は前の終わり + `intervalSeconds`）、要求が最後に変わった時刻のいちばん遅いものを越えない。
- `goalsNotOverRead`：要求がある間、理由（期限・書き込み・goal.json の変化・初回・鍵の記録が無い）の無いゴールの読みをしない（落ち着く前の記録でも、中身が同じなら上げ直さない）。
- `tasksNotOverRead`：要求がある間、tasks.yaml の中身が見せているものと同じなら、速い段で `takt_list_tasks` を読まない。
- `safety`：上の 10 をすべて満たす。

到達条件（`--witnesses` で数えます）

- `firedBegin` … `firedTick`：13 の遷移がそれぞれ少なくとも 1 回起きる。
- `witnessFastCycles`（速い段が 3 回以上）、`witnessStatSkip`、`witnessContentSkip`、`witnessSameContentRewrite`、`witnessSameGrainRewrite`、`witnessSameGrainGoalWrite`、`witnessGoalsUpgrade`、`witnessTaskUpgrade`、`witnessFullByDeadline`、`witnessFullByWrite`、`witnessDiscardByWrite`、`witnessNotifSkipped`、`witnessNotifReadFailed`、`witnessNotifReread`、`witnessWaitedAfterStall`、`witnessCappedWait`（待ちが上限の 10 で止まる）、`witnessRecordDropped`（読み中に中身が変わって記録しない）、`witnessOutsideShown`。

## 結果

quint 0.32.0 で実行しました（2026-11-29。ほかの負荷のある機械）。

```sh
cd specs/quint/poller-tiers
quint typecheck pollerTiers.qnt
quint typecheck pollerTiers_test.qnt
quint test pollerTiers_test.qnt --main=pollerTiers_test
quint run pollerTiers.qnt --main=fixed --invariant=safety --max-steps=100 --max-samples=10000 --seed=0x40
```

- `quint typecheck`：2 ファイルともエラーなし。
- `quint test`：36 件すべて成功。
- `fixed` の `safety`：10,000 サンプル・100 ステップ（`--seed=0x40`）で反例なし（「Trace length statistics」は max=101・min=101。手元で約 13〜17 秒）。CI は seed を固定しないので、seed を固定しない 50,000 サンプル × 2 回（seed 0x519f5eeff066b8ee・0x2294bba1482b5b10）も流し、反例なし（各約 15 秒）。`noMixedSnapshot` と goal.json の落ち着きを直した後も、seed を固定しない 50,000 サンプル × 2 回（seed 0xa39379bbbd657243・0x63b1d26510cd4565）で反例なし。
- `--witnesses` に 31 の到達条件を渡すと、すべて 1% を超えて到達しました（いちばん薄いのは `witnessCappedWait` 2.63%、次が `witnessTaskUpgrade` 3.58%、`witnessContentSkip` 28.54%）。

### 変異

リポジトリの根から流します（上の `cd specs/quint/poller-tiers` の後なら、先に `cd ../../..` で戻ります）。

```sh
specs/quint/poller-tiers/mutants.sh           # 下の表の 19 組と原本の safety
specs/quint/poller-tiers/mutants.sh --matrix  # 変異 20 × 不変条件 10 の 200 回。表に無い違反が出ても失敗する
```

既定は `--max-steps=100 --max-samples=10000 --seed=0x40`（`STEPS`・`SAMPLES`・`SEED` で変えられます）。

`--matrix` の結果（2026-11-29、200 回、手元で約 43 分、終了コード 0）：違反した組は次の表と過不足なく一致し、表に無い違反はありませんでした。10 の不変条件は、どれも少なくとも 1 つの変異で違反し、`staleDropsTaskChange` を除く 19 の変異は、どれもちょうど 1 つの不変条件に違反します。`staleDropsTaskChange` はどれにも違反しません（書き込みで捨てた周期の後は、決め方の 5 で全部読みになるため）。原本の `safety` は違反なし。手元で約 29 分（ほかの負荷のある機械）、終了コード 0。

| モジュール | 違反する不変条件 |
| --- | --- |
| `oneTier` | `goalsNotOverRead` |
| `noSlowDeadline` | `outsideBounded` |
| `noWriteForce` | `writeReflected` |
| `statusSkip` | `notificationsCurrent` |
| `recordOnFailure` | `notificationsCurrent` |
| `noBackoff` | `backoffRespected` |
| `uncappedBackoff` | `neverLaterThanToday` |
| `noStartCap` | `neverLaterThanToday` |
| `wakeCutsBackoff` | `backoffRespected` |
| `noUpgrade` | `noMixedSnapshot` |
| `noGoalsKey` | `goalsFresh` |
| `noSettle` | `tasksFresh` |
| `noContentCompare` | `tasksNotOverRead` |
| `recordAtEnd` | `tasksFresh` |
| `skipInFull` | `outsideBounded` |
| `upgradeResetsDeadline` | `outsideBounded` |
| `stallDropsTaskChange` | `noMixedSnapshot` |
| `staleDropsTaskChange` | （なし。書き込みで捨てた周期の後は、決め方の 5 で全部読みになる） |
| `noGoalsSettle` | `goalsFresh` |
| `goalsReupgrade` | `goalsNotOverRead` |
| `idleWhileBusy` | `neverLaterThanToday` |

`pollerTiers_test.qnt` の 36 件のうち 19 件は、変異が違反に至る筋書き、1 件は `staleDropsTaskChange` が書き込みの規則で守られる筋書きです（`m` の別名を使うもの）。

### 4 つの確かめ

- (a) 不変条件が恒真でない：上の「変異」。world と view を比べる 6 つは判断の式と別の変数で書きました。f8b67b7 の版は 6 つのうち 5 つが式の形から必ず成り立ったので作り直し、410592b の版の `noMixedSnapshot` も判断と同じ印を見ていたので、ゴールに属すタスクの版の比べに直しました（設計の Quint の節）。
- (b) 各 action が少なくとも 1 回起きる：上の witness。
- (c) 状態・action と本番のコードの対応：設計の「読みを減らす PR」の Quint の対応表。
- (d) 検査の大きさと、それで見られないもの：上の「モデルの範囲と前提」と、設計の同じ節の一覧。「反例が見つからなかった」のは上の大きさでサンプルした跡の中だけで、「成り立つ」とは言えません。

## 仕様を直すとき

周期の種類の決め方、鍵で省く・上げる規則、通知の差分読み、詰まりの後の待ちのどれかを変えるときは、先にこの仕様を直して `quint test` と `quint run` と `mutants.sh --matrix` を流し、そのあとでコードを変えます。
