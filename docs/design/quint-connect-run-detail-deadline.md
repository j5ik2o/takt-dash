# 設計：`quint-connect` 次期モデル接続 — `run-detail-deadline`

`specs/quint/` 配下の全 16 仕様と既存 MBT ドライバの一次資料を照合したうえで、未接続モデル（PR #532 で接続完了済みの `mcp-http-session-endpoint` を除外した残り 4 仕様）の中から次期 1 モデルとして **`run-detail-deadline`**（`specs/quint/run-detail-deadline/runDetailDeadline.qnt`）を選定し、`detached` / `AwaitedCaller`（`backend/src/grpc/detached_read.rs`）・`within_budget`（`backend/src/grpc/run_detail.rs`）・`RUN_DETAIL_BUDGET`（`backend/src/grpc/mod.rs`）・`RUN_DETAIL_DEADLINE_MS`（`frontend/web/src/grpc/client.ts`）へ `quint-connect` で機械接続するための上流設計書である。

基準コミット：`ae89eec`（`origin/main`）

---

## 1. 一次資料照合：全 16 仕様の接続済み・未接続一覧

`docs/design/quint-connect.md`（L234-L249）、`specs/quint/` 配下の全 16 ディレクトリ、`backend/src/**/*_mbt_tests.rs`（7 件）、および TypeScript 側の MBT テスト配置（3 件）を直接照合した。

> **補足（TS 側テスト配置の一次確認）**：`docs/design/quint-connect.md`（L76-L78）の方針どおり、`@firfi/quint-connect` のテストは `frontend/web/test/`（通常の `npm run test` および `c8` カバレッジ対象）から分離して **`frontend/web/mbt/*.mbt.test.ts`** に配置されている（`frontend/web/test/` 配下に `quint-connect` テストは 0 件）。

### 1.1 接続済み（11 / 16 仕様：うち 1 件は別 PR #532 で完了済み）

| # | Quint 仕様（`specs/quint/`） | 言語 | 接続先ドライバ（一次資料） | 実行設定（`main` / `samples` / `steps` / `seed`） |
| --- | --- | --- | --- | --- |
| 1 | `decision-write-retry` | Rust | `backend/src/grpc/write_ledger_mbt_tests.rs`（L348-L354） | `fixed` / `100` / `20` / `0x305` |
| 2 | `decision-pending-check` | Rust | `backend/src/grpc/pending_check_mbt_tests.rs`（L666-L672） | `fixed` / `100` / `20` / `0x319` |
| 3 | `merge-wait-start` | Rust | `backend/src/mcp/tools/merge_wait_start_mbt_tests.rs`（L440-L446） | `fixed` / `100` / `30` / `0x90` |
| 4 | `activity-failure-events` | Rust | `backend/src/poller_activity_failure_mbt_tests.rs`（L516-L522） | `fixed` / `100` / `20` / `0x151` |
| 5 | `poller-event-recording` | Rust | `backend/src/poller_event_recording_mbt_tests.rs`（L467-L473） | `fixed` / `100` / `25` / `0x26` |
| 6 | `poller-tiers` | Rust | `backend/src/poller_tiers_mbt_tests.rs`（L843-L849） | `fixed` / `100` / `80` / `0x41` |
| 7 | `refresh-demand` | Rust | `backend/src/refresh_mbt_tests.rs`（L524-L530） | `fixed` / `50` / `150` / `0x40` |
| 8 | `state-stream-watchdog` | TS | `frontend/web/mbt/state-stream-watchdog.mbt.test.ts`（L291-L299） | `fixed` / `50` / `40` / `0x383` |
| 9 | `state-stream-relay` | TS | `frontend/web/mbt/state-stream-relay.mbt.test.ts`（L596-L604） | `fixed` / `1000` / `40` / `0x386` |
| 10 | `decision-offline-actions` | TS | `frontend/web/mbt/decision-offline-actions.mbt.test.ts`（L530-L538） | `fixed` / `100` / `30` / `0x450` |
| 11 | `mcp-http-session-endpoint` | Rust | 別 PR（#532）で接続完了済み（選定対象外） | — |

### 1.2 未接続（5 / 16 仕様：うち対象外 1 件、選定候補 4 件）

| # | Quint 仕様（`specs/quint/`） | 言語 | 対応する本番実装 | 区分・現状 |
| --- | --- | --- | --- | --- |
| 12 | **`run-detail-deadline`** | Rust（+ TS 定数） | `backend/src/grpc/detached_read.rs`, `backend/src/grpc/run_detail.rs`, `backend/src/grpc/mod.rs`, `frontend/web/src/grpc/client.ts` | **未接続（今回選定）** |
| 13 | `mcp-http-session` | Rust | `backend/src/mcp/http.rs` | 未接続（`tools_call` の内部ステップ分割と `is_connect()` 用ポート再バインドの seam 設計が前提） |
| 14 | `backend-shutdown-deadline` | Rust | `backend/src/main.rs`, `backend/src/poller_stop.rs`, `backend/src/mcp/registry.rs`, `backend/src/mcp/http.rs` | 未接続（4 モジュール横断＋仮想時計と実 HTTP / 子プロセス I/O の 1 秒刻み同期が重い） |
| 15 | `mcp-child-process` | Rust | `backend/src/mcp/client.rs`, `backend/src/grpc/write_ledger.rs` | 未接続（実 OS 子プロセス制御＋`std::time::Instant` 時計 seam の本番導入が必須） |
| 16 | `review-thread-ack` | Shell | 別リポジトリ `j5ik2o/ci`（`scripts/review-thread-resolution.sh`） | **対象外**（`docs/design/quint-connect.md` L249） |

---

## 2. 次期 1 モデル選定：`run-detail-deadline`

残りの未接続 4 候補を「バグ影響度」「状態遷移の重要度」「接続の明確さ（本番コードの最小改変または無改変で決定的に検証できるか）」の 3 軸で比較した結果、**`run-detail-deadline`** を次期 1 モデルに選定する。

### 2.1 残り 4 候補の比較

| 候補 | バグ影響度 | 状態遷移の重要度 | 接続の明確さ（本番コード改変要否） | 判定 |
| --- | --- | --- | --- | --- |
| **`run-detail-deadline`** | **高**：`GetRunDetail` が 30 秒超の正当な遅い読み取りで失敗する（issue #59）／要求打ち切りで stdio 子プロセスを初期化中・往復中に破棄し再起動ループに陥る（issue #180）／諦めた要求のタスクが鍵待ちや後続呼び出しでレーンを詰まらせる | **高**：9 action（`fixed` 有効 7 + 到達不能 2）・8 安全不変条件・2 到達条件（`recoveryAfterInitTimeout`, `slowSuccess`）。`mutants.sh` で 10 変異すべて検証済み | **最高（本番改変ゼロ・100% 決定的）**：`detached`（`detached_read.rs` L75）は既に `C: ToolCaller + Send + 'static` でジェネリック、`within_budget`（`run_detail.rs` L47）は既に `tokio::time::Instant` と `Future` を受け取る。`tokio::time::pause` 仮想時計と `Arc::strong_count(&handle)`（`detached_read.rs` L246 の先例あり）で OS 子プロセスも TCP ソケットも使わず全 17 状態変数を決定的に照合できる。さらに `frontend/web/src/grpc/client.ts`（L168）の `RUN_DETAIL_DEADLINE_MS` を読み込み、Rust/TS 間の期限順序まで機械検証できる | **採用** |
| `mcp-http-session` | **最高**：セッションリーク・重複書き込み・誤 `Unknown`（`WriteLedger` 汚染） | **最高**：6 action・6 不変条件・並行 6 要求 | **低（本番 seam 導入が必要）**：`HttpReadHandle::tools_call`（`http.rs` L515-L568）が `ensure_session` → `call_once` → 読み取り I/O リトライ（L533）→ 404 `forget` → `ensure_session` → `call_once` を単一 `async fn` に畳み込んでいる。さらに `NotSent`（L324-L325）は `hyper` の `error.is_connect()`（TCP `ECONNREFUSED`）のみで発火するため、fake サーバー停止中に `call_once` 1 回目と 2 回目の間へ `start` を割り込ませられず、同一ポート再バインドのフレーク要因も抱える | 次期以降（seam 設計後） |
| `backend-shutdown-deadline` | **高**：launchd の 20 秒 SIGKILL 超過による takt-mcp セッション残留（issue #364） | **高**：7 action・6 不変条件・8 到達条件 | **低**：`main.rs`・`poller_stop.rs`・`registry.rs`・`http.rs` の 4 モジュール横断。`shutdown_within`（`registry.rs` L488）が実 `hyper` HTTP `DELETE`（`http.rs` L244）と stdio `child.kill()` を並列駆動するため、`tokio::time::pause` による 1 秒刻み `tick` と実ソケット／子プロセス I/O の同期に重い抽象化 seam が要る | 後回し |
| `mcp-child-process` | **中〜高**：stdio 子プロセスのリーク・dirty 再利用・温め失敗時のバックオフ誤発火（issue #279） | **高**：15+ action・16 不変条件 | **低**：`McpClient`（`client.rs` L275-L291）が `tokio::process::Command::spawn`・`kill_on_drop(true)` に直接依存し、さらに `next_spawn_at`（L282）が `std::time::Instant`（Tokio 仮想時計ではない）を使用しているため、子プロセス seam と時計 seam の本番導入が必須 | 後回し |

### 2.2 選定理由の要約

1. **残り 4 仕様の中で唯一、本番コード無改変かつ 100% 決定的に接続できる**：`detached_read.rs` の `detached<C: ToolCaller + Send + 'static>` と `run_detail.rs` の `within_budget` がすでにクリーンな抽象境界を持っており、仮想時計（`start_paused(true)`）と `oneshot` ゲートだけで全遷移を決定的にリプレイできる。OS 子プロセス・TCP ポート・実時間 sleep を一切使わないため `quint-mbt` CI でのフレーク要因がゼロである。
2. **既存の単体・PBT を超える統合検証になる**：既存テストは `detached_read.rs` L181-L273（`detached` 単体の PBT）と `run_detail.rs` L414-L445（`within_budget` 単体の PBT）に分かれているが、両者と本番定数 `RUN_DETAIL_BUDGET`（45 秒）・`frontend/web/src/grpc/client.ts` の `RUN_DETAIL_DEADLINE_MS`（50 秒）を組み合わせて、`ensure_started`（初期化 1 回限り）→ `CALLS = 3` 回の `call_tool` → 期限超過 → 切り離し継続 → 後続要求のキュー待ち・回復（`recoveryAfterInitTimeout`）・30 秒超の遅い成功（`slowSuccess`）を一気通貫で仕様と照合するテストはまだ存在しない。
3. **2 件の既存 issue（#59・#180）と 2 件のレビュー指摘（設計レビュー指摘 1・Devin Review 指摘）をすべて機械的に守れる**：`runDetailDeadline.qnt` の 8 安全不変条件はすべて過去の実不具合・レビュー指摘に直結しており、回帰防止の価値が高い。

---

## 3. 仕様と本番コードの 1 対 1 対応表

対象仕様：`specs/quint/run-detail-deadline/runDetailDeadline.qnt`（`--main=fixed`, `WEB_DEADLINE = 50, BUDGET = 45, DETACH = "call", CHECK_WAITER = true`, L496-L498）

### 3.1 定数・型・状態変数の対応

| Quint 仕様（`runDetailDeadline.qnt`） | 本番コード（ファイル名・行番号） | 対応・観測方法 |
| --- | --- | --- |
| `WEB_DEADLINE = 50`（L30, L497） | `frontend/web/src/grpc/client.ts` L168：`export const RUN_DETAIL_DEADLINE_MS = 50_000;` | ドライバ初期化時に `../frontend/web/src/grpc/client.ts` から `RUN_DETAIL_DEADLINE_MS` を解析し、`Duration::from_millis(...)` として外側の `tokio::time::timeout(web_deadline, ...)` に適用する（Rust/TS 間の定数ドリフトも検出） |
| `BUDGET = 45`（L31, L497） | `backend/src/grpc/mod.rs` L94：`pub const RUN_DETAIL_BUDGET: std::time::Duration = std::time::Duration::from_secs(45);` | `within_budget(started_at + RUN_DETAIL_BUDGET, &run_slug, ...)` へ本番定数をそのまま渡す |
| `CALL_TIMEOUT = 15`（L36）, `CALLS = 3`（L37） | `backend/src/mcp/tools/mod.rs` L79（stdio 経路の `request_timeout: Duration::from_secs(15)`）, `backend/src/grpc/resolve.rs` L185-L206（`read_remote_run_detail` の 3 呼び出し）。注：`backend/src/grpc/mod.rs` L89 の `READ_TIMEOUT = 15s` は HTTP 経路の 1 呼び出し期限であり、L95 の `assert!(3 * READ_TIMEOUT <= RUN_DETAIL_BUDGET)` の根拠にも使われる | `detached` に渡す `read` クロージャ内で `AwaitedCaller::call_tool` を `CALLS = 3` 回ループ呼び出しする |
| `INIT_TIMEOUT = 60`（L35） | `backend/src/mcp/client.rs` L242：`const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(60);` | 仕様が生成する `initD ∈ 1..=59` をドライバがそのまま受ける |
| `OpPhase = OpNone \| OpInit \| OpCalling`（L40）, `opPhase`（L55） | `backend/src/grpc/detached_read.rs` L51（`ensure_started`）→ L57（`call_tool`）→ 完了/中断（`AwaitedCaller` drop） | `FakeToolCaller` 共有状態で観測：`ensure_started` 待機中は `OpInit`、`call_tool` 待機中は `OpCalling`、それ以外は `OpNone` |
| `now: int`（L48） | `tokio::time::Instant::now()`（仮想時計 `start_paused(true)`） | `origin` からの経過秒 `Instant::now().duration_since(origin).as_secs() as i64` を直接投影 |
| `procReady: bool`（L50） | `McpClient::process.is_some()` 相当（`backend/src/mcp/client.rs` L277） | `FakeToolCaller` 共有状態の `proc_ready: bool`（`ensure_started` 完了時に `true`） |
| `spawns: int`（L52） | `McpClient::spawn` 呼び出し回数（`backend/src/mcp/client.rs` L425 `async fn spawn`、`start` からの呼び出しは L406） | `FakeToolCaller::ensure_started` で `!proc_ready` のときに起動した回数 |
| `killedByCancel: bool`（L54） | `detached`（`detached_read.rs` L85）が `tokio::spawn` で切り離すことにより、要求打ち切りで進行中の `ensure_started` / `call_tool` future が drop されないこと | `FakeToolCaller::ensure_started` / `call_tool` 内に `DropGuard` を置き、完了前に future が drop されたら `killed_by_cancel = true`（かつ `op_phase = OpNone`, `proc_ready = false`）を記録 |
| `opEventAt: int`（L57） | 進行中の `ensure_started` / `call_tool` が完了する仮想時刻 | ドライバが `initD` / `callD` を受け取った時点で `now + initD` / `now + callD` を記録（`OpNone` 遷移時は前値を保持し L231/L270/L278 と一致させる） |
| `opCallsLeft: int`（L58） | `read` クロージャ内の残り `call_tool` 回数（`3 → 2 → 1 → 0`） | `read` クロージャが共有状態へ直接書き込む残り回数 |
| `opOrphan: bool`（L60） | `AwaitedCaller::awaited()` の反転（`detached_read.rs` L39-L41：`self.waiter.strong_count() == 0`） | `op_phase != OpNone` かつ進行中 op の呼び出し元要求が終了済み（`!caller_alive`）であるかを直接投影 |
| `reqCount: int`（L61）, `reqActive: bool`（L62）, `reqStartedAt: int`（L63） | 進行中の `GetRunDetail` RPC（`backend/src/grpc/mod.rs` L494-L509） | ドライバの `active_req: Option<ActiveReq>` と累積開始数 `req_count`・直近開始時刻 `req_started_at` |
| `reqQueued: bool`（L65） | `detached` タスクが `handle.lock_owned()`（`detached_read.rs` L87）で鍵待ち中か | 進行中要求の `detached` タスクがまだ op 実行（`OpInit`/`OpCalling`）に入っていない状態（`req_active && !active_req_running`） |
| `reqFoundReady: bool`（L67） | 要求開始時点のスナップショット（`procReady && opPhase == OpNone && waitingTasks == 0`） | `startRequest` 時に観測した `proc_ready && op_phase == OpNone && waiting_tasks == 0` を保持 |
| `outcomes: List[Outcome]`（L43, L68） | `within_budget`（`run_detail.rs` L47-L62）および外側 `web_deadline` の戻り値 | 実戻り値から直接生成：`Ok(Ok(()))` → `"Ok"`、`Ok(Err(Status::DeadlineExceeded))` → `"BackendDeadline"`、`Err(_elapsed)` → `"WebDeadline"`。`elapsed` は実仮想時計の `(Instant::now() - req_started_at).as_secs()` |
| `waitingTasks: int`（L70） | `handle.lock_owned()` を待つ `detached` タスク数（`detached_read.rs` L86-L89） | `Arc::strong_count(&handle) - 1 - usize::from(op_phase != OpNone)` から直接観測（`detached_read.rs` L246 と同一手法） |
| `abandonedOps: int`（L72） | 要求終了後に鍵を取得して `read` クロージャを開始してしまったタスク数（`detached_read.rs` L88, L91 が防止） | `read` クロージャ冒頭で呼び出し元要求が既に終了済みなら `abandoned_ops += 1` を記録 |
| `orphanCalls: int`（L74） | 要求終了後に新しく始まった `call_tool` 回数（`detached_read.rs` L52-L56 が防止） | `FakeToolCaller::call_tool` 冒頭で呼び出し元要求が既に終了済みなら `orphan_calls += 1` を記録 |

### 3.2 関数・状態遷移・ガードの対応

| Quint 仕様（`runDetailDeadline.qnt`） | 本番コード（ファイル名・行番号） | 整合性 |
| --- | --- | --- |
| `DETACH = "call"` の要求切り離し（L124-L128） | `backend/src/grpc/detached_read.rs` L85-L95：`tokio::spawn(async move { ... })` と `receiver.await`（L96） | 完全一致。要求 future が `within_budget` で drop されても spawn 済みタスクは中断されず、`ensure_started` / 進行中 `call_tool` は最後まで進む |
| `CHECK_WAITER = true` の鍵待ち中止（L116, L193-L195） | `backend/src/grpc/detached_read.rs` L86-L93：`tokio::select! { client = handle.lock_owned() => client, () = sender.closed() => return }` および L91 `if sender.is_closed() { return; }` | 完全一致。要求が drop されて `receiver` が消えると `sender.closed()` が発火し、鍵を取らずにタスク終了する（`Arc::strong_count` も即減る） |
| `opOrphan` 時の新規 `call_tool` 拒否（L229-L233, L258-L275） | `backend/src/grpc/detached_read.rs` L51-L57：`AwaitedCaller::call_tool` が `self.client.ensure_started().await?` の直後に `if !self.awaited()` を検査し、`TransportError::NotSent` を返して `self.client.call_tool` を呼ばない | 完全一致。初期化中に要求が諦めても初期化は完了させ（`procReady = true`）、最初の `call_tool` には進まない。呼び出し 1・2 回目中に諦めた場合も進行中の 1 回だけ終えて次の `call_tool` を断る |
| `budgetExpires`（L298-L303） | `backend/src/grpc/run_detail.rs` L47-L62：`within_budget` の `tokio::time::timeout_at(deadline, work)` → `Status::deadline_exceeded` | 完全一致。`timeout_at` は内側の `work` を先に poll する（L45-L46）ため、期限ちょうど（`now == opEventAt == reqStartedAt + BUDGET`）に終わる `callDone` が先に選ばれた場合も `Ok` を返せる |
| `BUDGET < WEB_DEADLINE`（L497 の `fixed` import 定数値；L415 の `backendAnswersFirst` がその帰結を検査する） | `backend/src/grpc/mod.rs` L94（`RUN_DETAIL_BUDGET = 45s`）< `frontend/web/src/grpc/client.ts` L168（`RUN_DETAIL_DEADLINE_MS = 50_000`） | 完全一致。外側の `web_deadline` より先に `within_budget` が `BackendDeadline` を返す |

---

## 4. Action / State の対応とゴースト変数・除外の根拠

### 4.1 Action 写像表（全 9 action + `init`）

`specs/quint/run-detail-deadline/mutants.sh`（L11-L14, L39-L49, L145-L176）および本設計時の `quint run --main=fixed --mbt --max-steps=60 --max-samples=100 --seed=0x59` 実測により、`fixed` では以下 7 action + `init` が到達し、`abandonedDequeue` と `webDeadlineExpires` は不変条件により到達不能（0 回）であることを確認済みである。

| `mbt::actionTaken` | `mbt::nondetPicks` | ドライバが実行する本番処理と検証内容 |
| --- | --- | --- |
| `init` | — | 単一スレッド仮想時計ランタイム（`Builder::new_current_thread().enable_time().start_paused(true)`）を初期化し、`origin = Instant::now()`、`handle = Arc::new(AsyncMutex::new(FakeToolCaller::new(shared)))`、および `RUN_DETAIL_DEADLINE_MS` の読み込み結果を設定する |
| `startRequest` | `initD: i64`, `callD: i64` | `started_at = Instant::now()`、`req_count += 1`、`req_found_ready = proc_ready && op_phase == OpNone && waiting_tasks == 0` を記録。要求 future `ReqFuture`（`tokio::time::timeout(web_deadline, within_budget(started_at + RUN_DETAIL_BUDGET, &slug, detached(handle.clone(), read_closure)))`）を構築する。<br>・**`op_phase == OpNone && waiting_tasks == 0` の場合**：`dequeue_gate` は即時通過させ、`req_fut` を 1 回 poll して `detached` タスクを起動し `drain_runtime()` で進める。`!proc_ready` なら `FakeToolCaller::ensure_started` が `OpInit` に入り `op_event_at = now + initD`、`proc_ready` なら `call_tool` が `OpCalling` に入り `op_event_at = now + callD`。<br>・**進行中 op がある場合**：`read_closure` の冒頭に `dequeue_gate: oneshot::Receiver<()>` を仕込んでおき、`req_fut` を 1 回 poll + `drain_runtime()` で `detached` タスクを `handle.lock_owned()` 待ち（`req_queued = true`）へ進める |
| `dequeue` | `initD: i64`, `callD: i64` | 待機中だった `req_queued` の `dequeue_gate` へ `()` を送信し `drain_runtime()` で進める。`read_closure` が `AwaitedCaller::call_tool` へ入り、`!proc_ready` なら `OpInit`（`op_event_at = now + initD`）、`proc_ready` なら `OpCalling`（`op_event_at = now + callD`）へ遷移し、`req_queued = false`・`waiting_tasks = 0` となる |
| `initDone` | `callD: i64` | `FakeToolCaller::ensure_started` が待つ `init_tx` へ `()` を送信し `drain_runtime()` で進める。`proc_ready = true` となり、本番 `AwaitedCaller::call_tool`（`detached_read.rs` L52-L57）が `self.awaited()` を実判定する。<br>・**`!op_orphan`（要求待機中）**：`self.client.call_tool` へ進み `OpCalling`・`op_event_at = now + callD`。<br>・**`op_orphan`（要求終了済み）**：`AwaitedCaller` が `NotSent` を返して `read_closure` が終了し `OwnedMutexGuard` を解放、`op_phase = OpNone`・`op_orphan = false` となる（後続要求が `req_queued` であっても `dequeue_gate` で停止するため、次ステップの `dequeue` より先に `OpCalling` へ進まない） |
| `callDone` | `callD: i64` | `FakeToolCaller::call_tool` が待つ `call_tx` へ `()` を送信し `drain_runtime()` で進める。<br>・**`op_calls_left > 1 && !op_orphan`**：次の `AwaitedCaller::call_tool` が開始し `op_calls_left -= 1`・`op_event_at = now + callD`。<br>・**`op_orphan`**：`op_calls_left > 1` でも次ループの `AwaitedCaller::call_tool` が `!self.awaited()` で `NotSent` を返し `read_closure` 終了、`op_phase = OpNone`・`op_calls_left = 0`・`op_orphan = false`。<br>・**`op_calls_left == 1 && !op_orphan`**：`read_closure` が `Ok(())` を返し `detached` の `oneshot` へ送信。続けて `req_fut` を 1 回 poll し、`within_budget` から `Ok(Ok(()))` を観測して `outcomes.push(Outcome { result: "Ok", ... })`、`req_active = false`、`op_phase = OpNone` とする |
| `budgetExpires` | — | `init_tx` / `call_tx` は送信せず、`req_fut` を 1 回 poll する。仮想時刻が `started_at + RUN_DETAIL_BUDGET` に達しているため、本番 `within_budget`（`run_detail.rs` L55-L60）が `Err(Status::deadline_exceeded)` を返すことを実観測し、`outcomes.push(Outcome { result: "BackendDeadline", ... })` を記録。直後に `req_fut` を drop（`waiting: Arc<()>` と `receiver` を解放）して `drain_runtime()` を呼び、`op_phase != OpNone` かつ `!was_queued` なら `op_orphan = true` とする（`was_queued` なら `sender.closed()` により `detached` タスクが鍵を取らず終了し `waiting_tasks` が 0 になる） |
| `advance` | `gap: i64` | `runDetailDeadline.qnt`（L321-L325）と同じ次イベント時刻 `next_at = min(op_next, req_next)` を計算し、`tokio::time::advance(Duration::from_secs((next_at - now) as u64))` で仮想時計のみ進める。`req_fut` は `tokio::spawn` せずドライバ内に保持しているため、同時刻タイ（`now == opEventAt == reqStartedAt + BUDGET`）でも次ステップが `callDone` か `budgetExpires` かに応じて poll 順を決定的に制御できる |
| `stutter` | — | no-op（`req_active == false && op_phase == OpNone && req_count == 3 && waiting_tasks == 0` であることを確認） |
| `abandonedDequeue` | `initD`, `callD` | `fixed`（`CHECK_WAITER = true`）では到達不能（`switch!` で `unreachable!`） |
| `webDeadlineExpires` | — | `fixed`（`BUDGET = 45 < WEB_DEADLINE = 50`）では到達不能（`switch!` で `unreachable!`） |

### 4.2 State 投影とゴースト変数・除外の扱い（先例付き）

本モデルでは、`runDetailDeadline.qnt` の**全 17 状態変数すべてを `RunDetailDeadlineState`（`impl State<RunDetailDeadlineDriver>`）へ投影し、毎ステップ完全一致検証にかける（除外フィールドは 0 件）**。

- **本番コードの観測値から直接投影する変数（13 件）**：`now`（Tokio 仮想時計）、`procReady`・`spawns`・`killedByCancel`・`opPhase`・`opCallsLeft`・`opOrphan`（`FakeToolCaller` / `DropGuard` / `read` クロージャ）、`reqActive`・`reqQueued`・`outcomes`（`within_budget` / `web_deadline` 実戻り値）、`waitingTasks`（`Arc::strong_count(&handle)`）、`abandonedOps`・`orphanCalls`（`detached` / `AwaitedCaller` のガード突破検知カウンタ）。
- **環境入力・スナップショットをドライバが保持する変数（4 件）**：`opEventAt`（`nondetPicks` の `initD`/`callD` から決まる次イベント時刻）、`reqCount`・`reqStartedAt`・`reqFoundReady`（要求開始時の記録）。
- **既存 Rust / TS 側の先例との整合**：
  - Rust 側の `write_ledger_mbt_tests.rs`（L60-L68：`applied` カウンタと `attempts` の環境状態をドライバが保持しつつ `ledger` を本番 `WriteLedger` から直接投影）および `refresh_mbt_tests.rs`（L75-L99：全 11 状態変数を除外なしで完全投影）と同一の規律である。
  - TS 側の `state-stream-watchdog.mbt.test.ts`（`docs/design/quint-connect.md` L201：`witness*` 専用カウンタのみ除外し観測可能な実状態と不変条件を照合）とも矛盾しない（`runDetailDeadline.qnt` には `witness*` 状態変数が無く、到達条件はすべて既存状態変数 `spawns`・`outcomes` 上の述語で定義されている）。

### 4.3 `fixed`（`BUDGET = 45`）における `reqQueued` 期限切れの数理的境界と補完テスト

`runDetailDeadline.qnt` の `fixed`（`BUDGET = 45`, `INIT_TIMEOUT = 60`, `CALL_TIMEOUT = 15`）では、`initD <= INIT_TIMEOUT - 1 = 59`・`callD <= CALL_TIMEOUT - 1 = 14`（L395-L396）のため、先行要求が `budgetExpires`（45 秒）で終了した時点で残っている初期化時間は最大 `59 - 45 = 14` 秒、残っている呼び出し時間は最大 `14` 秒である。したがって後続要求が鍵待ち（`reqQueued == true`）で待たされる時間は最大 14 秒（`< BUDGET = 45`）となり、**`fixed` のトレース上では `reqQueued == true` 中の `budgetExpires` は数理的に 0 回**である（本設計時の 100 トレース実測でも `0` 件、かつ `specs/quint/run-detail-deadline/mutants.sh` L60 の `M08` が `CHECK_WAITER = false` を検出するために `BUDGET = 15` へ引き下げている事実と完全に一致する）。

このため、同一テストファイル `run_detail_deadline_mbt_tests.rs` 内に以下 2 本を並置する：
1. **主 MBT テスト（`mbt_detached_read_and_within_budget_match_run_detail_deadline_spec`）**：`#[quint_run(..., main = "fixed", max_samples = 100, max_steps = 60, seed = "0x59")]` により全 7 有効 action・両 witness（`recoveryAfterInitTimeout`, `slowSuccess`）・本番定数 `RUN_DETAIL_BUDGET`（45s）と `RUN_DETAIL_DEADLINE_MS`（50s）の整合を検証。
2. **補完テスト（`mbt_detached_read_cancels_queued_waiter_before_lock_acquisition`）**：短い予算（`budget = 10s`、先行保持 `20s`）で本番の `within_budget` + `detached` を仮想時計上で駆動し、鍵待ち中に期限切れになった要求が `sender.closed()`（`detached_read.rs` L88, L91）で即座に離脱し、`waitingTasks` が `0` に戻って `abandonedOps == 0` を保つことを直接検証する（変異 V7 を確実に検出するため）。

---

## 5. MBT ドライバ構成

### 5.1 テストファイル配置とモジュール接続（本番コード改変ゼロ）

- **新規テストファイル**：`backend/src/grpc/run_detail_deadline_mbt_tests.rs`
- **モジュール宣言の追加（1 箇所のみ）**：`backend/src/grpc/mod.rs` 末尾（L1082 の後）に以下を追加する。
  ```rust
  #[cfg(all(test, feature = "quint-mbt"))]
  mod run_detail_deadline_mbt_tests;
  ```
- **可視性への影響ゼロ**：`detached`（`detached_read.rs` L75）、`AwaitedCaller`（`detached_read.rs` L33）、`within_budget`（`run_detail.rs` L47）はいずれも `pub(super)` であり、`RUN_DETAIL_BUDGET`（`grpc/mod.rs` L94）は `pub const`、`READ_TIMEOUT`（`grpc/mod.rs` L89）は `grpc` モジュール内可視であるため、`backend/src/grpc/mod.rs` の子モジュールとして配置すれば本番コードの可視性変更・テスト用フック追加は一切不要である。
- **既存カバレッジ・通常テストへの非干渉**：
  - `#[cfg(all(test, feature = "quint-mbt"))]` により通常の `cargo test --workspace`（`make done`）からは完全に除外される。
  - ファイル名末尾が `_tests.rs` のため、`Makefile`（L75）の `cargo llvm-cov --ignore-filename-regex '...|_tests\.rs$'` によりカバレッジ集計からも自動除外される。

### 5.2 モック / スタブ境界

| 層 | 実コードを使う部分 | テストダブル / 境界 |
| --- | --- | --- |
| 期限境界（Backend） | `backend/src/grpc/run_detail.rs` の `within_budget`（L47-L62）と `backend/src/grpc/mod.rs` の `RUN_DETAIL_BUDGET`（L94） | なし（本番実装・本番定数をそのまま呼び出す） |
| 切り離し・鍵待ち・孤立ガード | `backend/src/grpc/detached_read.rs` の `detached`（L75-L101）と `AwaitedCaller`（L33-L68） | なし（本番実装をそのまま呼び出す） |
| 期限境界（Web 定数） | `frontend/web/src/grpc/client.ts` L168 の `RUN_DETAIL_DEADLINE_MS` | ファイルから `export const RUN_DETAIL_DEADLINE_MS = <数値>;` を読み取り、外側 `tokio::time::timeout` の期限に使用（解析失敗時は panic） |
| 子プロセス I/O（`ToolCaller`） | `backend/src/mcp/client.rs` の `ToolCaller` トレイト（L171-L193） | `FakeToolCaller`：`ensure_started` / `call_tool` で `oneshot::Receiver<()>` を待ち、`initDone` / `callDone` ステップでのみ完了させる。`DropGuard` により未完了 drop（`killedByCancel`）を検出 |
| 時刻進行 | Tokio の `tokio::time::Instant` / `timeout_at` / `timeout` | `tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true)` + `tokio::time::advance`（実時間待ち 0 ms） |

### 5.3 `quint-mbt` CI と `Makefile` への組み込み方

- **`Makefile`（L104-L108）**：変更不要。既存の `quint-mbt` ターゲットが
  `PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt`
  を実行するため、テスト関数名を `mbt_...` とするだけで自動実行対象に含まれる。
- **`.github/workflows/ci.yml`（L151-L205）**：変更不要。`quint-mbt` ジョブはすでに `make quint-mbt` を実行し、`required-ci`（L185, L202）の必須チェックに昇格済みである。
- **ドキュメント同期（実装 PR 時の更新対象）**：実装 PR で `docs/design/quint-connect.md`（L236-L249 の Phase 3 表）と `specs/quint/run-detail-deadline/README.md`（L5 の「機械的にはつながっていません」）を「導入済み」へ更新する。

---

## 6. 壊した実装で確実に失敗することを確認する検証計画

### 6.1 `max_samples` / `seed` の到達性実測と確認手順

本設計時点で `quint 0.32.0`（Rust evaluator）により `specs/quint/run-detail-deadline/runDetailDeadline.qnt`（`--main=fixed`, `--max-steps=60`, `--max-samples=100`, `--n-traces=100`, `--seed=0x59`）の `--mbt` 出力を実測し、以下を確認済みである：

- **全 7 有効 action + `init` の到達実測（100 トレース）**：
  - `init=100`, `startRequest=300`, `advance=940`, `initDone=100`, `callDone=782`, `budgetExpires=61`（うち初期化中 `duringInit=true` が 27 回、呼び出し中 `OpCalling` が 34 回）, `dequeue=45`, `stutter=3772`
  - 到達不能 2 action：`abandonedDequeue=0`, `webDeadlineExpires=0`
- **両 witness の到達実測（100 トレース）**：
  - `recoveryAfterInitTimeout`：27 / 100 トレース
  - `slowSuccess`（30 秒超で成功）：49 / 100 トレース

実装 PR 時に仕様やパラメータを変更した場合は、以下の手順で到達性を再確認する：

```sh
work=$(mktemp -d)
./node_modules/.bin/quint run specs/quint/run-detail-deadline/runDetailDeadline.qnt \
  --main=fixed --max-steps=60 --max-samples=100 --n-traces=100 \
  --mbt --out-itf="$work/t_{seq}.itf.json" --seed=0x59
jq -r '.states[]."mbt::actionTaken"' "$work"/t_*.itf.json | sort | uniq -c
rm -rf "$work"
```

### 6.2 壊した実装（変異 V1〜V7）の検証計画

実装 PR の完了前に、**本番コードの守りを 1 箇所ずつ一時的に壊して MBT テストを実行し、全 7 件で期待どおり非 0 終了（失敗）すること**を実測確認してから元に戻す（`specs/quint/run-detail-deadline/mutants.sh` L52-L63 の M01〜M10 に対応）。

| # | 一時的に壊す本番コード（ファイル・行番号） | 再現する不具合（対応する仕様不変条件 / `mutants.sh`） | MBT で期待される失敗内容 |
| --- | --- | --- | --- |
| V1 | `backend/src/grpc/mod.rs` L94：`RUN_DETAIL_BUDGET` を `Duration::from_secs(55)`（`> WEB_DEADLINE = 50s`）へ広げる | Backend 総上限が Web deadline より長い（`backendAnswersFirst` 違反 / `M01`） | `budgetExpires`（45s 時点）で `within_budget` がタイムアウトせず `Pending` のままになり、`outcomes` の `"BackendDeadline"` 不一致で即座に失敗する |
| V2 | `backend/src/grpc/mod.rs` L94：`RUN_DETAIL_BUDGET` を `Duration::from_secs(30)`（`< 3 * 15s`）へ縮める（※ L95 の `const` assert も一時コメントアウト） | issue #59 の再発：30 秒超の正当な遅い読み取りが総上限で打ち切られる（`readyReadsWithinCallTimeoutsSucceed` 違反 / `M02`） | `slowSuccess` 経路（100 トレース中 49 回到達）で `within_budget` が `Status::deadline_exceeded` を返し、`outcomes` が `"Ok"` ではなく `"BackendDeadline"` となって失敗する |
| V3 | `backend/src/grpc/detached_read.rs` L52-L56：`AwaitedCaller::call_tool` の `if !self.awaited() { return Err(...); }` を削除する | Devin Review 指摘の再発：要求に諦められた孤立 op が初期化完了後や呼び出し 1・2 回目完了後に次の `call_tool` を始めてしまう（`noCallsAfterAbandon` 違反 / `M09`, `M10`） | `budgetExpires` 後の `initDone`（27 回到達）または `callDone`（34 回到達）で `FakeToolCaller::call_tool` が呼ばれ、`orphanCalls`（`1 != 0`）および `opPhase`（`OpCalling != OpNone`）不一致で即座に失敗する |
| V4 | `backend/src/grpc/detached_read.rs` L85-L96：`detached` の `tokio::spawn` を外し、呼び出しタスク内で直接 `handle.lock_owned().await` と `read(...)` を実行する | issue #180 の元のバグ：要求打ち切りで進行中の初期化・呼び出し future が drop され子プロセスが破棄される（`noKillByCancel` / `spawnsOnce` 違反 / `M03`, `M04`） | `budgetExpires` で `req_fut` が drop された瞬間に `DropGuard` が発火し、`killedByCancel`（`true != false`）および `opPhase`（`OpNone != OpInit/OpCalling`）不一致で即座に失敗する |
| V5 | `backend/src/grpc/run_detail.rs` L55：`within_budget` の `tokio::time::timeout_at(deadline, work).await` を `Ok::<_, ()>(work.await)` に置き換えてタイムアウトを無効化する | Backend 総上限が効かない（`requestsAreBounded` / `backendAnswersFirst` 違反 / `M06`） | `budgetExpires` ステップで `req_fut` が `Pending` のまま完了せず、即座に失敗する |
| V6 | `frontend/web/src/grpc/client.ts` L168：`RUN_DETAIL_DEADLINE_MS` を `30_000`（旧値 `DEFAULT_UNARY_DEADLINE_MS`）へ戻す | issue #59 の Web 側期限逆転（`backendAnswersFirst` / `readyReadsWithinCallTimeoutsSucceed` 違反 / `current`・`detachOnly`） | 30 秒超の `callDone` または 45 秒の `budgetExpires` で外側 `web_deadline` が先に発火し、`outcomes` が `"WebDeadline"` となって不一致で失敗する |
| V7 | `backend/src/grpc/detached_read.rs` L86-L93：`tokio::select!` の `() = sender.closed() => return` および `if sender.is_closed() { return; }` を外し、`let client = handle.lock_owned().await;` に戻す | 設計レビュー指摘 1 の再発：要求に諦められたタスクが鍵待ちに残り、鍵が空いた後に誰も待っていない読み取りを始める（`waitingTasksBoundedByWaiters` / `noReadsForAbandonedWaits` 違反 / `M08`） | §4.3 の補完テスト `mbt_detached_read_cancels_queued_waiter_before_lock_acquisition` で、10s 期限切れ後も `waitingTasks == 1` のまま残り、20s の鍵解放後に `abandonedOps == 1` となって確実に失敗する |

### 6.3 検証実行手順（実装 PR 時のコマンド）

```sh
# 1. 正常系：新規 MBT テスト 2 本および全 quint-mbt スイートの通過確認
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- run_detail_deadline_mbt
make quint-mbt

# 2. V1〜V7 の各変異を 1 件ずつ適用し、上記コマンドがすべて非 0 で失敗することを実測確認する
#    ※ 確認後は git checkout -- backend/src/ frontend/web/src/ で必ず元に戻す

# 3. 通常ビルド・テスト・カバレッジへの非干渉確認
make done
```
