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
2. **Remote / Unknown での表示補正・自動終了の停止**：`poller_cycle.rs:353` は `local` のみ `refresh_pull_request_states` を実行し、`poller_gh.rs:111` は `!is_local()` を一律スキップするため、Remote / Unknown では閉じた PR でもマージ待ち判断待ちが残り続け、中止済みゴールの自動終了（`takt_finish_goal`）も動かない。
3. **proto / Web の PR 状態欠如**：`proto/taktdash.proto` の `message PullRequest` は `number` と `url` のみを持ち、確認済み PR 状態（`OPEN` / `CLOSED` / `MERGED` / 未確認）が画面へ伝わらない。

本設計は、`pullRequest.state` を `takt-mcp` → `backend` → `proto` → `frontend/web` の公開契約へ昇格し、Local / Remote / Unknown のすべての接続先で一貫した PR 状態表示・判断待ち表示補正・フェイルクローズな自動終了判定を実現する。

---

## 2. 上流 `j5ik2o/takt` との境界と依存関係

| 区分 | 内容 | 本 PR での依存 |
| --- | --- | --- |
| **`takt-dash` 側で完結する範囲（本 issue の実装対象）** | `takt_list_goals` の `pullRequest.state` 解析（欠損・未知値はフェイルクローズ）、`proto/taktdash.proto` の `PullRequestState` 公開、Local / Remote / Unknown 一貫の表示補正・自動終了判定、`Lane::Manager` の `non_local_spawn_origin()` 適用、Web UI 表示 | **上流コード変更へのブロッキング依存なし**。現行 `takt-mcp`（`e0f266905` 以降）が返す `"open" / "closed" / "merged"` をそのまま受理し、フィールドを返さない旧 `takt-mcp` に対しては `None`（未確認）へ安全に縮退する |
| **上流 `j5ik2o/takt` で明文化・固定すべき公開契約（後続フォロー）** | ① `takt_list_goals` / `takt_get_goal` の `pullRequest.state` を公開スキーマとして固定（値域は `"open" | "closed" | "merged"`、確認不能時は省略または `null`）、② 返す状態はそのゴールの現行 `pullRequest.number` に対する確認結果であり、別 PR 番号の残留値や未確認の永続キャッシュから `closed`/`merged` を返さない鮮度契約、③ 上記を検証する契約テストの CI 固定 | 本実装の前提として文書化し、必要に応じて `j5ik2o/takt` 側へ契約固定 issue を起票する |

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

### 3.3 `StateStore`・`StoreSignature`・gRPC 組み立て

- **`backend/src/store.rs`**：
  - `GoalTermination` の `pull_request` を PR 番号と組にした `ConfirmedPullRequest { number: PullRequestNumber, state: PullRequestState }`（`Option<ConfirmedPullRequest>`）へ改める（`docs/known-gaps.md` の #488 指摘も併せて解消）。
  - `GoalTermination::suppresses_display_for(&self, current_pr: Option<PullRequestNumber>) -> bool` を提供し、`finish_request == Requested` または「記録済み PR 番号がゴールの現行 `pull_request_number` と一致し、かつ `state.is_closed()`」のときのみ抑制する。別 PR 番号の `CLOSED` 記録が新 PR に誤適用される事故を型と照合で防ぐ。
  - `StateStore::effective_pull_request_state(&self, project: &str, goal: &GoalEntry) -> Option<PullRequestState>`（または `ProjectView` への解決済み状態の載せ込み）で、現行 PR 番号に一致する `terminations` の確認済み状態があればそれを優先し、無ければ `goal.pull_request_state` を返す。
  - `merge_decisions` は `PendingDecision.pull_request_state` へ上記の解決済み状態を設定する。
- **`backend/src/poller_signature.rs`**：
  - `ProjectSignature` に当該プロジェクトの確認済み PR 状態マップ（`BTreeMap<GoalId, ConfirmedPullRequest>`）を含める。これにより、snapshot 自体は同じでも `gh` 確認結果が変わったサイクル（例：`UNSPECIFIED` → `OPEN`）で `WatchState` 購読者へ確実に配信される。
- **`backend/src/grpc/mapping.rs` / `assembly.rs`**：
  - `pull_request_state(Option<PullRequestState>) -> v1::PullRequestState` を追加。
  - `assemble_goals`・`assemble_pending_decisions` の `pull_request(number, url, state)` へ解決済み `PullRequestState` を渡す。

### 3.4 Frontend（TypeScript）復元・型・表示

- **`frontend/web/src/state/proto-values.ts`**：
  - `PULL_REQUEST_STATE` 定数オブジェクト（`UNSPECIFIED: 0, OPEN: 1, CLOSED: 2, MERGED: 3`）と `ENUM_NAME_TO_NUMBER.PullRequestState` を追加する。
- **`frontend/web/src/state/restore-state.ts`**：
  - `toPullRequest` で `value.state` を復元する。欠落・`null`・`UNSPECIFIED`・未知の数値／未知の文字列はすべて `PULL_REQUEST_STATE.UNSPECIFIED`（`0`）へ安全に畳み込み、復元エラーを起こさない。
- **共通表示ヘルパ**（`frontend/web/src/state/pull-request.ts` または既存の `decision-labels.ts` / `goal-badge.ts` 近傍）：
  - `pullRequestStateLabel(state: number | undefined): string | undefined` を 1 箇所に定義する。
    - `OPEN` → `"オープン"`
    - `CLOSED` → `"クローズ"`
    - `MERGED` → `"マージ済み"`
    - `UNSPECIFIED` / `undefined` / 未知値 → `undefined`（ラベル非表示）
  - 以下の 3 画面コンポーネントからこの共通ヘルパを参照し、Local / Remote / Unknown すべてで同じ表記にする：
    - `frontend/web/src/components/goals-content.tsx`（例：`プルリクエスト #42（オープン）`）
    - `frontend/web/src/components/projects-content.tsx`（例：`プルリクエスト #42 を開く（オープン）`）
    - `frontend/web/src/components/decisions-content.tsx`（例：`プルリクエスト #42（オープン）`）
  - `UNSPECIFIED` のときはラベルを付けないため、既存の state 未設定フィクスチャ・表示テストと 100% 互換。

---

## 4. 接続先別の解決規則・表示補正・自動終了判定の根拠

### 4.1 確認ソースと優先順位

確認元を表す内部列挙型 `PullRequestStateSource::{Gh, Mcp}` を導入し、`verified_pr` の値を `(PullRequestNumber, PullRequestState, PullRequestStateSource)` とする。

| 接続先（`ServerHost`） | `Full` 周期での確認方法 | ローカル `gh` 起動 | 表示補正・`terminations` 反映 |
| --- | --- | --- | --- |
| **`Local`** | ① 既存の間引き条件（`newly_waiting \|\| key_changed \|\| due`、および PR 番号変化時）で `gh pr view` を実行し、`Confirmed(s)` なら `(num, s, Gh)` を採用。② `gh` が `Unknown` または間引きで未実行の場合、`goal.pull_request_state` が `Some(s)` なら `(num, s, Mcp)` を採用。③ どちらも無ければ未確認（記録を変えない） | あり（従来どおり） | 採用成功時に `store.record_pull_request` へ反映 |
| **`Remote(_)` / `Unknown`** | `gh` は一切起動しない。`Full` 周期の `takt_list_goals` から得た `goal.pull_request_state` が `Some(s)` なら `(num, s, Mcp)` を採用。`None`（欠損・`null`・未知値）なら未確認（フェイルクローズ） | **0 回（#281 厳守）** | 採用成功時に `store.record_pull_request` へ反映 |

- `detect_with_terminations`（`backend/src/events.rs`）および `merge_decisions`（`backend/src/store.rs`）は、Local / Remote / Unknown を問わず同じ `terminations` 記録を参照するため、`CLOSED` / `MERGED` の表示補正と `AwaitingMerge` 出来事抑制が全接続先で一貫する。
- `OPEN` が確認された場合は `terminations` の `pull_request` を `Open` で上書きするため、リオープンされた PR が古い `CLOSED` のまま隠れ続けることもない。

### 4.2 自動終了判定（`auto_terminate_closed_goals`）の根拠と安全境界

`poller_gh.rs::auto_terminate_closed_goals` の `!is_local()` 一律スキップを外し、以下の**すべての条件**を満たす場合のみ `takt_finish_goal` を 1 回投函する。

1. `config.auto_terminate_closed_goals == true` かつ `manager_server`（`StdioMcpServer`）が設定済み。
2. 当該プロジェクトでこの周期に **`ReadScope::Full` の読み取りが採用されている**（`adopted_sequences` に登録済み）。
3. 対象ゴールが `AwaitingMerge` かつ `ExecutionStatus::Aborted` かつ人のマージ待ちかつ `pull_request_number` が存在し、`finish_request` が `NotRequested` または `Failed(_)`。
4. 書き込みゲートを保持した状態で `write_sequence == adopted_sequence`（読み取り採用後の割り込み書き込み無し）。
5. **同一周期・同一 PR 番号の確認済み根拠**：
   - `verified_pr` に `(number, state, source)` があり、`number == goal.pull_request_number` かつ `state.is_closed()`（`Closed | Merged`）である。
   - `verified_pr` が `None` の場合：
     - `Local` のみ直前に `gh pr view` を実行して再確認（従来どおり）。
     - `Remote` / `Unknown` は **`gh` を起動せず即リターン（フェイルクローズ、`takt_finish_goal` 0 件）**。これにより、`pullRequest.state` が欠損・未知値の既存テスト（`issue_281_phase1_red_test.rs::red_6a`）はそのまま通る。
6. **Remote / Unknown での `Lane::Manager` 起動起点**：
   - `terminate_goal_if_closed` は `self.registry.client_with_origin(..., (!is_local).then(crate::mcp::non_local_spawn_origin))` を使い、Remote / Unknown でローカルの `project.cwd` を子プロセスのカレントディレクトリにしない（`project.cwd` は MCP ツール引数としてのみ渡す）。#281 のローカル `project.cwd` 非接触原則を維持する。
7. **監査可能な終了理由文**：
   - `PullRequestStateSource::Gh`：既存の文面（`"プルリクエスト #{pull_request} の状態は gh の確認で {confirmed} でした。..."`）を維持。
   - `PullRequestStateSource::Mcp`：`"プルリクエスト #{pull_request} の状態は takt-mcp の pullRequest.state の確認で {confirmed} でした。..."` と明記し、自動終了の根拠をログ・manager 側で区別可能にする。

---

## 5. Quint 仕様への影響

`specs/quint/` 配下の全 16 仕様を照合した結果、**Quint 仕様および MBT ハーネスへの影響は無し（変更不要）**。

- `specs/quint/poller-tiers/pollerTiers.qnt`：`README.md:60` で「`gh` の PR の確かめ」は明示的にモデル対象外。
- `specs/quint/merge-wait-start/mergeWaitStart.qnt`：`resolve_awaiting_merge_at` のみモデル化しており、`pullRequest.state` に依存しない。
- `specs/quint/decision-pending-check/`・`decision-write-retry/`・`decision-offline-actions/`・`poller-event-recording/`：PR 状態・自動終了を扱わない。

---

## 6. 変更予定ファイル一覧

### Proto / 生成コード
- `proto/taktdash.proto`（`enum PullRequestState`、`PullRequest.state = 3`）
- `frontend/web/src/proto/taktdash.ts`（`make proto-gen` による再生成）

### Backend（Rust）
- `backend/src/domain.rs`（`PullRequestState::from_mcp_str` と単体テスト）
- `backend/src/model.rs`（`GoalEntry.pull_request_state`, `PendingDecision.pull_request_state`）
- `backend/src/mcp/tools/goal.rs`（`parse_goal` の `pullRequest.state` 解析）
- `backend/src/store.rs`（`ConfirmedPullRequest`、`GoalTermination` の PR 番号照合、解決済み PR 状態投影）
- `backend/src/events.rs`（`suppresses_display_for` 呼び出しへ追従）
- `backend/src/poller_gh.rs`（`PullRequestStateSource`、Local / Remote / Unknown 統一の `refresh_pull_request_states` と `auto_terminate_closed_goals`、`client_with_origin`）
- `backend/src/poller_cycle.rs`（Remote / Unknown でも `Full` 周期に MCP PR 状態を取り込む、`verified_pr` 型の更新）
- `backend/src/poller_signature.rs`（確認済み PR 状態を指紋へ追加）
- `backend/src/grpc/mapping.rs` / `backend/src/grpc/assembly.rs`（`v1::PullRequestState` 写像と組み立て）
- テスト：`backend/tests/poller_test.rs`・`backend/tests/mcp_client_test.rs`・`backend/tests/issue_281_phase1_red_test.rs`（および新規 `backend/tests/issue_498_pr_state_test.rs`）

### Frontend（TypeScript / Web）
- `frontend/web/src/state/proto-values.ts`（`PULL_REQUEST_STATE`、`ENUM_NAME_TO_NUMBER`）
- `frontend/web/src/state/restore-state.ts`（`toPullRequest` の `state` 復元・未知値フォールバック）
- `frontend/web/src/state/pull-request.ts`（新規：`pullRequestStateLabel` 共通ヘルパ）
- `frontend/web/src/components/goals-content.tsx`
- `frontend/web/src/components/projects-content.tsx`
- `frontend/web/src/components/decisions-content.tsx`
- テスト：`frontend/web/test/state/restore-state.test.ts`・`frontend/web/test/pages/goals.test.ts`・`frontend/web/test/pages/projects-issue78.test.ts`・`frontend/web/test/components/`

---

## 7. RED テスト計画（フェーズ 2 実装入口）

1. **パーサ境界・欠損/未知値テスト（Rust）**：
   - `parse_goal` が `"open"` / `"closed"` / `"merged"`（および大文字）を `Some(PullRequestState)` へ変換し、欠損・`null`・`""`・`"draft"`・`"unknown"`・数値ではエラーにせず `None` を返すこと。
2. **Remote / Unknown 表示補正 & 自動終了（Rust 結合）**：
   - `Remote` / `Unknown` ホストで `pullRequest.state: "closed"` / `"merged"` を受けたとき、ローカル `gh` 起動 0 回・ローカル `project.cwd` での `manager` 起動 0 回で、判断待ちから除外され、`autoTerminateClosedGoals: true` で `takt_finish_goal` が 1 回送られること（理由文に `takt-mcp` 由来が記録されること）。
   - `pullRequest.state` が欠損・未知値・`"open"` のときは `takt_finish_goal` が 0 回で判断待ちに残ること（既存 `red_6a` を含むフェイルクローズ）。
3. **同一ゴール PR 番号切替テスト（Rust）**：
   - ゴール `g1` の PR #12 が `CLOSED` と記録された後、同じ `g1` が新しい PR #13（`OPEN` または未確認）へ切り替わったとき、旧 PR #12 の `CLOSED` で PR #13 が隠れたり誤終了したりしないこと。
4. **proto / gRPC / Web 復元・表示テスト（Rust + TypeScript）**：
   - `GetState` / `WatchState` で Local / Remote / Unknown いずれも `PullRequest.state` が正しく出力されること。
   - Web の `restore-state` が旧 backend 応答（`state` 欠落）・`UNSPECIFIED`・未知 enum 値で落ちずに `UNSPECIFIED` へ畳み込み、`OPEN` / `CLOSED` / `MERGED` のみ 3 画面（Goals / Projects / Decisions）で一貫したラベルを表示すること。
