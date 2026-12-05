# 設計：`quint-connect` 低優先モデル接続 — `mcp-child-process`

`specs/quint/` 配下の全 16 仕様と既存 MBT ドライバを照合したうえで、quint-connect 本格展開の残りである低優先 3 モデルのうち **`mcp-child-process`**（`specs/quint/mcp-child-process/childProcess.qnt`）を対象に、takt-mcp の子プロセスの起動・所有・往復・打ち切り・破棄を実コードへ機械接続するための上流設計書である。接続先は `backend/src/mcp/client.rs` の `McpClient` と、鍵なし書き込みの切り離し実行を持つ `backend/src/grpc/write_ledger.rs` である。

基準コミット：`9c4c270`（`origin/main`）

実装は後続 PR で行う。本設計では `backend/` と `specs/quint/` を変更しない。`.qnt` 仕様も変更しない（判断と代替案は §9）。

---

## 1. 一次資料照合とタスク指定の写像訂正

### 1.1 仕様の構造

`childProcess.qnt`（852 行）は、1 つの `McpClient` に対する最大 5 件の操作（`OP_IDS = 0.to(4)`）、最大 2 回の `shutdownClient`、論理時刻 `0..7` を扱う。モジュールは 3 つで、`current`（`TAKE_DURING_REQUEST=true`, `WARMUP_RETRY=true`, `DETACH_UNKEYED_WRITE=true`）が現在のコードに対応する（L827-L833）。

- 状態変数：`client`（`slot`, `lockedBy`, `consecutiveFailures`, `nextSpawnAt`）、`children`、`nextChildId`、`ops`、`now`、`shutdownCalls`、`audit`（L95-L101）。
- action は 15 個と `init`：`arrive(id, kind)`、`acquireLock(id)`、`startAlreadyRunning(id)`、`startBlockedByBackoff(id)`、`failSpawnImmediate(id)`、`beginSpawn(id)`、`completeSpawn(id)`、`failSpawnInit(id)`、`beginRequest(id)`、`completeExchange(id)`、`completeExchangeToolError(id)`、`failExchange(id)`、`cancelCaller(id)`、`shutdownClient`、`advanceTime`（L274-L635）。
- 安全不変条件は 16 個（`safety`, L756-L773）、進行条件（witness）は 12 個（L775-L824）。
- `audit` は不変条件と witness の集計専用のゴースト状態であり、本番コードに対応する状態を持たない（L70-L87）。したがって MBT の状態投影からは除外する（§4.3）。

### 1.2 仕様 README と現在のコードの対応

仕様 README（`specs/quint/mcp-child-process/README.md` L29-L51）の対応表は基準コミットより前の行番号を含むため、現在の `client.rs` / `write_ledger.rs` の行番号で要点を引き直す。

| 仕様の要素 | 現在のコード（行番号） | 整合性の要点 |
| --- | --- | --- |
| `ClientState`（`slot`, `consecutiveFailures`, `nextSpawnAt`） | `client.rs` L275-L291（`McpClient` の `process`, `consecutive_spawn_failures`, `next_spawn_at`） | `slot` は `process.is_some()` と子プロセス ID、`lockedBy` は `registry.rs` L102 の `ClientHandle = Arc<AsyncMutex<McpClient>>` の排他取得に対応する |
| `OnSpawnFailure` / `shouldBackoffOnFailure` | `client.rs` L293-L300、L396-L423（`start`） | `BackOff` のときだけ `consecutive_spawn_failures` を増やし `next_spawn_at` を設定する |
| `backoffDelay` | `client.rs` L251-L252、L262-L268（`spawn_backoff`） | 1〜3 回は 5/10/20 秒（1/2/4 単位）でモデルと一致する。4 回目は実装 40 秒（8 単位）に対しモデル 4 単位で食い違う（§3.7）。モデルは 1, 2, 4 単位で頭打ちする |
| `warm_up` / `WARMUP_RETRY` | `client.rs` L353-L355（`warm_up` → `start(Retry)`） | 温めの起動失敗は `next_spawn_at` を設定しない。呼び出し元は `poller.rs` L626 |
| `ensure_started` / 呼び出し経路の `BackOff` | `client.rs` L392-L394、L362-L368（`call_tool`） | 呼び出し経路の起動失敗は抑制を始める。`WriteSource::connect` も `ensure_started` を通る |
| `startAlreadyRunning` | `client.rs` L397-L399 | `process.is_some()` なら即 `Ok(())` |
| `startBlockedByBackoff` | `client.rs` L400-L405 | `next_spawn_at` 未満なら `TransportError::Backoff` を返し、起動しない |
| `failSpawnImmediate` / `beginSpawn` / `completeSpawn` / `failSpawnInit` | `client.rs` L406-L422（`start` の `match self.spawn()`）、L425-L461（`spawn`） | `spawn` は `kill_on_drop(true)`（L439）と `command.spawn()`（L440）を持ち、初期化完了まで `self.process` に入れずローカル変数が所有する。失敗時はローカルの `process` が `kill_on_drop` で破棄される |
| `beginRequest` / `completeExchange` / `failExchange` | `client.rs` L468-L483（`request`）、L494-L502（`exchange`）、L504-L536（`exchange_until_reply`） | `request` は `self.process.take()` で子プロセスを外して往復し、成功時だけ `self.process = Some(process)` に戻す。失敗時は戻さず drop して `kill_on_drop` で終了させる |
| `completeExchangeToolError` / `writeRecorded` | `client.rs` L553-L576（`extract_tool_text` の `isError`）、`writes.rs` L110-L123（`answered?` の後だけ `lane.record_write()`） | 輸送成功でも `isError` は道具エラーであり、子プロセスは破棄せず返し、書き込みは記録しない |
| `shutdownClient` | `client.rs` L376-L380、`registry.rs` L488-L508（`shutdown_within`）、L500（`client.lock().await.shutdown()`） | `process.take()` で取り出せたときだけ `child.kill()` する。空なら何もしない |
| `cancelCaller`（切り離しなし） | `client.rs` L439（`kill_on_drop`）、L470（`take`） | future の drop で所有中の `process` が drop され、1 回だけ終了する |
| `OpKind::{UnkeyedWrite, KeyedWrite}` の切り離し | `write_ledger.rs` L141-L146（`UnkeyedWrite` の `key = None` 経路の `tokio::spawn`）、L164-L182（`KeyedWrite` の `key = Some` 経路の `tokio::spawn` と `wait(receiver)`） | 呼び出し側の future が落ちても、spawn 済みの書き込みタスクは最後まで進む |

### 1.3 タスク指定の写像訂正

一次資料を照合した結果、次の 4 点を訂正する。いずれも本設計の seam の形を変える。

1. **`std::time::Instant` ではなく `tokio::time::Instant`**：`docs/design/quint-connect-mcp-http-session-endpoint.md` L38・L55 と `docs/design/quint-connect-run-detail-deadline.md` L54 は `next_spawn_at` を `std::time::Instant` と書くが、現在の `client.rs` は `tokio::time::Instant` を import し（L16）、`next_spawn_at` の型も `Option<Instant>`（L282）、比較も `Instant::now()`（L400-L401, L417）である。したがって「Tokio 仮想時計ではないので時計 seam が必須」という理由は成り立たない。ただし、`tokio::time::pause()` は実 OS 子プロセスの I/O 待ちの間にも時計を進めうるため、実プロセスを駆動する MBT ではグローバル時計を止めない。注入可能な時計 seam は必要である（§3.7）。
2. **`termination.rs` は対象外**：`docs/design/quint-connect.md` L250 は低優先 3 モデルの接続先をまとめて `backend/src/mcp/, termination.rs` と書くが、`mcp-child-process` の対象は `client.rs` と `write_ledger.rs` である。`termination.rs` は manager レーンの子プロセスへ `takt_finish_goal` を 1 回投函するだけで、子プロセスの所有・起動・kill を持たない。
3. **`writeRecorded` は `McpClient` のフィールドではない**：仕様の `writeRecorded` は `writes.rs` の `source.answer...().await` が成功した後（`answered?` の後）に `lane.record_write()` を呼ぶかどうかに対応する（`writes.rs` L116-L123、L193-L210、L248-L250、L266-L271）。MBT ドライバはこの 1 行の順序を写す（§3.9）。実際の `writes.rs` の入力検証と記録順序は `write_grpc_test.rs` が担う。
4. **`lockedBy` は `McpClient` のフィールドではない**：`lockedBy` は `registry.rs` L102 の `ClientHandle = Arc<AsyncMutex<McpClient>>` を誰が保持しているかに対応する。MBT ドライバは `Arc<tokio::sync::Mutex<McpClient>>` の所有権で表す（§3.8）。

### 1.4 既存テストと不足

- `backend/tests/mcp_client_test.rs` は実 `node` の mock MCP サーバ（`backend/tests/mock_mcp_server.mjs`）を使い、起動失敗・初期化失敗・タイムアウト・不正応答・打ち切り・プロセス死亡・再起動を結合的に検証する。`--spawn-log`、`--pid-file`、`--behavior`、`--initialize-delay-ms` などで観測点を持つ（L188-L214、L216-L230、L304-L320）。
- `backend/tests/write_retry_test.rs` と `backend/src/grpc/write_ledger_tests.rs` は `WriteLedger` の重複排除・打ち切り・結果不明を検証する。
- `backend/src/mcp/registry.rs` L881-L961 は `shutdown_within` を停止した時計で proptest 検証する。

不足しているのは、**15 action の順序を Quint のトレースどおりに再生し、各ステップの状態を完全一致で比べる検査**である。既存テストは個別の筋書きを固定するが、仕様のガード（`process.is_some()`、`next_spawn_at`、`take()`、`dirty`、`closeCount`）が同時に成り立つかは、たまたまその経路を踏まなければ分からない。

---

## 2. 選定理由（境界の独立性・決定性）

### 2.1 残り低優先 3 モデルの比較

| モデル | 接続先 | 境界の独立性 | 決定性 | 判定 |
| --- | --- | --- | --- | --- |
| **`mcp-child-process`** | `client.rs`, `write_ledger.rs` | **高い**：1 クライアントの状態機械。SQLite・HTTP・gRPC に依存せず、設定と OS 子プロセスと時計だけが外部 | **高い**：子プロセスはテスト用の外部プログラム、初期化と応答はファイル gate で止め、時計は注入、ロックは `Arc<Mutex>` で所有 | **採用** |
| `mcp-http-session` | `mcp/http.rs` | 中：HTTP セッションの確立・404 再確立・読み取り I/O リトライが 1 つの async 関数に畳み込まれている | 中：セッション ID と 404 のタイミングを実 HTTP で作る必要がある | 次期（seam 設計後） |
| `backend-shutdown-deadline` | `poller_stop.rs`, `mcp/registry.rs`, `mcp/http.rs`, `main.rs` | 低：4 モジュール横断と実時間の期限 | 低〜中：仮想時計と実 I/O の同期が重い | 設計済み（PR #547、`docs/design/quint-connect-backend-shutdown-deadline.md`）。本設計はその `ShutdownItem` とアイテム別 gate の考え方を子プロセスに適用する |

### 2.2 境界の独立性

`McpClient` は 1 プロジェクト分の takt-mcp 子プロセスを所有するだけの状態機械である（`client.rs` L270-L291）。子プロセスの起動・初期化・往復・破棄は `process` と `next_spawn_at` の 2 つに集約され、他の永続化やネットワーク層を持たない。`WriteLedger` もメモリ上の `Arc<Mutex<HashMap<...>>>` だけで、既に MBT パイロット（`decision-write-retry`）で決定的に駆動できることが確認されている（`backend/src/grpc/write_ledger_mbt_tests.rs`）。したがって、子プロセスの境界だけを外部プログラムと時計に切り出せば、残りは実コードのまま再生できる。

### 2.3 決定性

- 子プロセスは実 OS プロセスだが、**起動の成否は wrapper の存在**、**初期化の完了は gate ファイル**、**応答は gate ファイルと mode ファイル**、**通信失敗は exit gate** で決める。時間待ちに頼らない。
- `next_spawn_at` の判定は注入した手動時計で行う。`tokio::time::pause()` は使わない（§3.7）。
- 排他は `Arc<tokio::sync::Mutex<McpClient>>` の所有権で表し、`try_lock` で「誰も持っていない」ことを直接確かめる。
- 書き込みの切り離しは実 `WriteLedger::run` の `tokio::spawn` を通す。caller の future を abort しても内側のタスクが残ることを、実コードで確かめる。
- seed は `0x379` を選ぶ。200 トレース・35 手で全 15 action と `init` が到達することを実測した（§5）。

### 2.4 検証価値

仕様 README が扱う不具合（issue #279 / PR #379）は、往復中の打ち切りで子プロセスが残る、読みかけの子プロセスを再利用する、温めの失敗でバックオフを誤発火する、鍵なし書き込みが呼び出し側の打ち切りで止まる、という 4 種である。これらは 16 個の安全不変条件（`noChildRemainsAfterCancel`、`noOrphanAliveChild`、`atMostOneLiveChild`、`noDoubleClose`、`closedChildNotReferenced`、`noDirtyChildReused`、`idleSlotIsClean`、`warmUpFailureDoesNotStartBackoff`、`callFailureStartsBackoff`、`noSpawnDuringBackoff`、`unkeyedWriteSurvivesCallerCancel`、`keyedWriteSurvivesCallerCancel`、`writeRecordedOnlyOnSuccess`、`sentWriteCanFinish`、`lockOwnershipConsistent`、`lockHolderCanProgress`）に分かれており、個別の筋書きテストより広い組み合わせを 1 つのドライバで覆える。子プロセスのリークは backend の資源を蝕み、dirty 再利用は応答の取り違えを生むため、影響は中〜高である。

---

## 3. 子プロセス（spawn/kill/lifecycle）を抽象化する seam の設計

### 3.1 全体像

```
quint-connect  --mbt トレース（current）
        │  step(action, nondetPicks)
        ▼
┌──────────────────────────────────────────────────────────────────────┐
│ McpChildProcessDriver                                                │
│  - current_thread Runtime（enable_all）                              │
│  - Arc<tokio::sync::Mutex<McpClient>>（実コード client.rs）          │
│  - WriteLedger（実コード write_ledger.rs。書き込みの切り離し）       │
│  - ManualSpawnClock（時計 seam。§3.7）                               │
│  - children / ops / now / shutdownCalls の観測表                     │
└───────────────┬──────────────────────────────────┬───────────────────┘
                │ 実 McpClient の start / request  │ WriteLedger::run
                ▼                                  ▼
┌──────────────────────────────┐   ┌───────────────────────────────────┐
│ spawn-gate wrapper           │   │ gated write future                │
│  （存在すれば spawn 成功）   │   │  lock → ensure_started → call_tool│
└──────────────┬───────────────┘   └───────────────────────────────────┘
               │ exec node
               ▼
┌──────────────────────────────────────────────────────────────────────┐
│ backend/tests/mock_mcp_server.mjs（fake takt-mcp）                    │
│  --pid-file / --spawn-log / --calls / --control-dir                  │
│  initialize.<pid>.gate / reply.<pid>.gate / reply.<pid>.mode          │
│  exit.<pid>.gate / request.<pid>.log                                 │
└──────────────────────────────────────────────────────────────────────┘
```

### 3.2 子プロセス seam：fake takt-mcp の契約

本設計の子プロセス seam は、**本番コードに子プロセスの trait を足すのではなく、OS プロセスの境界をテスト用の実プログラムで置き換える**。理由は、検証したいコードが `Command::spawn`・`kill_on_drop`・`exchange_until_reply`・`extract_tool_text`・`request` の `take` そのものであり、子プロセスを trait で偽物にすると、その本番ロジックまで偽物に置き換わってしまうからである。実 OS プロセスを残し、その振る舞いだけを gate で制御する。

| 部品 | 契約 | 本番コードへの影響 |
| --- | --- | --- |
| `spawn-gate` wrapper | 実行可能な shell script。存在すれば `Command::spawn` が成功し、`node backend/tests/mock_mcp_server.mjs "$@"` を exec する。削除すると `spawn` が `ENOENT` で失敗する | なし（テスト資産） |
| `--pid-file` | fake が起動時に自分の PID を 1 行書く（既存） | なし |
| `--spawn-log` | fake が `start <pid> <ms>` と `ready <pid> <ms>` を追記する（既存） | なし |
| `--calls` | fake が受けた `tools/call` を JSONL で追記する（既存） | なし |
| `--control-dir` | fake が gate とログを置くディレクトリ。**ファイル名に自分の PID を含める**（`initialize.<pid>.gate` など） | 追加（テスト資産） |
| `initialize.<pid>.gate` | initialize の応答前に、このファイルが現れるまで待つ | 追加（テスト資産） |
| `reply.<pid>.gate` / `reply.<pid>.mode` | `tools/call` を受けたら `request.<pid>.log` に追記し、gate が現れるまで待つ。mode が `ok` なら通常の応答、`isError` なら `isError: true` の応答を返す | 追加（テスト資産） |
| `exit.<pid>.gate` | fake が 5ms 間隔で監視し、現れたら `process.exit(3)` する。初期化中・往復中の通信失敗を作る | 追加（テスト資産） |

gate のファイル名に PID を含めるため、ある子プロセスの gate が次の子プロセスに漏れない。ドライバは `--pid-file` から PID を読み、その PID の gate を作る。`spawn` の前に、同じディレクトリの古い gate とログを消す。

### 3.3 spawn の成否 seam

- **`failSpawnImmediate`**：driver が wrapper を削除した状態で `start` を実行する。`Command::spawn` は同期的に `Err(Spawn)` を返し、子プロセスは作られない（`client.rs` L440）。モデルの `children` に子は増えない。
- **`beginSpawn`**：wrapper を置いた状態で `start` を実行する。`spawn` が子を作り、`initialize` の応答待ちで止まる。driver は PID を観測して `children[cid] = Initializing` とし、`slot` は `NONE` のままにする。これは `spawn` が初期化完了まで `self.process` に入れないこと（`client.rs` L425-L461）に対応する。
- **`startAlreadyRunning`**：すでに `slot` がある状態で `start` を実行する。`process.is_some()` で即 `Ok(())`（L397-L399）。新しい PID が増えないことを spawn log で確かめる。
- **`startBlockedByBackoff`**：`next_spawn_at` が未来の状態で `start` を実行する。`TransportError::Backoff` が返り、子は作られない（L400-L405）。

wrapper の削除・作成は、同じ `McpClient` の設定（`config.command` は wrapper のパス）を変えずに行う。`Command::spawn` は exec の失敗を同期で返すため、単一スレッドのドライバで競合しない。

### 3.4 初期化（initialize）seam

`beginSpawn` の後、`spawn` のローカル変数 `process` が initialize の往復を持つ（`client.rs` L446-L459）。driver は次の 3 つを gate で分ける。

| action | driver の操作 | 観測 | モデルの状態 |
| --- | --- | --- | --- |
| `beginSpawn` | wrapper を置き、`start` タスクを起動。PID が出るまで待つ | `start <pid>`、`process` は `None` | `Spawning`、`heldChild = cid`、`Initializing` |
| `completeSpawn` | `initialize.<pid>.gate` を作る | `ready <pid>`、`start` が `Ok`、`slot = pid` | `Alive`、`slot = cid`、WarmUp なら `Done`・ロック解放、それ以外は `ReadyToCall`・ロック保持 |
| `failSpawnInit` | `exit.<pid>.gate` を作る | fake が終了し、`read_line` が 0 を返して `spawn` が `Err(ProcessExited)`、ローカルの `process` が drop | `Closed`（`closeCount = 1`）、`Failed`、バックオフは `kind` に従う |

`failSpawnInit` で `kill_on_drop` が実際に走るかは、PID が消えることで確かめる。`beginSpawn` の間は adapter が `McpClient` のロックを持つため、driver は `self.process` を直接は観測できない。ローカル所有は、`failSpawnInit` の後と `cancelCaller`（`Spawning`）の後に `mbt_observe()` が `None` を返すことで確かめる。途中で `self.process` に入れる変異は、これらの後で `slot` が残ることで検出する。

### 3.5 往復（exchange）seam

`McpClient::request` は `self.process.take()` で子プロセスを外し、成功時だけ戻す（`client.rs` L468-L483）。driver はこの境界をそのまま使う。

| action | driver の操作 | 観測 | モデルの状態 |
| --- | --- | --- | --- |
| `beginRequest` | adapter の送信 gate（プロセス内の `Notify`）を開ける（adapter が `call_tool` を呼ぶ） | `request.<pid>.log` に道具名。`client.process` は adapter が所有しているため、driver は `slot = NONE` を投影する | `Exchanging`、`heldChild = cid`、`slot = NONE`、`sentToTakt = true`、`dirty = true` |
| `completeExchange` | `reply.<pid>.mode = ok`、`reply.<pid>.gate` を作る | タスクが `Ok`、`slot = pid`、`dirty = false` | `Done`、`writeRecorded = true`（書き込みのみ） |
| `completeExchangeToolError` | `reply.<pid>.mode = isError`、gate を作る | `extract_tool_text` が `ToolCallError`、`slot = pid`、`dirty = false` | `Failed`、`writeRecorded = false` |
| `failExchange` | `exit.<pid>.gate` を作る | タスクが `Err(ProcessExited)`、PID が消える、`slot = NONE` | `Closed`、`Failed`、`dirty` は子とともに消える |
| `cancelCaller`（切り離しなし） | タスクを abort する | future の drop で `process` が drop、PID が消える | `Aborted`、`heldChild = NONE`、ロック解放 |
| `cancelCaller`（切り離しあり） | 外側の `WriteLedger::run` タスクだけ abort する | 内側の書き込みタスクは残り、`process` は内側が持つ | `callerCancelled = true`、phase はそのまま、`heldChild` はそのまま |

`beginRequest` の間は adapter が `McpClient` のロックを持つため、driver は `self.process` を直接は観測できない。`slot = NONE` は「往復中で adapter が子を所有している」として投影し、`cancelCaller` または `failExchange` でタスクが終わった後に、ロックを取って `mbt_observe()` が `None` を返すことを確かめる。`request` が `take()` せず `self.process.as_mut()` で借りたまま往復する変異（`check_mutations.py` の `request-borrows-child` 相当）は、この後に `slot` が残ることでモデルと不一致になる。

`completeExchangeToolError` は、fake が `isError: true` を返したときに `call_tool` が `Err(CallError::Tool)` を返すことを使う。子プロセスが `slot` に戻っていること（破棄していないこと）と、`writeRecorded` が false であることを別々に投影する。

### 3.6 kill とライフサイクルの観測

- 子プロセスの同一性は PID で表す。driver は `children: BTreeMap<cid, ChildView { pid, status, closeCount, ... }>` を持ち、`nextChildId` で cid を振る。
- `Initializing` は「PID が出て `ready` がまだ出ていない」、`Alive` は「`ready` が出て、`Closed` でない」、`Closed` は「終了指令（`kill_on_drop` / `child.kill()`）または fake の exit で PID が消えた」と投影する。
- `closeCount` は driver が観測した終了の回数である。同じ PID を二度 `Closed` にしない。`atMostOneLiveChild` は `status != Closed` の子の数を数える。
- モデルの `Closed` は「終了指令を出してクライアントの管理から外れた状態」であり、OS の `waitpid` 回収完了時刻は抽象化境界の外である（README L69）。driver は PID の消失を最大 2 秒待ち、消えなければテストを失敗させる。実コードは `kill_on_drop` と `child.kill().await` を持つため、シグナルの送信自体は実物で確かめられる。
- `cancelCaller` の drop による終了は、driver がタスクを abort した後に PID の消失を待って確かめる。`shutdownClient` は `client.shutdown()` の後で PID の消失を待つ。

### 3.7 時計 seam（`SpawnClock`）

`next_spawn_at` の判定に使う時計だけを注入可能にする。`tokio::time::pause()` は使わない。実 OS 子プロセスの stdout 待ちの間にもランタイムが idle になると時計が自動で進み、`exchange` の `timeout` が早期に発火しうるためである。

```rust
// client.rs（設計上の契約。実装 PR で確定する）
pub(crate) trait SpawnClock: Send + Sync {
    fn now(&self) -> Instant; // tokio::time::Instant
}

pub(crate) struct SystemSpawnClock;
impl SpawnClock for SystemSpawnClock {
    fn now(&self) -> Instant { Instant::now() }
}

pub struct McpClient {
    // 既存のフィールド...
    clock: Arc<dyn SpawnClock>,
}
```

- `start` の `Instant::now()`（L400-L401, L417）を `self.clock.now()` に置き換える。本番の `SystemSpawnClock` は `Instant::now()` と同じ値を返すため、挙動は変わらない。
- MBT の `ManualSpawnClock` は `base: Instant` と `offset: Duration` を持ち、`now() = base + offset` を返す。`advanceTime` は `offset += 5s` とする。
- `SpawnClock` と `ManualSpawnClock` は `pub(crate)` とし、`mcp/mod.rs` から `pub(crate) use` する。MBT ドライバは `Arc<ManualSpawnClock>` を `McpClient::with_clock` に渡し、同じ Arc を保持して `advance` と論理時刻の投影に使う。クレート外へは公開しない。
- 1 論理単位 = 5 秒 = `SPAWN_BACKOFF_BASE`（`client.rs` L251）。モデルの `backoffDelay` の 1, 2, 4 は、実コードの 5 秒、10 秒、20 秒に対応する。`MAX_TIME = 7` は 35 秒で、`SPAWN_BACKOFF_MAX = 300` 秒には達しない。
- **cf≧4 の頭打ち不整合**：モデルの `backoffDelay` は failures が 3 以上で 4 単位に頭打ちする（`childProcess.qnt` L120-L121）。実 `spawn_backoff` は `SPAWN_BACKOFF_BASE` を失敗のたびに倍にし、`SPAWN_BACKOFF_MAX = 300s` まで続ける（`client.rs` L262-L268）。1〜3 回は 5/10/20 秒（1/2/4 単位）で一致するが、4 回目は実装 40 秒（8 単位）に対しモデル 4 単位で、`now=7` の 4 回目失敗ではモデル `nextSpawnAt=11`、投影 `15` となる。`MAX_TIME=7` では 4 回目が `now=7` の上限で、5 回目はモデルの `nextSpawnAt=11` に届かないため、到達可能な不整合は cf=4 だけである（4 回失敗の並びを一時的な Quint テストで実行し、`now=7`, cf=4, `nextSpawnAt=11` を確認した）。
- **cf≦3 の保証と cf≧4 の明示失敗**：MBT ドライバは各 action の実行後、状態比較の前に `consecutiveFailures <= 3` を表明する。選定 seed `0x379`・200 トレースで観測した最大は 2 であり、この範囲では `(next_spawn_at.duration_since(base).as_secs() / 5)` の投影はモデルと一致する。cf≧4 のトレースが来た場合は、状態比較の前に「モデルの `backoffDelay` は 4 単位で頭打ち、実装の `spawn_backoff` は 8 単位」と明示して失敗させる。汎用の状態不一致にしないのは、投影のずれを実装バグと取り違えないためである。
- **cf=4 を含むトレースを採る場合**：投影側で実装の 8 単位をモデルの 4 単位へ読み替える補正を入れるか、`.qnt` の `backoffDelay` を実装に合わせて 8 単位まで延ばす（§9 の fallback。本設計では `.qnt` を変更しない）。前者を選ぶ場合は、補正が効く範囲と、`noSpawnDuringBackoff` をモデルの 4 単位で判定することを doc に明記する。
- `nextSpawnAt` の投影は `(next_spawn_at.duration_since(base).as_secs() / 5)` で行う。`None` は `-1`。この式は cf≦3 の範囲でだけ使う。
- `request_timeout` は MBT では十分大きく（例：3600 秒）設定し、実時間の `timeout` がトレースの途中で発火しないようにする。通信失敗は exit gate で作る。

### 3.8 ロック seam

- `Arc<tokio::sync::Mutex<McpClient>>` を 1 本作り、各操作の adapter が `lock_owned()` で排他を取る。モデルの `lockedBy` は、どの op の adapter が guard を持っているかで表す。
- `acquireLock` は adapter に lock gate を開け、`locked` の通知を待つ。`try_lock()` が成功する間は `lockedBy = NONE`、失敗する間は guard を持つ op の id を投影する。
- `shutdownClient` はモデルどおり `lockedBy == NONE` のときだけ呼ぶ。driver は `try_lock()` で空を確かめてから `client.shutdown()` を呼ぶ。実コードの `registry.rs` L500 は `client.lock().await.shutdown()` であり、モデルの「ロックを取ってから閉じる」に対応する。

### 3.9 書き込みの切り離し seam

書き込み（`UnkeyedWrite` / `KeyedWrite`）は、実 `WriteLedger::run` に **gate 付きの書き込み future** を渡して駆動する。`WriteLedger` の `tokio::spawn`（`write_ledger.rs` L141-L146, L164-L182）と `Ticket` の決着（L79-L109）は実コードのまま使う。

- `arrive` の直後に外側の `WriteLedger::run` タスクを 1 度 poll し、内側の `tokio::spawn` を確定させる。これにより、`WaitingLock` の段階で `cancelCaller` されても、内側の書き込みタスクは存在し続ける。
- 書き込み future は次の順で進み、各段で driver の gate を待つ：`lock_owned()` → `ensure_started()`（または `warm_up()`）→ 送信 gate → `call_tool` → 応答 gate → 成功なら記録カウンタを +1。
- **`WriteLedger::run` へ渡す鍵は `OpKind` で分ける**。`KeyedWrite` は `k{op_id}` を `IdempotencyKey` にした `Some(...)`（op ごとに一意）を渡し、`UnkeyedWrite` は `None` を渡す。`None` が `write_ledger.rs` L141-L146 の `let Some(key) = key else { tokio::spawn(prepare()?).await }` に入り、本番の鍵なし切り離し経路をそのまま踏む。`Some` は L164-L182 の `Begin::Fresh` の `tokio::spawn` を通る。

| `kind` | `WriteLedger::run` の `key` | 通る本番経路 | 主に検証する条件 |
| --- | --- | --- | --- |
| `UnkeyedWrite` | `None` | L141-L146（台帳を引かず `tokio::spawn`） | `unkeyedWriteSurvivesCallerCancel`、`unkeyedWriteCompletesAfterCallerCancel` |
| `KeyedWrite` | `Some(k{op_id})` | L164-L182（`Begin::Fresh` の `tokio::spawn`） | `keyedWriteSurvivesCallerCancel`、`keyedWriteCompletesAfterCallerCancel` |

本番の呼び出し元は、`idempotency_key(&request.idempotency_key)?`（`grpc/mod.rs` L372-L374）が返す `Option` をそのまま `WriteLedger::run` に渡す（L981 など）。鍵なしの要求は `None` になるため、driver の `UnkeyedWrite -> None` は本番の分岐と一致する。

- `UnkeyedWrite` は `key = None` なので `WriteLedger::begin`（L192-L207）を呼ばず、台帳のエントリを作らない。したがって冪等キーの重複排除・保持期限は `KeyedWrite` の鍵についてだけ踏む。`UnkeyedWrite` の切り離しは L141-L146 の `tokio::spawn` が実際に走ることで検証され、V13（L141-L146 の spawn を外す）は、鍵なしの `cancelCaller` で子が Aborted になる不一致として検出される。
- `Err(CallError::Tool)` は実 `write_failure`（`backend/src/grpc/failure.rs` L140-L182）で `WriteFailure` に変換し、成功時だけ記録カウンタを進める。これは `writes.rs` の `answered?; lane.record_write();`（L122-L123）の順序の写像である。
- `cancelCaller`（切り離しあり）は、`WriteLedger::run` を実行している**外側のタスク**を abort する。内側の `tokio::spawn` された書き込みタスクは残り、gate を開ければ最後まで進む。`completeExchange` / `failExchange` は内側のタスクの gate を開け、台帳の決着と記録カウンタを観測する。
- `cancelCaller`（切り離しなし）は、read / warmup の adapter タスク自体を abort する。future の drop で `process` が drop され、`kill_on_drop` で終了する。

この seam により、`unkeyedWriteSurvivesCallerCancel`、`keyedWriteSurvivesCallerCancel`、`sentWriteCanFinish`、`writeRecordedOnlyOnSuccess` を、`WriteLedger` の実コードと `McpClient` の実コードの組み合わせで再生できる。

### 3.10 seam の置き場所と本番改変のまとめ

| seam | 置き場所 | 本番改変 |
| --- | --- | --- |
| 子プロセスの起動・初期化・応答・終了 | `backend/tests/mock_mcp_server.mjs` と `spawn-gate` wrapper、`--control-dir` の gate | **なし**（テスト資産のみ） |
| 時計 | `client.rs` の `SpawnClock` と `clock` フィールド、`start` の 2 箇所 | **小**：フィールド追加と `Instant::now()` の置換（本番挙動不変） |
| 状態の直接観測 | `client.rs` の `#[cfg(all(test, feature = "quint-mbt"))] mbt_observe()` | **テスト時のみ**（feature 無効時は存在しない） |
| 排他 | driver 内の `Arc<tokio::sync::Mutex<McpClient>>` | なし |
| 書き込みの切り離し | 実 `WriteLedger::run` ＋ driver の gate 付き future | なし |
| kill の観測 | `--pid-file` と `process_exists`（既存の `backend/tests/common/mod.rs` L26-L33） | なし |

`mbt_observe()` は `pid`、`consecutive_spawn_failures`、`next_spawn_at` だけを返す。`#[cfg(all(test, feature = "quint-mbt"))]` でゲートするため、`make done` の通常ビルドと `clippy -D warnings` に影響しない。`--all-features` のテストビルドでは MBT テストが使うため `dead_code` にもならない。

---

## 4. ドライバ契約（Quint action ↔ 実コードの写像、state 投影）

### 4.1 テストファイルの配置と実行基盤

- 新規ファイル：`backend/src/grpc/mcp_child_process_mbt_tests.rs`
- モジュール組み込み：`backend/src/grpc/mod.rs` の末尾に次を追加する。

```rust
#[cfg(all(test, feature = "quint-mbt"))]
#[path = "mcp_child_process_mbt_tests.rs"]
mod mcp_child_process_mbt_tests;
```

- `grpc` の兄弟モジュールから `write_ledger::WriteLedger`（`pub(super)`）と `failure::write_failure`（`pub(super)`）を使える。`McpClient` は `crate::mcp` から `pub` で見える。本番の可視性は広げない。
- 実行基盤：`tokio::runtime::Builder::new_current_thread().enable_all().build()`。実 OS 子プロセスを扱うため `enable_all` にする。`tokio::time::pause()` は使わない。
- adapter は `ensure_started` / `call_tool` の前後で `mbt_observe()` を取り、`Arc<Mutex<OpObservation>>` に置く。driver はロックが空いている間は直接 `mbt_observe()` を呼び、adapter がロックを持つ間は最後の観測とモデルの action から状態を投影する。`beginRequest` / `beginSpawn` の途中は adapter が子を所有しているため、`slot = NONE` はこの投影で表す。
- fake のスクリプトは `Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mock_mcp_server.mjs")` で解決する。`node` は CI の `quint-mbt` ジョブに既にある（`.github/workflows/ci.yml` L213-L216）。
- 各トレースの `init` と、Quint 0.32.0 が有限トレースの先頭に残す初期 `step` の両方を `reset()` として扱う（既存 `write_ledger_mbt_tests.rs` L142-L145 と同じ）。

### 4.2 Action 写像表（全 15 action ＋ `init`）

`mbt::nondetPicks` は `arrive` が `id` と `kind`、それ以外の id 付き action が `id`、`shutdownClient` と `advanceTime` は無しである。`id` は `0..=4`、`kind` は `WarmUp` / `ReadCall` / `UnkeyedWrite` / `KeyedWrite` のいずれか。

| `mbt::actionTaken` | 引数 | driver が実行する実コードと観測 |
| --- | --- | --- |
| `init` / 初期 `step` | — | ランタイム、`Arc<Mutex<McpClient>>`、`WriteLedger`、`ManualSpawnClock`、gate ディレクトリを初期化する。前のトレースのタスクを abort し、PID を消してから作り直す |
| `arrive(id, kind)` | `id`, `kind` | op 表に `WaitingLock` を登録する。書き込みなら `WriteLedger::run` の外側タスクを起動し、内側の書き込み future を lock gate で止める。このとき `KeyedWrite` は `key = Some(k{id})`、`UnkeyedWrite` は `key = None` を渡す（§3.9 の表）。読み取り・温めなら adapter タスクを起動し、同じく lock gate で止める |
| `acquireLock(id)` | `id` | lock gate を開け、adapter が `lock_owned()` を取るまで待つ。`try_lock()` が失敗することを確かめ、`Starting` / `lockedBy = id` にする |
| `startAlreadyRunning(id)` | `id` | start gate を開け、`ensure_started()`（WarmUp は `warm_up()`）を実行させる。`process.is_some()` で即 `Ok` になり、PID が増えないことを spawn log で確かめる。WarmUp は `Done`・ロック解放、それ以外は `ReadyToCall`・ロック保持 |
| `startBlockedByBackoff(id)` | `id` | start gate を開け、`ensure_started()` が `TransportError::Backoff` を返すことを観測する。`Failed`、ロック解放、子なし |
| `failSpawnImmediate(id)` | `id` | wrapper を削除して start gate を開ける。`Command::spawn` が `Err(Spawn)` を返すことを観測する。`Failed`、子なし、呼び出し経路ならバックオフ開始 |
| `beginSpawn(id)` | `id` | wrapper を置いて start gate を開ける。PID が出るまで待ち、`Spawning`・`heldChild = cid`・`Initializing`、`slot = NONE` にする |
| `completeSpawn(id)` | `id` | `initialize.<pid>.gate` を作り、start が `Ok` になるまで待つ。`Alive`・`slot = cid`、WarmUp は `Done`・ロック解放、それ以外は `ReadyToCall`・ロック保持 |
| `failSpawnInit(id)` | `id` | `exit.<pid>.gate` を作り、start が `Err(ProcessExited)` になるまで待つ。PID の消失を確かめ、`Closed`（`closeCount = 1`）・`Failed`、`kind` に応じてバックオフ |
| `beginRequest(id)` | `id` | send gate を開け、`request.<pid>.log` に道具名が出るまで待つ。往復中で adapter が子を所有しているとして `Exchanging`・`heldChild = cid`・`slot = NONE`・`sentToTakt = true`・`dirty = true` にする。`client.process` の直接確認は、タスクが終わった後の `cancelCaller` / `failExchange` で行う |
| `completeExchange(id)` | `id` | `reply.<pid>.mode = ok` と `reply.<pid>.gate` を作り、タスクが `Ok` になるまで待つ。`slot = pid`・`dirty = false`・`Done`、書き込みなら記録カウンタを 1 にする |
| `completeExchangeToolError(id)` | `id` | `reply.<pid>.mode = isError` と gate を作り、`call_tool` が `Err(CallError::Tool)` になるまで待つ。`slot = pid`・`dirty = false`・`Failed`、記録なし |
| `failExchange(id)` | `id` | `exit.<pid>.gate` を作り、タスクが `Err(TransportError::ProcessExited)` になるまで待つ。PID の消失を確かめ、`Closed`・`Failed`・`slot = NONE` |
| `cancelCaller(id)` | `id` | 切り離しなし：adapter タスクを abort し、ロック解放と（子を持っていれば）PID の消失を待つ。`Aborted`・`heldChild = NONE`。切り離しあり：`WriteLedger::run` の外側タスクだけ abort し、内側の書き込みタスクは残す。`callerCancelled = true` で phase と `heldChild` は変えない |
| `shutdownClient` | — | `lockedBy == NONE` を確かめ、`client.shutdown()` を呼ぶ。`slot` があれば PID の消失を待つ。`slot = NONE`・`Closed`・`shutdownCalls += 1`。空なら何もしない |
| `advanceTime` | — | `ManualSpawnClock::advance(5s)` と `now += 1`。実時間は進めない |

### 4.3 State 投影

`McpChildProcessState`（`impl State<McpChildProcessDriver>`）で、モデルの状態変数を実コードの観測値へ投影する。

| 仕様の状態変数 | 投影元 | 備考 |
| --- | --- | --- |
| `client.slot` | `mbt_observe().pid` を cid に逆引き。`None` は `-1` | ロックが空いているステップで `client.process` を直接見る。`beginRequest` / `beginSpawn` の間は adapter がロックを持つため、`cancelCaller` / `failExchange` / `failSpawnInit` の後に `None` であることが `take()` とローカル所有の検証になる |
| `client.lockedBy` | `try_lock()` が成功なら `-1`、失敗なら guard を持つ op の id | `acquireLock` / `cancelCaller` / `completeExchange` の前後で確かめる |
| `client.consecutiveFailures` | `mbt_observe().consecutive_spawn_failures` | 実コードの値をそのまま投影 |
| `client.nextSpawnAt` | `mbt_observe().next_spawn_at` を `(next - base) / 5s` で整数化。`None` は `-1` | 手動時計の論理時刻に対応。cf≦3 の範囲でだけ有効で、cf≧4 は §3.7 の明示失敗で止める |
| `children` | driver の `BTreeMap<cid, ChildView>` | `status` は PID と `ready` の観測、`dirty` は往復中の `heldChild`、`closeCount` は観測した終了回数、`usedWhileDirty` は dirty 中の `beginRequest`、`cancelledWhileActive` は**切り離しなし**の active 中の `cancelCaller`（切り離しありでは子を触らない） |
| `nextChildId` | driver の cid 採番 | `beginSpawn` のたびに +1 |
| `ops` | driver の op 表 | `kind` は `arrive`、`phase` は §4.2 の観測結果、`callerCancelled` / `heldChild` / `sentToTakt` / `writeRecorded` は対応する観測 |
| `now` | `ManualSpawnClock` の論理時刻 | `advanceTime` の回数 |
| `shutdownCalls` | driver の `shutdownClient` 実行回数 | 最大 2 |
| `audit` | **除外（ゴースト）** | witness と不変条件の集計専用。本番に対応する状態がない。既存 `mcp-http-session-endpoint` の `staleAtAcquire` 除外と同じ扱い |

`dirty` は本番にフィールドがないため、driver の観測で表す。ただし「往復中は `client.process` が `None`、完了後は同じ PID が `slot` に戻る」ことを毎ステップ確かめるため、単なる自己申告ではない。`usedWhileDirty` が真になる経路は、`take()` を外した変異でだけ現れる。

### 4.4 リセットと後始末

- `reset()` は全 op の外側タスクを abort し、adapter に reset を通知して gate 待ちを解除する。残った PID をすべて kill し、消失を待つ。`WriteLedger` の内側タスクは、reset 通知で `Err(WriteFailure::Failed(...))` を返して終わる。
- `Arc<Mutex<McpClient>>` を新しく作り、古い `McpClient` を drop する。idle な `process` は `kill_on_drop` で終わる。
- gate ディレクトリと spawn log、request log を消す。
- 1 トレースの途中で失敗した場合も、次の `init` で同じ後始末を通す。PID の取り残しはテスト失敗として報告する。

---

## 5. seed 選定と網羅性の実測方針（action 到達）

### 5.1 選定 seed と実測

- 選定：`seed = "0x379"`、`max_samples = 200`、`max_steps = 35`。`0x379` は仕様 README の検査（L151-L178）と同じ seed であり、witness の既知値と比較しやすい。
- 実測（`quint run childProcess.qnt --main=current --max-steps=35 --max-samples=200 --n-traces=200 --mbt --out-itf=... --seed=0x379`、200 トレース）:

| action | 回数 |
| --- | ---: |
| `arrive` | 1000 |
| `acquireLock` | 618 |
| `startAlreadyRunning` | 44 |
| `startBlockedByBackoff` | 240 |
| `failSpawnImmediate` | 130 |
| `beginSpawn` | 147 |
| `completeSpawn` | 56 |
| `failSpawnInit` | 80 |
| `beginRequest` | 90 |
| `completeExchange` | 34 |
| `completeExchangeToolError` | 25 |
| `failExchange` | 28 |
| `cancelCaller` | 868 |
| `shutdownClient` | 400 |
| `advanceTime` | 1400 |
| `init` / 初期 `step` | 2 / 198 |

全 15 action と `init` が到達し、最少は `completeExchangeToolError` の 25 回である。100 トレースでも全 action が到達する（最少は `completeExchangeToolError` と `failExchange` の各 15 回）ため、CI 時間が厳しければ 100 に下げられる。

### 5.2 witness の到達と見えない経路

同じ 200 トレースでの witness 到達は次のとおり。

| witness | 到達 |
| --- | ---: |
| `warmUpSucceeded` | 8 / 200 |
| `warmUpFailedWithoutBackoff` | 21 / 200 |
| `callBackedOffAfterFailure` | 134 / 200 |
| `recoveredAfterBackoff` | 9 / 200 |
| `cancelledReadDisposedAndRebuilt` | **0 / 200** |
| `cancelledDuringSpawnDisposed` | 11 / 200 |
| `exchangeFailedAndRecovered` | 1 / 200 |
| `toolErrorReusesCleanChild` | 18 / 200 |
| `unkeyedWriteCompletesAfterCallerCancel` | 12 / 200 |
| `keyedWriteCompletesAfterCallerCancel` | 16 / 200 |
| `shutdownClosedLiveChild` | 2 / 200 |
| `shutdownSkippedWhenAlreadyClosed` | 16 / 200 |

`cancelledReadDisposedAndRebuilt` は 1000 トレースでも 0 だった（README の 50,000 サンプルでは 8 件、0.02%）。この組み合わせは MBT の seed では踏まない。ただし、この witness が要求する「往復中の打ち切りで子プロセスを破棄する」部分は `cancelCaller` と `noChildRemainsAfterCancel` の投影で検証でき、「その後に別の要求が再起動して成功する」部分は `childProcess_test.qnt` の `cancelledReadDisposesChildAndRebuildsAfterFixTest`（L50-L70）と、仕様側の 50,000 サンプル `quint run --witnesses` が担う。MBT の目的は action の順序と状態一致であり、witness の全件到達ではない。

### 5.3 seed の再探索手順

仕様や実装を変えたときは、次の手順で action 到達を測り直す。

```sh
work=$(mktemp -d)
./node_modules/.bin/quint run specs/quint/mcp-child-process/childProcess.qnt \
  --main=current --max-steps=35 --max-samples=200 --n-traces=200 \
  --mbt --out-itf="$work/t_{seq}.itf.json" --seed=0x379
jq -r '.states[]."mbt::actionTaken"' "$work"/t_*.itf.json | sort | uniq -c
jq -r '.states[]."current::childProcess::client".consecutiveFailures."#bigint" // "0"' \
  "$work"/t_*.itf.json | sort -n | tail -1
rm -rf "$work"
```

全 15 action と `init` が 1 回以上出ることを必須とする。出ない action があれば、`max_samples` を増やす、`max_steps` を増やす、複数 seed を試す、の順で調整する。`completeExchangeToolError` と `failExchange` は最少なので、この 2 つを基準にする。

同じ ITF で `consecutiveFailures` の最大値も測り、**3 以下であることを必須**とする。選定 seed `0x379`・200 トレースの実測最大は 2 である。4 以上が出た seed は採らない（§3.7 の頭打ち不整合）。やむを得ず cf=4 を含むトレースを採る場合は、先に §3.7 の補正か §9 の fallback を決める。

### 5.4 CI 実行時間の見積もり（Explain the Number）

仕様だけの 200 トレースは 0.48 秒（`quint run` の実測）だが、これは Rust MBT ドライバの時間ではない。MBT はトレースごとに実 `node` 子プロセスを起動するため、子プロセスの起動回数（200 トレースで `beginSpawn` は 147 回。`failSpawnImmediate` と `startAlreadyRunning` は子を起動しない）と Node の起動時間が支配する。実装後に `make quint-mbt` で実測し、`quint-mbt` ジョブの `timeout-minutes: 15`（`.github/workflows/ci.yml` L204）に、既存の 10 モデルと合わせて収まることを確かめる。収まらない場合は、まずトレース数を 200 から 100 へ下げる（全 action 到達は保たれる）。それでも超える場合は、fake を Node スクリプトから小さな Rust バイナリ（`backend/tests/` の example）へ替える。時間の数値を先に約束しない。

---

## 6. `Makefile` と CI（`ci.yml` の `quint-mbt` ジョブ）への組み込み位置

- **`Makefile`**：変更不要。既存の `quint-mbt` ターゲット（L112-L116）が
  `PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt`
  を実行するため、テスト関数名を `mbt_...` にすれば自動的に対象になる。
- **`.github/workflows/ci.yml`**：変更不要。`quint-mbt` ジョブ（L200-L230）は `actions/setup-node@v4` で Node 22 を用意し、`make quint-mbt` を実行する。`required-ci`（L232-L253）は既に `quint-mbt` を必須にしている。追加の依存やステップは要らない。
- **ドキュメント同期（実装 PR 時）**：`docs/design/quint-connect.md` L250 の Phase 3「低」行を「導入済み」へ更新し、`specs/quint/mcp-child-process/README.md` L5 の「機械的にはつながっていません」を、MBT ドライバのパスと実行設定に合わせて更新する。

---

## 7. 壊した実装で確実に失敗することを確認する検証計画

実装 PR の完了前に、本番コードの守りを 1 箇所ずつ一時的に壊し、MBT が非 0 で失敗することを確かめる。仕様側は `check_mutations.py` が 19 変異すべてで期待する不変条件の違反を実測済みであり（README L232-L260）、`childProcess_test.qnt` は 15 件すべて成功する（本設計の作業時にも `quint test` で 15 passing を確認）。実装側の変異は、この 19 変異のうち `client.rs` と `write_ledger.rs` に対応するものを優先する。

| # | 一時的に壊す本番コード | 期待する MBT の失敗 |
| --- | --- | --- |
| V1 | `client.rs` L439 の `command.kill_on_drop(true)` を外す | `beginSpawn` 後の `cancelCaller` で PID が残り、モデルの `Closed` と不一致 |
| V2 | `client.rs` L426-L459 の初期化失敗でローカルの `process` を drop しない | `failSpawnInit` で PID が残り、`noOrphanAliveChild` 相当の状態不一致 |
| V3 | `client.rs` L470 の `self.process.take()` を `as_mut()` に戻す | `beginRequest` の `slot` が `NONE` にならず、モデルと不一致 |
| V4 | `client.rs` L478-L481 の失敗時に `self.process = Some(process)` を戻す | `failExchange` の `slot` が `NONE` にならず、`Closed` と不一致 |
| V5 | `client.rs` L474-L476 の成功時に `self.process = Some(process)` を戻さない | `completeExchange` の `slot` が `NONE` のまま、モデルと不一致 |
| V6 | `client.rs` L377-L379 の `self.process.take()` を外し、kill しても slot に残す | `shutdownClient` の `slot` が `NONE` にならず、`noDoubleClose` 相当の不一致 |
| V7 | `client.rs` L397-L399 の `process.is_some()` の早期 return を外す | `startAlreadyRunning` で新しい PID が増え、`atMostOneLiveChild` 相当の不一致 |
| V8 | `client.rs` L400-L405 の `next_spawn_at` 判定を外す | `startBlockedByBackoff` で子が起動し、`noSpawnDuringBackoff` 相当の不一致 |
| V9 | `client.rs` L353-L355 の `warm_up` を `start(BackOff)` に変える | `failSpawnInit`（WarmUp）で `nextSpawnAt` が設定され、モデルと不一致 |
| V10 | `client.rs` L392-L394 の `ensure_started` を `start(Retry)` に変える | 呼び出し経路の失敗で `nextSpawnAt` が設定されず、モデルと不一致 |
| V11 | `client.rs` L408-L409 の成功時の `consecutive_spawn_failures = 0` / `next_spawn_at = None` を外す | `completeSpawn` 後も `nextSpawnAt` が残り、モデルと不一致 |
| V12 | `client.rs` L554 の `isError` 判定を外す | `completeExchangeToolError` が `Ok` になり、`phase` と `writeRecorded` がモデルと不一致 |
| V13 | `write_ledger.rs` L141-L146 の鍵なしの `tokio::spawn` を外す | 鍵なし書き込みの `cancelCaller` で子が Aborted になり、`unkeyedWriteSurvivesCallerCancel`（および witness `unkeyedWriteCompletesAfterCallerCancel`）の不一致 |
| V14 | `write_ledger.rs` L164-L182 の鍵ありの `tokio::spawn` を外す | 鍵あり書き込みの `cancelCaller` で子が Aborted になり、`keyedWriteSurvivesCallerCancel` 相当の不一致 |

`writes.rs` の `answered?; lane.record_write();` の順序は、本 MBT の書き込み future が写すだけで、本番の `writes.rs` を呼ばない。この 1 行の回帰は `write_grpc_test.rs` が担う（§8 の blind spot）。実装側の変異は、本番コードを壊す V1〜V14 に限る。

実行手順（実装 PR 時）：

```sh
# 1. 正常系
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mcp_child_process
make quint-mbt

# 2. V1〜V14 を 1 件ずつ適用し、すべて非 0 で失敗することを実測する
#    確認後は git checkout -- backend/src/ で戻す

# 3. 通常ビルド・テスト・カバレッジへの非干渉
make done
```

変異を当てたときに MBT が失敗しない場合は、その変異が選定 seed のトレースで踏まれていない可能性がある。§5.3 の action 到達を測り直し、必要なら `max_samples` を増やす。

---

## 8. 検査の大きさと見られないもの（Quint 決まり d）

本仕様の検査は `quint run` の乱数シミュレーションであり、Apalache 等の全状態探索ではない。MBT は選ばれたトレースを実コードへ再生するだけである。次は見ていない。

- **選ばれたトレースの外**：200 トレース（または CI 短縮時の 100 トレース）で踏んだ状態だけを比べる。16 個の不変条件はモデル側の `quint run` / `quint verify` が検査し、MBT はそのトレース上の実装状態を照合する。MBT 自身は不変条件を評価しない。
- **`cancelledReadDisposedAndRebuilt` の組み合わせ**：200 でも 1000 でも 0 件。仕様側の 50,000 サンプルと `childProcess_test.qnt` の筋書きが担う（§5.2）。
- **OS のプロセス回収（`waitpid`）の完了時刻**：モデルの `Closed` は終了指令を出して管理から外れた状態であり、実際の回収完了時刻は抽象化境界の外（README L69）。driver は PID の消失を最大 2 秒待つが、回収のスケジューリング自体は検証しない。
- **`noDoubleClose` の closeCount の一部**：`closeCount` は driver が観測した終了回数であり、実装が同じ子プロセスへ `kill` を二度送っても OS 上は冪等で、driver には 1 回と見える。MBT が実際に捕まえるのは、閉じた子プロセスを `slot` や `heldChild` に残す参照漏れ（`closedChildNotReferenced` と `slot` の不一致）である。二重 kill の抑止そのものは `client.rs` の `take()` と `Option` の構造で表される。
- **`spawn_permits()` の同時起動数（上限 3）**：単一クライアントの所有・開閉には影響しないため、モデルも README も省略している（README L63）。
- **実時間の期限値**：`INITIALIZE_TIMEOUT = 60s`、`SPAWN_BACKOFF_BASE = 5s`、`SPAWN_BACKOFF_MAX = 300s`、道具別タイムアウト。モデルは論理時刻で代替し、MBT は手動時計で 1 単位 = 5 秒だけを写す。実時間の期限切れは `mcp_client_test.rs` の責務。
- **JSON-RPC の行分割・サーバー通知・`extract_tool_text` の解析詳細**：`extract_tool_text` の `isError` と本文抽出は通るが、行の分割や通知の順序はモデル化しない。`mcp_client_test.rs` が担う。
- **`WriteLedger` の冪等キー重複排除・不一致検出・保持期限**：`decision-write-retry` の MBT と `write_ledger_tests.rs` が担う。本 MBT の `KeyedWrite` は op ごとに一意な鍵を使うため重複排除・保持期限は踏まず、`UnkeyedWrite` は `key = None` で `WriteLedger::begin` を呼ばない鍵なし経路（台帳を引かない）を通る。この `None` 経路が L141-L146 の切り離し実行を実際に走らせ、`unkeyedWriteSurvivesCallerCancel` を検証する。
- **実 `writes.rs` の入力検証と `record_write()` の順序**：MBT の書き込み future は `answered?; record_write();` の順序を写すが、RPC ごとの入力検証（`prepare_answer` など）は呼ばない。`write_grpc_test.rs` が担う。
- **レジストリのレーン振り分け・HTTP セッション・設定の再読込**：`mcp-http-session` / `mcp-http-session-endpoint` の MBT と `registry.rs` の proptest が担う。

これらは隠れた仮定ではなく、設計書上で明示した blind spot である。子プロセスの送出そのもの（`Command::spawn`、`kill_on_drop`、`child.kill()`）は実物を通すため、モデルより強い。見ていないのは、その前後の OS スケジューリングと、子プロセスを使わない層の詳細である。

---

## 9. `.qnt` 仕様の変更要否

**変更しない**。全 15 action は名前付き `mbt::actionTaken` として到達し（§5.1）、状態変数と `nondetPicks` の写像は本設計で完結する。`audit` はゴーストとして投影から外し、`children` の `dirty` / `usedWhileDirty` / `closeCount` / `cancelledWhileActive` は driver の観測で表す。仕様を変えずに seam 側で吸収する前提が実装時に崩れた場合に備え、次の 4 つの独立した fallback を分けて記す。

### 9.1 送信前の切り離し書き込み

`cancelCaller` は `WaitingLock` / `Starting` / `Spawning` / `ReadyToCall` / `Exchanging` のすべてで起きうる（L225-L226）。書き込みの `WriteLedger::run` は最初の poll で内側のタスクを spawn するため、RPC の future が `run` に到達した後なら、`WaitingLock` での打ち切りでも内側は残る。本設計は `arrive` の時点で `WriteLedger::run` を起動し、lock gate で止めることでこれを再生する。

fallback（`arrive` での起動が本番構造上避けられない場合）：`init` に「切り離し書き込みは `sentToTakt` の後だけ `cancelCaller` できる」制約を足す。その場合は `.qnt` の変更内容と、`check_mutations.py` の 19 変異・`childProcess_test.qnt` の 15 件・`--mbt` の全 action 到達を複数 seed で再実測した結果を実装 PR に記す。

### 9.2 `advanceTime` と実 I/O の時計

`advanceTime` は op が実行中でも常に取れる（L604-L613）。`tokio::time::pause()` を使うと実 I/O 待ちの間に時計が進み、`exchange` の `timeout` が早期に発火しうる。本設計は `SpawnClock` を注入し、`advanceTime` を手動時計の進みだけにする。

fallback（`SpawnClock` の導入が本番構造上避けられない場合）：`tokio::time::pause()` と `advance` を使い、`request_timeout` を十分大きくする。その場合も `advanceTime` 中の実 I/O の有無をログで確かめ、早期 timeout がないことを実測する。`.qnt` は変更しない。

### 9.3 kill の観測

PID の消失を `process_exists` で待つ方式は、OS の回収が遅いと 2 秒の上限を超えうる。本設計は既存テスト（`common/mod.rs` L26-L33、`http_read_test.rs` L689-L692、`write_grpc_test.rs` L1369）と同じ方式を使う。

fallback（PID 観測が不安定な場合）：`McpProcess` の `Drop` に `#[cfg(all(test, feature = "quint-mbt"))]` の観測フックを足し、`kill_on_drop` が効いたことをカウンタで記録する。この場合も本番挙動は変えず、`.qnt` も変更しない。フックを足した場合は、V1（`kill_on_drop` を外す）でカウンタが増えないことを確かめる。

### 9.4 cf=4 の頭打ち

モデルの `backoffDelay` は cf≧3 で 4 単位に頭打ちし、実装の `spawn_backoff` は cf=4 で 8 単位になる（§3.7）。本設計は選定 seed で cf≦3 を保証し、cf≧4 は明示失敗する。fallback（cf=4 を含むトレースを採る必要が出た場合）：(a) 投影で実装の 8 単位をモデルの 4 単位へ読み替える、(b) `.qnt` の `backoffDelay` を 8 単位まで延ばす、のどちらかを選ぶ。後者は `.qnt` 変更になるため、`check_mutations.py` の 19 変異・`childProcess_test.qnt` の 15 件・`--mbt` の全 action 到達を再実測し、結果を実装 PR に記す。

いずれの fallback も、現時点の設計判断は「`.qnt` 変更なし、seam で吸収」である。

---

## 10. 実装 PR の完了条件

1. `backend/src/grpc/mcp_child_process_mbt_tests.rs` が `#[quint_run(spec = "../specs/quint/mcp-child-process/childProcess.qnt", main = "current", max_samples = 200, max_steps = 35, seed = "0x379")]` で動く。
2. `make quint-mbt` が通り、選定 seed で全 15 action と `init` が到達する（§5.1 を再実測）。あわせて、選定 seed の全状態で `consecutiveFailures <= 3`（実測最大 2）を確かめ、cf≧4 は §3.7 の明示失敗で止める。
3. §7 の V1〜V14 を 1 件ずつ当てて、すべて MBT が非 0 で失敗する。
4. `make done`（`RUST_TEST_THREADS=1 make done`）が通り、`cargo clippy --workspace --all-targets --all-features -- -D warnings` が通る。`SpawnClock` と `mbt_observe()` は feature 無効時に存在しないか未使用警告を出さない。
5. `docs/design/quint-connect.md` L250 と `specs/quint/mcp-child-process/README.md` L5 を「導入済み」に更新する。
6. `.qnt` を変更していない。変更が必要になった場合は §9 の fallback と再実測結果を同じ PR に含める。
