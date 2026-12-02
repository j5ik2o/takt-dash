# 設計：`quint-connect` 次期モデル接続 — `mcp-http-session-endpoint`

`specs/quint/` 配下の全 16 仕様と既存 MBT ドライバの一次資料を照合したうえで、未接続モデルの中から次期 1 モデルとして **`mcp-http-session-endpoint`**（`specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt`）を選定し、`McpClientRegistry`（`backend/src/mcp/registry.rs`）および `HttpSession`（`backend/src/mcp/http.rs`）へ `quint-connect` で機械接続するための上流設計書である。

基準コミット：`c0d3713`（`origin/main`）

---

## 1. 一次資料照合：全 16 仕様の接続済み・未接続一覧

`docs/design/quint-connect.md`（L234-L249）、`specs/quint/` 配下の全 16 ディレクトリ、`backend/src/**/*_mbt_tests.rs`（7 件）、および TypeScript 側の MBT テスト配置（3 件）を直接照合した。

> **補足（TS 側テスト配置の一次確認）**：`docs/design/quint-connect.md`（L76-L78）の方針どおり、`@firfi/quint-connect` のテストは `frontend/web/test/`（通常の `npm run test` および `c8` カバレッジ対象）から分離して **`frontend/web/mbt/*.mbt.test.ts`** に配置されている（`frontend/web/test/` 配下に `quint-connect` テストは 0 件）。

### 1.1 接続済み（10 / 16 仕様）

| # | Quint 仕様（`specs/quint/`） | 言語 | 接続先ドライバ（一次資料） | 実行設定（`main` / `samples` / `steps` / `seed`） |
| --- | --- | --- | --- | --- |
| 1 | `decision-write-retry` | Rust | `backend/src/grpc/write_ledger_mbt_tests.rs`（L348-L357） | `fixed` / `100` / `20` / `0x305` |
| 2 | `decision-pending-check` | Rust | `backend/src/grpc/pending_check_mbt_tests.rs`（L666-L672） | `fixed` / `100` / `20` / `0x319` |
| 3 | `merge-wait-start` | Rust | `backend/src/mcp/tools/merge_wait_start_mbt_tests.rs`（L440-L446） | `fixed` / `100` / `30` / `0x90` |
| 4 | `activity-failure-events` | Rust | `backend/src/poller_activity_failure_mbt_tests.rs`（L516-L522） | `fixed` / `100` / `20` / `0x151` |
| 5 | `poller-event-recording` | Rust | `backend/src/poller_event_recording_mbt_tests.rs`（L467-L473） | `fixed` / `100` / `25` / `0x26` |
| 6 | `poller-tiers` | Rust | `backend/src/poller_tiers_mbt_tests.rs`（L843-L849） | `fixed` / `100` / `80` / `0x41` |
| 7 | `refresh-demand` | Rust | `backend/src/refresh_mbt_tests.rs`（L524-L530） | `fixed` / `50` / `150` / `0x40` |
| 8 | `state-stream-watchdog` | TS | `frontend/web/mbt/state-stream-watchdog.mbt.test.ts`（L291-L299） | `fixed` / `50` / `40` / `0x383` |
| 9 | `state-stream-relay` | TS | `frontend/web/mbt/state-stream-relay.mbt.test.ts`（L596-L604） | `fixed` / `1000` / `40` / `0x386` |
| 10 | `decision-offline-actions` | TS | `frontend/web/mbt/decision-offline-actions.mbt.test.ts`（L530-L538） | `fixed` / `100` / `30` / `0x450` |

### 1.2 未接続（6 / 16 仕様：うち対象外 1 件、Rust 候補 5 件）

| # | Quint 仕様（`specs/quint/`） | 言語 | 対応する本番実装 | 区分・現状 |
| --- | --- | --- | --- | --- |
| 11 | **`mcp-http-session-endpoint`** | Rust | `backend/src/mcp/registry.rs`, `backend/src/mcp/http.rs` | **未接続（今回選定）** |
| 12 | `mcp-http-session` | Rust | `backend/src/mcp/http.rs` | 未接続（次々期候補：後述の seam 課題あり） |
| 13 | `backend-shutdown-deadline` | Rust | `backend/src/main.rs`, `poller_stop.rs`, `mcp/registry.rs`, `mcp/http.rs` | 未接続（4 モジュール横断＋仮想時間×実 I/O の同期が重い） |
| 14 | `run-detail-deadline` | Rust / TS | `backend/src/grpc/mod.rs`, `detached_read.rs`, `frontend/web/src/grpc/client.ts` | 未接続（stdio 子プロセス＋Rust/TS 言語横断の期限境界） |
| 15 | `mcp-child-process` | Rust | `backend/src/mcp/client.rs`, `backend/src/grpc/write_ledger.rs` | 未接続（実 OS 子プロセス制御＋`std::time::Instant` 時計 seam が必要） |
| 16 | `review-thread-ack` | Shell | 別リポジトリ `j5ik2o/ci`（`scripts/review-thread-resolution.sh`） | **対象外**（`docs/design/quint-connect.md` L249） |

---

## 2. 次期 1 モデル選定：`mcp-http-session-endpoint`

未接続の Rust 5 候補を「バグ影響度」「状態遷移の重要度」「接続の明確さ（既存本番コードへのクリーンなドライバ接続性）」の 3 軸で比較した結果、**`mcp-http-session-endpoint`** を次期 1 モデルに選定する。

### 2.1 5 候補の比較

| 候補 | バグ影響度 | 状態遷移の重要度 | 接続の明確さ（本番コード改変要否） | 判定 |
| --- | --- | --- | --- | --- |
| **`mcp-http-session-endpoint`** | **高**：接続先変更・トークンローテーション直後に旧設定要求が新 `slot` を上書きし、以降の全画面読み書きが旧接続先へ吸い込まれる／takt-mcp 側に TTL なしセッションが永続リーク（issue #364） | **高**：`UNCONFIGURED` → 反映済み → 接続先変更／削除、共有 `slot`・ephemeral 払い出し・`Drop` による `DELETE` 回収の全 5 action・4 安全不変条件 | **最高（本番改変ゼロ）**：`McpClientRegistry::retain_configured`・`http_session` は同期・決定的。`HttpSession::shares_with`/`server` 既存の観測 API に加え、インプロセス fake HTTP サーバー（別ポート＋別トークンの主テストと、同一ポート＋別トークンのトークン単独変更テストの 2 本構成）へ `SessionInner::drop` の実 `DELETE` を流して `closeUnowned` まで丸ごと実機検証可能 | **採用** |
| `mcp-http-session` | **最高**：セッションリーク・重複書き込み・誤 `Unknown`（`WriteLedger` 汚染） | **最高**：6 action・6 不変条件・並行 6 要求 | **中〜低**：`HttpReadHandle::tools_call`（`http.rs` L515-L568）が `ensure_session`・`call_once`・読み取り I/O リトライ・404 `forget`→再確立→再試行を単一 async 関数に畳み込んでおり、モデルが要求する 404 後 `Retrying` 中の他要求割り込みや `stop`/`start` 割り込み（同一ポート再バインド含む）を本番改変なしでステップ分割できない | 次々期（seam 設計後に着手） |
| `backend-shutdown-deadline` | **高**：launchd の 20 秒 SIGKILL 超過によるセッション残留 | **高**：7 action・6 不変条件 | **低**：`main.rs`・`poller_stop.rs`・`registry.rs`・`http.rs` の 4 モジュール横断＋`tokio::time::pause()` と応答しない HTTP 接続・stdio `child.kill()` の 1 秒刻み同期が必要 | 後回し |
| `run-detail-deadline` | **中〜高**：stdio 画面読み取りの打ち切りによる子プロセス破棄・再起動ループ | **中**：9 action・8 不変条件 | **低**：stdio 子プロセス起動＋Web 50s / Backend 45s の Rust/TS 境界横断 | 後回し |
| `mcp-child-process` | **中〜高**：stdio 子プロセスのリーク・dirty 再利用・バックオフ誤発火 | **高**：15+ action・16 不変条件（852 行） | **低**：`Command::spawn`・`kill_on_drop`・`std::time::Instant`（`next_spawn_at`）をステップ制御する子プロセス／時計 seam の本番導入が必須 | 後回し |

### 2.2 選定理由の要約

1. **本番主力トランスポート（常駐 HTTP）の重大バグを直接カバーできる**：`mcp-http-session-endpoint` は現在本番で常用される常駐 HTTP サーバーの設定リロード・トークンローテーション時の `slot` 整合性と、TTL のない takt-mcp セッションのリーク防止（`Drop` → `DELETE`）を検証する。
2. **既存の `proptest` より強い保証が得られる**：`backend/src/mcp/registry.rs`（L810-L874）には `http_session` と `retain_configured` の `proptest` があるが、テスト内で `HttpSession` を確立せず `DELETE` も送っていないため、**`SessionInner::drop`（`http.rs` L372-L380）が実際に takt-mcp へ `DELETE` を送って未所有セッションを閉じること（`noOrphanSession`・`slotSessionIsLive`）は未検証**である。本 MBT 接続により、レジストリの所有権遷移と `SessionInner::drop` の実 HTTP `DELETE` を一気通貫で検証できる。
3. **本番コードの変更ゼロ・フレーク要因ゼロで `quint-mbt` CI に載る**：`mutants.sh` で全 5 action の `--mbt` 到達と全 9 変異の検出が確認済みであり、`registry.rs` のサブモジュールとして配置すればカプセル化を壊さずに全状態を直接観測できる。実時間タイマー待ちや外部プロセス起動も不要である。

---

## 3. 仕様と本番コードの 1 対 1 対応表

対象仕様：`specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt`（`--main=fixed`, `MATCH_ENDPOINT = true`, L230-L232）

### 3.1 型・状態変数の対応

| Quint 仕様（`sessionEndpoint.qnt`） | 本番コード（ファイル名・行番号） | 対応・観測方法 |
| --- | --- | --- |
| `ENDPOINTS = Set(1, 2)`（L19） | `crate::config::HttpMcpServer { endpoint, authorization }`（`backend/src/mcp/registry.rs` L28, L122, L133、`backend/src/config.rs` L148-L153） | 仕様は endpoint を原子値 `1` / `2` で抽象化しているため、実装側の「URL 変更」と「同一 URL でのトークン単独変更」の両方を漏れなく検証するため 2 本の必須テストを用意する。主テストは別ポート＋別 Bearer トークンの 2 サーバー、トークン単独変更テストは同一ポート＋別 Bearer トークン（`Authorization` ヘッダで endpoint 1/2 を判別）を割り当てる |
| `REMOVED = -1`（L20） | `RegistryInner::http_endpoints` に `server_id` が存在しない状態（`registry.rs` L133, L269, L427） | `retain_configured` へ空の `BTreeMap` を渡した状態に対応 |
| `UNCONFIGURED = -2`（L21） | `RegistryInner::configured == false`（`registry.rs` L136, L269, L433） | `McpClientRegistry::new()` 直後の未反映状態。最初の `retain_configured` 呼び出しで `true` に遷移する |
| `reflected: int`（L42） | `RegistryInner::{configured, http_endpoints}`（`registry.rs` L133-L136） | `registry.inner.lock()` から直接投影：`!configured` → `-2`、`http_endpoints.get(SERVER_ID)` → `Some(ep1) => 1` / `Some(ep2) => 2` / `None => -1` |
| `slot: Slot { endpoint, sid }`（L39, L43） | `RegistryInner::http_sessions: BTreeMap<String, HttpEntry>`（`registry.rs` L121-L124, L138） | `registry.inner.lock()` から直接投影：`None` → `EMPTY_SLOT (-1, -1)`、`Some(entry)` → `(endpoint_id(&entry.server), sid_of(&entry.session))` |
| `sessions: int -> Session { endpoint, live }`（L37, L44） | `HttpSession` / `SessionInner`（`backend/src/mcp/http.rs` L68-L81）＋ takt-mcp サーバー側セッション表 | fake HTTP サーバー 1・2 が共有する観測状態：`POST initialize` で `sid = nextSid` を採番し `{ endpoint, live: true }` を登録、`DELETE`（`Mcp-Session-Id` ヘッダ付き）受信で `live = false` へ更新 |
| `nextSid: int`（L46） | `SessionInner::establish`（`http.rs` L174-L215）の `initialize` 呼び出し回数 | fake HTTP サーバー側の採番カウンタから直接投影 |
| `file: int`（L41）, `edits: int`（L47） | 設定ファイル（`backend/src/grpc/resolve.rs` L92 の `load_config`、および `backend/src/poller.rs` L576-L581 の `sync_clients` が読む設定） | ドライバ側の現在設定 `file`（初期値 `1`）と編集回数 `edits`（初期値 `0`）で表現（環境状態） |
| `requests: int -> Request { phase, endpoint, sid, staleAtAcquire }`（L28-L34, L45） | 画面読み取り（`backend/src/grpc/resolve.rs` L122-L127）および書き込み（`backend/src/grpc/lanes.rs` L62-L67）の各要求が保持する `ResolvedProject` と `HttpSession` | ドライバの要求テーブル `requests[id]` に解決済み `endpoint` と `Option<HttpSession>`（`Holding` 中のみ保持）を持ち、`phase`（`Resolved` / `Holding` / `Done`）と観測済み `sid` を投影 |

### 3.2 純粋関数・判定ロジックの対応

| Quint 仕様（`sessionEndpoint.qnt`） | 本番コード（ファイル名・行番号） | 整合性 |
| --- | --- | --- |
| `ephemeral(reflected, endpoint)`（L74-L76） | `registry.rs` L269-L272：`if inner.configured && inner.http_endpoints.get(server_id) != Some(server) { return HttpSession::for_server(server.clone()); }` | 完全一致（`UNCONFIGURED` は `!inner.configured` で偽、`REMOVED` は `None != Some(server)` で真、接続先不一致は `Some(other) != Some(server)` で真） |
| `sharesSlot(slot, endpoint)`（L70） | `registry.rs` L273-L277：`if let Some(entry) = inner.http_sessions.get(server_id) { if &entry.server == server { return entry.session.clone(); } }` | 完全一致（URL と `Authorization` トークンの両方を含む `HttpMcpServer` の値一致で共有可否を判定） |
| `keepSlot(slot, file)`（L79-L80） | `registry.rs` L423-L431：`inner.http_sessions.iter().filter(\|(id, entry)\| http.get(*id) != Some(&entry.server))` で不一致エントリを除去 | 完全一致 |
| `closeUnowned(sessions, slot, requests)`（L61-L67） | `registry.rs` L282（`drop(replaced)`）、L435-L436（`drop(inner); drop(removed);`）、要求終了時の `HttpSession` drop → `http.rs` L372-L387（`impl Drop for SessionInner` → `take_and_close()` → `spawn_close()` → `DELETE` 送信） | `Arc<SessionInner>` の参照カウント 0 到達により自動発火。ただし `spawn_close`（`http.rs` L384）は `tokio::runtime::Handle::try_current()` を要求するため、ドライバ側で Tokio ランタイム内から drop し、`DELETE` 到着を待機する |

---

## 4. Action / State の対応と除外（非対応）の根拠

### 4.1 Action 写像表（全 5 action + `init`：除外なし）

`specs/quint/mcp-http-session-endpoint/mutants.sh`（L35-L41, L130-L151）により、`fixed` の `--mbt` 出力では以下 5 action すべてが名前付き `mbt::actionTaken` として到達することが確認済みである。

| `mbt::actionTaken` | `mbt::nondetPicks` | ドライバが実行する本番処理と検証内容 |
| --- | --- | --- |
| `init`（および初期ステップ） | — | `McpClientRegistry::new()` を生成し、fake HTTP サーバー 1・2 のセッション表・採番カウンタを初期化。`file = 1`, `edits = 0`, `requests.clear()` |
| `editConfig` | `endpoint: i64`（`1`, `2`, `-1`） | ドライバの設定ファイル状態 `file = endpoint`、`edits += 1` を更新（本番の `takt-dash.toml` 書き換えに対応） |
| `reflect` | — | Tokio ランタイム内で実行する。呼び出し前に `registry.inner.lock()` で現在の `slot`（`http_sessions.get(SERVER_ID)`）を確認し（`HttpSession` はクローンせず、`slot_sid` と `entry.server` のみ観測してロックを解放）、`file == REMOVED` または `entry.server != server_for(file)` の場合に**「ドライバ自身の `requests` テーブルに `phase == Holding` かつ `session.shares_with(slot_session)`（または `r.sid == slot_sid`）の要求が 0 件か」**でレジストリ単独所有を判定する。続いて `registry.retain_configured(&BTreeSet::new(), http_map_for(file))`（`registry.rs` L415-L437）を実行し、レジストリ単独所有だった場合のみ `Drop` による `DELETE` が fake サーバーへ届くまで待機する |
| `resolve` | `id: i64`（`0..=3`） | 現在の `file`（`1` または `2`）を要求 `id` の解決済み接続先として `requests[id] = { phase: Resolved, endpoint: file, sid: -1, session: None }` に記録（`resolve.rs` L91-L94 の `load_config` 時点のスナップショットに対応） |
| `acquire` | `id: i64`（`0..=3`） | Tokio ランタイム内で実行する。呼び出し前に `registry.inner.lock()` で置換対象になり得る既存 `slot`（`UNCONFIGURED` かつ `entry.server != server_for(req.endpoint)`）の `old_sid` と、`requests` テーブル上に `phase == Holding` かつ `r.sid == old_sid` の要求が 0 件か（レジストリ単独所有か）を確認しロックを解放する。次に `let session = registry.http_session(SERVER_ID, &server_for(req.endpoint));`（`registry.rs` L266-L284）を呼び出す。直後に一時値 `&mut self` の `.await` 跨ぎを避けつつ一時クローンを明示解放するため、`let mut handle = HttpReadHandle::with_session(session.clone(), Duration::from_secs(5)); handle.connect().await; drop(handle);`（`http.rs` L427-L429, L478-L480）を実行する。<br>・**新規 `HttpSession` の場合**：fake サーバーが `POST initialize` + `POST notifications/initialized` を受け取り新規 `sid` を採番・`live = true` で登録する。ドライバは `Authorization` ヘッダおよび到達ポートが `req.endpoint` と一致することを検証する。<br>・**既存 `slot` 共有の場合**：`ensure_session`（`http.rs` L485-L487）が既存の `session_id` を即時返却するため `initialize` は発生しない。`session.shares_with(&slot_session)`（`http.rs` L116）で共有一致を確認し、既存の `sid` を記録する。<br>・**旧 `slot` 置換でレジストリ単独所有が外れた場合**：上記の事前判定が単独所有であれば、`registry.rs` L282 の `drop(replaced)` で発火した `DELETE` の到着を待機する。<br>・最後に `requests[id]` を `phase = Holding`, `sid = observed_sid`, `session = Some(session)` へ更新する |
| `finish` | `id: i64`（`0..=3`） | Tokio ランタイム内で `let held = requests[id].session.take().unwrap();` を取り出し、**最後の持ち主か**を「(a) `registry.inner.lock()` 上の `slot` が `req.sid` を保持していない（`HttpSession` はクローンせず `shares_with` / `slot_sid` で照合して即ロック解放）かつ (b) ドライバの `requests` テーブルに `j != id`・`phase == Holding`・`r.sid == req.sid` の他要求が 0 件」で判定したうえで `drop(held)` する。最後の持ち主だった場合のみ `SessionInner::drop`（`http.rs` L375-L378）が送る `DELETE` の到着を待機し、`requests[id].phase = Done` へ更新する |

### 4.2 State 投影と除外フィールドの根拠

`SessionEndpointState`（`impl State<SessionEndpointDriver>`）で比較するフィールドと、意図的に除外するゴースト変数を明示する。

| 仕様の状態変数（`sessionEndpoint.qnt`） | 投影対象 | 観測ソース / 除外根拠 |
| --- | --- | --- |
| `fixed::sessionEndpoint::file`（L41） | **比較する** | ドライバの現在設定 `file` |
| `fixed::sessionEndpoint::reflected`（L42） | **比較する** | `registry.inner` の `configured`・`http_endpoints` から直接投影（本番内部状態の検証） |
| `fixed::sessionEndpoint::slot`（L43） | **比較する** | `registry.inner.http_sessions` から直接投影（`endpoint` は `entry.server`、`sid` は `entry.session` との `shares_with` 照合で特定） |
| `fixed::sessionEndpoint::sessions`（L44） | **比較する** | fake HTTP サーバーのセッション表（`initialize` で追加、`DELETE` 受信で `live = false`）から直接投影。`noOrphanSession`・`slotSessionIsLive` を実 HTTP 往復で直接検証 |
| `fixed::sessionEndpoint::requests`（L45） | **比較する**（`phase`, `endpoint`, `sid`） | ドライバの要求テーブルから投影（`endpoint` は `session.server()` との一致も毎回検証） |
| `fixed::sessionEndpoint::nextSid`（L46） | **比較する** | fake HTTP サーバーの総 `initialize` 採番数から直接投影 |
| `fixed::sessionEndpoint::edits`（L47） | **比較する** | ドライバの `editConfig` 実行回数 |
| `Request.staleAtAcquire`（L34, L129） | **除外（ゴースト）** | witness `staleRequestServed`（L212-L213）の到達集計専用の補助フィールドであり、本番コードに相当する状態を持たない。Rust 側の既存先例 `backend/src/grpc/write_ledger_mbt_tests.rs`（L60-L68 の `WriteRetryState`：`#[serde(rename = ...)]` で比較対象フィールドのみ宣言し、未宣言の変数は serde が無視する仕組み）に倣い `RequestState` から省略する |
| `fixed::sessionEndpoint::releasedByReflect`（L49, L112-L113） | **除外（ゴースト）** | witness `oldSlotClosedOnReflect`（L223）の到達集計専用の補助変数。本番の観測対象である `slot` の解放と `sessions[sid].live == false`（実 `DELETE` 到着）は `slot` と `sessions` の投影で完全に検証される |

### 4.3 仕様と本番コードの抽象化ギャップと扱い

- **セッション確立タイミング（仕様 README L36）**：仕様では `acquire` 時点でセッションが takt-mcp に存在するものとみなすが、本番の `McpClientRegistry::http_session` は遅延確立（`HttpSession::for_server` は `session_id = None` で返し、最初の `tools/call` / `connect` で `initialize` を送る）。本ドライバでは `acquire` 内で `http_session` の直後に `HttpReadHandle::connect().await` を呼ぶことで、仕様の「置き場を作った時点でセッションがサーバーに存在する」前提と本番の `SessionInner::establish`・`SessionInner::drop`（`session_id.take()` が `Some` のときのみ `DELETE` を送る）を厳密に一致させる。
- **ドライバによる余分な `Arc` 保持の禁止と最後の持ち主判定**：`SessionInner::drop` は `Arc::strong_count == 0` になった瞬間にのみ発火する。そのため、ドライバは `sessions` 追跡テーブルに `HttpSession` のクローンを保持してはならない。`HttpSession` の強い参照を持つのは本番の `registry.inner.http_sessions` と、現在 `phase == Holding` の要求スロット（`requests[id].session`）だけに限定する（`acquire` 内の `HttpReadHandle` も `connect().await` 後に即 `drop(handle)` で解放する）。また、`holder_count()`（`http.rs` L128）を呼ぶための一時クローンによる参照カウント変動を避けるため、`reflect` / `acquire`（置換時）/ `finish` の 3 経路すべてで「最後の持ち主か（`DELETE` 待機が必要か）」の判定は **ドライバ自身の `requests` テーブル（`phase == Holding` かつ `session.shares_with(...)` / `sid` 一致の有無）と `registry.inner.http_sessions` の参照照合（非クローン）** を主材料とする。セッション ID の逆引きは「生成時に fake サーバーから得た `sid`」と `HttpSession::shares_with`（`registry.inner.http_sessions` および `Holding` 中の要求の `HttpSession` との比較）またはポインタ識別子（`Arc` を保持しない非所有トークン）で行う。
- **`DELETE` 到着待機の有限上限**：`reflect` / `acquire`（置換時）/ `finish` で最後の持ち主が drop された場合、ドライバは fake サーバーの `Notify`（または `tokio::sync::watch`）で対象 `sid` の `live == false` 遷移を待機する。万一本番コードが壊れて `DELETE` を送らない場合にテストがハングしないよう、待機には短い上限（例：`Duration::from_secs(2)`）を設け、タイムアウト時は `live == true` のまま返して直後の `State` 比較で即座に失敗させる。

---

## 5. MBT ドライバ構成と `quint-mbt` CI への組み込み

### 5.1 テストファイル配置とモジュール接続

既存の `backend/src/grpc/write_ledger.rs`（L223-L225）と同一のパターンを採用する。

- **新規テストファイル**：`backend/src/mcp/registry_mbt_tests.rs`
- **モジュール組み込み**：`backend/src/mcp/registry.rs` 末尾（`mod tests` の後、L961 直後）に以下を追加する：

```rust
#[cfg(all(test, feature = "quint-mbt"))]
#[path = "registry_mbt_tests.rs"]
mod mbt_tests;
```

- **メリット**：
  - `RegistryInner`（`configured`, `http_endpoints`, `http_sessions`）は private のまま直接観測でき、本番 API の可視性を一切広げない。
  - `#[cfg(all(test, feature = "quint-mbt"))]` でゲートされるため、`make done`（`cargo test --workspace`）や `cargo clippy --all-targets`（feature 無効時）に影響せず、`dead_code` 警告も生じない。

### 5.2 テストハーネスとモック / スタブ境界

```
┌────────────────────────────────────────────────────────────────────┐
│  quint-connect (#[quint_run])                                      │
│  specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt         │
│  --main=fixed  max_samples=100  max_steps=25  seed="0x364"         │
└──────────────────────────┬─────────────────────────────────────────┘
                           │ step(editConfig / reflect / resolve / acquire / finish)
                           ▼
┌────────────────────────────────────────────────────────────────────┐
│  SessionEndpointDriver (backend/src/mcp/registry_mbt_tests.rs)     │
│  - Tokio single-thread Runtime (enable_all)                        │
│  - 実コード: McpClientRegistry (registry.rs)                       │
│  - 実コード: HttpSession / HttpReadHandle::connect / Drop (http.rs)│
│  - 環境スタブ: file (設定ファイル相当), requests[0..=3]            │
└───────────────┬───────────────────────────────┬────────────────────┘
                │ POST initialize /             │ POST initialize /
                │ notifications/initialized /   │ notifications/initialized /
                │ DELETE (Mcp-Session-Id)       │ DELETE (Mcp-Session-Id)
                ▼                               ▼
┌──────────────────────────────┐ ┌───────────────────────────────────┐
│ In-process Fake HTTP Server 1│ │ In-process Fake HTTP Server 2     │
│ 127.0.0.1:<ephemeral port 1> │ │ 127.0.0.1:<ephemeral port 2>      │
│ Bearer token-1               │ │ Bearer token-2                    │
└──────────────┬───────────────┘ └────────────────┬──────────────────┘
               └──────────────┬───────────────────┘
                              ▼
             Shared FakeSessionsState (Arc<Mutex<...>> + Notify)
             - next_sid: i64
             - sessions: BTreeMap<i64, SessionState { endpoint, live }>
             - authorization / endpoint 一致アサーション
```

| 境界 | 実コード / スタブ | 役割・設計意図 |
| --- | --- | --- |
| `McpClientRegistry`（`http_session`, `retain_configured`） | **実コード** | 検証対象の中核。`configured`・`http_endpoints`・`http_sessions` の遷移をそのまま実行 |
| `HttpSession`・`HttpReadHandle::connect`・`SessionInner::drop` | **実コード** | セッション確立の再利用（`ensure_session`）、接続先ごとの HTTP 送信、`Arc` 解放時の自動 `DELETE` 送信をそのまま実行 |
| 設定ファイル（`takt-dash.toml`）と `resolve_project` | **軽量スタブ（メモリ上の `file: i64`）** | `sessionEndpoint.qnt` がモデル化しているのは「解決時点の接続先」と「反映時点の接続先」のズレのみ。実ファイル I/O を省き決定性と速度を確保 |
| 常駐 takt-mcp HTTP サーバー（Endpoint 1 / 2） | **インプロセス fake HTTP サーバー（`tokio::net::TcpListener` on `127.0.0.1:0`）** | 既存の `pending_check_mbt_tests.rs`（L15-L21）と同じ軽量 HTTP 実装で `POST`（`initialize` / `notifications/initialized`）と `DELETE`（`Mcp-Session-Id`）を処理し、`Authorization` ヘッダ一致を検証したうえで `sessions` テーブルを更新する。`sessionEndpoint.qnt` は endpoint を原子値 `Set(1, 2)` としてモデル化しているため、**主テスト（別ポート＋別トークンの 2 サーバー）**に加え、**トークン単独変更テスト（同一ポート＋別トークン、`Authorization` ヘッダで endpoint 1/2 を判別）を必須の 2 本目の `#[quint_run]` テスト関数として同ファイルに配置する**（これにより「URL は同じでトークンだけ変えた場合に旧 `slot` を共有し続ける比較バグ（V6a）」を確実に検出できる） |

### 5.3 `#[quint_run]` 実行パラメータと到達性（必須 2 本構成）

```rust
/// 主テスト：Endpoint 1 / 2 に別ポート＋別 Bearer トークンを割り当てる。
#[quint_run(
  spec = "../specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt",
  main = "fixed",
  max_samples = 200,
  max_steps = 25,
  seed = "0x365"
)]
fn mbt_registry_matches_mcp_http_session_endpoint_spec() -> impl Driver {
  SessionEndpointDriver::distinct_ports_and_tokens()
}

/// トークン単独変更テスト（必須）：Endpoint 1 / 2 に同一ポート＋別 Bearer トークンを割り当て、
/// fake サーバーが `Authorization` ヘッダで endpoint を判別する。
#[quint_run(
  spec = "../specs/quint/mcp-http-session-endpoint/sessionEndpoint.qnt",
  main = "fixed",
  max_samples = 200,
  max_steps = 25,
  seed = "0x365"
)]
fn mbt_registry_matches_mcp_http_session_endpoint_token_rotation_spec() -> impl Driver {
  SessionEndpointDriver::same_port_distinct_tokens()
}
```

- **パラメータ根拠**：初期値（`seed = "0x364"`, `max_samples = 100`）では初回 `reflect` 前の `slot` 置換経路を踏めず V3 / V6a-L274 が未到達だったため、実測で同経路へ 2 回到達し V1〜V6b 全 8 変異が失敗する **`seed = "0x365"`, `max_samples = 200`, `max_steps = 25`** を採用した（2 本合計の実行時間は約 2.6 秒）。
- **到達性アサーション（action・witness・変異検出の 3 点）**：
  1. 実装時に `seed = "0x364"`・`max_samples = 100`・`max_steps = 25` で全 5 action（`editConfig`, `reflect`, `resolve`, `acquire`, `finish`）と、少なくとも 1 回以上の `DELETE` 送信（`oldSlotClosedOnReflect`・`staleRequestServed`・`slotShared`・`slotMovedToNewEndpoint` 相当）が到達することを実機ログで確認する。
  2. **§6 の変異 V1〜V6b の全件**について、実際に本番コードを 1 箇所ずつ壊した状態で上記テストが非 0 で失敗することを実測確認する（特に V2 は「初回 `reflect` 前の `acquire`」経路に依存するため、100 サンプルで未到達となる変異が 1 件でもあれば、`max_samples` の引き上げまたは全変異に到達する `seed` への変更を行って再確認する）。

### 5.4 `quint-mbt` CI への組み込み方

- **`Makefile`（L104-L108）**：
  ```makefile
  quint-mbt:
  	test -x node_modules/.bin/quint || npm ci
  	test -d frontend/web/node_modules || npm --prefix frontend/web ci
  	PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt
  	QUINT_BIN="$(CURDIR)/node_modules/.bin/quint" npm --prefix frontend/web run test:mbt
  ```
  フィルタ引数 `-- mbt` により、テスト関数名に `mbt` を含む上記 2 本（`mbt_registry_matches_mcp_http_session_endpoint_spec` および `mbt_registry_matches_mcp_http_session_endpoint_token_rotation_spec`）が **Makefile・CI ワークフロー（`.github/workflows/ci.yml` L151-L181, L183-L204 `required-ci`）の変更なしで自動的に実行・必須ゲート対象へ組み込まれる**。
- **ドキュメント同期**：実装 PR で `docs/design/quint-connect.md`（L236-L249）の Phase 3 表と `specs/quint/mcp-http-session-endpoint/README.md`（L5）の「機械的にはつながっていません」の記述を「導入済み」へ更新する。

---

## 6. 壊した実装で確実に失敗することを確認する検証計画

実装 PR の完了前に、**本番コードの守りを 1 箇所ずつ一時的に壊して `make quint-mbt`（または対象テスト単体）を実行し、全件で期待どおり MBT が失敗すること**を確認してから元に戻す（`specs/quint/mcp-http-session-endpoint/mutants.sh` L44-L54 の変異設計と対応づける）。

| # | 一時的に壊す本番コード（ファイル・行番号） | 再現する不具合（対応する仕様不変条件） | MBT で期待される失敗内容 |
| --- | --- | --- | --- |
| V1 | `backend/src/mcp/registry.rs` L269：`inner.http_endpoints.get(server_id) != Some(server)` を `!inner.http_endpoints.contains_key(server_id)`（ID のみ照合）に戻す | **issue #364 の元のバグ**（`MATCH_ENDPOINT = false` 相当、`slotMatchesReflected` 違反） | 旧接続先の `acquire` が新接続先の `slot` を上書きし、`State` 比較の `slot`（`endpoint` / `sid`）不一致で即座に失敗する |
| V2 | `backend/src/mcp/registry.rs` L269：`inner.configured &&` を削り、未反映状態でも `http_endpoints` 照合してしまう | `UNCONFIGURED` を `REMOVED` と誤認して初回 `reflect` 前に共有 `slot` を作れない | 初回 `reflect` 前の `acquire` で `slot` が `EMPTY_SLOT` のままになり、`State` 比較の `slot` 不一致で失敗する |
| V3 | `backend/src/mcp/registry.rs` L274：`if &entry.server == server` を削除し、接続先を見ずに既存 `slot` を返す | `sharesSlot` の接続先照合漏れ（`requestUsesItsEndpoint` 違反） | 異なる接続先の要求が既存 `slot` の `HttpSession` を返され、`requests[id].sid` および `session.server()` 一致検証で失敗する |
| V4 | `backend/src/mcp/registry.rs` L427：`retain_configured` の `http.get(*id) != Some(&entry.server)` を `!http.contains_key(*id)` に緩める | 接続先変更時の `retain_configured` で旧 `slot` を手放さない（`slotMatchesReflected` / `noOrphanSession` 違反） | `reflect` 後も `registry.inner.http_sessions` に旧エントリが残り、`slot` および `sessions[sid].live`（`DELETE` 未送信）の不一致で失敗する |
| V5 | `backend/src/mcp/http.rs` L376-L378：`impl Drop for SessionInner` の `spawn_close(closing)` をコメントアウトする | 最後の持ち主が消えても takt-mcp へ `DELETE` を送らない（`noOrphanSession` 違反） | `reflect` / `finish` / `slot` 置換後に fake HTTP サーバーへ `DELETE` が届かず、`sessions[sid].live` が `true` のまま残って `State` 比較で失敗する |
| V6a | `backend/src/mcp/registry.rs` L269（`inner.http_endpoints.get(server_id) != Some(server)`）または L274（`&entry.server == server`）の `HttpMcpServer` 比較を `endpoint`（URL/ポート）のみの比較に緩め、`authorization` を無視する | 同一 URL でトークンだけローテーションした際に、旧トークンの `slot` を共有し続ける／旧トークンの要求を ephemeral にしない（`slotMatchesReflected` / `requestUsesItsEndpoint` 違反） | **必須のトークン単独変更テスト**（`mbt_registry_matches_mcp_http_session_endpoint_token_rotation_spec`）で、同一ポートかつ別トークンの要求が旧 `slot` に当たることで `slot`・`requests[id].sid`・`Authorization` 不一致により確実に失敗する（※別ポートの主テストでは検出できないため 2 本目が必須） |
| V6b | `backend/src/mcp/http.rs` L274-L276：`SessionInner::request` の `authorization` ヘッダ付与を削除または固定値に壊す | 接続先ごとの Bearer トークンが HTTP 要求へ正しく付与されない | 主テスト・トークン単独変更テスト双方の fake HTTP サーバー側 `Authorization` ヘッダ検証で即座に失敗する |

### 検証実行手順（実装 PR 時のコマンド）

```sh
# 1. 正常系：新規 MBT テスト 2 本および全 quint-mbt スイートの通過確認
PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt_registry_matches_mcp_http_session_endpoint
make quint-mbt

# 2. V1〜V6b の各変異を 1 件ずつ適用し、上記コマンドがすべて非 0 で失敗することを実測確認する
#    ※ 100 サンプル・seed="0x364" で未到達の変異がある場合は、全変異が失敗するまで max_samples / seed を引き上げて再確認する
#    ※ 確認後は git checkout -- backend/src/ で必ず元に戻す
# 3. 通常ビルド・テストへの非干渉確認
make done
```
