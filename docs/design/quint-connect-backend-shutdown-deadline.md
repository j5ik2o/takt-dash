# 設計：`quint-connect` 低優先モデル接続 — `backend-shutdown-deadline`

`specs/quint/` 配下の全 16 仕様と既存 MBT ドライバを照合したうえで、quint-connect 本格展開の残りである低優先 3 モデルのうち **`backend-shutdown-deadline`**（`specs/quint/backend-shutdown-deadline/shutdownDeadline.qnt`）を対象に、実時間タイムアウトを抽象化する seam を設計し、`backend/src/` の停止経路（`poller_stop.rs`・`mcp/registry.rs`・`mcp/http.rs`・`main.rs`）へ `quint-connect` で機械接続するための上流設計書である。

基準コミット：`9c4c270`（`origin/main`）

---

## 1. 一次資料照合とタスク指定の写像訂正

### 1.1 仕様の構造（一次資料）

- `shutdownDeadline.qnt`：停止の合図（`signal`）から、takt-mcp への接続（HTTP セッション 3 件・stdio 子プロセス 2 件）を閉じ終えてプロセスが終わるまでの状態機械。モジュールは定数 `PARALLEL` / `DEADLINE` / `CANCEL_CYCLE` / `CYCLE_GRACE` / `ABORT_CYCLE_TASKS` で切り替え、`fixed`（`PARALLEL=true, DEADLINE=true, CANCEL_CYCLE=true, CYCLE_GRACE=2, ABORT_CYCLE_TASKS=true`）が修正案（L324-L326）。
- action は全 7 個：`signal`・`cycleEnds`・`cancelCycle`・`complete(i)`・`operationEnds(i)`・`tick`・`finishStop`（`init` と、`step` が `nondet i = ITEMS.oneOf()` で `complete` / `operationEnds` の引数 `i` を選ぶ）。
- 不変条件は 6 個（`stopBeforeExitTimeout`・`closesWithinDeadline`・`respondingSessionsClosed`・`idleChildrenKilled`・`abandonOnlyAtDeadline`・`shortCyclesComplete`）、進行条件（`--witnesses`）は 8 個。
- `mutants.sh`（README 記載どおり）が、原本 `fixed` の `safety` 非違反・8 到達条件・筋書き 11 件・修正前/途中の 6 モジュールの違反・11 変異の `[violation]`・**`--mbt` による全 7 action 到達**をすべて確認済み。実測の action 到達（`seed=0x364`, 1000 本・60 手）：`signal=1000`、`cycleEnds=60`、`cancelCycle=916`、`complete=3401`、`operationEnds=936`、`tick=11175`、`finishStop=953`。

### 1.2 本番コードの対応（一次資料：仕様 README「仕様とコードの対応」表）

仕様 README（`specs/quint/backend-shutdown-deadline/README.md` L31-L48）に、仕様の要素と本番コードの対応がすでに列挙されている。要点のみ以下に再掲する（詳細は README が正本）。

| 仕様の要素 | 本番コード |
| --- | --- |
| `signal` | SIGTERM・SIGINT（`main.rs` L115-L123）→ 停止の watch（`stop_tx.send(true)`） |
| `Draining` と `cycleLength` | `poller_stop.rs` の `run_until_stopped` / `cycle_until_grace`（L131-L202）が、合図の前に始めた `read_cycle_once` を待つこと |
| `CANCEL_CYCLE` と `CYCLE_GRACE` | `poller_stop.rs` の `cycle_until_grace`（L189-L202）が `select!` で合図を待ち、`timeout(CYCLE_GRACE, cycle)` で打ち切る |
| `ABORT_CYCLE_TASKS` と `cycleHeld` | `poller_stop.rs` の `ReadTask`（L41-L62）が、周期の future を捨てたらタスクも `abort` して鍵を放す |
| `HTTP_ITEMS` | レジストリの常駐サーバーごとの `HttpSession`（`registry.rs` の `http_sessions`）と、定期読み取りのプロジェクトごとの `HttpReadHandle`（`poller.rs` の `reads`） |
| `CLOSE_BOUND` | `http.rs` の `SESSION_CLOSE_BOUND`（L56-L57）＝ `CLOSE_WAIT_FOR_ESTABLISH`（5 秒）＋ `CLOSE_TIMEOUT`（5 秒） |
| `STDIO_ITEMS` と `busy` | レジストリの stdio クライアント（`McpClient`）。閉じる前に `client.lock().await` で鍵を取る（`registry.rs` L500） |
| `OP_BOUND` | 道具の呼び出しの上限（`request_timeout` と道具ごとの上限。値は設定による。モデルでは 30 秒） |
| `SHUTDOWN_DEADLINE` | `registry.rs` の `SHUTDOWN_DEADLINE`（15 秒）。`shutdown_within`（L488-L518）が `JoinSet` の全部の終わりを待つ上限 |
| `STOP_DEADLINE` | `main.rs` が停止の合図から gRPC サーバーと定期読み取りの終わりを待つ上限（`poller_stop.rs` の `STOP_DEADLINE`、18 秒） |
| `EXIT_TIMEOUT` | launchd の `ExitTimeOut` の既定（20 秒）。`poller_stop.rs` の `LAUNCHD_EXIT_TIMEOUT` |
| （モデルの外） | `main.rs` が `STOP_DEADLINE` のあと `runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT)`（1 秒）で捨てる |
| `Abandoned` | 打ち切りで閉じる処理の future を捨てる（`registry.rs` L509-L517）。stdio 子プロセスは `kill_on_drop`、HTTP セッションは再起動まで残る |

### 1.3 既存の性質テスト（一次資料）

- `registry.rs` L881-L959：`shutdown_within` が「鍵を持たれたものが 1 つでもあれば、止めた時計でちょうど `deadline` で返り、無ければ時計を進めずに返る。返ったあとレジストリは空で、閉じる処理は鍵を持ち続けない」ことを `start_paused(true)` の単一スレッドランタイム＋`ClientHandle` の `AsyncMutex` を握る方式で proptest 検証済み。
- `poller_stop.rs` L237-L298：`run_until_stop_deadline` を止めた時計で proptest 検証済み。
- `backend/tests/http_read_test.rs`・`poller_rebuild_tests.rs`：実 HTTP 経路・周期の打ち切りの性質テスト（README L7）。

### 1.4 タスク指定の写像訂正（重要）

本タスクの指示には「`shutdownDeadline.qnt` ↔ `backend/src/termination.rs`」とあるが、一次資料を照合した結果、**`termination.rs` は本仕様の対象ではない**。`termination.rs` は manager レーンの子プロセスへ `takt_finish_goal` を 1 回投函する `request_finish_goal` だけを持ち（21 行）、停止の上限や接続の後始末とは無関係である。仕様 README の対応表（L31-L48）と実装の実体は、**`poller_stop.rs`（周期の打ち切り・`STOP_DEADLINE`）・`mcp/registry.rs`（`shutdown_within`・`SHUTDOWN_DEADLINE`）・`mcp/http.rs`（`SESSION_CLOSE_BOUND`・`HttpSession::close`）・`main.rs`（信号と停止の全体）** の 4 モジュールに渡る。本設計はこの 4 モジュールを接続対象とし、`termination.rs` は対象に含めない。

---

## 2. 選定理由（境界の独立性・決定性）

1. **launchd の 20 秒 SIGKILL 超過という実被害（issue #364）を仕様ごと実コードで照合できる**：`stopBeforeExitTimeout`・`closesWithinDeadline`・`respondingSessionsClosed`・`idleChildrenKilled`・`abandonOnlyAtDeadline`・`shortCyclesComplete` の 6 不変条件はすべて過去の実不具合（順次閉じ・上限なし・周期待ち・読み取りタスク未中断）に直結し、回帰防止の価値が高い。
2. **「実時間タイムアウト」と「応答する／しない接続」が、すでに境界として分離できる**：
   - 時計は本番コードが既に `tokio::time::Instant` に依存しており、`start_paused(true)` の仮想時計で全 `tick` を決定的に進められる（`registry.rs` L894-L898 と `poller_stop.rs` L258-L262 の既存 proptest が先例）。
   - stdio の「busy」は `ClientHandle = Arc<AsyncMutex<McpClient>>` の鍵を握るだけでモデル化でき、`McpClient` は子プロセスを起動しないまま作れる（`process: None`）。実 OS 子プロセスは不要。
   - HTTP の「responsive／unresponsive」はインプロセスの fake HTTP サーバー（`registry_mbt_tests.rs`・`pending_check_mbt_tests.rs` の既存パターン）で制御できる。
3. **低優先 3 モデルのうち「周期（cycle）」の seam だけが残る**：`mcp-child-process`（実 OS 子プロセス＋`std::time::Instant` 時計 seam）や `mcp-http-session`（`tools_call` の内部ステップ分割）と違い、本モデルの残る難所は「周期を決定的に打ち切る seam」1 点に絞られる。周期 seam を設計すれば、あとの接続・上限は既存の性質テストの手法をそのまま流用できる。

---

## 3. 実時間タイムアウトを抽象化する seam の設計

### 3.1 停止経路の 3 層の deadline と「item」の対応

`shutdownDeadline.qnt` の状態機械は、次の 3 層の上限と、閉じる対象（`Item`）の有限集合として整理できる。seam はこの 3 層と item を、仮想時計上で決定的に制御する境界である。

```
                 signal (SIGTERM/SIGINT)
                      │  phase: Running
                      ▼
   ┌─ Draining（周期の途中なら周期を待つ）──────────────┐
   │  cycleElapsed < CYCLE_GRACE(=2)                   │  ← 層1: cycle_until_grace
   │    cycleEnds   : cycleElapsed == cycleLength      │
   │    cancelCycle : cycleElapsed == CYCLE_GRACE      │
   └──────────────────────────┬───────────────────────┘
                              ▼  phase: Stopping（startClosing = 全 item 同時に Closing）
   ┌─ 閉じる段（clock を 1 秒刻みで進める）──────────────┐
   │  complete(i)     : 応答する HTTP の DELETE / 空いた stdio の kill
   │  operationEnds(i): busy な stdio の鍵が空く（道具の呼び出し終了）
   │  tick            : clock+1。elapsed+1>=CLOSE_BOUND で HTTP は GaveUp、
   │                    elapsed+1>=OP_BOUND で busy な stdio の鍵が放たれる
   │  overDeadline    : clock>=SHUTDOWN_DEADLINE で残りを Abandoned にして Exited
   └──────────────────────────┬───────────────────────┘  ← 層2: shutdown_within(SHUTDOWN_DEADLINE)
                              ▼  finishStop: 全 item finished → Exited
   （層3: main.rs の run_until_stop_deadline(STOP_DEADLINE) が全体を打ち切る）
```

### 3.2 時計 seam（仮想時計）

- `tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build()` を使い、`tick` action を `tokio::time::advance(Duration::from_secs(1))` に写像する。本番コードの時間参照はすべて `tokio::time::Instant`・`tokio::time::sleep`・`tokio::time::timeout`・`tokio::time::timeout_at` なので、実時間待ち 0 ms で決定的に進む（`registry.rs` L894-L898・`poller_stop.rs` L258-L262 の既存テストが同一手法）。
- 仕様の「時間は 1 単位を 1 秒」は、`sinceSignal`（合図からの tick 数）と `clock`（Stopping に入ってからの tick 数）にそのまま対応する。ドライバは `advance(1s)` の呼び出し回数と phase 遷移を数えて投影する。

### 3.3 接続（item）seam

| item 種別 | 本番コード | seam（テストで決定的に制御する方法） | 本番改変の要否 |
| --- | --- | --- | --- |
| HTTP セッション（`HTTP_ITEMS` = 0..=2） | `HttpSession`（`registry.rs` の `http_sessions`）＋ `HttpReadHandle`（`poller.rs` の `reads`） | インプロセス fake HTTP サーバー（`TcpListener` on `127.0.0.1:0`）へ向ける。`responsive=true` は DELETE に即応（`2xx`/`404`）、`responsive=false` は TCP 接続は受けて応答を返さない。`HttpSession::close()`（`http.rs` L139-L144）の `CLOSE_WAIT_FOR_ESTABLISH`＋`CLOSE_TIMEOUT` が仮想時計上で発火する | **「確立の途中」を再現する test 専用 hook のみ必要（下記 3.3.1）** |
| stdio 子プロセス（`STDIO_ITEMS` = 3..=4） | `McpClient`（`registry.rs` の `clients`、`ClientHandle = Arc<AsyncMutex<McpClient>>`） | `McpClient` を子プロセス未起動（`process: None`）で作り、`shutdown()`（`client.rs` L376-L380）は no-op で即返る。「`busy=true`」は `ClientHandle` の `AsyncMutex` をドライバが `lock_owned().await` で握っておく（`registry.rs` L920-L930 の既存 proptest と同一） | **不要** |

#### 3.3.1 本番コードに必要な最小 seam：HTTP「確立の途中」の再現

仕様の `CLOSE_BOUND = 10`（`shutdownDeadline.qnt` L39）は `SESSION_CLOSE_BOUND`（`http.rs` L56-L57）＝「確立の待ち 5 秒 ＋ DELETE 5 秒」に対応する。しかし `HttpSession::close()` は、**確立が進行中でない限り** `timeout(CLOSE_WAIT_FOR_ESTABLISH, establishing.lock())` を即座に抜けて DELETE だけを待つため、確立済みセッションの実クローズは `CLOSE_TIMEOUT`（5 秒）で返り、`CLOSE_BOUND`（10 秒）に届かない。

- **モデルとのずれ**：`shutdownDeadline.qnt` の `tickItem`（L111-L116）は、応答しない HTTP を `elapsed + 1 >= CLOSE_BOUND`（＝ 10 単位）で初めて `GaveUp` にする。実コードが 5 秒で返ると、`tick` の刻み（1 秒）に対してドライバが観測する「その item の close が終わる時刻」が 10 単位ではなく 5 単位になり、`elapsed` の投影がずれる。
- **seam の方針**：`SessionInner.establishing: AsyncMutex<()>`（`http.rs` L79）をテストから握れる最小の hook を追加し、`responsive=false` の item では**確立の途中**を再現する。これにより `close()` は「確立の待ち 5 秒 → DELETE の 5 秒」の計 `CLOSE_BOUND = 10` 秒で返り、モデルの `tickItem` と厳密に一致する。hook は `#[cfg(test)]`（または `#[cfg(all(test, feature = "quint-mbt"))]`）に閉じ、本番の可視性・挙動を変えない。
- **代替（hook を避ける場合）**：`responsive=false` の item を「確立の途中」にせず、実クローズ 5 秒をモデルの `CLOSE_BOUND = 10` に読み替える補正をドライバ側に置く方法もあるが、`elapsed`・`GaveUp` の境界が仕様と 1 対 1 で対応しなくなるため、本設計では確立 hook を採る（`.qnt` は変更しない）。

### 3.4 周期（cycle）seam

`signal` が周期の途中に届いたときの `Draining`（`cycleLength > 0`）と、周期の読み取りタスクが鍵を持つ相手（`cycleHeld`）を決定的に再現する seam。

- 本番の `run_until_stopped`（`poller_stop.rs` L131-L185）と `cycle_until_grace`（L189-L202）は `&mut Poller` を取り、`poller.read_cycle_once()`（`poller_cycle.rs` L30）を駆動する。`read_cycle_once` は設定の再読込・SQLite・子プロセス起動を伴い、そのまま MBT で駆動するのは重く非決定的。
- **seam の方針**：`cycle_until_grace` の「周期」を、`&mut Poller` の具体型から**注入可能な future とその中断ハンドル**へ切り出す。すなわち `cycle_until_grace`（および `run_until_stopped` の周期実行部）を、`Future`（周期本体）＋「周期が spawn した読み取りタスクの集合（`cycleHeld` に対応）を abort する」操作、の組へ一般化する。本番は従来どおり `poller.read_cycle_once()` と `ReadTask` を渡し、MBT ドライバは
  - `cycleLength`（残りの長さ）と `cycleHeld`（どの item の鍵を持つか）を `init` の nondet pick から設定し、
  - 周期 future を「ドライバが指示するまで完了しない」（＝ `cycleEnds` をドライバが発火）または「`CYCLE_GRACE` 経過まで完了しない」（＝ `cancelCycle` が発火）ように制御する。
- この一般化は `poller_stop.rs` のローカルな関数シグネチャ変更に留まり、本番の挙動は不変（既存の `poller_rebuild_tests.rs`・`stop_deadline_tests` が回帰を担保）。具体的な型（trait かジェネリクスか）は実装 PR で確定するが、設計上は「周期を future ＋中断ハンドルとして注入する」ことを seam の契約とする。

### 3.5 seam の置き場所と本番改変のまとめ

| seam | 置き場所 | 本番改変 |
| --- | --- | --- |
| 仮想時計 | ドライバ内（`start_paused(true)`） | 不要 |
| stdio の busy | ドライバ内（`AsyncMutex` を握る） | 不要 |
| HTTP の responsive／確立の途中 | ドライバ内（fake サーバー）＋ `http.rs` の `establishing` を握る `#[cfg(test)]` hook | **`http.rs` に test 専用 hook 1 箇所** |
| 周期（cycle） | `poller_stop.rs` の `cycle_until_grace`／`run_until_stopped` を future ＋中断ハンドル注入へ一般化 | **`poller_stop.rs` の関数シグネチャ（本番挙動不変）** |

MBT テスト本体は `backend/src/poller_stop.rs` 末尾の既存パターン（L300-L302）に倣い、`#[cfg(all(test, feature = "quint-mbt"))] #[path = "shutdown_deadline_mbt_tests.rs"] mod mbt_tests;` として配置する（`registry.rs` の `shutdown_within`・`McpClient`・`HttpSession` は `pub`／`pub(crate)` でモジュール外から到達可能なため、`poller_stop.rs` の子モジュールからも利用できる）。

---

## 4. ドライバ契約（Quint action ↔ 実コードの写像、state 投影）

対象モジュール：`fixed`（`PARALLEL=true, DEADLINE=true, CANCEL_CYCLE=true, CYCLE_GRACE=2, ABORT_CYCLE_TASKS=true`）。

### 4.1 Action 写像表（全 7 action ＋ `init`）

| `mbt::actionTaken` | `mbt::nondetPicks` | ドライバが実行する本番処理と検証内容 |
| --- | --- | --- |
| `init` | `responsive`（HTTP の powerset）、`busy`（STDIO の powerset）、`cycle`（0..=30）、`held`（全 item の powerset） | 仮想時計ランタイムを初期化し、環境を設定する。`responsive` に応じて fake HTTP サーバーの応答を決め、`busy` に応じて `ClientHandle` の `AsyncMutex` を握る。`cycle` を `cycleLength`、`held` を周期タスクが鍵を持つ `cycleHeld` として保持する |
| `signal` | — | 停止の watch へ `send(true)`（`main.rs` L122 相当）。`cycleLength > 0` なら `Draining`、`0` なら `Stopping`（`startClosing`＝全 item を `Closing` に）を観測 |
| `cycleEnds` | — | 注入した周期 future をドライバが完了させ（`cycle_until_grace` の `Some(result)` 分岐）、`Draining → Stopping`＋`startClosing` を観測。周期タスクの鍵（`cycleHeld`）が放たれることを検証 |
| `cancelCycle` | — | `cycleElapsed == CYCLE_GRACE` まで仮想時計を進め、周期 future を完了させない（`timeout(CYCLE_GRACE, cycle)` が `None` を返す分岐）。`ReadTask::abort`（`releaseCycleHeld`）により鍵が放たれることを検証 |
| `complete(i)` | `i: int` | 応答する HTTP の `HttpSession::close()` の DELETE 応答、または空いた stdio の `McpClient::shutdown()` の kill を観測。`shutdown_within` の `JoinSet` の当該タスクが完了し、item `i` が `Closed` になることを検証 |
| `operationEnds(i)` | `i: int` | busy だった stdio の `ClientHandle` の `AsyncMutex` をドライバが解放し（道具の呼び出し終了に相当）、`busy = false` に遷移することを観測 |
| `tick` | — | `tokio::time::advance(Duration::from_secs(1))`。応答しない HTTP は `CLOSE_BOUND`（10 単位）で `GaveUp`、busy な stdio は `OP_BOUND`（30 単位）で鍵が放たれる。`overDeadline`（`clock >= SHUTDOWN_DEADLINE` または `sinceSignal >= STOP_DEADLINE`）なら残りを `Abandoned` にして `Exited` を観測 |
| `finishStop` | — | 全 item が `finished`（`Closed`/`GaveUp`/`Abandoned`）になった時点で `shutdown_within` の `JoinSet` が空になり、`Stopping → Exited` を観測 |

### 4.2 State 投影

`ShutdownDeadlineState`（`impl State<ShutdownDeadlineDriver>`）で、仕様の状態変数を実コードの観測値へ投影し、毎ステップ完全一致検証にかける。

| 仕様の状態変数 | 投影ソース |
| --- | --- |
| `phase` | ドライバの観測：`Running` → `Draining`（`signal` 時 `cycleLength > 0`）→ `Stopping`（`cycleEnds`/`cancelCycle` または `signal` 時 `cycleLength == 0`）→ `Exited`（`finishStop` または `overDeadline`） |
| `sinceSignal` | `signal` からの `advance(1s)` 回数（＝ tick 数） |
| `clock` | `Stopping` に入ってからの tick 数 |
| `cycleLength` | `init` の nondet pick `cycle`（環境選択。不変） |
| `cycleElapsed` | `Draining` 中の tick 数（`cancelCycle` の `CYCLE_GRACE` 判定に使う） |
| `cycleCancelled` | `cancelCycle` が発火したか |
| `items`（`status`/`elapsed`/`responsive`/`busy`/`wasBusy`/`cycleHeld`） | item ごとに観測：`status` は実クローズの結果（`Closed`＝DELETE 応答/kill、`GaveUp`＝`CLOSE_TIMEOUT` で打ち切り、`Abandoned`＝`SHUTDOWN_DEADLINE`/`STOP_DEADLINE` 打ち切り、`Closing`＝閉じる処理中、`Waiting`＝未開始）。`responsive`/`busy`/`wasBusy`/`cycleHeld` は `init` の環境選択を保持し、`elapsed` はその item が `Closing` になってからの tick 数 |

### 4.3 除外・ゴースト変数

`shutdownDeadline.qnt` には witness 専用の補助状態変数は存在せず、到達条件（`stoppedWithEverythingClosed` など 8 個）はすべて既存状態変数（`phase`・`items`・`cycleLength`・`cycleCancelled` など）上の述語で定義されている。したがって **除外フィールドは 0 件**とし、全状態変数を完全投影する（`refresh_mbt_tests.rs` の全 11 状態変数を除外なしで完全投影した先例と同一の規律）。

---

## 5. seed 選定と網羅性の実測方針（action 到達）

- **一次資料の既知値**：仕様の `mutants.sh` が `--mbt`（`seed=0x364`, `1000` 本・`60` 手）で全 7 action の到達を確認済みで、実測は `signal=1000`、`cycleEnds=60`、`cancelCycle=916`、`complete=3401`、`operationEnds=936`、`tick=11175`、`finishStop=953` である。
- **seed の一次候補**：`seed = "0x364"`（仕様と同一）。`cycleEnds` が 60 / 1000 本（約 6%）と稀少であるため、**`max_samples = 1000`・`max_steps = 60`** を MBT の実行パラメータの起点とする（`mutants.sh` の `--mbt` 到達確認と同一規模）。実測の確認手順は次のとおり。

```sh
work=$(mktemp -d)
./node_modules/.bin/quint run specs/quint/backend-shutdown-deadline/shutdownDeadline.qnt \
  --main=fixed --max-steps=60 --max-samples=1000 --n-traces=1000 \
  --mbt --out-itf="$work/t_{seq}.itf.json" --seed=0x364
jq -r '.states[]."mbt::actionTaken"' "$work"/t_*.itf.json | sort | uniq -c
rm -rf "$work"
```

- **網羅性の判定**：全 7 action ＋ `init` が 1 回以上到達することを必須とする（`docs/design/quint-connect.md` L87 の基準）。`cycleEnds` が 0 になる seed／トレース数では不採用とし、必要なら（a）トレース数を引き上げる、（b）`cycleEnds` がより多く到達する seed を探索する、の順で調整する。
- **seed 探索の方針**：`cycleEnds` は「合図が周期の残り 1〜2 単位のときに届く」という、`cycleLength ∈ {1, 2}` の初期状態に依存する稀少経路である。複数 seed（`0x364` を起点に数 seed）で `--mbt` を流し、`cycleEnds` の到達本数と全体の実行時間を見比べて、CI で許容できる最小のトレース数に落ち着ける。MBT ドライバ自体は仮想時計＋fake サーバーで実 I/O が無く、`mutants.sh` が同規模（1000 本 × 60 手）を約 27 秒で完走していることから、`quint-mbt` CI（`timeout-minutes: 15`）には十分収まる。

---

## 6. 検査の大きさと見られないもの（Quint 決まり d）

本仕様は `quint run` による乱数シミュレーションであり、Apalache 等の全状態探索ではない。以下は見られない（README「モデルの範囲」L50-L54 と同一の限界）。

- **gRPC サーバーの穏やかな停止の中身**：`STOP_DEADLINE` が外から打ち切るだけで、サーバー内部の停止手順はモデル化していない。
- **閉じる段の途中に届いた要求が置き場を作り直すこと**：モデルには要求の到着が無い。
- **打ち切った周期の中の個々の処理**：周期は `await` の境目で止まり、出来事の記録とメモリ更新の間の半端な状態はモデル化していない（`poller_rebuild_tests.rs` の既存テストが担保）。
- **launchd の plist との実機整合**：`LAUNCHD_EXIT_TIMEOUT`（20 秒）と plist の `ExitTimeOut` の一致は `const` assert（`poller_stop.rs` L30-L34）で担保するが、plist ファイル自体の実体はリポジトリ外のため MBT では検証しない。

加えて、MBT ドライバでは「応答する／しない」を fake サーバーの応答有無で抽象化するため、**実 takt-mcp の TCP 挙動（接続リセット・半開き・遅延）そのもの**は検証しない。これは `backend/tests/http_read_test.rs` の実 HTTP テストの責務であり、MBT はその上の停止状態機械の整合（ガード・順序・上限）を検証する。

---

## 7. `Makefile` と CI（`ci.yml`）への組み込み位置

- **`Makefile`**：変更不要。既存の `quint-mbt` ターゲットが
  `PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt`
  を実行するため、テスト関数名を `mbt_...` とするだけで自動実行対象に含まれる。
- **`.github/workflows/ci.yml`**：変更不要。`quint-mbt` ジョブは既に `make quint-mbt` を実行し、`required-ci` の必須チェックへ昇格済みである。
- **ドキュメント同期（実装 PR 時の更新対象）**：実装 PR で `docs/design/quint-connect.md`（L250 の Phase 3「低」行）を「導入済み」へ更新し、`specs/quint/backend-shutdown-deadline/README.md`（L7 の「機械的にはつながっていません」）を更新する。

---

## 8. 壊した実装で確実に失敗することを確認する検証計画

実装 PR の完了前に、本番コードの守りを 1 箇所ずつ一時的に壊して MBT テストが非 0 で失敗することを確認する（`mutants.sh` の M01〜M11 と対応づける）。

| # | 一時的に壊す本番コード | 再現する不具合（対応する不変条件 / `mutants.sh`） |
| --- | --- | --- |
| V1 | `registry.rs` L500-L504 の `closing.spawn` を直列（`for` で逐次 `await`）に戻す | 順次閉じによる `stopBeforeExitTimeout` / `closesWithinDeadline` 違反（`M03`/`M06`） |
| V2 | `registry.rs` L508 の `timeout(deadline, ...)` を外して無限待ちにする | 上限なしの `closesWithinDeadline` / `respondingSessionsClosed` 違反（`M01`/`M02`） |
| V3 | `poller_stop.rs` L200 の `timeout(CYCLE_GRACE, cycle)` を外し周期を最後まで待つ | 周期待ちで `stopBeforeExitTimeout` 違反（`withoutCycleCancel` 相当） |
| V4 | `poller_stop.rs` L60 の `ReadTask` の `self.0.abort()` を外す | 読み取りタスクが鍵を持ったまま残り `respondingSessionsClosed` / `idleChildrenKilled` 違反（`M04`/`M07`） |
| V5 | `http.rs` L47-L52 の `CLOSE_TIMEOUT` / `CLOSE_WAIT_FOR_ESTABLISH` を広げる | 応答しないサーバーの打ち切りが遅れ `closesWithinDeadline` 違反 |
| V6 | `poller_stop.rs` L15 の `CYCLE_GRACE` を 0 にする | 短い周期も打ち切り `shortCyclesComplete` 違反（`M10`/`M11`） |

検証実行手順（実装 PR 時のコマンド）：

```sh
# 1. 正常系：新規 MBT テストおよび全 quint-mbt スイートの通過確認
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- shutdown_deadline_mbt
make quint-mbt

# 2. V1〜V6 の各変異を 1 件ずつ適用し、上記コマンドがすべて非 0 で失敗することを実測確認する
#    ※ 確認後は git checkout -- backend/src/ で必ず元に戻す

# 3. 通常ビルド・テスト・カバレッジへの非干渉確認
make done
```

---

## 9. `.qnt` 仕様の変更要否

**変更不要**。全 7 action は名前付き `mbt::actionTaken` として到達し（`mutants.sh` が確認済み）、状態変数・`nondetPicks` の写像も本設計で完結する。§3.3.1 の `CLOSE_BOUND = 10` と実クローズ 5 秒のずれは、仕様を変えるのではなく「確立の途中を再現する test 専用 hook」で解消する方針とした。万一、実装時に `establishing` を握る hook が `http.rs` の構造上避けられない場合は、その代替案（ドライバ側で `CLOSE_BOUND` に読み替える補正）を採るが、いずれの場合も `.qnt` は変更しない。
