# run 詳細の取得の期限と、stdio の画面読み取りの切り離し（[issue #59](https://github.com/j5ik2o/takt-dash/issues/59) と [issue #180](https://github.com/j5ik2o/takt-dash/issues/180)）

run 詳細の取得（GetRunDetail）が、backend の総上限と Web の gRPC の deadline の順にそろい、stdio の画面読み取りレーンの起動・初期化・道具の呼び出しが要求の打ち切りで止まらないことを、Quint の仕様で確かめた記録です。設計は `docs/design/issue-59-180.md` にあります。

仕様とコードは `backend/src/grpc/run_detail_deadline_mbt_tests.rs`（`quint-connect`、`fixed`・`seed = "0x59"`・100 トレース × 60 ステップ＋`CHECK_WAITER` 補完テスト）で機械的に接続しています（設計：`docs/design/quint-connect-run-detail-deadline.md`）。あわせて `backend/tests/run_detail_test.rs` の統合テストと、`backend/src/grpc/` の性質のテスト（tokio の時間を止めて確かめる）が細部を確かめます。

## ファイル

| ファイル | 内容 |
| --- | --- |
| `runDetailDeadline.qnt` | 状態機械、不変条件、到達の確認 |
| `runDetailDeadline_test.qnt` | issue の筋書きを修正前・途中の版・修正案でたどるテスト（12 件） |
| `mutants.sh` | 不変条件が恒真でないことと、到達条件・各 action の到達を流し直す道具。CI には載せず、仕様を直したときに手元で流す |

`runDetailDeadline.qnt` は遷移を 4 つの定数で切り替えます。

| モジュール | `WEB_DEADLINE` | `BUDGET` | `DETACH` | `CHECK_WAITER` | 表すもの |
| --- | --- | --- | --- | --- | --- |
| `current` | 30 | 0（なし） | `none` | － | 修正前。Web の deadline は 30 秒で、backend の総上限は無い。読み取りは要求の future の中にあり、打ち切りで捨てられる |
| `budgetOnly` | 50 | 45 | `none` | － | 期限だけを直した版 |
| `detachInitOnly` | 50 | 45 | `init` | － | 期限を直し、起動と初期化だけを要求から切り離した版 |
| `detachOnly` | 30 | 0 | `call` | true | 読み取り全体を切り離したが、期限を直さない版 |
| `runToEnd` | 50 | 45 | `op` | true | 読み取り全体を切り離し、要求が諦めた後も残りの呼び出しを最後まで流す版（PR の最初の版。Devin Review の指摘） |
| `withoutWaiterCheck` | 50 | 45 | `op` | false | 読み取り全体を切り離したが、鍵を待つ間に要求を確かめない版（設計の最初の版。設計レビューの指摘 1） |
| `fixed` | 50 | 45 | `call` | true | 修正案。要求が諦めたら、進行中の段（初期化か 1 回の呼び出し）だけを終えて止める。Web 50 秒、backend の総上限 45 秒、読み取り全体（鍵の取得、起動と初期化、道具の呼び出し）を要求から切り離す |

## 仕様とコードの対応

| 仕様の要素 | コード |
| --- | --- |
| `WEB_DEADLINE` | `frontend/web/src/grpc/client.ts` の `RUN_DETAIL_DEADLINE_MS`（修正案で 50 秒）。修正前は `DEFAULT_UNARY_DEADLINE_MS`（30 秒）。tonic のサーバーは `grpc-timeout` で要求の future を捨てる |
| `BUDGET` | `backend/src/grpc/mod.rs` の `RUN_DETAIL_BUDGET`（45 秒）。`get_run_detail` の本体を `tokio::time::timeout` で包む |
| `INIT_TIMEOUT` | `backend/src/mcp/client.rs` の `INITIALIZE_TIMEOUT`（60 秒） |
| `CALL_TIMEOUT` | `backend/src/mcp/tools/mod.rs` の `client_config` の `request_timeout`（15 秒）。HTTP は `backend/src/grpc/mod.rs` の `READ_TIMEOUT`。HTTP は #576 から `READ_TIMEOUT` が呼び出しの全体（確立の待ち・往復・送り直し）の上限（`backend/src/mcp/http.rs` の `tools_call` の `deadline`）。#576 より前は 1 往復で 2 倍まで延びた |
| `CALLS` | 回り道（`ReadSource::read_remote_run_detail`）の呼び出しの回数。`takt_get_run` の本体、view instructions、view task の 3 回。stepLogs のページはモデルに入れない |
| `op` と `OpInit`・`OpCalling` | `ReadSource::Stdio` の読み取り。鍵（`ClientHandle` の `lock`）を持ち、`call_tool` の中の `ensure_started` → `spawn`（起動と initialize）と、`request`（道具の往復）を進める |
| `DETACH = "none"` の打ち切り | 修正前。要求の future を捨てると、`spawn` の中の子プロセスは `kill_on_drop` で止まり、`request` で外していた子プロセスも捨てられる（`client.rs` の `request` の説明） |
| `DETACH = "call"` と `opOrphan` | 修正案。`resolve.rs` の `ReadSource::Stdio` の各読み取りを、`detached_read.rs` の `detached` が `tokio::spawn` したタスクで行い、要求は結果を待つだけにする。要求が終わると、`AwaitedCaller` が新しい呼び出しを断る（初期化は先に済ませる）。進行中の初期化と呼び出しは最後まで進む |
| `orphanCalls` | 要求に諦められた op が新しく始めた呼び出しの数。`DETACH = "op"` で増える |
| `reqQueued` | 切り離した読み取りが鍵を持っている間に来た要求は、`lock_owned().await` で鍵を待つ |
| `waitingTasks` と `CHECK_WAITER` | 鍵を待つタスクの数。修正案のタスクは、`tokio::select!` で鍵の取得と `oneshot` の送り手の `closed()` を待ち、要求が諦めたら鍵を取らずに終える。鍵の待ちは先着順（tokio の `Mutex` は公平） |
| `abandonedDequeue` と `abandonedOps` | 要求を確かめない版で、諦められたタスクが鍵を取って読み取りを流すこと |
| `budgetExpires` の `BackendDeadline` | `Status::deadline_exceeded`。Web は `BackendUnavailableError("no-response")` にして「backend が応答しません。読み取りが遅れている可能性があります。」と前に読めた内容を出す |
| `webDeadlineExpires` の `WebDeadline` | Web 側の deadline の超過（同じ表示）。修正案では起きない |

時間は 1 単位を 1 秒とします。成功する初期化は 60 秒未満、成功する呼び出しは 15 秒未満で終わります。

## モデルの範囲

- 画面は 1 つで、要求は前の要求が終わってから出します（画面の自動更新と再読み込み）。要求は最大 3 件です。
- 読み取りレーンは 1 本、子プロセスは 1 つです。
- 初期化と呼び出しの失敗（期限切れ、輸送エラー、道具のエラー）は入れていません。失敗の扱い（子プロセスを捨てる、バックオフ）は変えないためです。
- 停止は入れていません。切り離した読み取りが鍵を持っている間の停止は、[issue #364](https://github.com/j5ik2o/takt-dash/issues/364) の仕様（`specs/quint/backend-shutdown-deadline/`）で、鍵の埋まった stdio のクライアント（`busy`）として扱われています。閉じる段は上限（15 秒）で見捨て、ランタイムを捨てると、タスクの中の子プロセスは `kill_on_drop` で止まります。停止の全体の上限（18 秒）は変わりません。
- HTTP の接続先は入れていません。セッションの確立はすでに別のタスクで走り（`http.rs` の `ensure_session`）、要求を打ち切ってもセッションを捨てないためです。

## 条件

不変条件（安全性）

- `backendAnswersFirst`：backend が Web の deadline より先に答える（Web の deadline で打ち切られる要求は無い）。
- `readyReadsWithinCallTimeoutsSucceed`：子プロセスが使え、レーンも空いていた要求は、どの呼び出しも 1 回の期限内に終わる限り成功する（issue #59）。
- `noKillByCancel`：要求の打ち切りで子プロセスを捨てない（issue #180）。
- `spawnsOnce`：初期化が失敗しないモデルなので、子プロセスの起動は 1 回だけ。
- `requestsAreBounded`：要求は、backend の総上限（無ければ Web の deadline）を超えて待たない。
- `waitingTasksBoundedByWaiters`：鍵を待つタスクの数は、待っている要求の数を超えない。
- `noReadsForAbandonedWaits`：要求に諦められた後で、鍵の待ちから読み取りを始めるタスクは無い。
- `noCallsAfterAbandon`：要求に諦められた op は、新しい道具の呼び出しを始めない。
- `safety`：上の 8 つ。

到達の確認（`quint run` で違反として見つかれば、その筋書きに到達できる）

- `recoveryAfterInitTimeoutUnreachable`：初期化の途中で総上限で返った要求のあとで、別の要求が子プロセスを起動し直さずに成功する。
- `slowSuccessUnreachable`：30 秒を超えて成功する取得。

## 検査の結果（quint 0.32.0）

```sh
cd specs/quint/run-detail-deadline
quint typecheck runDetailDeadline.qnt
quint typecheck runDetailDeadline_test.qnt
quint test runDetailDeadline_test.qnt --main=runDetailDeadline_test
for m in current budgetOnly detachInitOnly detachOnly runToEnd withoutWaiterCheck fixed; do
  for inv in backendAnswersFirst readyReadsWithinCallTimeoutsSucceed noKillByCancel spawnsOnce requestsAreBounded \
      waitingTasksBoundedByWaiters noReadsForAbandonedWaits noCallsAfterAbandon; do
    quint run runDetailDeadline.qnt --main=$m --invariant=$inv --max-samples=20000 --max-steps=40
  done
done
quint run runDetailDeadline.qnt --main=fixed --invariant=safety --max-samples=100000 --max-steps=60
quint run runDetailDeadline.qnt --main=fixed --invariant=recoveryAfterInitTimeoutUnreachable --max-samples=5000 --max-steps=40
quint run runDetailDeadline.qnt --main=fixed --invariant=slowSuccessUnreachable --max-samples=5000 --max-steps=40
```

- `typecheck`：2 ファイルともエラーなし。
- `quint test`：12 件すべて成功。
- 不変条件ごとの `quint run`：

| モジュール | backendAnswersFirst | readyReads… | noKillByCancel | spawnsOnce | requestsAreBounded | waitingTasksBounded… | noReadsForAbandoned… | noCallsAfterAbandon |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `current` | 違反 | 違反 | 違反 | 違反 | 成立 | 成立 | 成立 | 成立 |
| `budgetOnly` | 成立 | 成立 | 違反 | 違反 | 成立 | 成立 | 成立 | 成立 |
| `detachInitOnly` | 成立 | 成立 | 違反 | 違反 | 成立 | 成立 | 成立 | 成立 |
| `detachOnly` | 違反 | 違反 | 成立 | 成立 | 成立 | 成立 | 成立 | 成立 |
| `runToEnd` | 成立 | 成立 | 成立 | 成立 | 成立 | 成立 | 成立 | 違反 |
| `withoutWaiterCheck` | 成立 | 成立 | 成立 | 成立 | 成立 | 違反 | 違反 | 違反 |
| `fixed` | 成立 | 成立 | 成立 | 成立 | 成立 | 成立 | 成立 | 成立 |

- `fixed` の `safety`（10 万件、60 手）：違反なし。
- `fixed` の到達の確認 2 つ：どちらも違反として見つかる（到達できる）。

### 変異検査と action 到達（`mutants.sh`）

```sh
specs/quint/run-detail-deadline/mutants.sh
```

原本（`fixed`）の `safety` が 10 万件・60 手（`seed=0x59`）で違反なし、`runDetailDeadline_test` の 12 件がすべて通り、`current` が `backendAnswersFirst` に違反することを対照として確かめたうえで、以下を検証します。

#### 壊した版（1 行変異 10 件）

`runDetailDeadline.qnt` の 1 行だけを置き換えた最小変異を `fixed`（2 万件・60 手・`seed=0x59`）で流し、`safety` を構成する 8 つの不変条件すべてで狙った `[violation]` が出ることを確かめます。

| ID | 壊した内容 | 狙った不変条件 | 再現の seed |
| --- | --- | --- | --- |
| M01 | `fixed` の `BUDGET` を `WEB_DEADLINE` より大きい 55 にする | `backendAnswersFirst` | `0x59` |
| M02 | `fixed` の `BUDGET` を `CALLS * CALL_TIMEOUT` 未満の 30 に縮める | `readyReadsWithinCallTimeoutsSucceed` | `0xb99` |
| M03 | `endRequest` で切り離し分岐を外し打ち切りで子プロセスを捨てる | `noKillByCancel` | `0x59` |
| M04 | `endRequest` で初期化だけを切り離し呼び出し中の打ち切りで子プロセスを捨てる | `noKillByCancel` | `0x329` |
| M05 | `initDone` で初期化完了後に `procReady` を `true` にしない | `spawnsOnce` | `0x59` |
| M06 | `advance` で `BUDGET` の期限を次の出来事時刻に含めない | `requestsAreBounded` | `0x329` |
| M07 | `startRequest` で鍵待ちの `waitingTasks` を二重計上する | `waitingTasksBoundedByWaiters` | `0x329` |
| M08 | `fixed` で `BUDGET = 15`・`CHECK_WAITER = false` にする（鍵待ち要求が期限切れ後に読み取りを始める） | `noReadsForAbandonedWaits` | `0x59` |
| M09 | `initDone` で孤立した初期化のあとに `DETACH == "call"` で止めず呼び出しを始める | `noCallsAfterAbandon` | `0x59` |
| M10 | `callDone` で孤立した呼び出しのあとに `DETACH == "call"` で止めず次の呼び出しを始める | `noCallsAfterAbandon` | `0x8c9` |

`fixed`（`DETACH = "call"`・`BUDGET = 45`）では切り離された op の残り時間は最大 `INIT_TIMEOUT - BUDGET = 15` 秒（`< BUDGET`）のため、鍵待ちの要求が待機中に期限切れになることは起きません。M08 では `BUDGET = 15` と組み合わせて `CHECK_WAITER = false` のときの違反を確認しています。

#### 到達条件（`--witnesses`）

原本の `fixed`（10 万件・60 手・`seed=0x59`）で 2 つの到達条件がどちらも 1 本以上の跡で起きます。

| 条件 | 到達した trace |
| --- | --- |
| `not(recoveryAfterInitTimeoutUnreachable)` | 24773 / 100000（24.77%） |
| `not(slowSuccessUnreachable)` | 49512 / 100000（49.51%） |

#### action 到達（`--mbt --out-itf`）

1000 本・60 手（`seed=0x59`）の跡で、`step` の 9 つの action すべてが有効なモジュールで 1 回以上起き、無効なモジュールでは 0 回であることを確かめます。

| モジュール | `startRequest` | `dequeue` | `abandonedDequeue` | `initDone` | `callDone` | `budgetExpires` | `webDeadlineExpires` | `advance` | `stutter` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `fixed` | 3000 | 465 | 0 | 1000 | 7927 | 622 | 0 | 9516 | 37470 |
| `withoutWaiterCheck` | 3000 | 711 | 8 | 1000 | 9000 | 808 | 0 | 10763 | 34710 |
| `current` | 3000 | 0 | 0 | 1336 | 2985 | 0 | 2365 | 6626 | 43688 |

### 検査規模と限界

- `quint run` は乱数シミュレーションであり、全状態空間の網羅検査（モデル検査）ではありません。原本の `fixed` は 10 万サンプル・最大 60 手（`seed=0x59`）、変異体は各 2 万サンプル・最大 60 手、action 到達は各 1000 トレース・最大 60 手で検査しています。
- モデルの規模は画面 1 つ・順次要求最大 3 件（`MAX_REQUESTS = 3`）・読み取りレーン 1 本・子プロセス 1 つ・呼び出し 3 回（`CALLS = 3`）に限定しています。
- 初期化や呼び出しの失敗（期限切れ・輸送エラー・道具エラー）、`stepLogs` のページ読み取り、複数画面からの同時要求、プロセス停止、HTTP 接続先は対象外です（上の「モデルの範囲」を参照）。
- 仕様と実装コードは機械的には結合していないため、定数や `ReadSource::Stdio` の切り離し実装を変えた際は本仕様と `mutants.sh` を合わせて更新・再実行する必要があります。

## 更新するタイミング

- `RUN_DETAIL_BUDGET`、`RUN_DETAIL_DEADLINE_MS`、`INITIALIZE_TIMEOUT`、読み取りの 1 回の期限、回り道の呼び出しの回数、`ReadSource::Stdio` の読み取りの実行のしかたを変えるときは、先にこの仕様を直して検査し直します。
