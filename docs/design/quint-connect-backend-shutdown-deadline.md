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

## 2. 独立レビュー指摘への対応（本改訂の骨子）

### 2.1 第 1 回レビュー（指摘 1〜6 ＋ CI 時間）

別系統レビュー（一次資料と `mutants.sh`・Quint 11 テスト・`registry` の停止 proptest・`seed=0x364` の 1000 トレース ITF 集計を実測）が、本設計書の初版に 6 件の指摘を付した。いずれも一次資料で再確認のうえ **正当** と判定し、反映した。

| # | 指摘（要約） | 判定 | 反映先 |
| --- | --- | --- | --- |
| 1 | stdio の `elapsed` を「Closing 起点」とする投影は誤り（.qnt L117-L120 は全 tick 加算） | 反映 | §4.2（item 種別別の `elapsed`） |
| 2 | `busy` と `cycleHeld` は独立に選ばれ同一 stdio 上に両立しうるのに、単一 `AsyncMutex` 写像では表せない | 反映 | §3.3（2 フラグの独立ゲート） |
| 3 | `shutdown_within` は全 close を 1 つの `JoinSet` へ同時 spawn し item 別結果を返さないため、`complete(i)`／`finishStop` の item 別再生に gate・完了通知・poll 分離が要る | 反映 | §3.5・§4.1 |
| 4 | `establishing` hook だけでは、`session_id` が無いと DELETE なしで返り 10 秒を保証できない | 反映 | §3.3（確立済み session の準備と close 継続時間の抽象化） |
| 5 | `process: None` では `McpClient::shutdown` が kill せず、`idleChildrenKilled` を観測できない | 反映 | §3.3（kill を記録する stdio fake） |
| 6 | 変異 V1・V3・V5 の期待する不変条件が誤り | 反映 | §8（変異ごとの正しい観測条件） |
| — | 「約 27 秒」は仕様のみの計測で Rust ドライバの CI 時間の根拠にならない（Explain the Number） | 反映 | §5 |

`.qnt` の変更要否は §9 にまとめた（**変更しない**方針。理由も同節に記載）。

### 2.2 第 2 回レビュー（周期境界の action 写像、指摘 1〜6）

第 2 回レビュー（kimi-k3.1-pro）は第 1 回の指摘と CI 時間の訂正を「概ね妥当」と認めつつ、周期境界の action 写像に残る 6 件を指摘した。いずれも一次資料（`shutdownDeadline.qnt` 特に L203-L208・`mutants.sh`・`poller_stop.rs`・`mcp/{registry,http,client}.rs`）で再確認のうえ **正当** と判定し、本改訂で反映した。

| # | 指摘（要約） | 判定 | 反映先 |
| --- | --- | --- | --- |
| 1 | `.qnt` L203-L208 は cycleLength 到達 tick で `cycleHeld` を解放するのに、設計 §4.1/§4.2 は `cycleEnds` で future 完了・鍵解放としており完全一致が崩れる（Draining のまま `cycleHeld` true→false の ITF を実測確認） | 反映 | §3.1・§3.3・§3.4・§4.1・§4.2 |
| 2 | `cancelCycle` は時計を再進行させず、grace 到達 tick 後の timeout/abort 確定だけ | 反映 | §4.1 |
| 3 | §8 V2 を外側の `STOP_DEADLINE` が残る M02/`closesWithinDeadline` 相当へ直す | 反映 | §8 |
| 4 | V3 を fixed トレース上の `cancelCycle` 時点の状態不一致として記す | 反映 | §8 |
| 5 | §9 の fallback を「busy 初期状態制約」「CLOSE_BOUND」「cycle seam」ごとに分ける | 反映 | §9 |
| 6 | kill/CLOSE_BOUND の fake 抽象は、実 I/O を既存テストへ残す「明示された blind spot」として許容 | 反映 | §6 |

### 2.3 第 3 回レビュー（最終、指摘 1 件）

第 3 回レビュー（kimi-k3.1-pro）は第 2 回の修正を認めつつ、残る指摘を 1 件だけ付した（レビュアー明記：その他の残指摘はない）。一次資料（`shutdownDeadline.qnt` の `overDeadline` L212-L213・`SHUTDOWN_DEADLINE = 15`・`mutants.sh` の M02）で再確認し、**正当** と判定して反映した。

| # | 指摘（要約） | 判定 | 反映先 |
| --- | --- | --- | --- |
| 1 | §8 V2 の期待失敗が成立しない（fixed モデルは `clock=15` の `tick` で `Exited` になるため、「実装だけを 18 秒まで進めて検査」は不可）。正しくは `clock=15` 時点の状態不一致 | 反映 | §8 V2 |

### 2.4 CodeRabbit レビュー（PR #547、指摘 6 件）

CodeRabbit のレビューが 6 件付き、いずれも一次資料（`shutdownDeadline.qnt`・`poller_stop.rs`・`mcp/{http,client}.rs`・設計書本文）で再確認のうえ **正当** と判定して反映した。

| # | 指摘（要約） | 判定 | 反映先 |
| --- | --- | --- | --- |
| 1 | 検証手順の `git checkout -- backend/src/` が検証前からある未ステージ変更まで上書きする | 反映 | §8 検証実行手順（隔離 worktree／変異ファイル限定の復元） |
| 2 | V4 検証でテスト周期が実 `ReadTask` を使うかが未定義 | 反映 | §3.4・§8 V4（周期 future が実 `ReadTask` を生成し、`cancelCycle` の drop/abort で `cycleHeld` 解放） |
| 3 | const assert が plist `ExitTimeOut` との一致まで保証するように読める | 反映 | §6（assert は定数間の順序のみ保証し plist 値は検査しない） |
| 4 | `HttpSession::close` に「確立中の鍵解放を待った後、同一呼び出しで DELETE」のケース（≈9〜10 秒）が無い | 反映 | §3.3.2・§9.2（確立待ち＋DELETE の最悪 10 秒を明記し「5 秒以下」前提を訂正） |
| 5 | テスト名 `mbt_shutdown_deadline_matches_spec` がフィルター `shutdown_deadline_mbt` に一致せず 0 件でも成功する | 反映 | §8（フィルターを `mbt_shutdown_deadline` へ更新し件数確認を追記） |
| 6 | stdio 表行の `busy \|\| cycle_held` のパイプが Markdown 列区切りと誤認される | 反映 | §3.3 表（`\|\|` へエスケープし 4 列表示を維持） |

`.qnt` は変更しない。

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
   │    tick（cycleLength 到達）: 周期の読み取りが終わり│
   │       releaseCycleHeld で cycleHeld を解放（phase は Draining のまま）│
   │    cycleEnds   : cycleElapsed == cycleLength で close 開始（startClosing）│
   │    cancelCycle : cycleElapsed == CYCLE_GRACE で abort 確定＋close 開始│
   └──────────────────────────┬───────────────────────┘
                              ▼  phase: Stopping（startClosing = 全 item 同時に Closing）
   ┌─ 閉じる段（clock を 1 秒刻みで進める）──────────────┐
   │  complete(i)     : 応答する HTTP の DELETE / 空いた stdio の kill
   │  operationEnds(i): busy な stdio の鍵が空く（道具の呼び出し終了）
   │  tick            : clock+1。HTTP は elapsed+1>=CLOSE_BOUND で GaveUp、
   │                    stdio は elapsed+1>=OP_BOUND で busy の鍵が放たれる
   │  overDeadline    : clock>=SHUTDOWN_DEADLINE で残りを Abandoned にして Exited
   └──────────────────────────┬───────────────────────┘  ← 層2: shutdown_within(SHUTDOWN_DEADLINE)
                              ▼  finishStop: 全 item finished → Exited
   （層3: main.rs の run_until_stop_deadline(STOP_DEADLINE) が全体を打ち切る）
```

### 3.2 時計 seam（仮想時計）

- `tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build()` を使い、`tick` action を `tokio::time::advance(Duration::from_secs(1))` に写像する。本番コードの時間参照はすべて `tokio::time::Instant`・`tokio::time::sleep`・`tokio::time::timeout`・`tokio::time::timeout_at` なので、実時間待ち 0 ms で決定的に進む（`registry.rs` L894-L898・`poller_stop.rs` L258-L262 の既存テストが同一手法）。
- 仕様の「時間は 1 単位を 1 秒」は、`sinceSignal`（合図からの tick 数）と `clock`（Stopping に入ってからの tick 数）にそのまま対応する。ドライバは `advance(1s)` の呼び出し回数と phase 遷移を数えて投影する。

### 3.3 接続（item）seam：`ShutdownItem` 抽象の導入

初版は stdio の「busy」を `ClientHandle = Arc<AsyncMutex<McpClient>>` を握ることで、HTTP の「responsive／unresponsive」を fake サーバーの応答有無で、そのまま `shutdown_within` に流す設計だった。しかしレビュー指摘 2・3・4・5 のとおり、この写像は次の 3 点で仕様と噛み合わない。

1. `busy` と `cycleHeld` は仕様の `init`（L131-L145）が独立に選ぶ（`busy = STDIO_ITEMS.powerset().oneOf()`、`held = ITEMS.powerset().oneOf()`、`cycleHeld = cycle > 0 and held.contains(i)`（L145））ため、**同一の stdio item 上で `busy && cycleHeld` が両立しうる**。実コードの `client.lock()` は 1 つの `AsyncMutex` なので、単一の鍵では二重所有を表せない。
2. `shutdown_within`（L498-L508）は stdio・HTTP・reads の全 close を 1 つの `JoinSet` へ同時 `spawn` し、`timeout(deadline, join_all)` で待つだけで **item 別の完了結果を返さない**。モデルの `complete(i)`（item 1 件が閉じる）と `finishStop`（全 item 終了）を別々に再生するための粒度が無い。
3. stdio を `process: None` で作ると `McpClient::shutdown`（`client.rs` L376-L380）が `if let Some(process) = ...` で何もせず、**kill が観測できない**（`idleChildrenKilled` の検証不能）。HTTP も `session_id` が `None` だと `take_and_close`（`http.rs` L227-L230）が `None` を返して DELETE を送らず、`CLOSE_BOUND` に届かない。

このため seam は、`shutdown_within` が扱う「閉じる対象」を次の **`ShutdownItem`** という抽象へ一般化し、MBT ドライバはその test 実装（fake）を駆動する。

```
/// 停止時に閉じる対象 1 件。実装は stdio クライアント・HTTP セッション・読み取りハンドル。
/// （設計上の契約。実装 PR で trait または注入可能クロージャとして確定する）
trait ShutdownItem {
  /// 要求が道具を呼んでいる間 true（モデルの busy）。operationEnds(i) で false になる。
  fn busy(&self) -> bool;
  /// 周期の読み取りタスクがこの item の鍵を持っている間 true（モデルの cycleHeld）。
  /// 周期の読み取りが終わる tick（cycleLength 到達）または打ち切り（cancelCycle の abort）で
  /// false になる（cycleEnds は鍵を解放しない。§4.1 参照）。
  fn cycle_held(&self) -> bool;
  /// 閉じる。busy || cycle_held の間は鍵を待ち、空いたら kill（stdio）または DELETE（HTTP）する。
  /// 完了を item 単位で通知する（models の complete(i) / finishStop を分離するため）。
  async fn close(self) -> ItemOutcome;
}
```

| item 種別 | 本番実装 | MBT 用 test 実装（fake） | 対応する仕様要素 |
| --- | --- | --- | --- |
| HTTP セッション（`HTTP_ITEMS` = 0..=2） | `HttpSession`（`registry.rs` の `http_sessions`）＋ `HttpReadHandle`（`poller.rs` の `reads`）。`close` は `HttpSession::close`（`http.rs` L139-L144） | インプロセス fake HTTP サーバーへ向けた `HttpSession` を**確立済み**（`initialize` まで済ませて `session_id = Some`）にした上で、`responsive=true` は DELETE に即応（`2xx`/`404`）、`responsive=false` は応答を返さない。`close` の継続時間を後述のとおり `CLOSE_BOUND` に合わせる | `responsive`・`CLOSE_BOUND` |
| stdio 子プロセス（`STDIO_ITEMS` = 3..=4） | `McpClient`（`registry.rs` の `clients`）。`close` は `client.lock().await.shutdown()` | `busy` と `cycle_held` を**独立した 2 つのフラグ**で持ち、`close` は `busy \|\| cycle_held` の間だけ待つ。空いたら **kill を記録する fake**（実 OS 子プロセスは起動しないが `kill()` 呼び出しを観測して `ItemOutcome::Closed` を返す） | `busy`・`cycleHeld`・`OP_BOUND` |

#### 3.3.1 stdio：`busy` と `cycleHeld` の独立ゲートと kill の記録

- 実コードでは `busy`（要求が道具を呼んでいる間 `client.lock()` を握る）と `cycleHeld`（周期の読み取りタスクが `client.lock()` を握る）は**同一の鍵**であり、現実には同時に成立しない。しかし仕様の `init` はこれらを独立に選ぶため、`busy && cycleHeld` が初期状態の一部として現れる（レビュアー実測で 1000 本中 427 本）。仕様は「可能な状態を過大に見積もる」安全側の抽象であり、`mutants.sh` はこの下で `safety` を確認済み。
- したがって seam の stdio test 実装は、`busy` と `cycle_held` を**2 つの独立フラグ**として持ち、`close()` は `busy || cycle_held` の間だけ待つ（モデルの `canCompleteNow`＝「`!cycleHeld` かつ `!busy`」に一致）。`operationEnds(i)` が `busy` を、周期の読み取りが終わる `tick`（`cycleLength` 到達）または `cancelCycle` の abort（いずれも `ABORT_CYCLE_TASKS`）が `cycle_held` を解放する。これにより `.qnt` を変えずに二重所有を忠実に再生できる（§9 参照）。
- **kill の記録**：`idleChildrenKilled`（「合図時に鍵が空いていた子プロセスは kill される」）を観測するため、test 実装は `close()` が「鍵を取って kill した」事実を `ItemOutcome::Closed(killed: true)` として返す。実 OS 子プロセスの `child.kill()` そのものは既存テスト（`backend/tests/http_read_test.rs`・`poller_rebuild_tests.rs`）と `client.rs` の単体テストの責務とし、MBT は「空いた stdio が kill に至る」遷移を記録 fake で検証する。

#### 3.3.2 HTTP：確立済み session の準備と `CLOSE_BOUND` への抽象化

- **確立済み session の準備（指摘 4 への直接対応）**：`session_id` が `None` のままだと `HttpSession::close` は `take_and_close`（`http.rs` L227-L230）が `None` を返して DELETE を送らない。そのため fake サーバーへ向けた `HttpSession` は **`initialize` を済ませて `session_id = Some`** にした状態で `close` に臨ませる。
- **`CLOSE_BOUND` への抽象化（指摘 4 の深い含意）**：仕様の `CLOSE_BOUND = 10` は「確立の待ち 5 秒 ＋ DELETE 5 秒」の和（`SESSION_CLOSE_BOUND`）で、`tickItem`（L114-L116）は応答しない HTTP を `elapsed + 1 >= CLOSE_BOUND`（＝ 10 単位）で `GaveUp` にする。実コードの `HttpSession::close`（`http.rs` L139-L144）は、まず `timeout(CLOSE_WAIT_FOR_ESTABLISH, establishing.lock())` で**確立の鍵の解放を待ち**、その後に `take_and_close` の DELETE（`CLOSE_TIMEOUT`）を**同じ呼び出しで**実行する。したがって 1 回の `close` は、(a) 確立済みなら確立待ちが即返り **DELETE の `CLOSE_TIMEOUT`（5 秒）だけで返る**が、(b) **確立の途中なら確立待ち（`CLOSE_WAIT_FOR_ESTABLISH`、5 秒）＋ DELETE（`CLOSE_TIMEOUT`、5 秒）で最大約 10 秒 ＝ `SESSION_CLOSE_BOUND` までかかる**。すなわち `CLOSE_BOUND = 10` は「1 回の close の最悪時間」に対応する**宣言された上限**（`registry.rs` L38-L41 の順序 assert の根拠）であり、モデルはそれを item の打ち切り境界として単純化している。確立待ちと DELETE が同時に起きるのではなく、**確立中の場合は同一 `close` 呼び出し内で順に起きる**点が、§9.2 の「5 秒以下」前提を訂正する根拠である。
- **seam の方針**：MBT の HTTP test 実装は、`responsive=false` のとき `close()` を**仮想時計上でちょうど `CLOSE_BOUND`（10 秒）待って `GaveUp` を返す**ものとして実装する（`responsive=true` は 1 単位未満で `Closed`）。実コードの DELETE と確立待ちの分離・実際の 5 秒は `http_read_test.rs`・`registry_mbt_tests.rs` が担い、MBT の責務は「応答しない item が `SHUTDOWN_DEADLINE` ではなく `CLOSE_BOUND` で個別に打ち切られ、応答する item が上限前に閉じる」という**停止の編成**の照合に絞る。これは指摘 4 の「10 秒を保証する」要求を、実 `close` を無理に 10 秒化するのではなく seam 側の抽象で満たす設計判断である。

### 3.4 周期（cycle）seam

`signal` が周期の途中に届いたときの `Draining`（`cycleLength > 0`）と、周期の読み取りタスクが鍵を持つ相手（`cycleHeld`）を決定的に再現する seam。

- 本番の `run_until_stopped`（`poller_stop.rs` L131-L185）と `cycle_until_grace`（L189-L202）は `&mut Poller` を取り、`poller.read_cycle_once()`（`poller_cycle.rs` L30）を駆動する。`read_cycle_once` は設定の再読込・SQLite・子プロセス起動を伴い、そのまま MBT で駆動するのは重く非決定的。
- **seam の方針**：`cycle_until_grace` の「周期」を、`&mut Poller` の具体型から**注入可能な future とその中断ハンドル**へ切り出す。すなわち `cycle_until_grace`（および `run_until_stopped` の周期実行部）を、`Future`（周期本体）＋「周期が spawn した読み取りタスクの集合（`cycleHeld` に対応）を abort する」操作、の組へ一般化する。本番は従来どおり `poller.read_cycle_once()` と `ReadTask` を渡し、MBT ドライバは
  - `cycleLength`（残りの長さ）と `cycleHeld`（どの item の鍵を持つか）を `init` の nondet pick から設定し、
  - 周期 future を「ドライバが指示するまで完了しない」よう制御する。周期の読み取りの完了（＝ `cycleHeld` の解放）は `tick` が `cycleLength` に達した時点で起こり、`cycleEnds` はその後の close 開始（`startClosing`）だけを担う。打ち切りは「`CYCLE_GRACE` に達する `tick` まで完了しない」ことで `cancelCycle`（timeout 確定＋abort）を発火させる。
- この一般化は `poller_stop.rs` のローカルな関数シグネチャ変更に留まり、本番の挙動は不変（既存の `poller_rebuild_tests.rs`・`stop_deadline_tests` が回帰を担保）。具体的な型（trait かジェネリクスか）は実装 PR で確定するが、設計上は「周期を future ＋中断ハンドルとして注入する」ことを seam の契約とする。seam の周期 future は、`tick` の進行と `cycleEnds`／`cancelCycle` の確定を仕様の順序どおりに観測できるよう、「完了（`cycleLength` 到達）」「打ち切り（`CYCLE_GRACE` 到達で未完了）」の 2 点をドライバが明示的に制御する（§4.1 参照）。
- **周期 future は実 `ReadTask` を生成する（指摘 2 への直接対応）**：注入する周期 future は「ドライバが指示するまで完了しない」ダミーではなく、**本番と同様に `ReadTask::spawn`（`poller_stop.rs` L41-L47）で実 `ReadTask` を生成し、そのタスクが `client.lock()` を握る（＝ `cycleHeld`）** ものとする。これにより `cycleHeld` の解放は、周期 future が捨てられたときに `ReadTask` の `Drop`（L57-L62）が `self.0.abort()` を呼んで読み取りタスクを中断し、タスクが保持していた鍵（`cycleHeld`）が放たれる、という**実コードの接続そのもの**で起こる。つまり seam の「中断ハンドル」は `ReadTask` の drop/abort に写像し、合成フラグの書き換えでは置き換えない。この接続が V4 の変異対象（`self.0.abort()` の除去）が MBT で実際に観測可能であることの根拠になる。

### 3.5 item 別 close gate と完了通知、`complete(i)`／`finishStop` の poll 分離

指摘 3 のとおり、モデルの `complete(i)`（item 1 件の閉鎖）と `finishStop`（全 item 終了 → `Exited`）は別 action であり、`shutdown_within` の単一 `JoinSet` では再生できない。seam は次の構成でこれを解消する。

- **item 別 close gate**：`startClosing`（`signal`/`cycleEnds`/`cancelCycle` で発火）は全 item の `close()` を起動するが、各 item の close future はドライバが個別に進められる gate を持つ。`complete(i)` は item `i` の gate を開けて close を完了させ、その完了通知（`ItemOutcome::Closed`）を観測する。
- **完了通知**：各 item の `close()` は `oneshot`/`watch` で完了を通知し、ドライバは「item `i` が閉じた」を `complete(i)` の結果として観測する。`GaveUp`（CLOSE_BOUND 到達）と `Abandoned`（SHUTDOWN_DEADLINE/STOP_DEADLINE 打ち切り）も同様に item 単位で通知される。
- **最後の `complete` と `finishStop` の poll 分離**：モデルは「最後の item が閉じる（`complete(i)`）」と「全 item 終了を観測して `phase = Exited`（`finishStop`）」を別々に進める。ドライバは、最後の item の close 完了を観測しても phase を `Stopping` のまま保ち、次の `finishStop` ステップで初めて「全 item `finished`」を観測して `Exited` へ進む。すなわち item の完了通知と「停止の全体が返った」ことの観測を**別の poll 段階**に分離する。

### 3.6 seam の置き場所と本番改変のまとめ

| seam | 置き場所 | 本番改変 |
| --- | --- | --- |
| 仮想時計 | ドライバ内（`start_paused(true)`） | 不要 |
| `ShutdownItem` 抽象（busy/cycleHeld の独立ゲート、kill 記録、close 継続時間の抽象化、item 別完了通知） | `registry.rs` の `shutdown_within` を item 集合の抽象へ一般化 ＋ 各 item の test 実装 | **`registry.rs` の `shutdown_within` シグネチャ（本番挙動不変）** |
| HTTP 確立済み session の準備 | ドライバ内（fake サーバーへ `initialize` 済みで臨む） | 不要 |
| 周期（cycle） | `poller_stop.rs` の `cycle_until_grace`／`run_until_stopped` を future ＋中断ハンドル注入へ一般化 | **`poller_stop.rs` の関数シグネチャ（本番挙動不変）** |

MBT テスト本体は `backend/src/poller_stop.rs` 末尾の既存パターン（L300-L302）に倣い、`#[cfg(all(test, feature = "quint-mbt"))] #[path = "shutdown_deadline_mbt_tests.rs"] mod mbt_tests;` として配置する（`registry.rs` の `shutdown_within`・`McpClient`・`HttpSession` は `pub`／`pub(crate)` でモジュール外から到達可能なため、`poller_stop.rs` の子モジュールからも利用できる）。

---

## 4. ドライバ契約（Quint action ↔ 実コードの写像、state 投影）

対象モジュール：`fixed`（`PARALLEL=true, DEADLINE=true, CANCEL_CYCLE=true, CYCLE_GRACE=2, ABORT_CYCLE_TASKS=true`）。

### 4.1 Action 写像表（全 7 action ＋ `init`）

| `mbt::actionTaken` | `mbt::nondetPicks` | ドライバが実行する本番処理と検証内容 |
| --- | --- | --- |
| `init` | `responsive`（HTTP の powerset）、`busy`（STDIO の powerset）、`cycle`（0..=30）、`held`（全 item の powerset） | 仮想時計ランタイムを初期化し、環境を設定する。`responsive` に応じて各 HTTP item の応答性を、`busy` に応じて各 stdio item の `busy` フラグを、`cycle` を `cycleLength`、`held`（`cycle > 0` のとき）を各 item の `cycleHeld` として設定する |
| `signal` | — | 停止の watch へ `send(true)`（`main.rs` L122 相当）。`cycleLength > 0` なら `Draining`、`0` なら `Stopping`（`startClosing`＝全 item の `close()` を起動し `Closing` に）を観測 |
| `cycleEnds` | — | `cycleElapsed == cycleLength` に達した `tick` の後、周期 future の完了（`read_cycle_once` が返る）を観測して `Draining → Stopping`＋`startClosing`（全 item の `close()` を起動）を観測する。**`cycleEnds` 自身は `cycleHeld` を解放しない**（解放は直前の `tick` が `releaseCycleHeld` で済ませる。`.qnt` L167 は `startClosing` のみ） |
| `cancelCycle` | — | `cycleElapsed == CYCLE_GRACE` に達した `tick` の後、周期 future を完了させない（`timeout(CYCLE_GRACE, cycle)` が `None` を返す分岐）。**時計は進めず**、周期タスクの abort（`releaseCycleHeld`）と `startClosing` を確定して `cycleCancelled` を立てる。`cycleHeld` の解放と `Draining → Stopping` を観測する |
| `complete(i)` | `i: int` | item `i` の close gate を開けて `close()` を完了させ、完了通知を観測する。応答する HTTP は DELETE 応答、空いた stdio は kill 記録により `Closed`。item 単位で観測し、phase は `Stopping` のまま |
| `operationEnds(i)` | `i: int` | busy だった stdio item `i` の `busy` フラグをドライバが解放し（道具の呼び出し終了に相当）、`busy = false` に遷移することを観測 |
| `tick` | — | `tokio::time::advance(Duration::from_secs(1))`。**Draining 中は** `cycleElapsed` を 1 進め、`cycleLength` に達した tick で `releaseCycleHeld`（周期の読み取り完了＝ `cycleHeld` 解放）を観測する。**Stopping 中は** 応答しない HTTP が `CLOSE_BOUND`（10 単位）で `GaveUp`、busy な stdio が `OP_BOUND`（30 単位）で `busy` を解放する。`overDeadline`（`clock >= SHUTDOWN_DEADLINE` または `sinceSignal >= STOP_DEADLINE`）なら残りを `Abandoned` にして `Exited` を観測 |
| `finishStop` | — | 全 item の完了通知を観測して（`ITEMS.forall(finished)`）、`Stopping → Exited` を観測。直前の `complete` とは別の poll 段階として処理する |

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
| `items` の `status` | item ごとに観測：`Closed`＝DELETE 応答/kill 記録、`GaveUp`＝`CLOSE_BOUND` 到達（HTTP のみ）、`Abandoned`＝`SHUTDOWN_DEADLINE`/`STOP_DEADLINE` 打ち切り、`Closing`＝閉じる処理中、`Waiting`＝未開始 |
| `items` の `elapsed` | **item 種別ごとに異なる**（指摘 1 の反映）。下記 4.2.1 に詳述 |
| `items` の `responsive`/`busy`/`wasBusy`/`cycleHeld` | `init` の環境選択を保持。`busy` は `operationEnds`/`OP_BOUND` 到達で、`cycleHeld` は `cycleLength` 到達の `tick`（`releaseCycleHeld`）または `cancelCycle`（abort）で解放される（`cycleEnds` は解放しない。`wasBusy` は不変） |

#### 4.2.1 `elapsed` の item 種別別投影（指摘 1 の訂正）

初版は `elapsed` を一律「その item が `Closing` になってからの tick 数」としたが、`.qnt` の `tickItem`（L111-L120）は item 種別で異なる加算をするため誤り。

- **stdio（L117-L120）**：`tickItem` は busy の有無によらず `elapsed: it.elapsed + 1` を**毎 tick 加算**する。`init`（L142-L143）で `elapsed: 0` から始まり、`tick` 以外に `elapsed` を変える action は無い。また `sinceSignal` も `init` で 0、`signal`（L158）で 0 に戻し、以後 `tick`（L219）で毎回 +1 される。したがって **stdio の `elapsed` は `sinceSignal` と常に等しい**（＝合図からの tick 数）。「Closing 起点」ではない。
- **HTTP（L114-L116）**：`status != Closing` または `cycleHeld` の間は加算せず、`status == Closing && !cycleHeld` の間だけ毎 tick +1 する。したがって HTTP の `elapsed` は**その item が `Closing` に入ってから（`cycleHeld` でない間）の tick 数**である。`GaveUp` は `elapsed + 1 >= CLOSE_BOUND` で起きる。

ドライバはこの 2 通りの加算を仮想時計の tick 回数から再現して投影する。レビュアーが `seed=0x364` の 1000 トレース ITF で確認した「Draining/Waiting と Closed の状態でも stdio の `elapsed` が加算される」挙動は、この `sinceSignal` 一致として投影に織り込む。

### 4.3 除外・ゴースト変数

`shutdownDeadline.qnt` には witness 専用の補助状態変数は存在せず、到達条件（`stoppedWithEverythingClosed` など 8 個）はすべて既存状態変数（`phase`・`items`・`cycleLength`・`cycleCancelled` など）上の述語で定義されている。したがって **除外フィールドは 0 件**とし、全状態変数を完全投影する（`refresh_mbt_tests.rs` の全 11 状態変数を除外なしで完全投影した先例と同一の規律）。

---

## 5. seed 選定と網羅性の実測方針（action 到達）

- **一次資料の既知値**：仕様の `mutants.sh` が `--mbt`（`seed=0x364`, `1000` 本・`60` 手）で全 7 action の到達を確認済みで、実測は `signal=1000`、`cycleEnds=60`、`cancelCycle=916`、`complete=3401`、`operationEnds=936`、`tick=11175`、`finishStop=953` である。
- **seed の一次候補**：`seed = "0x364"`（仕様と同一）。`cycleEnds` が 60 / 1000 本（約 6%）と稀少であるため、**`max_samples = 1000`・`max_steps = 60`** を MBT の実行パラメータの起点とする。実測の確認手順は次のとおり。

```sh
work=$(mktemp -d)
./node_modules/.bin/quint run specs/quint/backend-shutdown-deadline/shutdownDeadline.qnt \
  --main=fixed --max-steps=60 --max-samples=1000 --n-traces=1000 \
  --mbt --out-itf="$work/t_{seq}.itf.json" --seed=0x364
jq -r '.states[]."mbt::actionTaken"' "$work"/t_*.itf.json | sort | uniq -c
rm -rf "$work"
```

- **網羅性の判定**：全 7 action ＋ `init` が 1 回以上到達することを必須とする（`docs/design/quint-connect.md` L87 の基準）。`cycleEnds` が 0 になる seed／トレース数では不採用とし、必要なら（a）トレース数を引き上げる、（b）`cycleEnds` がより多く到達する seed を探索する、の順で調整する。
- **seed 探索の方針**：`cycleEnds` は「合図が周期の残り 1〜2 単位のときに届く」という、`cycleLength ∈ {1, 2}` の初期状態に依存する稀少経路である。複数 seed（`0x364` を起点に数 seed）で `--mbt` を流し、`cycleEnds` の到達本数を見比べて、CI で許容できる最小のトレース数に落ち着ける。
- **CI 実行時間の根拠（Explain the Number）**：`mutants.sh` の「約 27 秒」は **Quint 仕様単体のシミュレーション（仕様側の乱数実行）のみの計測**であり、Rust MBT ドライバ（トレースごとに fake item・仮想時計を駆動する）の CI 時間の根拠にはならない。MBT の実行時間は**実装後に `make quint-mbt` で実測**し、`quint-mbt` ジョブ（`timeout-minutes: 15`）に収まることを確認する。収まらない場合はトレース数を下げ、全 7 action 到達を保つ最小規模に調整する。

---

## 6. 検査の大きさと見られないもの（Quint 決まり d）

本仕様は `quint run` による乱数シミュレーションであり、Apalache 等の全状態探索ではない。以下は見られない（README「モデルの範囲」L50-L54 と同一の限界）。

- **gRPC サーバーの穏やかな停止の中身**：`STOP_DEADLINE` が外から打ち切るだけで、サーバー内部の停止手順はモデル化していない。
- **閉じる段の途中に届いた要求が置き場を作り直すこと**：モデルには要求の到着が無い。
- **打ち切った周期の中の個々の処理**：周期は `await` の境目で止まり、出来事の記録とメモリ更新の間の半端な状態はモデル化していない（`poller_rebuild_tests.rs` の既存テストが担保）。
- **launchd の plist との実機整合**：`poller_stop.rs` L30-L34 の `const` assert は、**定数間の順序のみ**（`CYCLE_GRACE + SHUTDOWN_DEADLINE < STOP_DEADLINE` かつ `STOP_DEADLINE + RUNTIME_SHUTDOWN_TIMEOUT < LAUNCHD_EXIT_TIMEOUT`）をコンパイル時に保証する。plist の `ExitTimeOut` の実値（`LAUNCHD_EXIT_TIMEOUT` = 20 秒と一致すべき値）は **検査も保証もしていない**。plist ファイル自体がリポジトリ外（`~/Library/LaunchAgents/com.ideoplus.taktdash-backend.plist`）にあり、assert はそれを参照しないためである。MBT でも検証しない。

加えて、§3.3 の seam により、以下の実体は MBT の対象外で、既存の実 I/O テストが担う。

- **実 takt-mcp の TCP 挙動（接続リセット・半開き・遅延）と実 `HttpSession::close` の DELETE／確立待ちの分離**：`backend/tests/http_read_test.rs`・`registry_mbt_tests.rs` の責務。MBT は「応答する／しない」を fake サーバーの応答有無で抽象化し、close の継続時間は seam で `CLOSE_BOUND` に合わせる。
- **実 OS 子プロセスの `child.kill()`**：`client.rs` の単体テストと `poller_rebuild_tests.rs` の責務。MBT は kill を記録する fake で「空いた stdio が kill に至る」遷移を検証する。

これら 2 点（kill の記録 fake・close 継続時間の `CLOSE_BOUND` 抽象）は、実 I/O そのものを MBT から外して既存テストへ残す**明示された blind spot** であり、許容できる。理由は、仕様が検証するのは「どの item をいつ閉じ・いつ打ち切るか」という停止の編成（順序・上限・状態遷移）であって、DELETE や `child.kill()` の実送信の成否ではないためである。この切れ目を踏まえ、MBT の責務を「応答しない item が `SHUTDOWN_DEADLINE` ではなく `CLOSE_BOUND` で個別に打ち切られる／空いた stdio が kill に至る」という遷移の照合に絞り、実 I/O の成否は既存の実 HTTP テスト・単体テストが担保する。この盲点は本節の他の限界（gRPC の穏やかな停止の中身など）と同様、設計書上で明示する限界であって隠れた仮定ではない。

---

## 7. `Makefile` と CI（`ci.yml`）への組み込み位置

- **`Makefile`**：変更不要。既存の `quint-mbt` ターゲットが
  `PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt`
  を実行するため、テスト関数名を `mbt_...` とするだけで自動実行対象に含まれる。
- **`.github/workflows/ci.yml`**：変更不要。`quint-mbt` ジョブは既に `make quint-mbt` を実行し、`required-ci` の必須チェックへ昇格済みである。
- **ドキュメント同期（実装 PR 時の更新対象）**：実装 PR で `docs/design/quint-connect.md`（L250 の Phase 3「低」行）を「導入済み」へ更新し、`specs/quint/backend-shutdown-deadline/README.md`（L7 の「機械的にはつながっていません」）を更新する。

---

## 8. 壊した実装で確実に失敗することを確認する検証計画

実装 PR の完了前に、本番コードの守りを 1 箇所ずつ一時的に壊して MBT テストが非 0 で失敗することを確認する。**各変異が違反させるべき不変条件は、`mutants.sh` の M01〜M11 が実測で確認した対応（指摘 6 の反映）に合わせる**。

| # | 一時的に壊す本番コード | 再現する不具合（対応する仕様不変条件 / `mutants.sh`） | MBT で期待される失敗内容 |
| --- | --- | --- | --- |
| V1 | `registry.rs` L498-L507 の close を並列（`JoinSet`/`spawn`）から直列（1 件ずつ逐次 `await`）に戻す | 順次閉じ（`startClosing` を `startNext` にした変異 M03/M06 に相当）。**`respondingSessionsClosed` と `idleChildrenKilled`** | 応答しない item を順に待つうち `SHUTDOWN_DEADLINE` に達し、後ろの応答する HTTP・空いていた stdio が `Abandoned` のまま残って状態不一致で失敗する |
| V2 | `registry.rs` L508 の `timeout(deadline, ...)` を外す（内側の `SHUTDOWN_DEADLINE` だけ失われ、外側の `STOP_DEADLINE` は残る） | 閉じる段の上限なし（`overDeadline` から閉じる段の上限 `SHUTDOWN_DEADLINE` だけを外した M02 に相当）。**`closesWithinDeadline`** | `clock=15` の `tick` で、fixed モデルは `overDeadline`（`nextClock >= SHUTDOWN_DEADLINE`）により `Exited` に遷移し残りを `Abandoned` にするが、実装（`timeout` を外した）は内側上限で打ち切らないため `Stopping` のまま item が `Closing` に残る。この `clock=15` 時点の状態不一致（モデル `Exited`/`Abandoned` 対 実装 `Stopping`/`Closing`）で失敗する |
| V3 | `poller_stop.rs` L200 の `timeout(CYCLE_GRACE, cycle)` を外し周期を最後まで待つ | 周期の打ち切りが起きない（`CANCEL_CYCLE=false` の `withoutCycleCancel` に相当し、`cancelCycle` が決して発火しない）。**`respondingSessionsClosed`**（および `idleChildrenKilled`） | fixed トレース上で `cycleLength > CYCLE_GRACE` の初期状態を引いたとき、モデルは `cancelCycle` 時点で `cycleCancelled=true`・`cycleHeld` 解放・item を `Closing` に進めるが、実装は周期を待ち続け `cycleHeld` を持ったまま item が `Waiting` に残る。この `cancelCycle` 時点の状態不一致で失敗する |
| V4 | `poller_stop.rs` L60 の `ReadTask` の `self.0.abort()` を外す | 周期を打ち切っても読み取りタスクが鍵を持ったまま残る（`cancelCycle` で鍵を解放しない M04/M07 に相当）。**`respondingSessionsClosed` と `idleChildrenKilled`** | 注入した周期 future は実 `ReadTask` を生成し、その `Drop` の `self.0.abort()` が `cycleHeld` を解放する（§3.4）。この `abort()` を外すと、`cancelCycle` で周期 future が捨てられても読み取りタスクが走り続けて鍵を持ったまま残り、その item の close が鍵待ちのまま `Abandoned` になって `respondingSessionsClosed`/`idleChildrenKilled` で失敗する |
| V5 | `http.rs` L47-L52 の `CLOSE_TIMEOUT`／`CLOSE_WAIT_FOR_ESTABLISH` を広げる | `SESSION_CLOSE_BOUND`（＝ seam が `CLOSE_BOUND` として参照する値）がモデルの `CLOSE_BOUND = 10` からずれる | **`closesWithinDeadline` ではなく**、応答しない HTTP の `GaveUp` が 10 秒時点で起きない（seam の close 継続時間が 10 単位を超える）ことで、`tick` 10 回目の状態比較で item の `status`（モデル `GaveUp` 対 実装 `Closing`）が不一致になり失敗する |
| V6 | `poller_stop.rs` L15 の `CYCLE_GRACE` を 0 にする | 短い周期も即打ち切り（`cancelCycle` を `CYCLE_GRACE` 待たずに行う M10 に相当）。**`shortCyclesComplete`** | `cycleLength <= SHORT_CYCLE` でも `cycleCancelled` が立ち、`shortCyclesComplete` で失敗する |

検証実行手順（実装 PR 時のコマンド）：

```sh
# 1. 正常系：新規 MBT テストおよび全 quint-mbt スイートの通過確認
#    ※ テスト名は §3.6 の命名規則に従い mbt_shutdown_deadline_matches_spec とする。
#       フィルターは対象テスト名に一致させる（接頭辞 mbt_ で始まるため shutdown_deadline_mbt では一致しない）。
#       実行対象件数が想定どおり（この新規テスト 1 件）であることを -- --list 等で確認する。
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt_shutdown_deadline
make quint-mbt

# 2. V1〜V6 の各変異を 1 件ずつ適用し、上記コマンドがすべて非 0 で失敗することを実測確認する
#    ※ 1000 トレース・seed="0x364" で未到達の変異がある場合は、全変異が失敗するまで
#       max_samples / seed を引き上げて再確認する
#    ※ 変異は隔離した作業ツリー（git worktree add した清潔なツリー）で行う。
#       隔離しない場合は、検証開始前に git status で未ステージ変更が無いことを確認し、
#       変異を戻すときは git checkout -- backend/src/ ではなく、変異を適用したファイルだけを
#       git checkout -- <そのファイル> で戻す（既存の未ステージ変更を上書きしないため）。

# 3. 通常ビルド・テスト・カバレッジへの非干渉確認
make done
```

---

## 9. `.qnt` 仕様の変更要否

**変更しない**。全 7 action は名前付き `mbt::actionTaken` として到達し（`mutants.sh` が確認済み）、状態変数・`nondetPicks` の写像も本設計で完結する。ただし、仕様を変えずに seam 側で吸収する前提が実装時に崩れた場合に備え、次の 3 つの独立した fallback を分けて記す。いずれも現時点の設計判断は「`.qnt` 変更なし、seam で吸収」である。

### 9.1 busy 初期状態制約（`busy && cycleHeld` の二重所有）

`init` が `busy` と `held` を独立に選ぶため、同一 stdio item に両フラグが立つ初期状態が存在する。これは「単一の `client.lock()` を要求と周期タスクの 2 者が同時に持てない」という現実に対する仕様の安全側の過大近似であり、`mutants.sh` はこの下で `safety` を確認済み。本設計は仕様を温存し、**seam の stdio test 実装が `busy` と `cycleHeld` を独立ゲートとして持つ**ことで二重所有を忠実に再生する（§3.3.1）。

fallback（§3.3 の `ShutdownItem` 抽象が本番構造上避けられない場合）: `init` に `busy ∩ held = ∅` の制約を足す。その場合 `.qnt` 変更の内容（`init` への制約追加）と、`mutants.sh`（11 変異・8 到達条件）・`--mbt` の全 7 action 到達を `seed=0x364` ほか複数 seed で再実測した結果を明記する。

### 9.2 `CLOSE_BOUND = 10` と実 `close`（最悪 5〜10 秒）のずれ

モデルは「確立待ち 5 ＋ DELETE 5」の和を item の打ち切り境界として単純化している。実コードの 1 回の `close` は、確立済みなら 5 秒以下で返るが、**確立の途中なら確立待ち（`CLOSE_WAIT_FOR_ESTABLISH`、5 秒）＋ DELETE（`CLOSE_TIMEOUT`、5 秒）で最大約 10 秒 ＝ `SESSION_CLOSE_BOUND` までかかる**（§3.3.2）。これも仕様の単純化として温存し、**seam が close 継続時間を `CLOSE_BOUND` に抽象化**する（§3.3.2）。仕様定数と `SESSION_CLOSE_BOUND` の対応は §8 V5 でドリフト検出する。

fallback（seam 側の close 継続時間の抽象化が本番構造上避けられない場合）: ドライバ側で「実クローズ（確立済み 5 秒／確立中 最悪 10 秒）」をモデルの `CLOSE_BOUND = 10` に読み替える補正を置く。この場合 `.qnt` は変更しないが、`elapsed`／`GaveUp` の境界が仕様と 1 対 1 で対応しなくなるため、投影の補正を明記する。

### 9.3 cycle seam（周期 future の注入）

`cycle_until_grace`／`run_until_stopped` の周期を future ＋中断ハンドルへ一般化する（§3.4）。本番挙動は不変で、「`tick` が `cycleLength` 到達で `cycleHeld` を解放し、`cycleEnds` が close 開始を、`cancelCycle` が abort 確定を担う」という写像は seam 側の制御で完結する（§4.1）。

fallback（周期 future の注入が本番構造上避けられない場合）: 周期を注入するのではなく、`read_cycle_once` の完了と `ReadTask` の abort をテストから直接観測する方式へ切り替える。この場合も `.qnt` は変更しない。

現時点の設計判断は「`.qnt` 変更なし、seam で吸収」であり、上記 fallback はいずれも実装時に seam が本番構造上避けられないと判明した場合の代替経路として留保する。
