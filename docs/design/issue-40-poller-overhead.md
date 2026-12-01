# issue #40 改善設計：takt_get_goal 毎サイクル全失敗の停止とアイドル時ポーリング間隔の見直し

## 1. 背景と一次調査の結果

本番（`taktdash.config.json`: `intervalSeconds = 90`、5 プロジェクト、`autoTerminateClosedGoals = false`）の `data/backend-launchd.err.log`（2026-12-01 17:10〜17:16 UTC の直近サイクル行）から、稼働タスク 0・画面需要なしのアイドル状態でも以下が繰り返されていることを確認した。

- 約 90 秒周期で全 5 プロジェクトが `full_projects=5, fast_projects=0` として一斉に全部読みを実行し、1 サイクルあたり `tool_calls=59〜61`・`cycle_ms=14,158〜35,592ms`（稀に `tool_timeouts=1〜2`）を消費している。
- 1 サイクルのツール内訳：
  - `takt_get_goal(calls=3, failures=3, timeouts=0)`（毎サイクル 3 件すべて失敗）
  - `takt_list_goal_questions(calls=20, failures=0)`
  - `takt_list_goals(calls=15, failures=0)`
  - `takt_list_tasks(calls=11〜13, failures=0, timeouts=0〜2)`
  - `takt_list_goal_registration_proposals(calls=5, failures=0)`
  - `takt_list_standalone_inquiries(calls=5, failures=0)`

---

## 2. (a) `takt_get_goal` 毎サイクル 3 件全失敗の根本原因と設計

### 根本原因

1. **本番 `goal.json` の実態**：5 プロジェクト計 121 ゴールのうち、`"notifications"` キーを持たないゴールがちょうど **3 件**存在する。
   - `takt`: 1 件（`created` / `paused`）
   - `takt-dash`: 1 件（`created` / `aborted`、終端）
   - `fraktor-ng-rs`: 1 件（`created` / `active`）
2. **`takt-mcp` 側の契約**（`dist/features/mcp/goalResponse.js`）：
   - `takt_list_goals`（`goalSummary`）は `notificationCount: goal.notifications?.length ?? 0` を返すため、`"notifications"` キーが無いゴールにも `notificationCount: 0` を返す（`:53`）。
   - 一方 `takt_get_goal(path="notifications")` は対象フィールドが未定義のとき `Error('Selected field does not exist')` を投げ、MCP 道具エラー（`isError: true`）として返す（`:84`）。
3. **backend 側の取りこぼし**：
   - `backend/src/mcp/tools/mod.rs` の `read_goal_text`（`:744`）および `read_goal_array`（`:773`）は既に `is_missing_goal_field(&error)`（`backend/src/mcp/tools/goal.rs:89-91`）で `Selected field does not exist` を「任意項目の空」として正常終了している。
   - しかし `backend/src/mcp/tools/notifications.rs` の `list_goal_notifications`（`:131-133`）だけが `is_missing_goal_field` を扱っておらず、`ToolError::Tool` をそのまま返していた。
4. **毎サイクル再試行＋連鎖影響**：
   - `list_notifications_scoped`（`notifications.rs:111-114`）は `ToolError::Tool` を `degrades_to_previous` で縮退扱いとし、`degraded = true` を立てたうえ、`terminal_reads.notification_counts`（および終端ゴールの `terminal_reads.notifications`）に記録しない。
   - 結果として、次サイクルでも `previous == None` のまま同じ 3 ゴールへ `takt_get_goal` を呼び出して失敗し続ける。
   - さらに **`degraded = true` の連鎖影響**として、`backend/src/mcp/tools/scoped.rs:573` で当該 3 プロジェクトの `TerminalReads.goals_key` が常に `None` になる。これにより、画面閲覧中の `ReadScope::Fast` でも毎周期 `goals_upgraded = true` となり、本来不要な全部読み昇格を引き起こしていた。

### 最小・安全な設計

- `backend/src/mcp/tools/notifications.rs` の `list_goal_notifications` で、`takt_get_goal` の応答が `Err(ToolError::Tool(error)) if is_missing_goal_field(&error)` の場合、これまで集めた通知（先頭ページなら空）で `Ok((notifications, awaiting_merge_at))` を返す（`read_goal_text` / `read_goal_array` と同一規則）。
- 挙動：
  - **初回サイクル（起動後 1 回のみ）**：当該 3 ゴールは「通知 0 件で読了」として `terminal_reads.notification_counts[goal_id] = 0`（終端ゴールは `terminal_reads.notifications` にも）が記録され、`degraded = false` となる。同時に 3 プロジェクトの `goals_key` も正常に記録される。
  - **2 サイクル目以降**：`listed == Some(0)` と `previous == Some(0)` が一致するため `takt_get_goal` は呼ばれない（定常時 `calls=0, failures=0`）。
  - **後日通知が追記された場合**：`notificationCount` が `1` 以上へ進み `listed != previous` となるため、`takt_get_goal` を呼んで新着通知を確実に取得する。
  - **`Selected field does not exist` 以外の道具エラー・タイムアウト**：従来どおり `degrades_to_previous` で縮退し、`notification_counts` と `goals_key` を記録せず次サイクルで読み直す。

### 不採用とした代替案

- **任意の道具エラーでのバックオフ / スキップ**：一時エラー時に通知を取りこぼす（Quint `poller-tiers` の `recordOnFailure` 変異と同等で `notificationsCurrent` に違反）。
- **`listed == Some(0)` の初回スキップ**：`docs/design/issue-40.md` 設計 2 の規則（「前回の記録が無い初回は読む」）および既存テスト `e37_notification_counts_are_committed_on_success` と衝突する。本修正のみで 2 サイクル目以降は 0 回になるため不要。

---

## 3. (b) アイドル時（全プロジェクト稼働タスク 0・画面需要なし）のポーリング間隔・ティア見直し設計

### 現状と原因

- `read_scope`（`backend/src/poller.rs:151-174`）は画面需要なし（`effective == config_interval`）のとき常に `ReadScope::Full` を返す（`outsideBounded` の逃げ道契約）。
- 本番では `intervalSeconds = 90` のため、全 5 プロジェクトで稼働タスク 0・画面需要なしの状態が続いていても 90 秒ごとに 56〜59 回の MCP 呼出が一斉に走り、単一スレッドの Node `takt-mcp` に周期的な CPU スパイク（~88%）と時折のタイムアウトを発生させている。

### 最小・安全な設計（オプトイン `idleIntervalSeconds`）

既存の `#40` 契約・テスト（E24 等）・Quint 仕様（`poller-tiers` / `refresh-demand`）を一切壊さず、アイドル時の MCP 負荷を確実に下げるため、**設定ファイルに任意項目 `idleIntervalSeconds` を追加**し、全プロジェクトがアイドルかつ異常が無いサイクルの待ち間隔を延ばす。

1. **設定（`backend/src/config.rs` / `taktdash.config.example.json`）**
   - `RawConfig` に任意項目 `idleIntervalSeconds: Option<u64>` を追加。
   - 検証規則：指定された場合、`1` 以上かつ `intervalSeconds` 以上であること（未満なら `ConfigError::Invalid`）。
   - 省略時は `interval_seconds` と同値（現行挙動と 100% 同一）。
   - 本番推奨値：`intervalSeconds: 90` に対して `idleIntervalSeconds: 300`（5 分）。

2. **アイドル判定条件（`backend/src/poller_cycle.rs`）**
   以下の **すべて** を満たすサイクル終了時のみ `idle_wait = true` とする。
   - `self.idle_interval > self.config_interval`
   - `report.projects_failed == 0`（障害検知・`Unresponsive` 遷移・回復検知を遅らせない）
   - `report.tool_timeouts == 0`（詰まり発生時は `intervalSeconds` と既存の `stall_wait` を維持）
   - `self.seed_pending.is_empty() && self.unrecorded_lost.is_empty() && self.pending_start.is_none()`（未完了の出来事記録・基準化再試行を遅らせない）
   - `report.projects_read == config.projects.len()`（書き込み競合による `read_result_is_stale` 破棄があったサイクルはアイドル扱いしない）
   - 全設定プロジェクトの採用済み snapshot（`self.previous`）において、以下がすべて 0 件であること：
     - 稼働タスク（`TaskStatus::Pending | TaskStatus::Running`）
     - 未回答の問い合わせ（ゴール質問・standalone 問い合わせ：`!inquiry.answered`）
     - ゴール登録提案（`proposals`）
     - マージ待ちゴール（`GoalStatus::AwaitingMerge`）

3. **待ち間隔の解決（`backend/src/poller_stop.rs`）**
   - `Poller::wait_interval()` を `poller_stop.rs` に配置し、`run_until_stopped` の待ち基準 `base` を `poller.wait_interval()`（`idle_wait` が真なら `idle_interval`、偽なら `config_interval`）にする（`poller.rs` の肥大を避ける）。
   - 待ちループ内は現行どおり `poller.refresh_demand.effective(base, Instant::now())` と `next_cycle_at_with_base(...)` を使用する。
   - **画面閲覧中・LAN/VPN からの利用の応答性**：
     - ブラウザ（ローカル・LAN・VPN 問わず）がページを開くと `WatchState` の `RefreshDemand::acquire` が `demand_changes` を即時通知する。
     - `effective(idle_interval, now)` は即座に画面の要求レート（1〜10 秒、`minReadIntervalMs` 以上）を返し、`cycle_started + effective <= now` であれば待ちを即座に切り上げて読み取りサイクルを開始する（遅延 0）。
     - 画面閲覧中（需要あり）は `effective` が要求レートになるため、`idleIntervalSeconds` の影響は一切受けない。
   - **稼働タスク開始時 / 障害発生時の復帰**：
     - 次のサイクルで `Pending`/`Running` タスクまたは失敗・タイムアウトを検出した時点で即座に `idle_wait = false` となり、`intervalSeconds`（90 秒）へ戻る。
   - **設定読込失敗時**：従来どおり `DEFAULT_INTERVAL_SECONDS`（30 秒）へフォールバックする。

4. **ティア（`read_scope`）は変更しない**
   - アイドル時の各サイクルも従来どおり `ReadScope::Full` を維持する（`read_scope` の引数・式は不変）。
   - アイドル中に `Fast` を許可する案は、非終端ゴールの `takt_list_goal_questions`（20 回）や `standalone` / `proposals`（10 回）の計 30 回が依然 90 秒ごとに走るうえ、`poller-tiers` の `choosesFull` と `outsideBounded` を変更する必要があるため不採用とした。

5. **ログ出力（`backend/src/poller_cycle.rs`）**
   - 既存パーサ（`tools/prod-check/prod_log.py`、`tools/measure-refresh/refresh_judge.py`）の正規表現は `cycle_ms=...tool_timeouts=...` と末尾 `tools=...` に依存するため、`local_mismatch` と `tools=` の間に `idle_wait`（`bool`）を追加し、既存フィールドの並びは変えない。

### 効果試算（本番 5 プロジェクト、`intervalSeconds=90`, `idleIntervalSeconds=300`）

| 指標 | 現状 | 改善後（定常アイドル時） |
| --- | --- | --- |
| `takt_get_goal` 呼出・失敗 / サイクル | 3 回（全失敗） | **0 回（失敗 0）** |
| `goals_key` 記録プロジェクト数 | 2 / 5（3 件は縮退で欠落） | **5 / 5** |
| アイドル時サイクル頻度 | 40 回 / 時（90 秒ごと） | **12 回 / 時（300 秒ごと、-70%）** |
| アイドル時 MCP 呼出総数 | 約 2,360 回 / 時 | **約 672 回 / 時（-72%）** |
| 画面接続時の初動遅延 | 即時（`demand_changes` 起床） | **即時（変化なし）** |

（補足：単一スレッド Node `takt-mcp` への同時 5 プロジェクト並列送信による単発ピーク低減は、L1 画面応答への影響評価を伴うため本改善のスコープ外とし、必要なら別課題で扱う。）

---

## 4. 既存契約・状態遷移・Quint 仕様への影響

- **Quint 仕様 `specs/quint/poller-tiers/`**：**先行修正あり（`pollerTiers.qnt`・`pollerTiers_test.qnt`・`mutants.sh`・`README.md`）**
  - (a) は `Selected field does not exist`（任意フィールド未存在）を「通知 0 件の正常応答」として扱うだけで、失敗時に `readCount` を更新しない契約（`notificationsCurrent`・`recordOnFailure` 変異）を壊さない。
  - (b) は `pollerTiers.qnt` に `IDLE_CONFIG = 20`・`worldIdle` / `shownIdle` / `idleWait`・遷移 `idleChange`・`baseInterval` / `eff`・`neverLaterThanToday` のアイドル時 bound・変異 `idleWhileBusy`（非アイドル時に `IDLE_CONFIG` で待つと `neverLaterThanToday` に違反）および witness（`firedIdleChange`・`witnessIdleWait`・`witnessIdleWakeByDemand`）を先行追加し、`quint typecheck`・`quint test`・`quint run`・`mutants.sh` で検証する。
- **Quint 仕様 `specs/quint/refresh-demand/`**：**変更不要（影響なし）**。`RefreshDemand` の API・TTL・D16 の式は不変。
- **`#40` の不変条件 1〜14・既存テスト（E1〜E57）**：すべて維持（proto・DB・フロントエンド・LAN/VPN 経路に変更なし）。

---

## 5. 変更予定ファイルと検証計画（フェーズ 2：RED テスト → 実装）

### 変更予定ファイル
1. `backend/src/mcp/tools/notifications.rs`：`list_goal_notifications` で `is_missing_goal_field` を空通知として正常終了する。
2. `backend/src/config.rs`：`idleIntervalSeconds` のパースと検証（1 以上かつ `intervalSeconds` 以上）。
3. `backend/src/poller.rs`・`backend/src/poller_cycle.rs`・`backend/src/poller_stop.rs`：`idle_interval` / `idle_wait` の保持・判定・`run_until_stopped` での待ち基準切替・ログ欄追加。
4. `taktdash.config.example.json`：`idleIntervalSeconds` の記載例を追加。
5. テスト：`backend/tests/poller_tiers_test.rs`・`backend/tests/poller_test.rs`・`backend/tests/config_test.rs`（必要に応じ `backend/tests/mock_mcp_server.mjs` に `notifications` フィールド欠落シミュレーションを追加）。

### RED テスト観点
1. **`takt_get_goal` 欠落フィールド**：`Selected field does not exist` を返すゴールに対して、初回でエラー縮退せず通知 0 件・`notification_counts=0`・`goals_key` が記録され、2 サイクル目以降は `takt_get_goal` が 0 回になること。後日通知が追加されたら再取得すること。また、それ以外の `ToolError::Tool` は従来どおり縮退して再試行すること。
2. **`idleIntervalSeconds` 設定検証**：省略時は `intervalSeconds` と同値、`0` や `intervalSeconds` 未満は `ConfigError::Invalid`、`intervalSeconds` 以上は受理されること。
3. **アイドル時ポーリング間隔と即時起床**：
   - 全プロジェクト稼働タスク 0・需要なしで `idleIntervalSeconds` で待機すること。
   - アイドル待機中に画面需要が到着したら即座に待ちを切り上げて読み取ること。
   - `Running` または `Pending` タスクが存在する場合・プロジェクト読み取り失敗がある場合・`tool_timeouts > 0` の場合は `intervalSeconds` のまま待機すること。
   - 稼働タスク完了で 0 件になったら次の待機から `idleIntervalSeconds` へ遷移すること。
