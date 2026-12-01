# issue #498 設計：`pullRequest.state` の公開契約昇格と Remote/Unknown 一貫処理

対象の issue：[j5ik2o/takt-dash#498](https://github.com/j5ik2o/takt-dash/issues/498)（#281 後続）
照合基点：`origin/main` `d876d90`
一次資料：
- `docs/design/issue-281.md`（§5.3 Remote / Unknown の `gh` フェイルクローズと #498 切り出し）
- `docs/design/issue-281-candidates.md`（§3 `takt-mcp` `e0f266905` の `pullRequest.state` 現状、§4 評価軸）
- `docs/known-gaps.md`（#488 指摘：`poller_gh.rs` の PR 番号組管理）
- 実装照合：`proto/taktdash.proto`、`backend/src/domain.rs`、`backend/src/model.rs`、`backend/src/mcp/tools/goal.rs`、`backend/src/pull_request.rs`、`backend/src/poller_gh.rs`、`backend/src/poller_cycle.rs`、`backend/src/store.rs`、`backend/src/poller_signature.rs`、`backend/src/grpc/{mapping,assembly}.rs`、`frontend/web/src/state/{proto-values,restore-state,domain-primitives}.ts`、`frontend/web/src/components/{goals,projects,decisions}-content.tsx`

---

## 1. 背景と目的

#281 フェーズ 1 で `ServerHost::{Local, Remote, Unknown}` を導入し、Remote / Unknown 接続先ではローカル `project.cwd` を作業ディレクトリにした `gh pr view` の起動を完全に禁止した。その結果、現行 `origin/main` には次の非対称が残っている。

1. **パーサでの破棄**：`takt-mcp`（`j5ik2o/takt` `e0f266905` の `listTaktGoals` → `readGoalPullRequestStatus`）は `pullRequest.state`（`"open" | "closed" | "merged"`、確認不能時は省略）を返すが、`backend/src/mcp/tools/goal.rs::parse_goal` は `number` と `url` のみを読み、`state` を捨てている。
2. **Remote / Unknown での表示補正の停止**：`poller_cycle.rs:353` は `local` のみ `refresh_pull_request_states` を実行するため、Remote / Unknown では閉じた PR でもマージ待ち判断待ちが残り続け、出来事検出でも抑制されない。
3. **proto / Web の PR 状態欠如**：`proto/taktdash.proto` の `message PullRequest` は `number` と `url` のみを持ち、確認済み PR 状態（`OPEN` / `CLOSED` / `MERGED` / 未確認）が画面へ伝わらない。

本設計は、`pullRequest.state` を `takt-mcp` → `backend` → `proto` → `frontend/web` の公開契約へ昇格し、Local / Remote / Unknown のすべての接続先で一貫した PR 状態表示・判断待ち表示補正を実現しつつ、上流鮮度契約が未固定の間は自動終了の書き込み発火をフェイルクローズで保留する。

---

## 2. 上流 `j5ik2o/takt` との境界と依存関係

| 区分 | 内容 | 本 PR での依存と動作 |
| --- | --- | --- |
| **`takt-dash` 側で完結する範囲（本 issue の実装対象）** | `takt_list_goals` の `pullRequest.state` 解析（欠損・未知値はフェイルクローズ）、`proto/taktdash.proto` の `PullRequestState` 公開、Local / Remote / Unknown 一貫の PR 状態表示と判断待ち表示補正（`AwaitingMerge` 抑制含む）、`ConfirmedPullRequest` による PR 番号紐付け（#488 解消） | **上流コード変更へのブロッキング依存なし**。現行 `takt-mcp`（`e0f266905` 以降）が返す `"open" / "closed" / "merged"` を公開契約・表示・判断待ち補正に利用し、フィールドを返さない旧 `takt-mcp` に対しては `None`（未確認）へ安全に縮退する |
| **上流 `j5ik2o/takt` で明文化・固定すべき公開契約（自動終了書き込み有効化の前提）** | ① `takt_list_goals` / `takt_get_goal` の `pullRequest.state` を公開スキーマとして固定（値域は `"open" | "closed" | "merged"`、確認不能時は省略または `null`）、② 返す状態はそのゴールの現行 `pullRequest.number` に対するライブまたは鮮度保証付き確認結果であり、別 PR 番号の残留値や未確認の永続キャッシュから `closed`/`merged` を返さない鮮度契約、③ 上記を検証する契約テストの CI 固定 | **上流の鮮度契約が未固定の間、MCP 由来のみの `pullRequest.state` による自動終了書き込み（`takt_finish_goal`）はフェイルクローズで保留する**。Remote / Unknown での自動終了書き込みは上流鮮度契約の固定後に有効化する |

---

## 3. 型・proto・パーサ設計（欠損・未知値のフェイルクローズ）

### 3.1 Backend ドメイン型と MCP パーサ

- **`backend/src/domain.rs`**：
  - 既存の `PullRequestState::{Open, Closed, Merged}` を維持し、`TryFrom<&str>`（`gh` 出力および内部正準字面用の厳格な大文字 `"OPEN" | "CLOSED" | "MERGED"`）の既存契約とテストを壊さない。
  - MCP 応答境界用の純粋関数 `PullRequestState::from_mcp_str(value: &str) -> Option<Self>` を追加する。
    - `"open" | "OPEN"` → `Some(PullRequestState::Open)`
    - `"closed" | "CLOSED"` → `Some(PullRequestState::Closed)`
    - `"merged" | "MERGED"` → `Some(PullRequestState::Merged)`
    - それ以外（空文字・`"draft"`・`"unknown"`・混在表記 `"Open"`・空白含む字面）→ `None`（未確認）。
- **`backend/src/mcp/tools/goal.rs`**：
  - `parse_goal` で `pullRequest.state` を読む。
  - `pullRequest` が無い、`state` キーが欠損、`null`、文字列以外（数値・真偽値・オブジェクト）、または `from_mcp_str` が `None` の場合は、いずれも **`parse_goal` をエラーにせず `pull_request_state: None`** とする（旧 `takt-mcp` 互換かつ将来の未知値に対してフェイルクローズ）。
  - `pullRequest.number` が無いゴールでは `pull_request_state` も `None` に倒し、番号の無い状態値だけで後段が誤動作しないようにする。
- **`backend/src/model.rs`**：
  - `GoalEntry` に `pub pull_request_state: Option<PullRequestState>` を追加する。
  - `PendingDecision` に `pub pull_request_state: Option<PullRequestState>` を追加する。

### 3.2 `proto/taktdash.proto` と前後方互換

`proto/taktdash.proto` に `enum PullRequestState` を追加し、`message PullRequest` にフィールド 3 を追加する（`make proto-gen` で `frontend/web/src/proto/taktdash.ts` を同期）。

```protobuf
// プルリクエストの状態を表す。
enum PullRequestState {
  PULL_REQUEST_STATE_UNSPECIFIED = 0;  // 未確認・欠損・未知の値（旧 backend 互換）
  PULL_REQUEST_STATE_OPEN = 1;         // オープン（OPEN）
  PULL_REQUEST_STATE_CLOSED = 2;       // クローズ（CLOSED）
  PULL_REQUEST_STATE_MERGED = 3;       // マージ済み（MERGED）
}

// プルリクエストを表す。
message PullRequest {
  int64 number = 1;            // 番号
  string url = 2;              // URL
  PullRequestState state = 3;  // 確認できた状態（未確認・欠損・未知の値は UNSPECIFIED）
}
```

| backend | 旧 Web / BFF | 新 Web / BFF |
| --- | --- | --- |
| 旧 backend（field 3 なし） | 従来どおり番号・URL のみ表示 | `state = UNSPECIFIED (0)` として復元し、状態ラベルを省略（既存表示と完全一致） |
| 新 backend（`state = OPEN/CLOSED/MERGED`） | field 3 を無視し従来表示 | 状態ラベル（「オープン」/「クローズ」/「マージ済み」）を一貫表示 |
| 新 backend（`state = UNSPECIFIED`） | 従来表示 | 状態ラベルを省略（未確認を偽の `OPEN` 等に正規化しない） |
| 将来の拡張 enum 値（未知番号 / 未知文字列） | 無視 | `UNSPECIFIED (0)` へフォールバック（画面復元を落とさない） |

### 3.3 `StateStore`・PR 番号伝播経路（#488 対策）・`StoreSignature`・gRPC 組み立て

- **`backend/src/store.rs`**：
  - PR 番号と状態の組を表す値型 `ConfirmedPullRequest { pub number: PullRequestNumber, pub state: PullRequestState }` を導入し、`GoalTermination.pull_request` を `Option<ConfirmedPullRequest>` へ改める（`docs/known-gaps.md` の #488 指摘を解消）。
  - `GoalTermination::suppresses_display_for(&self, current_pr: Option<PullRequestNumber>) -> bool` を提供し、`finish_request == Requested`、または「記録済み `ConfirmedPullRequest.number` がゴールの現行 `current_pr` と一致し、かつ `state.is_closed()`」のときのみ抑制する。別 PR 番号の `CLOSED` 記録が差し替わった新 PR に誤適用される事故を構造的に防ぐ。
  - **PR 番号の伝播経路（全段で `(PullRequestNumber, PullRequestState)` を保持）**：
    1. `Poller::refresh_pull_request_states`（`poller_gh.rs`）：確認結果を `verified_pr: BTreeMap<String, BTreeMap<GoalId, VerifiedPullRequest>>`（`number`, `state`, `source`）へ格納する。`gh_last_probe` のキーも `(String, GoalId, PullRequestNumber)` とし、同一ゴールで PR 番号が切り替わった直後に 30 秒待たず再確認できるようにする。
    2. 周期手元の overlay（`poller_cycle.rs`）：`terminations` の複製に対し、`verified_pr` の各 `(goal_id, VerifiedPullRequest { number, state, .. })` を `ConfirmedPullRequest { number, state }` として上書き合成する。
    3. 出来事検出（`events.rs::detect_with_terminations`）：上記 overlay を受け取り、`termination.suppresses_display_for(goal.pull_request_number)` で判定する。
    4. 採用確定時の記録（`poller_cycle.rs` → `store.record_pull_request(project, goal_id, Some(ConfirmedPullRequest { number, state }))`）：PR 番号ごと `StateStore` へ反映する。
    5. 投影・表示（`store.rs::merge_decisions` および `StateStore::effective_pull_request_state`）：`suppresses_display_for(goal.pull_request_number)` で判定し、PR 番号が一致する `ConfirmedPullRequest` の `state` を優先、無ければ `goal.pull_request_state` を返す。
- **`backend/src/poller_signature.rs`**：
  - `ProjectSignature` に当該プロジェクトの確認済み PR 状態マップ（`BTreeMap<GoalId, ConfirmedPullRequest>`）を含める。snapshot 自体は同じでも確認済み PR 状態が変わったサイクル（例：`UNSPECIFIED` → `OPEN`）で `WatchState` 購読者へ確実に配信される。
- **`backend/src/grpc/mapping.rs` / `assembly.rs`**：
  - `pull_request_state(Option<PullRequestState>) -> v1::PullRequestState` を追加。
  - `assemble_goals`・`assemble_pending_decisions` の `pull_request(number, url, state)` へ解決済み `PullRequestState` を渡す。

### 3.4 Frontend（TypeScript）寛容デコード・型・表示

- **`frontend/web/src/state/proto-values.ts`**：
  - `PULL_REQUEST_STATE` 定数オブジェクト（`UNSPECIFIED: 0, OPEN: 1, CLOSED: 2, MERGED: 3`）と `ENUM_NAME_TO_NUMBER.PullRequestState` を追加する。
- **`frontend/web/src/state/pull-request.ts`（新規モジュール）**：
  - `enumFromWire`（`proto-values.ts`）は未知値で `Error` を throw する厳格デコーダであるため、`PullRequest.state` には直接使用せず、専用の**寛容デコーダ `pullRequestStateFromWire(value: unknown): PullRequestState`** を定義する：
    - 数値 `1 | 2 | 3` または文字列 `"PULL_REQUEST_STATE_OPEN" | "PULL_REQUEST_STATE_CLOSED" | "PULL_REQUEST_STATE_MERGED"` → 対応する `PULL_REQUEST_STATE` 値。
    - `undefined`・`null`・`0`・`"PULL_REQUEST_STATE_UNSPECIFIED"`・未知の数値（例：`99`、`-1`）・未知の文字列（例：`"UNRECOGNIZED"`、`"DRAFT"`、`""`）・その他の型 → **throw せず `PULL_REQUEST_STATE.UNSPECIFIED`（`0`）へ安全に畳み込む**。
  - 同じモジュールに共通表示ヘルパ `pullRequestStateLabel(state: number | undefined): string | undefined` を定義する：
    - `OPEN` → `"オープン"`
    - `CLOSED` → `"クローズ"`
    - `MERGED` → `"マージ済み"`
    - `UNSPECIFIED` / `undefined` / 未知値 → `undefined`（ラベル非表示）
- **`frontend/web/src/state/restore-state.ts`**：
  - `toPullRequest` は `state: pullRequestStateFromWire(value.state)` を呼び出す 1 行追加に留め、行数上限（400 行近傍）を超えないようにする。
- **画面表示（3 画面一貫）**：
  - `frontend/web/src/components/goals-content.tsx`（例：`プルリクエスト #42（オープン）`）
  - `frontend/web/src/components/projects-content.tsx`（例：`プルリクエスト #42 を開く（オープン）`）
  - `frontend/web/src/components/decisions-content.tsx`（例：`プルリクエスト #42（オープン）`）
  - `UNSPECIFIED` のときはラベルを付けないため、既存の state 未設定フィクスチャ・表示テストと 100% 互換。

---

## 4. 接続先別の解決規則・表示補正・自動終了判定の根拠

### 4.1 確認ソースと優先順位

確認元を表す内部列挙型 `PullRequestStateSource::{Gh, Mcp}` と構造体 `VerifiedPullRequest { number: PullRequestNumber, state: PullRequestState, source: PullRequestStateSource }` を導入する。

| 接続先（`ServerHost`） | `Full` 周期での確認方法 | ローカル `gh` 起動 | 表示・判断待ち補正（`terminations`） | 自動終了書き込み（`takt_finish_goal`） |
| --- | --- | --- | --- | --- |
| **`Local`** | ① 既存の間引き条件（`newly_waiting \|\| key_changed \|\| due`、および PR 番号変化時）で `gh pr view` を実行し、`Confirmed(s)` なら `(num, s, Gh)` を採用。② `gh` が `Unknown` または間引きで未実行の場合、`goal.pull_request_state` が `Some(s)` なら `(num, s, Mcp)` を採用。③ どちらも無ければ未確認 | あり（従来どおり） | 採用成功時に `store.record_pull_request` へ反映 | **同一周期・同一 PR 番号の `Gh` 確認（`CLOSED`/`MERGED`）のみを根拠に発火**（`Mcp` のみでは発火せず、`gh` 直接再確認へフォールバック） |
| **`Remote(_)` / `Unknown`** | `gh` は一切起動しない。`Full` 周期の `takt_list_goals` から得た `goal.pull_request_state` が `Some(s)` なら `(num, s, Mcp)` を採用。`None`（欠損・`null`・未知値）なら未確認（フェイルクローズ） | **0 回（#281 厳守）** | 採用成功時に `store.record_pull_request` へ反映（`CLOSED`/`MERGED` の判断待ち除外・`AwaitingMerge` 出来事抑制が Local と一貫） | **フェイルクローズで保留（0 件）**。上流 `j5ik2o/takt` の鮮度契約固定後に有効化する |

- `OPEN` が確認された場合は `terminations` の `pull_request` を `ConfirmedPullRequest { number, state: Open }` で上書きするため、リオープンされた PR が古い `CLOSED` のまま隠れ続けることもない。

### 4.2 自動終了判定（`auto_terminate_closed_goals`）のフェイルクローズ境界

§2 の上流境界と完全に一致させ、上流 `j5ik2o/takt` の鮮度契約が未固定の間は以下を厳守する。

1. **Remote / Unknown はフェイルクローズで自動終了書き込みを保留**：
   - `auto_terminate_closed_goals` は `!config.host_for_project(project).is_local()` のプロジェクトについて、`takt_finish_goal` の書き込みを行わない（`gh` もローカル `project.cwd` も一切起動しない）。
   - 将来、上流 `j5ik2o/takt` で `pullRequest.state` の鮮度契約と CI テストが固定された後続 PR で Remote / Unknown の自動終了を有効化する際は、`Lane::Manager` の起動に `client_with_origin(..., (!is_local).then(non_local_spawn_origin))` を適用しローカル `project.cwd` 非接触を維持する。
2. **Local は同一周期・同一 PR 番号の `Gh` 直接確認のみを自動終了の根拠とする**：
   - `terminate_goal_if_closed` は `verified` が `Some(VerifiedPullRequest { number, state, source: PullRequestStateSource::Gh })` かつ `number == pull_request` かつ `state.is_closed()` のときのみ直ちに発火する。
   - `verified` が `None` または `source == PullRequestStateSource::Mcp` の場合は、書き込みゲート保持下で直前に `gh pr view` を実行し、`Confirmed(Closed | Merged)` を直接得た場合のみ `takt_finish_goal` を投函する（`Unknown` ならフェイルクローズで見送る）。

---

## 5. Quint 仕様への影響（全 16 仕様照合一覧）

`specs/quint/` 配下の全 16 仕様を照合した結果、**Quint 仕様および MBT ハーネスへの影響は無し（変更不要）**。

| # | Quint 仕様ディレクトリ | モデル対象 | `#498`（`pullRequest.state`）の影響 |
| --- | --- | --- | --- |
| 1 | `activity-failure-events` | 読み取り失敗時の接続断・失敗出来事記録 | 無し（PR 状態非参照） |
| 2 | `backend-shutdown-deadline` | backend 停止期限と読み取りタスク中断 | 無し（PR 状態非参照） |
| 3 | `decision-offline-actions` | オフライン時の確認ダイアログ・フォーカス制御 | 無し（PR 状態非参照） |
| 4 | `decision-pending-check` | 書き込みゲート下の判断待ち照合と送信 | 無し（PR 状態非参照） |
| 5 | `decision-write-retry` | 書き込み再試行・台帳合流 | 無し（PR 状態非参照） |
| 6 | `mcp-child-process` | stdio 子プロセスの起動・終了管理 | 無し（PR 状態非参照） |
| 7 | `mcp-http-session` | HTTP MCP セッション共有・再確立 | 無し（PR 状態非参照） |
| 8 | `mcp-http-session-endpoint` | HTTP セッション終端・404 処理 | 無し（PR 状態非参照） |
| 9 | `merge-wait-start` | `resolve_awaiting_merge_at` の起点確定 | 無し（`pullRequest.state` 非依存） |
| 10 | `poller-event-recording` | 出来事記録失敗時のロールバックと世代リセット | 無し（PR 状態非参照） |
| 11 | `poller-tiers` | poller の 2 段読み・鍵比較・詰まり待ち | 無し（`README.md:60` で PR 確認は明示的に対象外） |
| 12 | `refresh-demand` | 画面要求の登録簿・間隔・寿命 | 無し（PR 状態非参照） |
| 13 | `review-thread-ack` | レビュースレッド承認引用判定（開発支援） | 無し（PR 状態非参照） |
| 14 | `run-detail-deadline` | `GetRunDetail` の期限・縮退 | 無し（PR 状態非参照） |
| 15 | `state-stream-relay` | SSE 状態ストリーム中継 | 無し（PR 状態非参照） |
| 16 | `state-stream-watchdog` | SSE ハーフオープン監視 | 無し（PR 状態非参照） |

---

## 6. 変更予定ファイル一覧と `aislop` 行数上限への配慮

### `aislop` 行数上限（400 行超肥大回避）の分離方針
- `backend/src/poller.rs`（現行 730 行）および `backend/src/poller_cycle.rs`（現行 517 行）には PR 状態の判定ロジックを増やさない。Local / Remote / Unknown 共通の PR 状態収集・`gh` 照会・overlay 適用ヘルパは **`backend/src/poller_gh.rs`（現行 234 行）** 側へ集約する。
- `frontend/web/src/state/restore-state.ts`（現行 398 行）は 400 行直前のため、寛容デコーダ（`pullRequestStateFromWire`）および共通ラベル変換（`pullRequestStateLabel`）は新規 **`frontend/web/src/state/pull-request.ts`** へ切り出し、`restore-state.ts` の差分は最小限（import と 1 行呼び出しのみ）に抑える。

### 変更予定ファイル
- **Proto / 生成コード**：`proto/taktdash.proto`、`frontend/web/src/proto/taktdash.ts`（`make proto-gen`）
- **Backend（Rust）**：`backend/src/domain.rs`、`backend/src/model.rs`、`backend/src/mcp/tools/goal.rs`、`backend/src/store.rs`、`backend/src/events.rs`、`backend/src/poller.rs`（`gh_last_probe` キー型のみ）、`backend/src/poller_gh.rs`、`backend/src/poller_cycle.rs`、`backend/src/poller_signature.rs`、`backend/src/grpc/mapping.rs`、`backend/src/grpc/assembly.rs`
- **Backend テスト**：`backend/tests/issue_498_pr_state_test.rs`（新規）、および既存テストの型追従
- **Frontend（TypeScript / Web）**：`frontend/web/src/state/proto-values.ts`、`frontend/web/src/state/pull-request.ts`（新規）、`frontend/web/src/state/restore-state.ts`、`frontend/web/src/components/goals-content.tsx`、`frontend/web/src/components/projects-content.tsx`、`frontend/web/src/components/decisions-content.tsx`
- **Frontend テスト**：`frontend/web/test/state/pull-request.test.ts`（新規）、`frontend/web/test/state/restore-state.test.ts`、`frontend/web/test/pages/goals.test.ts`、`frontend/web/test/pages/projects-issue78.test.ts`、`frontend/web/test/components/`

---

## 7. RED テスト計画（TDD 入口）

1. **パーサ境界・欠損/未知値テスト（Rust）**：
   - `parse_goal` が `"open"` / `"closed"` / `"merged"`（および大文字）を `Some(PullRequestState)` へ変換し、欠損・`null`・`""`・`"draft"`・`"unknown"`・数値・PR 番号欠損ではエラーにせず `None` を返すこと。
2. **Remote / Unknown 表示補正と自動終了フェイルクローズ（Rust 結合）**：
   - `Remote` / `Unknown` ホストで `pullRequest.state: "closed"` / `"merged"` を受けたとき、ローカル `gh` 起動 0 回で、判断待ちから除外され、`GetState` の `Goal.pull_request.state` に `CLOSED`/`MERGED` が出ること。かつ上流鮮度契約未固定のため `autoTerminateClosedGoals: true` でも `takt_finish_goal` は 0 件（フェイルクローズ保留）であること。
   - `pullRequest.state` が欠損・未知値・`"open"` のときは判断待ちに残り、`GetState` の `Goal.pull_request.state` が `UNSPECIFIED` または `OPEN` になること。
3. **Local の `gh` 優先＋MCP 補完と PR 番号切替（#488 対策、Rust 結合）**：
   - ゴール `g1` の PR #12 が `CLOSED` と記録された後、同じ `g1` が新しい PR #13（`OPEN` または未確認）へ切り替わったとき、旧 PR #12 の `CLOSED` で PR #13 が隠れたり誤終了したりしないこと。
   - Local で `gh` が失敗（`Unknown`）しつつ `takt-mcp` が `pullRequest.state: "closed"` を返したとき、表示補正は効くが `takt_finish_goal` は `gh` 直接確認が取れないため発火しないこと。
4. **Web 寛容デコード・3 画面一貫表示テスト（TypeScript）**：
   - `pullRequestStateFromWire` と `restoreState` が旧 backend 応答（`state` 欠落）・`null`・`0 (UNSPECIFIED)`・未知数値（`99`, `-1`）・未知文字列（`"UNRECOGNIZED"`, `"DRAFT"`）で throw せず `UNSPECIFIED` へ畳み込むこと。
   - `OPEN` / `CLOSED` / `MERGED` が Goals / Projects / Decisions の 3 画面で一貫したラベル（「オープン」/「クローズ」/「マージ済み」）を表示し、`UNSPECIFIED` ではラベルを省略すること。
