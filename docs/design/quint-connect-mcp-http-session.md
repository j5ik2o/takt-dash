# 設計：`quint-connect` 低優先モデル接続 `mcp-http-session`

`specs/quint/` 配下の全 16 仕様と既存 MBT ドライバを照合したうえで、quint-connect 本格展開の残りである低優先 3 モデルのうち最後の **`mcp-http-session`**（`specs/quint/mcp-http-session/httpSession.qnt`）を対象に、常駐 takt-mcp の HTTP セッションの確立・維持・失効からの作り直しを実コードへ機械接続するための上流設計書です。接続先は `backend/src/mcp/http.rs` の `HttpSession`・`SessionInner`・`HttpReadHandle` です。

基準コミット：`9c4c270`（`origin/main`）

実装は後続 PR で行います。本設計では `backend/` と `specs/quint/` を変更しません。`.qnt` 仕様も変更しません。判断と代替案は §9 に書きます。

---

## 1. 一次資料照合とタスク指定の写像訂正

### 1.1 仕様の構造

`httpSession.qnt`（229 行）は、1 台の常駐 takt-mcp に対する最大 6 件の要求（`REQUEST_IDS = 0.to(5)`）と、最大 2 回の takt-mcp の停止を扱います。モジュールは 3 つです。

| モジュール | 定数 | 表すもの |
| --- | --- | --- |
| `current` | `SHARED=false`, `CLASSIFY=false` | 修正前。要求ごとに initialize でセッションを作り、閉じない |
| `sharedOnly` | `SHARED=true`, `CLASSIFY=false` | セッションの共有だけを入れた途中の版 |
| `fixed` | `SHARED=true`, `CLASSIFY=true` | 修正案。MBT の対象 |

- 状態変数は `requests`・`up`・`live`・`slot`・`nextSid`・`stops` です（L35-L43）。witness 専用のゴースト変数はありません。
- action は `init` と `arrive(id, write)`・`acquire(id)`・`call(id)`・`lostResponse(id)`・`stop`・`start` の 6 個です（L45-L161）。
- 安全不変条件は 6 個です（L163-L190）。`sessionsDoNotGrowWithRequests`・`onlySlotSessionLives`・`writeDeliveredAtMostOnce`・`unknownMeansDelivered`・`rejectedWriteNotDelivered`・`readDeliveredAtMostThreeTimes`。
- 進行の条件（witness）は 6 個です（L192-L215）。`reconnectsAfterRestart`・`sessionIsReused`・`readSurvivesConnectionFailure`・`writeRejectedWhileDown`・`writeUnknownAfterLostResponse`・`allRequestsSettle`。
- `httpSession_test.qnt` は 10 件の筋書きテストを持ちます（L8-L98）。本設計は §3.3 と §3.5 で `concurrentRecoveryCreatesOneSessionTest` と同じ結果になることを確かめます。
- `mutants.sh` は 8 変異（M01-M08）で 6 不変条件の恒真化を防ぎ、`--mbt` で 6 action の到達を確認済みです（L105-L126）。既定は `STEPS=30`・`SAMPLES=50000`・`SEED=0x310`・`TRACES=1000`。

### 1.2 実コードの対応

| 仕様の要素 | 本番コード（`backend/src/mcp/http.rs`） | 対応の要点 |
| --- | --- | --- |
| `HttpSession` と `slot` | `HttpSession`（L68-L70）、`SessionInner`（L72-L81）、`session_id: Mutex<Option<String>>`（L76） | `session_id` が `Some` なら slot はそのセッション、`None` なら slot は空です。レジストリはサーバーごとに 1 つの `HttpSession` を共有します（`registry.rs` L120-L124, L266-L284） |
| `acquire` | `HttpReadHandle::ensure_session`（L484-L498）→ `SessionInner::establish`（L174-L215） | `current()` があれば再利用します（L178-L180）。無ければ `initialize`（L181-L191）と `notifications/initialized`（L208-L213）を送り、ID を保存します（L213）。確立は `establishing` の非同期鍵で直列化します（L176-L177） |
| 確立の失敗と後始末 | `establish` の `close_unsaved`（L220-L224） | 確立の途中で失敗したセッションは DELETE で閉じます。この経路は本モデルの外です（§1.4） |
| `call` の送信 | `HttpReadHandle::tools_call`（L515-L568）→ `call_once`（L570-L578）→ `SessionInner::send`（L308-L363） | `call_once` が `tools/call` を 1 回送り、応答の状態と本文を分類します |
| `call` の 404 | `send` の `is_session_expired`（L350-L354, L818-L823）、`ExchangeError::SessionExpired` | HTTP 404 かつ本文の JSON-RPC エラーが -32002 のときだけ、セッションの失効と判別します |
| `call` の接続失敗 | `send` の `error.is_connect()` 判定（L320-L330） | 接続を張れない失敗は `TransportError::NotSent`、張れたあとの I/O 失敗は `TransportError::Io` です |
| `call` の応答喪失 | `send` の本文読み取り（L345-L361） | 応答の前の切断や本文の時間切れは `TransportError::Io` または `TransportError::Timeout` になります |
| slot の解放（404） | `SessionInner::forget`（L154-L159） | `current` が失効したセッションと同じときだけ `None` にします。ほかの要求が先に作り直したセッションは消しません |
| `stop` / `start` | 本番コードにはありません。takt-mcp の停止と再起動が環境側で起きます | セッションは takt-mcp とともに消えます。backend の `HttpSession` は古い ID を保持したままです |
| 明示的な終了（DELETE） | `SessionInner::drop`（L372-L380）、`spawn_close`（L383-L387）、`HttpSession::close`（L139-L144） | 最後の持ち主が消えたとき、または backend の停止時に DELETE を送ります。本仕様の action には含まれません |
| 書き込みの Rejected / Unknown | `backend/src/grpc/failure.rs` の `write_failure`（L140-L182）、`backend/src/grpc/lanes.rs` の `connected_source`（L84-L88） | 確立の失敗はすべて `WriteFailure::Failed` です（`lanes.rs` L86）。送信後の失敗は `write_failure` が `Failed` と `Unknown` に分けます（`failure.rs` L142-L180） |

`HttpReadHandle` は読み取り用と書き込み用で再試行の方針が違います。読み取りは接続の失敗（`Io` または `NotSent`）で同じセッションへ 1 回送り直します（L529-L537）。書き込みは送り直しません（L399-L401, L433-L435）。どちらも、失効と判別できた 404 ではセッションを作り直して 1 回だけ再試行します（L538-L567）。

### 1.3 既存テストと不足

- `backend/tests/http_read_test.rs` は、1 セッションの再利用（L109-L128）、未知セッションからの復帰（L130-L153）、404 を繰り返すサーバーで無限再試行しないこと（L161-L173）、404 後の 1 回再試行（L175-L193）、ハンドルを落としたときの DELETE（L290-L305）、共有セッションの同時復帰（L307-L338）を実 HTTP で確かめます。
- `backend/tests/screen_http_test.rs` と `backend/tests/write_grpc_test.rs` は、画面の読み書き経路からセッションの増加と書き込みの重複を確かめます（`specs/quint/mcp-http-session/README.md` L5）。
- `backend/src/mcp/registry_mbt_tests.rs` は `mcp-http-session-endpoint` を MBT で接続済みです。設定の反映、接続先の変更、トークンのローテーション、`Drop` による DELETE を扱います。
- `backend/src/grpc/write_ledger_mbt_tests.rs` は冪等キーの台帳を扱います。

不足しているのは、**複数の要求が同じセッションを共有したまま 404・接続失敗・応答喪失をまたぐ順序を Quint のトレースどおりに再生し、各ステップのセッション ID・生きたセッション・要求の段階を完全一致で比べる検査**です。既存テストは個別の筋書きを固定しますが、要求どうしの割り込みで「古いセッションの 404 が新しい slot を消さないこと」や「読み取りの再送が 3 回を超えないこと」を、たまたまその順序を踏まない限り確かめられません。

### 1.4 タスク指定の写像訂正

一次資料を照合した結果、次の 5 点を訂正します。いずれも seam の形を変えます。

1. **`mcp-http-session` は `mcp-http-session-endpoint` ではない**：endpoint モデルはレジストリの接続先と `HttpSession` の所有権、`Drop` の DELETE を扱います。本モデルは 1 つのセッションの上で `tools/call` を送り、404 と接続失敗を分類し、要求どうしの割り込みで slot を壊さないことを扱います。両方とも必要です。
2. **仕様の「終了」は backend の明示的な close ではない**：仕様 README は、置き場の持ち主がいなくなったときと backend の停止時に送る DELETE、確立の途中で失敗したセッションへの DELETE をモデルの外としています（L31）。本モデルの「終了」は、takt-mcp の停止でセッションが消えることと、404 で失効したセッションを手放すことです。明示的な DELETE は endpoint モデルと shutdown モデルが担います。
3. **時計 seam は不要**：仕様は時刻を持ちません。`lostResponse` は実時間の timeout ではなく、fake HTTP サーバーが要求を処理したあとに応答を返さず接続を閉じることで作ります。`tokio::time::pause()` は使いません。`request_timeout` はトレース中に実時間で切れない十分な値にします。
4. **`lostResponse` の時間切れは実装と一致しない**：仕様は「応答の前の切断、時間切れ」を `lostResponse` として扱い、読み取りを 1 回送り直すとします（L115-L117）。実装の読み取り再送は `connection_failed()` が真のときだけです（L529）。`connection_failed()` は `Io` と `NotSent` だけで、`Timeout` を含みません（L836-L838）。したがって、時間切れの読み取りは実装では送り直しません。MBT は fake が接続を閉じて作る `Io` の経路だけを再生し、`Timeout` は保証範囲外として明示的に失敗させます（§4.4）。
5. **`tools_call` は 1 つの async 関数に畳み込まれている**：`ensure_session`・1 回目の送信・接続失敗の再送・404 の作り直し・再送が 1 つの関数に並びます（L515-L568）。このままでは Quint の 1 action が実コードの複数段に対応し、状態を一致させられません。本設計は、この判断列を `CallFlow` として取り出し、本番の `tools_call` と MBT ドライバが同じ段を共有する形にします（§3.4）。

---

## 2. 選定理由（境界の独立性・決定性）

### 2.1 残り低優先 3 モデルの比較

| モデル | 接続先 | 境界の独立性 | 決定性 | 判定 |
| --- | --- | --- | --- | --- |
| `mcp-child-process` | `mcp/client.rs`, `grpc/write_ledger.rs` | 高い。1 クライアントの状態機械で、外部は OS 子プロセスと時計だけ | 高い。子プロセスの起動・初期化・応答を gate で止める | 設計済み（PR #548、`docs/design/quint-connect-mcp-child-process.md`） |
| `backend-shutdown-deadline` | `poller_stop.rs`, `mcp/registry.rs`, `mcp/http.rs`, `main.rs` | 低。4 モジュール横断と実時間の期限 | 中。仮想時計と実 I/O の同期が重い | 設計済み（PR #547、`docs/design/quint-connect-backend-shutdown-deadline.md`） |
| **`mcp-http-session`** | `mcp/http.rs`, `grpc/failure.rs`, `grpc/lanes.rs` | **中から高**。HTTP セッションの状態機械で、外部は HTTP サーバーの存否だけ。DB・設定・子プロセスに依存しない | **高い**。fake HTTP サーバーがセッション ID、停止、応答喪失を決める。時計を使わない | **採用（今回）** |

先行 2 設計の教訓を引き継ぎます。時刻を扱う seam は注入式にし、実 I/O 待ちと `tokio::time::pause()` を両立させないこと。仕様の頭打ちや初期状態の制約と実装の振る舞いがずれる箇所は、投影の食い違いを実装バグと取り違えないよう「保証範囲または明示失敗」を設計に書くこと。本設計は時計を持たず、`Timeout` と `Io` のずれを §4.4 で保証範囲として明記します。

### 2.2 境界の独立性

`HttpSession` は 1 台の常駐サーバーに対する 1 つのセッションと、その確立の鍵だけを持ちます（L68-L81）。読み取りと書き込みは `HttpReadHandle` を通じて同じ `HttpSession` を共有します（L396-L435）。セッションの寿命は `session_id` の `Option` と、サーバー側の生きたセッション集合だけで決まります。設定の反映、SQLite、子プロセス、gRPC のサーバー実装はこの境界の外です。

`tools_call` の判断は `TransportError` と `ExchangeError` の分類に閉じています（L826-L863）。書き込みの最終分類は `write_failure`（`failure.rs` L140-L182）に閉じています。どちらも純粋な分岐であり、HTTP の境界だけを fake に置き換えれば、残りは実コードのまま再生できます。

### 2.3 決定性

- fake HTTP サーバーがセッション ID を採番し、`initialize` のたびに 1 つ増やします。実サーバーの採番に依存しません。
- `stop` は待ち受けを閉じ、`start` は同じポートで待ち受け直します。接続を張れない失敗は `NotSent` になり、実装の `is_connect()` 判定（L324-L330）をそのまま通します。
- `lostResponse` は、fake が `tools/call` を受け取って処理したあとに応答を書かずに接続を閉じます。実装は `Io` を受け取り、読み取りなら 1 回送り直します。
- 404 は、fake が `Mcp-Session-Id` を知らないセッションとして `-32002` の JSON-RPC エラーを返します。実装の `is_session_expired` をそのまま通します。
- 要求はトレースの action 順に 1 つずつ実行します。実際の並行実行はしません。仕様が表す割り込みは action の順序で再生します。
- seed は `0x310` を選びます。200 トレース・30 手で全 6 action と `init` が到達することを実測しました（§5）。

### 2.4 検証価値

本モデルが扱う不具合は、セッションのリーク、書き込みの重複送信、届いていない書き込みを「結果不明」と誤って伝えることです（issue #310、issue #80 A1）。`unknownMeansDelivered` は、結果不明と伝えた書き込みが実際に takt-mcp に届いていることを要求します。`rejectedWriteNotDelivered` は、失敗と伝えた書き込みが届いていないことを要求します。どちらも、利用者がやり直すかどうかを決める材料になります。

`mcp-http-session-endpoint` は設定の反映と `Drop` の DELETE を検証しますが、`tools_call` の内部の 404・再送・応答喪失は検証しません。本モデルはその隙間を埋めます。

---

## 3. HTTP セッションの確立・維持・終了を抽象化する seam の設計

### 3.1 全体像

```
quint-connect  --mbt トレース（fixed, seed=0x310）
        │  step(arrive / acquire / call / lostResponse / stop / start)
        ▼
┌──────────────────────────────────────────────────────────────────────┐
│ HttpSessionDriver（backend/src/mcp/http_session_mbt_tests.rs）       │
│  - current_thread Runtime（enable_all）                              │
│  - McpClientRegistry::http_session が返す 1 つの HttpSession         │
│  - 要求ごとの HttpReadHandle（read / write）と CallFlow              │
│  - up / stops / 要求表 / fake の処理回数の観測                        │
└───────────────┬──────────────────────────────────┬───────────────────┘
                │ 実 HttpReadHandle::CallFlow      │ fake の stop / start
                │ （ensure_session / call_once）   │ drop / 404
                ▼                                  ▼
┌──────────────────────────────────────────────────────────────────────┐
│ 実コード: HttpSession / SessionInner / HttpReadHandle                 │
│  - current() の再利用、establishing の鍵、initialize と initialized   │
│  - call_once、404 (-32002) の分類、forget、Io / NotSent の分類        │
└──────────────────────────────┬───────────────────────────────────────┘
                               │ HTTP（127.0.0.1:<固定ポート>）
                               ▼
┌──────────────────────────────────────────────────────────────────────┐
│ In-process fake takt-mcp HTTP server                                 │
│  - up: bool、listener（SO_REUSEADDR で同じポートを再 bind）           │
│  - next_sid、sessions: sid -> live                                   │
│  - initialize / notifications/initialized / tools.call / DELETE      │
│  - tools.call のモード: respond / drop（処理して応答を閉じる）        │
│  - 要求ごとの処理回数（args の _mbt_request で識別）                  │
└──────────────────────────────────────────────────────────────────────┘
```

### 3.2 HTTP 境界の seam：fake takt-mcp の契約

本設計の seam は、**本番コードに HTTP の trait を足さず、TCP の境界をインプロセスの fake サーバーで置き換える**ものです。検証したいのは `SessionInner::establish`、`forget`、`call_once`、`is_connect()`、`is_session_expired`、`connection_failed` そのものです。これらを trait で偽物にすると、検証対象まで偽物になります。

| 部品 | 契約 | 本番コードへの影響 |
| --- | --- | --- |
| `initialize` | 新しい `sid` を採番し、`Mcp-Session-Id: g<generation>-s<sid>` を付けて成功の JSON-RPC 応答を返す。`next_sid` を 1 進める | なし（テスト資産） |
| `notifications/initialized` | 202 を返す | なし |
| `tools/call`（生きたセッション） | 要求の `_mbt_request` ごとに処理回数を 1 進める。モードが `respond` なら結果を返す。`drop` なら応答を書かずに接続を閉じる | なし |
| `tools/call`（未知のセッション） | HTTP 404 と `{"error":{"code":-32002}}` を返す。処理回数は進めない | なし |
| `DELETE` | ヘッダの generation が現在の generation と一致するときだけ `sessions[sid].live = false` にし、204 を返す。前のトレースの DELETE は無視する。待ち手を `Notify` で起こす | なし。reset の `Drop` が送る DELETE の受け皿 |
| `generation` | `reset` ごとに 1 進める。session ID と DELETE の照合に使う | なし |
| `stop` | 待ち受けを閉じ、接続中のタスクを止め、`sessions` を空にする。`next_sid` と `generation` は保持する | なし |
| `start` | 同じポートを `SO_REUSEADDR` で再 bind する。`sessions` は空のまま | なし |
| `_mbt_request` | `params.arguments` にドライバが入れる要求 ID。fake は処理回数の集計にだけ使う | なし。実 takt-mcp は未知の引数を無視する |
| モード | `_mbt_request` ごとに `respond` または `drop` を持つ。ドライバが action に合わせて設定する | なし |

`stop` で本物の `ConnectionRefused` を作るために、待ち受けは閉じます。待ち受けを残したまま接続を切ると、実装は `Io` を受け取り、仕様の「接続を張れない失敗」と一致しません。同じポートの再 bind には `tokio::net::TcpSocket::set_reuseaddr(true)` を使います。再 bind に失敗した場合は、状態の不一致ではなくドライバの明示的なエラーとしてテストを止めます。

### 3.3 確立の seam（`acquire`）

`acquire` は実コードの `HttpReadHandle::ensure_session`（L484-L498）をそのまま呼びます。

- `current()` が `Some` なら、実装はサーバーへ何も送らずにその ID を返します（L485-L487）。仕様の「slot があれば何も送らずに使う」に対応します。
- `current()` が `None` なら、`establish` が `establishing` の鍵を取り（L176-L177）、`initialize` と `notifications/initialized` を送り、ID を保存します（L181-L213）。仕様の「1 つの遷移で確立する」に対応します。
- takt-mcp が止まっているときは、`initialize` の接続が張れず `NotSent` になります。`ensure_session` は `NotSent` をそのまま返します（L490-L497）。仕様の `acquire` の失敗（`Rejected`）に対応します。
- 2 つの要求が同じ 404 のあとに作り直す場合、1 つ目の `establish` が ID を保存し、2 つ目の `current()` がその ID を返します。仕様の `concurrentRecoveryCreatesOneSessionTest` と同じ結果になります。ただし、ドライバは action を順に実行するため、`establishing` の鍵の待ちは再生しません（§8）。
- 書き込みの `acquire` は、`connected_source`（`lanes.rs` L84-L88）と同じ順で `handle.connect()` を先に呼び、そのあと `CallFlow::Establish` を呼びます。2 回とも同じ `HttpSession` の `ensure_session` で、2 回目は既存の slot を使います。実装の 2 段の ensure を写します。読み取りは `CallFlow::Establish` だけです。
- `handle.connect()` が失敗した場合、ドライバはそのエラーを `CallFlow::fail_establish(error)` に渡します。`CallFlow` は `failure=Some(CallFailure::Establish(error))`、`stage=Finish` にします。`next()` は `stage` を返すだけなので、投影は `Rejected` になります。slot が空のときの down-server の書き込みも、この経路で `Rejected` になります。

`acquire` の失敗は、書き込みでは `lanes.rs` の `connected_source`（L84-L88）がすべて `WriteFailure::Failed` にします。読み取りでも失敗は `Rejected` です。仕様の `acquire` の失敗は、`Arrived` でも `Retrying` でも `Rejected` です（`CLASSIFY=true`）。対応は完全です。

### 3.4 維持の seam（`call` / `lostResponse`）：`CallFlow`

現在の `tools_call`（L515-L568）は、次の段を 1 つの関数に並べています。

1. `ensure_session`（L519）
2. 1 回目の `call_once`（L525-L528）
3. 接続の失敗なら同じセッションで 2 回目（L529-L537）
4. 404 の失効なら `forget` と `ensure_session`（L558-L559）
5. 作り直したセッションで 3 回目（L564-L567）

Quint の `call` は「1 回送る」、`lostResponse` は「1 回送って応答を失う」、`acquire` は「確立する」です。1 action が複数段に対応すると、状態を一致させられません。そこで、この判断列を `CallFlow` として取り出します。本番の `tools_call` は `CallFlow` を最後まで回す薄いループになり、MBT ドライバは同じ `CallFlow` を action ごとに 1 段ずつ進めます。

```rust
// http.rs（設計上の契約。名前と型は実装 PR で確定する）
struct CallFlow {
  session: Option<String>,      // acquire が返したセッション ID の控え。Retrying 中も最後の sid を保つ
  resent: bool,                 // 接続失敗で同じセッションへ送り直したか
  retried: bool,                // 404 でセッションを作り直したか
  retry_on_io_error: bool,      // 読み取り用なら true、書き込み用なら false
  stage: CallStep,              // 次に実行する段
  failure: Option<CallFailure>,
  success: Option<JsonRpcIncoming>,
}

enum CallStep {
  Establish, // 仕様の acquire
  Send,      // 仕様の call / lostResponse
  Finish,    // 終端
}

enum CallFailure {
  Establish(TransportError), // acquire の失敗。すべて Rejected
  Send(SendFailure),
}

enum SendFailure {
  NotSent(TransportError), // 要求は届いていない（接続を張れない）
  Lost(TransportError),    // 届いたか不明（Io）
  Timeout(TransportError), // 応答の時間切れ。読み取りは再送しない
  Expired,                 // 404 -32002、または読み取りの素の 404。forget 済み
  Other(TransportError),   // 書き込みの素の 404、HTTP ステータスなど
}

impl CallFlow {
  /// `Establish` の失敗と、書き込みの事前 `connect` の失敗を記録する。
  fn fail_establish(&mut self, error: TransportError) {
    self.failure = Some(CallFailure::Establish(error));
    self.stage = CallStep::Finish;
  }
}
```

`CallFlow::next()` は `self.stage` を返すだけの純粋な関数です。`stage` は `Establish` から始まり、`Establish`、`Send`、書き込みの事前 `connect` の結果でだけ変わります。`resent` と `retried` も、`Send` が失敗を分類した時点でだけ立ちます。`next()` はフラグを書き換えません。

| 実行 | 結果 | `resent` / `retried` の更新 | 次の `stage` |
| --- | --- | --- | --- |
| 書き込みの事前 `connect` | 失敗 | なし（`failure=Establish`） | `Finish` |
| `Establish` | 成功 | なし | `Send` |
| `Establish` | 失敗 | なし | `Finish` |
| `Send` | 成功 | なし | `Finish` |
| `Send` | `NotSent` または `Lost` で、読み取り用かつ `resent` と `retried` がどちらも false | `resent=true` | `Send` |
| `Send` | `NotSent` または `Lost` で、上記以外 | なし | `Finish` |
| `Send` | `Expired` で `retried` が false | `retried=true`、`forget` | `Establish` |
| `Send` | `Expired` で `retried` が true | `forget` | `Finish` |
| `Send` | `Timeout` または `Other` | なし | `Finish` |

仕様の `call` の down 枝と 404 枝、`lostResponse` は、失敗した action の中で `resent` と `retried` を更新します（`httpSession.qnt` L98-L109, L125-L128）。既存の `registry_mbt_tests.rs` は `Driver::step` の後に `State::from_driver` で全状態を組み、quint-connect に完全一致で比べさせます（L401-L474）。フラグを次の `next()` まで遅らせると、失敗 action の直後の比較で 1 action ずれます。この表はフラグを `Send` の失敗分類で立て、`next()` を `stage` の読み出しだけにします。

`Expired` の作り直しで `retried` が立つため、そのあとの 3 回目の送信が `NotSent` や `Lost` になっても再送しません。実装の 3 回目が失敗を直接返す動作と同じです。

`Send` は実行のたびに直前の `failure` と `success` を新しい結果で置き換えます。`Establish` は成功時に `session` を更新し、`failure` を消します。`failure` は終端の結果を返すためと、投影の分類のために残します。再送のために `stage` を `Send` に戻した場合も、`failure` は最後の分類を保持します。`next()` は `stage` だけを見ます。`Send` は実コードの `call_once`（L570-L578）を 1 回だけ呼び、`ExchangeError` を `SendFailure` に分類します。分類は現在の `ExchangeError` の判定をそのまま使います（L826-L863）。

- `SessionExpired` は `Expired`。このとき `forget(&session)` を呼びます（L154-L159）。
- `Transport(NotSent(_))` は `NotSent`。
- `Transport(Io(_))` は `Lost`。
- `Transport(Timeout(_))` は `Timeout`。読み取りは再送しません。MBT はこの経路を生成しません（§4.4）。
- `Status(404)` は、読み取り用なら `Expired` として `forget` し、書き込み用なら `Other` として `forget` します（L541-L548）。読み取りの素の 404 だけが失効と同じ扱いです。
- それ以外は `Other`。これには HTTP ステータス、`InvalidJson`、`Protocol` を含みます。MBT はこの経路を生成しません（§4.4）。

`Establish` は `ensure_session` を呼び、失敗を `not_sent`（L586-L591）で包みます。失敗は `fail_establish` で `CallFailure::Establish` として `Finish` へ進みます。読み取りでも書き込みでも `Rejected` です。`Send` の成功は `unwrap_result`（L593-L598）で `Value` にします。JSON-RPC のエラーは `TransportError::Rpc` になり、このモデルの外です（§4.4）。

本番の `tools_call` は `CallFlow` の `Finish` まで段を実行し、成功なら値を返し、失敗なら `TransportError` を返します。`aux_budget_exhausted` の確認（L522, L530, L555, L561）は本番のループに残します。MBT のハンドルは予算を持たないため、この分岐は踏みません。

この形にすると、MBT は「実コードの判断列」を再生します。ドライバが仕様に合わせて再試行を独自に実装するのではありません。`next()` が `Finish` を返したあとにトレースが同じ要求へ `call` を出せば、ドライバは「実装は終端なのに仕様は続く」として失敗します。`next()` が `Send` を返したのに仕様が `Rejected` なら、状態の不一致として失敗します。

### 3.5 失効と作り直しの seam（404）

- `Send` が `Expired` を受け取ると、実コードの `forget`（L154-L159）を呼びます。`current` が失効した ID と同じときだけ `None` にします。仕様の `slot' = if (SHARED and slot == r.sid) NONE else slot`（L109）と同じです。
- 次の `acquire` は `ensure_session` を呼びます。ほかの要求が先に作り直していれば、`current()` がその ID を返します。仕様の「作り直したセッションを 1 つだけ共有する」に対応します。
- 作り直しに失敗した場合、書き込みは `WriteFailure::Failed`、読み取りは失敗として返り、どちらも仕様の `Rejected` になります。仕様の `Retrying` からの `acquire` の失敗（`Rejected`）に対応します。
- 素の HTTP 404（本文が -32002 でない）は、読み取りでは失効と同じに扱い、書き込みでは `forget` して終端にします（L541-L548）。仕様の 404 は -32002 の失効を指すため、fake は書き込みにも -32002 を返します。素の 404 は §8 の範囲外です。

### 3.6 終了の seam（`stop` / `start`）

- `stop` は fake の待ち受けを閉じ、`sessions` を空にし、`up=false` にします。実装の `HttpSession` は古い `session_id` を保持したままです。仕様の `live' = Set()`、`slot` 不変に対応します。
- `start` は同じポートで待ち受け直し、`up=true` にします。`sessions` は空のままです。次の `call` は古い ID で 404 を受け、`Retrying` になります。
- backend の停止時に送る DELETE（`HttpSession::close`）と、最後の持ち主が消えたときの DELETE（`SessionInner::drop`）は、本モデルの action にありません。endpoint モデル（`noOrphanSession`・`slotSessionIsLive`）と shutdown モデル（`respondingSessionsClosed`）が担います。

### 3.7 時計 seam を持たない理由

仕様は時刻を持ちません。`request_timeout` は実時間ですが、fake はすべての要求に即座に応答するか、即座に接続を閉じます。したがって、トレースの途中で実時間の期限が切れることはありません。ドライバは `request_timeout` を十分大きな値（例：30 秒）にし、期限切れが起きたらテストの失敗として扱います。

`tokio::time::pause()` は使いません。先行モデルの教訓どおり、実 I/O 待ちと仮想時計を同時に進めると、期限の早期発火を起こします。本モデルは時計を進める action を持たないため、この問題を避けられます。

### 3.8 seam の置き場所と本番改変のまとめ

| seam | 置き場所 | 本番改変 |
| --- | --- | --- |
| HTTP の境界（セッション ID、停止、404、応答喪失） | `backend/src/mcp/http_session_mbt_tests.rs` のインプロセス fake サーバー | なし（テスト資産のみ） |
| `CallFlow`（確立・送信・失効・再送の判断列） | `backend/src/mcp/http.rs` の `tools_call` の近く | **中**：`tools_call` を `CallFlow` のループへ置き換える。本番の挙動はほぼ変えない（下の注記） |
| 書き込みの Unknown / Rejected の分類 | `backend/src/mcp/mod.rs` の `pub(crate) fn write_transport_is_unknown(&TransportError)` へ切り出し、`failure.rs` の `write_failure` が使う | **小**：分類の 1 箇所を共有する。本番の挙動は変えない |
| slot と要求の観測 | `http.rs` の子モジュール（`SessionInner::current` などを直接見る） | なし（`#[cfg(all(test, feature = "quint-mbt"))]` の内側） |
| fake の停止と再開 | ドライバ内の `TcpSocket`（`SO_REUSEADDR`） | なし |

注記：`CallFlow` 化により、二度目の 404（`Expired` で `retried` が true）のときに `forget` する設計は、仕様の「404 のたびに slot を空ける」に一致します。ただし、現行の `tools_call` の 3 回目送信は `forget` しません（`http.rs` L564-L567 は直接返します）。この 1 点だけ、ごく小さく挙動が変わります。これは潜在的な仕様乖離を塞ぐ良性の修正です。

`CallFlow` の取り出しは、`tools_call` の判断を 1 箇所に保つための変更です。`CallFlow` と `CallStep` は `http.rs` の内部に置き、クレート外へ公開しません。`write_transport_is_unknown` は `failure.rs` の分類を 1 箇所に保つための変更です。`failure_tests.rs` が既存の分類を固定します。

---

## 4. 対応表（Quint 決まり c）：ドライバ契約（Quint action ↔ 実コードの写像、state 投影）

### 4.1 テストファイルの配置と実行基盤

- 新規ファイル：`backend/src/mcp/http_session_mbt_tests.rs`
- モジュール組み込み：`backend/src/mcp/http.rs` の末尾（`mod tests` の後）に次を追加します。

```rust
#[cfg(all(test, feature = "quint-mbt"))]
#[path = "http_session_mbt_tests.rs"]
mod http_session_mbt_tests;
```

- 実行基盤：`tokio::runtime::Builder::new_current_thread().enable_all().build()`。`tokio::time::pause()` は使いません。
- ドライバは `McpClientRegistry::new()` を作り、`http_session("resident", &server)` で 1 つの `HttpSession` を得ます。要求ごとに `HttpReadHandle::with_session`（読み取り）または `with_session_for_write`（書き込み）を作ります。ハンドルは `request_timeout = 30s` で作ります。
- 各トレースの `init` と、Quint 0.32.0 が有限トレースの先頭に残す初期 `step` の両方を `reset()` として扱います（既存の `write_ledger_mbt_tests.rs` と同じ）。
- fake サーバーは `TcpSocket` で `127.0.0.1:0` に bind し、ポートを固定します。`reset()` は古いセッションの DELETE を待ったあと `generation` を 1 進め、`next_sid = 0`、`sessions = {}`、`up = true` にします。session ID は `g<generation>-s<sid>` です。

### 4.2 action の写像（全 6 action と `init`）

`mbt::nondetPicks` は `arrive` が `id` と `write`、`acquire`・`call`・`lostResponse` が `id`、`stop` と `start` は無しです。`id` は `0..=5` です。

| `mbt::actionTaken` | ドライバが実行する実コードと検証 |
| --- | --- |
| `init` / 初期 `step` | ランタイム、レジストリ、`HttpSession`、fake サーバー、要求表を初期化する。前のトレースのハンドルを落とし、fake のセッションと処理回数を消す |
| `arrive(id, write)` | 要求表に `id` が無いことを確かめ、`arrived` フラグを立て、`sid=-1`、`delivered=0`、`resent=false`、`retried=false` にする。`write` に応じて読み取り用または書き込み用のハンドルを作る。実コードは呼ばない |
| `acquire(id)` | `CallFlow::next()` が `Establish` であることを確かめる。書き込みなら `handle.connect()` を先に実行し、そのあと `CallFlow::Establish` を実行する。読み取りは `Establish` だけを実行する。`handle.connect()` が失敗したら `CallFlow::fail_establish(error)` に渡し、`failure=Establish`、`stage=Finish` にする。成功なら返った `sid` を `flow.session` に記録する。`next_sid` が 1 増えた場合は新しいセッション、増えない場合は既存の slot の再利用として検証する。失敗なら `Rejected` にする。`ensure_session` の失敗は `not_sent` を通す |
| `call(id)` | `next()` が `Send` であることを確かめ、`_mbt_request=id` とモード `respond` で `call_once` を 1 回実行する。結果が `Delivered`・`Expired`・`NotSent` のいずれかであることを確かめる。`Lost`・`Timeout`・`Other` は action と実装の分類が食い違うため、範囲外として明示的に失敗させる |
| `lostResponse(id)` | fake が `up` かつ要求の `sid` が生きていることを確かめる。モード `drop` で `call_once` を 1 回実行し、結果が `Lost` であることを確かめる。`Delivered`・`Expired`・`NotSent`・`Timeout`・`Other` なら明示的に失敗させる |
| `stop` | `up` が true で `stops < 2` であることを確かめる。fake の待ち受けを閉じ、`sessions` を空にし、`up=false`、`stops+=1` にする。`HttpSession` の `current` は触らない |
| `start` | `up` が false であることを確かめる。fake を同じポートで待ち受け直し、`up=true` にする。`sessions` は空のまま |

`call` と `lostResponse` はどちらも `Send` ですが、fake のモードと結果の分類で区別します。`call` が `Lost` を返すのは、fake が応答を落としたときだけです。ドライバはモードを action に合わせて設定するため、この食い違いは実装の分類ミスとして現れます。`resent` と `retried` は `call` と `lostResponse` の `Send` が失敗を分類した時点で立ちます。`next()` は立てません。

### 4.3 state 投影

`HttpSessionState`（`impl State<HttpSessionDriver>`）で、仕様の状態変数を実コードの観測値へ投影します。除外する変数はありません。

| 仕様の状態変数 | 投影元 | 備考 |
| --- | --- | --- |
| `requests` の `phase` | ドライバの要求表と `CallFlow::stage`、`SendFailure` の分類 | `Arrived` は要求表の `arrived` フラグが立っていて、`session`・`failure`・`success` がすべて `None` のとき。`Ready` は `arrived` が立っていて `stage==Send`。`Retrying` は `stage==Establish` かつ `retried`。`Succeeded` は `success`。`Rejected` と `Unknown` は `Finish` の分類で決める（§4.4） |
| `requests` の `sid` | `CallFlow::session` を整数へ写す。未確立は `-1` | fake が `g<generation>-s<sid>` を採番し、ドライバが `s<sid>` の部分を整数へ写す |
| `requests` の `write` | `arrive` の `write` | 読み取り用と書き込み用のハンドルの別 |
| `requests` の `resent` | `CallFlow::resent` | `Send` が接続失敗を分類した時点で立つ。接続失敗で同じセッションへ送り直したか |
| `requests` の `retried` | `CallFlow::retried` | `Send` が `Expired` を分類した時点で立つ。404 でセッションを作り直したか |
| `requests` の `delivered` | fake の `_mbt_request` ごとの処理回数 | 生きたセッションで `tools/call` を処理した回数。404 と接続失敗は数えない |
| `up` | ドライバの fake の状態 | `stop` で false、`start` で true |
| `live` | fake の `sessions` のうち `live=true` の ID 集合 | `stop` で空、`initialize` で追加、`DELETE` で削除 |
| `slot` | 実 `HttpSession` の `SessionInner::current()` を整数へ写す。`None` は `-1` | `forget` と `establish` の結果を直接見る |
| `nextSid` | fake の `next_sid` | `initialize` の採番回数。`stop` でも保持する |
| `stops` | ドライバの `stop` 回数 | 最大 2 |

`requests` の表そのものはドライバが持ちます。ただし、`phase` と `sid` と `resent` と `retried` は `CallFlow` の実状態から写し、`delivered` は fake の実処理回数から写します。ドライバが仕様に合わせて値を選ぶのではありません。`resent` と `retried` は失敗した action の分類時に立つため、失敗 action の直後の比較でも仕様と一致します。`next()` はフラグを変えません。

### 4.4 投影の規則と保証範囲

`Finish` に達したときの `phase` は、要求の種類と `SendFailure` の分類で決めます。

| 要求 | `Finish` の原因 | 仕様の `phase` |
| --- | --- | --- |
| 読み取り | 成功 | `Succeeded` |
| 読み取り | `Establish` の失敗 | `Rejected` |
| 読み取り | `NotSent`・`Lost`・`Expired`・`Other` のいずれか | `Rejected` |
| 読み取り | `Timeout` | 範囲外として明示失敗（仕様は再送を期待し、実装は再送しない） |
| 書き込み | 成功 | `Succeeded` |
| 書き込み | `Establish` の失敗 | `Rejected` |
| 書き込み | `NotSent` | `Rejected`（要求は届いていない） |
| 書き込み | `Lost` | `Unknown`（届いたか不明） |
| 書き込み | `Timeout` | `Unknown`（届いたか不明。MBT は生成せず、観測したら範囲外として明示失敗） |
| 書き込み | `Expired` | `Rejected`（要求は処理されていない） |
| 書き込み | `Other` | `write_transport_is_unknown` に従う。`Http` は `Rejected`、`InvalidJson`・`Protocol` は `Unknown`。MBT は `Other` を生成しない |

書き込みの事前 `connect` の失敗は `CallFailure::Establish` として記録するため、`Establish` の失敗と同じ行で `Rejected` になります。slot が空のときの down-server の書き込みも、この行で扱います。

書き込みの `NotSent` と `Lost` の区別は、`failure.rs` の `write_failure` と同じ分類を使います。`backend/src/mcp/mod.rs` へ `pub(crate) fn write_transport_is_unknown(&TransportError) -> bool` を切り出し、`write_failure` と MBT の両方がそれを使います。`TransportError::Io`・`Timeout`・`ProcessExited`・`InvalidJson`・`Protocol` は `Unknown`、`NotSent`・`NotSentTimeout`・`Rpc`・`Http`・`Spawn`・`Backoff` は `Failed` です（`failure.rs` L142-L180）。

次の 4 点は、MBT の保証範囲を外れます。外れた入力を観測した場合は、汎用の状態不一致ではなく、範囲外であることを名指しして失敗させます。

1. **応答喪失の `Timeout`**：仕様の `lostResponse` は時間切れを含みますが、実装の読み取り再送は `Io` と `NotSent` だけです（L836-L838）。fake は接続を閉じて `Io` を作り、`Timeout` は作りません。書き込みの `Timeout` は `Unknown` になり仕様の書き込み側と一致しますが、読み取り側は一致しないため、経路を分けずに範囲外とします。`Timeout` が観測されたら「仕様は読み取りを再送するが、実装は `Timeout` を再送しない」と明示して失敗させます。時間切れの扱いは既存テストと、必要なら別 issue で決めます。
2. **素の HTTP 404（書き込み）**：仕様の 404 は -32002 の失効です。実装は書き込みの素の 404 を失効と区別し、送り直さずに `forget` して終端にします（L541-L548）。fake は書き込みにも -32002 を返します。素の 404 を観測したら範囲外として失敗させます。読み取りの素の 404 は実装も失効と同じに扱うため、範囲内です。
3. **接続を張れたあと、サーバーが要求を受け取る前の `Io`**：実装は `Io` を「届いたか不明」として扱います。仕様の `lostResponse` は「届いて処理された」ことを前提にします。fake は必ず処理回数を進めてから応答を落とすため、MBT の範囲では `Unknown` は `delivered>0` になります。処理回数が 0 の `Io` を観測したら、モデルの前提外として明示的に失敗させます。実装がこの場合も `Unknown` にするのは保守的な振る舞いで、書き込みの冪等キーの台帳（`decision-write-retry`）が担います。
4. **JSON-RPC のエラーと HTTP ステータス**：仕様は成功と輸送の失敗だけを持ちます。`Delivered` でも JSON-RPC のエラーなら範囲外として明示的に失敗させます。fake は成功の応答だけを返します。HTTP ステータスのエラーは `Other` として扱い、MBT は生成しません。

この 4 点により、`unknownMeansDelivered` を「実装が常に満たす」と主張しません。MBT が保証するのは、fake が作る「届いてから応答を失った」経路で、実装の分類が仕様と一致することです。

### 4.5 リセットと後始末

- `reset()` は、まず待つ対象の `sid` を `current()` から控えます。次に、全要求のハンドルと `CallFlow`、レジストリ、`HttpSession` を `runtime.block_on` の内側で落とし、`tokio::task::yield_now().await` を挟んでから待機まで進めます。`SessionInner::drop` は `Handle::try_current()` でランタイムを探すため（L383-L387）、ランタイム外で最後の所有者を落とすと DELETE が送られず、次の待機が毎回タイムアウトします。`registry_mbt_tests.rs` の `reset`（L205-L217）と同じ方式です。この DELETE は待たずに spawn されるため、1 回の `yield_now` では完了を保証できません。
- fake の待ち受けが動いていて、古いセッションが生きている間は、その `live` が false になるまで最大 2 秒待ちます。`Notify` を使い、`registry_mbt_tests.rs` の `wait_until_closed`（L241-L259）と同じ方式にします。前のトレースが `stop` で終わっていれば待ち受けが無いので、この待ちは省きます。古いセッションが無い場合も待ちません。
- 待ちが終わったら、時間切れでも、`generation` を 1 進め、以後の session ID を `g<generation>-s<sid>` にします。遅れて届いた前のトレースの DELETE は generation 不一致で無視されます。次のトレースの `s0` は消えません。
- そのあと fake の待ち受けタスクと接続タスクを abort し、`sessions` と処理回数を消し、`next_sid=0`、`up=true` にします。待ち受けが閉じていれば同じポートで起動し直します。
- 1 トレースの途中で失敗した場合も、次の `init` で同じ後始末を通します。待ち受けの再 bind に失敗した場合は、テストの失敗として報告します。

この generation 付き ID と DELETE の照合は、endpoint の `registry_mbt_tests.rs`（L522-L589）と同じ方式です。前のトレースの DELETE が次のトレースへ漏れないことを、既存の実装パターンで担保します。

---

## 5. seed 選定と網羅性の実測方針（action 到達）

### 5.1 選定 seed とパラメータ

- 選定：`seed = "0x310"`、`max_samples = 200`、`max_steps = 30`。`0x310` は `mutants.sh` と README の検査と同じ seed で、witness の既知値と比較しやすい値です。
- `#[quint_run]` の設定：

```rust
#[quint_run(
  spec = "../specs/quint/mcp-http-session/httpSession.qnt",
  main = "fixed",
  max_samples = 200,
  max_steps = 30,
  seed = "0x310"
)]
fn mbt_http_session_matches_mcp_http_session_spec() -> impl Driver {
  HttpSessionDriver::new()
}
```

- 実測（`quint run httpSession.qnt --main=fixed --max-steps=30 --max-samples=200 --n-traces=200 --mbt --out-itf=... --seed=0x310`、200 トレース）：

| action | 回数 |
| --- | ---: |
| `arrive` | 1200 |
| `acquire` | 1335 |
| `call` | 825 |
| `lostResponse` | 654 |
| `stop` | 400 |
| `start` | 400 |
| `init` / 初期 `step` | 12 / 188 |

全 6 action と `init` が到達します。最少は `stop` と `start` の各 400 回です。trace の長さは最短 20、最長 31、平均 24.90 です。

- 100 トレースでも全 action が到達します。`acquire=667`、`arrive=600`、`call=422`、`lostResponse=320`、`stop=200`、`start=200`、`init=7`、`step=93`。CI 時間が厳しい場合は 100 に下げられます。

### 5.2 経路の到達

同じ 200 トレースで、連続する 2 状態の差分を見て、各変異を発火する action の遷移を数えました。表のうち M03/V3 と V6 は遷移で数え、それ以外は状態の出現で数えました。

| 経路 | 到達したトレース |
| --- | ---: |
| `Retrying` を含む | 57 / 200 |
| M03/V3 が発火する 404 遷移（404 の直前の slot が NONE でも対象 sid でもない `call`） | 42 / 200 |
| V6 が発火する失敗する書き込み `acquire`（`up=false`、slot 空、`Arrived` または `Retrying`、結果 `Rejected`） | 33 / 200 |
| 2 つ以上の異なる要求 `sid` を含む | 53 / 200 |
| `Unknown` を含む | 158 / 200 |
| `Rejected` を含む | 145 / 200 |
| `resent=true` を含む | 148 / 200 |
| `delivered>=2` を含む | 142 / 200 |

`Retrying` の要求と異なる `slot` が同時に生きる状態は 50 本ありますが、その状態は 404 の後に別の要求が新しい `slot` を作っただけでも成り立ちます。M03 が発火するのは、404 の時点で `slot` が NONE でなく、対象の `sid` とも異なる遷移だけです。その遷移を含むトレースは 42 本あります。M03 の変異はこの遷移で `slot` の不一致になります。`up=false` かつ書き込みの `Arrived` を含むトレースは 136 本ありますが、`acquire` が実行されるか、slot が空かを見ていません。V6 が発火するのは、`up=false`、slot 空、書き込みの `Arrived` または `Retrying` で `acquire` が失敗する遷移です。その遷移を含むトレースは 33 本あります。

### 5.3 seed の再探索手順

仕様や実装を変えたときは、次の手順で action 到達と経路の到達を測り直します。

```sh
work=$(mktemp -d)
./node_modules/.bin/quint run specs/quint/mcp-http-session/httpSession.qnt \
  --main=fixed --max-steps=30 --max-samples=200 --n-traces=200 \
  --mbt --out-itf="$work/t_{seq}.itf.json" --seed=0x310
jq -r '.states[]."mbt::actionTaken"' "$work"/t_*.itf.json | sort | uniq -c
rm -rf "$work"
```

全 6 action と `init` が 1 回以上出ることを必須とします。出ない action があれば、`max_samples` を増やす、`max_steps` を増やす、複数 seed を試す、の順で調整します。`stop` と `start` は 1 トレースあたり最大 2 回で、200 トレースでは各 400 回です。

§5.2 の遷移は、ITF の連続する `states` の `mbt::actionTaken` と `mbt::nondetPicks.id`、`requests` の前後の値を見て数えます。M03/V3 は `call` の直前に `requests[id].phase == "Ready"`、`up == true`、`live` が対象 `sid` を含まない、`slot` が `-1` でも `sid` でもない遷移です。V6 は `acquire` の直前に `write == true`、`up == false`、`slot == -1`、`phase` が `Arrived` または `Retrying` で、直後の `phase` が `Rejected` の遷移です。

### 5.4 CI 実行時間の見積もり（Explain the Number）

仕様だけの 200 トレースは 0.92 秒です（`quint run` の実測）。これは Rust MBT ドライバの時間ではありません。MBT はトレースごとに fake サーバーの起動と HTTP 往復を行います。実装後に `make quint-mbt` で実測し、`quint-mbt` ジョブの `timeout-minutes: 15`（`.github/workflows/ci.yml` L204）に、既存のモデルと合わせて収まることを確かめます。収まらない場合は、まずトレース数を 200 から 100 へ下げます。全 action 到達は 100 でも保たれます。

---

## 6. `Makefile` と CI（`ci.yml` の `quint-mbt` ジョブ）への組み込み位置

- **`Makefile`**：変更不要です。既存の `quint-mbt` ターゲット（L112-L116）が
  `PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt`
  を実行します。テスト関数名を `mbt_...` にすれば自動的に対象になります。
- **`.github/workflows/ci.yml`**：変更不要です。`quint-mbt` ジョブ（L200-L230）は Node 22、protoc、Quint evaluator を用意し、`make quint-mbt` を実行します。`required-ci`（L232-L253）は既に `quint-mbt` を必須にしています。
- **ドキュメント同期（実装 PR 時）**：`docs/design/quint-connect.md` L250 の低優先 3 モデルの行を、3 モデルそれぞれの「導入済み」の行へ分けます。`specs/quint/mcp-http-session/README.md` L5 の「機械的にはつながっていません」を、MBT ドライバのパスと実行設定に合わせて更新します。

---

## 7. 壊した実装で確実に失敗することを確認する検証計画

実装 PR の完了前に、本番コードの守りを 1 箇所ずつ一時的に壊し、MBT が非 0 で失敗することを確かめます。仕様側は `mutants.sh` が 8 変異（M01-M08）で 6 不変条件の違反を実測済みです。実装側の変異は、この 8 変異を `CallFlow` と分類の実装へ写します。

| # | 一時的に壊す本番コード | 再現する不具合（対応する仕様不変条件 / `mutants.sh`） | MBT で期待される失敗内容 |
| --- | --- | --- | --- |
| V1 | `http.rs` L485-L487 の `current()` の再利用を外し、`acquire` のたびに新しいセッションを作る | 共有 slot を使わない（M01）。`sessionsDoNotGrowWithRequests` | fake の生きたセッションが要求の数だけ増え、`live.size() <= 1` と一致しない。`nextSid` も要求の数だけ増える |
| V2 | `http.rs` L213 の `session_id` の保存を外す、または保存した ID を `current()` で返さない | 新規セッションを slot に記録しない（M02）。`onlySlotSessionLives` | fake に生きたセッションがあるのに `slot` が `-1` のままになり、`live ⊆ {slot}` と一致しない |
| V3 | `http.rs` L154-L159 の `forget` を、失効した ID と `current` の一致を見ずに無条件で消す | 404 で自分の使ったセッション以外でも slot を空ける（M03）。`onlySlotSessionLives` | §5.2 の 42 本のトレースで、404 の時点の slot が NONE でなく対象 sid と異なるため、古い要求の 404 が新しい `slot` を消し、`slot` が `-1` になって一致しない |
| V4 | `CallFlow::send()` の失敗分類で、書き込みの `Lost` でも `resent=true` と `stage=Send` にして送り直す（`retry_on_io_error` の判定を外す） | 応答を失った書き込みを送り直す（M04）。`writeDeliveredAtMostOnce` | fake の処理回数が 2 になり、`delivered <= 1` と一致しない |
| V5 | `write_transport_is_unknown` を、`NotSent` も `true` にする（届いていない書き込みを Unknown にする） | 停止中で届いていない書き込みを結果不明にする（M05）。`unknownMeansDelivered` | `delivered=0` で `phase=Unknown` になり、一致しない |
| V6 | `CallFlow` の `Establish` の失敗を、書き込みで `Unknown` にする（`not_sent` を通さない）。書き込みの事前 `connect` の失敗も同じ扱いにする | 404 後の作り直し失敗で書き込みを結果不明にする（M06）。`unknownMeansDelivered` | §5.2 の 33 本のトレースで、down-server の書き込み `acquire`（`Arrived` または `Retrying`、slot 空）が `delivered=0` の `Unknown` になり、一致しない |
| V7 | `write_transport_is_unknown` を、`Io` も `false` にする（応答を失った書き込みを Rejected にする） | 応答を失った書き込みを失敗として返す（M07）。`rejectedWriteNotDelivered` | `delivered=1` で `phase=Rejected` になり、一致しない |
| V8 | `CallFlow::send()` の失敗分類で、読み取りの `Lost` を `retried` の後でも `resent=true` と `stage=Send` にして送り直す、または再送の上限を外す | 応答を失った読み取りの再送上限を外す（M08）。`readDeliveredAtMostThreeTimes` | 1 件の読み取りの処理回数が 3 を超え、`delivered <= 3` と一致しない |

検証実行手順（実装 PR 時）：

```sh
# 1. 正常系
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt_http_session
make quint-mbt

# 2. 変異前の実装をコミットして基準を作る（未コミットの実装変更があれば）
git add backend/src && git commit -m "test(mcp): mcp-http-session MBT 実装"

# 3. V1〜V8 を 1 件ずつ適用する
#    変異ごとに差分を保存し、MBT の成否にかかわらず逆適用で戻す
git diff -- backend/src > /tmp/mcp-http-session-vN.patch
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt_http_session
git apply -R /tmp/mcp-http-session-vN.patch

# 4. 通常ビルド・テスト・カバレッジへの非干渉
make done
```

変異検査では `git checkout -- backend/src/` を使いません。変異前の実装をコミットし、変異の差分だけを逆適用して戻します。各変異の前後で `git status --short` が空であることを確かめます。

変異を当てたときに MBT が失敗しない場合は、その変異が選定 seed のトレースで踏まれていない可能性があります。§5.3 の action 到達と §5.2 の経路到達を測り直し、必要なら `max_samples` を増やします。

---

## 8. 検査の大きさと見られないもの（Quint 決まり d）

本仕様の検査は `quint run` の乱数シミュレーションであり、Apalache 等の全状態探索ではありません。MBT は選ばれたトレースを実コードへ再生するだけです。次は見ていません。

- **選ばれたトレースの外**：200 トレース（CI 短縮時は 100 トレース）で踏んだ状態だけを比べます。6 個の不変条件はモデル側の `quint run` と `mutants.sh` が検査し、MBT はそのトレース上の実装状態を照合します。MBT 自身は不変条件を評価しません。
- **本当の並行実行**：要求は action の順に 1 つずつ実行します。2 つの要求が同時に `establish` の鍵を待つこと、`current()` の確認と ID の保存の間の割り込み、HTTP 接続の同時利用は再生しません。`http_read_test.rs` L307-L338 の共有セッションの同時復帰がこの部分を担います。
- **応答喪失の時間切れ**：仕様は時間切れを含みますが、実装の読み取り再送は `Io` と `NotSent` だけです（§4.4）。MBT は `Io` だけを再生します。
- **素の HTTP 404（書き込み）**：実装は -32002 と区別します（§4.4）。MBT は -32002 だけを再生します。
- **接続を張れたあと、サーバーが要求を受け取る前の `Io`**：実装は `Io` を「届いたか不明」として扱います。MBT は「処理してから応答を落とす」経路だけを再生します。
- **HTTP ステータスのエラーと道具のエラー**：500 などのステータス、JSON-RPC のエラー、`isError` の道具のエラーはモデルにありません。`http_read_test.rs` と `write_grpc_test.rs` が担います。
- **`request_timeout` の実時間の期限切れ**：MBT では十分大きな値にし、期限切れを起こしません。時間切れの分類は `http_read_test.rs` と `write_grpc_test.rs` が担います。
- **明示的な DELETE と `Drop`**：`HttpSession::close`、`SessionInner::drop`、`spawn_close` は本モデルの action にありません。endpoint モデルと shutdown モデルが担います。
- **確立の途中で失敗したセッションの DELETE**：`close_unsaved`（L220-L224）は本モデルの外です。`http_read_test.rs` L437-L466 が担います。
- **接続先の設定変更とトークンのローテーション**：endpoint モデルが担います。
- **道具の本文の解析**：MBT は `tools_call` を直接呼び、`extract_tool_text` を通しません。`http_read_test.rs` と `write_grpc_test.rs` が担います。
- **許可（`permits`）と補助の読みの予算（`budget`）**：MBT のハンドルはどちらも持ちません。`poller` の経路のテストが担います。

これらは隠れた仮定ではなく、設計書で明示した blind spot です。セッションの確立・維持・失効からの作り直しと、書き込みの Rejected / Unknown の分類は実コードを通すため、モデルより強い保証になります。見ていないのは、実時間、本当の並行実行、HTTP のステータスと道具の本文です。

---

## 9. `.qnt` 仕様の変更要否

**変更しない**。全 6 action は `--mbt` で到達し（§5.1）、状態変数と `nondetPicks` の写像は本設計で完結します。ゴースト変数はありません。仕様を変えずに seam 側で吸収する前提が実装時に崩れた場合に備え、次の 4 つの独立した fallback を分けて書きます。

### 9.1 `CallFlow` の取り出しが本番構造上避けられない場合

`tools_call`（L515-L568）の判断列を `CallFlow` へ取り出せない場合、MBT ドライバは `call_once` と `ensure_session` を直接呼び、`tools_call` の順序をドライバで再現します。この場合、実装の再試行方針そのものは MBT で検証できません。既存の `http_read_test.rs` が方針を担い、MBT はセッションの状態だけを検証する、と設計書に明記します。`.qnt` は変更しません。

### 9.2 `stop` / `start` の同じポート再 bind が不安定な場合

`TcpSocket::set_reuseaddr(true)` で再 bind できない環境では、fake を子プロセス（Node または小さな Rust バイナリ）にし、プロセスを終了して起動し直します。ポートは子プロセスが解放します。`.qnt` は変更しません。子プロセスにする場合も、`initialize`・`tools/call`・`DELETE` の契約は同じです。

### 9.3 応答喪失の `Timeout` を再生する必要が出た場合

仕様は `lostResponse` に時間切れを含みますが、実装の読み取り再送は `Io` と `NotSent` だけです。時間切れを MBT で再生すると、仕様は読み取りの再送を期待し、実装は再送しません。この場合は、実装を仕様に合わせて `Timeout` も読み取りで再送する変更を検討するか、仕様の `lostResponse` を `Io` に限定する変更を検討します。後者は `.qnt` の変更になるため、`mutants.sh` の 8 変異・6 不変条件・6 action 到達を複数 seed で再実測し、結果を実装 PR に記します。本設計の現時点の判断は「`.qnt` 変更なし、`Timeout` は保証範囲外として明示失敗」です。

### 9.4 接続後の `Io` を「届いていない」と扱う必要が出た場合

実装は `Io` を「届いたか不明」として `Unknown` にします。仕様の `unknownMeansDelivered` は「届いていない書き込みを Unknown にしない」を要求します。接続後の `Io` が実際に届いていない場合までモデルで扱うなら、`init` に「`Io` は必ず届いている」制約を足すか、`lostResponse` の前提を変える必要があります。これは `.qnt` の変更になるため、再実測を同じ PR に含めます。本設計の現時点の判断は「`.qnt` 変更なし、fake は処理後にだけ `Io` を作る」です。

---

## 10. 実装 PR の完了条件

1. `backend/src/mcp/http_session_mbt_tests.rs` が `#[quint_run(spec = "../specs/quint/mcp-http-session/httpSession.qnt", main = "fixed", max_samples = 200, max_steps = 30, seed = "0x310")]` で動く。
2. `make quint-mbt` が通り、選定 seed で全 6 action と `init` が到達する（§5.1 を再実測）。§5.2 の経路到達も再実測する。
3. §7 の V1〜V8 を 1 件ずつ当てて、すべて MBT が非 0 で失敗する。
4. `make done`（`RUST_TEST_THREADS=1 make done`）が通り、`cargo clippy --workspace --all-targets --all-features -- -D warnings` が通る。`CallFlow` と `write_transport_is_unknown` は本番コードが使うため、feature 無効時も未使用警告を出さない。
5. `docs/design/quint-connect.md` L250 と `specs/quint/mcp-http-session/README.md` L5 を「導入済み」に更新する。
6. `.qnt` を変更していない。変更が必要になった場合は §9 の fallback と再実測結果を同じ PR に含める。
