# issue #181 設計：backend の状態永続化と再起動直後の前回状態表示

対象の issue：[j5ik2o/takt-dash#181](https://github.com/j5ik2o/takt-dash/issues/181)（backend の状態を永続化し、再起動直後でも前回の状態を表示する）
照合基点：`origin/main` `c4fd453`
一次資料（実ファイル照合）：
- `backend/src/main.rs`（起動順序 L66–133）
- `backend/src/store.rs`（`StateStore` / `ProjectSlot` / `StoreInner` L25–458）
- `backend/src/activity.rs`（`ActivityStore` / `ReaderPool` / `events` スキーマ L48–375）
- `backend/src/authority.rs`（`ActivityAuthority` / `0600` 原子的更新 / `scope_for` L1–281）
- `backend/src/poller.rs`・`backend/src/poller_cycle.rs`（定期読み取り・採用確定・失敗処理）
- `backend/src/poller_signature.rs`（`WatchState` 変化検出指紋）
- `backend/src/model.rs`（`ProjectSnapshot`・`RegistrationProposalEntry`・`TerminalReads`）
- `backend/src/events.rs`（差分検出の基準化契約）
- `backend/src/grpc/assembly.rs`・`backend/src/grpc/mapping.rs`・`backend/src/grpc/run_detail.rs`
- `proto/taktdash.proto`（`Project` L178–195、`DashboardState` L450–460、`GetRunDetailResponse` L550–580）
- `frontend/web/src/components/overview-content.tsx`（398 行）・`sidebar.tsx`（181 行）・`run-detail-content.tsx`（246 行）
- `frontend/web/src/state/dashboard.ts`（397 行）・`restore-state.ts`（400 行）・`read-coverage.ts`（56 行）
- `e2e/tests/overview-layout.spec.ts`（概要レイアウト契約）
- `docs/rollback.md`、`specs/quint/ci-specs.json`

---

## 1. 背景と目的

現行の backend は集約状態（`StateStore` 内の `ProjectSlot`）をメモリのみに保持しており、自動デプロイや障害による再起動のたびに空になる。

- 2026-11-16 の障害では、読み取り失敗が継続した間や再起動後の初回読み取り完了まで（実測約 80 秒）画面に状態が表示されなかった。
- 本設計は、プロジェクト単位の正常読み取りスナップショットを SQLite に永続化し、再起動直後の初回読み取り完了前でも前回の状態を表示できるようにする。
- 同時に、表示中の内容が「前回の保存状態（古い状態）」であることと最終保存時刻を UI 上で明確に示し、新しい読み取りが成功した時点で即座に最新状態へ切り替えて古い状態表示を解除する。

---

## 2. 既存コードの一次確認

### 2.1 ファイル構成と実態の照合

| 概念 | 実ファイル | 確認した現状 |
| --- | --- | --- |
| 状態ストア | `backend/src/store.rs`（`state.rs` は存在しない） | `StateStore` が `Arc<Mutex<StoreInner>>` を保持。各プロジェクトの `ProjectSlot` は `ProjectSlot::unread()`（`connection_state: None`, `last_read_at: None`, `snapshot: None`）で初期化される。 |
| アクティビティ永続化 | `backend/src/activity.rs`（`activity_store.rs` は存在しない） | `ActivityStore` が 1 本の `writer: Mutex<Connection>` と 4 本の `SQLITE_OPEN_READ_ONLY` な `ReaderPool` を持つ。`events` テーブルのみ作成。`configure()` は `busy_timeout(5s)` のみで、`journal_mode` は既定の `DELETE`、ファイル権限 `0600` は未明示。 |
| 権威ファイル（#79） | `backend/src/authority.rs` | `activity-authority.json` と `.lock` を `0o600` + 一時ファイル原子的リネームで管理。`scope_for(&config)` は非秘密ハッシュ、`fingerprint_for(&config)` は秘密を含むためメモリ内比較専用。 |
| 起動シーケンス | `backend/src/main.rs` | `load_config` → `TcpListener::bind` → `authority.start("applying")` → `ActivityStore::open` → `StateStore::new` → `authority.confirm_initial("active")` → `TaktDashServiceImpl::new` / `Poller::new` → `tokio::join!(server, poll)`。 |
| 定期読み取り | `backend/src/poller.rs`・`poller_cycle.rs` | プロジェクトごとに `read_snapshot_scoped` を実行し、書き込みゲート内で `read_result_is_stale` を確認、出来事記録（`record_events`）成功時のみ `store.record_success` と `self.previous.insert` を進める。 |
| 変化検出 | `backend/src/poller_signature.rs` | `StoreSignature` が `ProjectSignature` の差分で `WatchState` の配信要否を決める。`last_read_at` と `terminal_reads` は指紋から除外されている。 |

### 2.2 既存 SQLite テーブル追加案 vs 別ファイル案の比較

| 比較項目 | 案 A：既存 SQLite にテーブル追加（**採用**） | 案 B：別 JSON ファイル（例：`state-snapshot.json`） | 案 C：別 SQLite ファイル（例：`state-snapshot.sqlite`） |
| --- | --- | --- | --- |
| 配置・CLI 互換 | 既存 `--sqlite`（既定 `data/taktdash.sqlite`）のみで完結。テストの `tempfile` 分離もそのまま利用可。 | 新規パス解決・ロックファイル・`0600` 原子的リネーム管理が別途必要。 | `--sqlite` 以外に第 2 の DB パス管理とマイグレーション・接続管理が増える。 |
| ロールバック互換（`docs/rollback.md`） | `events` テーブルを変更しない別テーブル追加のため、旧版 backend へ戻しても `events` の読み書きは 100% 無傷。 | 旧版 backend に影響なし。 | 旧版 backend に影響なし。 |
| 並行読み取り・WAL 競合 | `ActivityStore::open` で `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;` を有効化（`:memory:` 除く）すれば、スナップショット書き込み中も 4 本の `ReaderPool` はブロックされない。 | 全プロジェクト分の JSON を毎回一括シリアライズ・fsync・rename する必要があり、プロジェクト単位の部分更新ができない。 | 競合しないが接続プールと WAL ファイルが 2 系統に増える。 |
| 原子性・破損耐性 | プロジェクト単位の `INSERT ... ON CONFLICT DO UPDATE` が SQLite トランザクションで原子的。部分更新や途中クラッシュで壊れない。 | temp 作成＋rename で原子的だが、1 プロジェクト更新ごとに全プロジェクト分を書き直す必要がある。 | SQLite トランザクションで原子的。 |
| 権限 `0600` | `ActivityStore::open` 時に本体ファイルへ `0o600` を適用（Unix）。親ディレクトリと合わせて最小権限を維持。 | `authority.rs` と同様に自前で `0o600` 実装が必要。 | 自前で `0o600` 実装が必要。 |
| 秘密情報非保存 | 専用 DTO（`PersistedProjectSnapshotV1`）経由のホワイトリスト直列化で構造的に秘密を除外。 | 同左。 | 同左。 |

**採用理由（案 A）**：issue #181 の方針（「置き場所は既存のアクティビティ保存と同じ SQLite を候補にする」）と合致し、`events` テーブル非変更によるロールバック互換性、プロジェクト単位の原子的 UPSERT、WAL 有効化による `ReaderPool` 非ブロック化、`--sqlite` 単一パス運用を同時に満たせるため。

> **WAL 有効化時の注意点**：`ActivityStore::open` は必ず `writer`（RW）を先に開いて `PRAGMA journal_mode = WAL` と `migrate` を完了させてから `ReaderPool::open`（`SQLITE_OPEN_READ_ONLY`）を開く順序（現行 `activity.rs:126-131`）を維持する。これにより、未初期化の WAL DB を RO で開くことによるエラーを防ぐ。`:memory:` では WAL を設定しない。

---

## 3. 永続化データモデルと秘密情報非保存境界

### 3.1 SQLite スキーマ

`ActivityStore` のマイグレーション（`backend/src/snapshot_store.rs` から呼び出す）で以下を追加する。

```sql
CREATE TABLE IF NOT EXISTS project_snapshots (
  server_id       TEXT    NOT NULL,
  project_name    TEXT    NOT NULL,
  schema_version  INTEGER NOT NULL,
  write_server_id TEXT    NOT NULL,
  file_host       TEXT    NOT NULL,
  authority_scope TEXT    NOT NULL,
  saved_at        TEXT    NOT NULL,
  last_read_at    TEXT    NOT NULL,
  snapshot_json   TEXT    NOT NULL,
  PRIMARY KEY (server_id, project_name)
);
```

- 複合主キー `(server_id, project_name)` によりプロジェクト単位で原子的に UPSERT できる。
- `saved_at` / `last_read_at` は既存の `activity::format_timestamp` と同じミリ秒固定幅 RFC3339 UTC 文字列（`%Y-%m-%dT%H:%M:%S%.3fZ`）。
- `schema_version` は現行 `1`（`SNAPSHOT_SCHEMA_VERSION = 1`）。将来の非互換変更時は版番号を上げ、不一致行を安全に破棄する。
- `authority_scope` は `ActivityAuthority::scope_for(&config)` の非秘密ハッシュ。監査・診断および `#79` との整合確認に用いる。

### 3.2 保存するデータ・保存しないデータ

ドメイン型（`model.rs`）を直接 `#[derive(Serialize)]` せず、**永続化専用のホワイトリスト DTO（`PersistedProjectSnapshotV1`）** を定義して変換する。これにより、将来のフィールド追加で秘密やパスが意図せず SQLite に漏れ出す事故を型レベルで防ぐ。

| 区分 | 対象 | 扱いと理由 |
| --- | --- | --- |
| **保存する** | `goals`（`goal_id`, `status`, `execution_status`, `objective(text, truncated)`, `integration_branch`, `pull_request_number`, `pull_request_url`, `pull_request_state`, `awaiting_merge_at`, `paused_reason`） | 概要・ゴール一覧・判断待ち（マージ待ち）の復元に必要。いずれも公開表示済みの非秘密情報。 |
| **保存する** | `tasks`（`name`, `goal_id`, `status`, `started_at`, `completed_at`, `run_slug`, `source_run_slug`, `current_step`, `merge_task`） | タスク件数集計・人のマージ待ち判定・`find_run_project` に必要。 |
| **保存する** | `inquiries`（`inquiry_id`, `goal_id`, `kind`, `recipient`, `body(text, truncated)`, `options`, `answered`, `created_at`） | 未回答問い合わせの判断待ち復元に必要。 |
| **保存する** | `runs`（`run_slug`, `session_id`, `task_name`, `goal_id`, `summary`, `status`, `current_step`, `current_step_number`, `total_steps`, `current_iteration`, `started_at`, `current_step_started_at`, `last_log_at`, `steps`, `reports`） | 実行中 run 一覧の復元に必要（本文や JSONL 生ログは含まない）。 |
| **保存する** | `notifications`（`notification_id`, `goal_id`, `kind`, `body`, `recorded_at`） | ブロック通知等の表示整合用。 |
| **保存する** | `confirmed_pull_requests`（`BTreeMap<GoalId, ConfirmedPullRequest>`） | `gh` 等で確認済みの `CLOSED`/`MERGED` PR が再起動直後に一瞬だけマージ待ちへ復活する誤表示を防ぐ（#498 整合）。 |
| **保存しない** | 認証情報・環境変数（HTTP `authorization`、`stdio.env`、`ActivityAuthority::fingerprint`） | 秘密情報のディスク出力禁止（`authority.rs` と同一原則）。 |
| **保存しない** | 接続先・パス情報（MCP URL、起動コマンド・引数、`project.cwd`、`ProposalSource`） | 環境依存・機微パスを永続化しない。 |
| **保存しない** | `proposals`（ゴール登録承認待ち） | `RegistrationProposalEntry` が `ProposalSource { connection, cwd }` と `repository_directory` を保持し、承認/却下は接続先一致を要求するため。復元時は空とし、初回読み取り成功で最新を取得する。 |
| **保存しない** | `terminal_reads`（`tasks_key` / `goals_key` 等）、`workflow_progress`、`RunLogHandles`、`workflows_cache`、`McpClientRegistry`、`WriteLedger` | プロセス固有の一時ハンドル・導出キャッシュ。再起動後の初回読み取りは必ず `ReadScope::Full` で検証・再構築する。 |
| **保存しない** | `connection_state`、`consecutive_failures`、`unresponsive_since`、`GoalTermination.finish_request` | 再起動後の接続状態・自動終了依頼は新プロセスで再評価する。 |

---

## 4. ライフサイクルと状態遷移

### 4.1 起動順序（`backend/src/main.rs`）

1. `load_config` → `sqlite_path` 親ディレクトリ作成 → `TcpListener::bind(listen)`（重複起動をここで遮断）
2. `ActivityAuthority::new` → `authority.start(&authority_scope)`（`status = "applying"` 確定）
3. `ActivityStore::open(&sqlite_path)`（`0600` 権限適用・WAL 有効化・`events` および `project_snapshots` マイグレーション）
4. `StateStore::new(config.server_meta, config.projects, config.thresholds)`
5. **状態スナップショット復元**（新規ステップ）：
   - `snapshot_store::restore_into_state_store(&activity, &store, &config, &authority_scope)`
   - `authority.confirm_initial` より**前**に完了させることで、gRPC サーバー起動・BFF の `active` 権威観測の時点で前回状態が `StateStore` に載っている状態を保証する。
6. `authority.confirm_initial(&authority_scope, initial_fingerprint)`（`status = "active"` 確定）
7. `TaktDashServiceImpl::new` / `Poller::new` → `tokio::join!(server, poll)`

### 4.2 復元条件・設定変更・破損データ時のフォールバック

起動時復元は「表示キャッシュの復元」であるため、権威ファイル（#79、フェイルクローズ）とは異なり、**異常時は起動を落とさず空状態（`ProjectSlot::unread()`）へフォールバックし警告ログを出す**。

1. **プロジェクト単位の整合照合**：
   - 現行 `config.projects` の各プロジェクトについて、`(project.server, project.name)` で保存行を引く。
   - 以下のすべてを満たす行のみ復元する：
     - `schema_version == 1`
     - `write_server_id == project.write_server`
     - `file_host == config.host_for_project(project).generation_key()`（Local / Remote / Unknown の所属世代が一致すること、#281 整合）
     - `saved_at`・`last_read_at` が妥当な RFC3339 時刻であり、`snapshot_json` が `PersistedProjectSnapshotV1` としてデコード・ドメイン検証（`GoalId`, `TaskName`, `RunSlug` 等）を通過すること。
   - `authority_scope` が現行の `ActivityAuthority::scope_for(&config)` と異なる場合（例：別プロジェクトの追加・削除で全体 `scope` が変化した場合）でも、上記プロジェクト単位キーが一致するプロジェクトは復元対象としつつ、`tracing::info!` で `scope` 変化を記録する。所属が変わったプロジェクトや設定から削除されたプロジェクトの行は復元せず破棄（警告ログ）する。
2. **破損・未知版・I/O エラー時のフォールバック**：
   - 破損行ごとに `tracing::warn!`（`server_id`, `project`, 理由分類のみ。生 JSON は出力しない）を記録し、そのプロジェクトは `ProjectSlot::unread()` のまま開始する。
   - テーブル読取自体が失敗した場合も `tracing::warn!` を記録し、全プロジェクトを空状態で起動継続する。
3. **`Poller.previous` との分離（出来事の重複・誤発火防止）**：
   - 復元したスナップショットは `StateStore` のスロット（表示・投影用）のみに載せ、**`Poller.previous` は起動時空のまま**にする。
   - これにより、`events.rs` の現行契約（起動直後の初回読み取りは基準化のみとし、停止期間中の古い変化を現在時刻の出来事として大量誤発火させない）と、`poller_cycle.rs` の初回 `ReadScope::Full` 強制（`prev.is_none()`）をそのまま維持できる。
   - なお、`terminal_reads` は復元時に空とするため、`poller_cycle.rs:167` の `read_baseline` が古い `tasks_key`/`goals_key` を誤用することはない。

### 4.3 `ProjectSlot` の鮮度状態と遷移

`ProjectSlot`（`backend/src/store.rs`）に復元状態を表すフィールドを追加する。

```rust
pub struct ProjectSlot {
  pub connection_state:     Option<ConnectionState>,
  pub consecutive_failures: u32,
  pub unresponsive_since:   Option<DateTime<Utc>>,
  pub last_read_at:         Option<DateTime<Utc>>,
  pub snapshot:             Option<ProjectSnapshot>,
  /// 永続化スナップショットから復元した未更新状態か。復元時の保存時刻を保持する。
  /// 初回の読み取り成功（`record_success`）またはリセット（`reset_project`）で `None` になる。
  pub restored_saved_at:    Option<DateTime<Utc>>,
}
```

- **復元直後**：`snapshot = Some(restored)`、`last_read_at = Some(restored_last_read_at)`、`restored_saved_at = Some(saved_at)`、**`connection_state = None`（未読）**。
  - `slot.is_connected()` は `false` を返すため、オフライン／未確認状態で誤って「接続中」表示になったり、判断待ち書き込みボタン（#307）が有効化されたりしない。
- **初回読み取り失敗継続時（`record_failure`）**：`connection_state` は `Delayed` → `Unresponsive` へ遷移するが、`snapshot`・`last_read_at`・`restored_saved_at` はすべて保持される。SQLite の保存行も更新しない。
- **新しい読み取り成功時（`record_success`）**：
  - `connection_state = Some(ConnectionState::Connected)`、`snapshot = Some(fresh)`、`last_read_at = Some(read_at)`、**`restored_saved_at = None`** へ即座に切り替わる。
  - `ProjectSignature`（`poller_signature.rs`）に `restored_from_cache: bool`（`restored_saved_at.is_some()`）を含めることで、スナップショット内容が前回と完全同一であっても「復元状態 → 最新状態」の切り替わりが `WatchState` 購読者へ即座に配信される。
- **保存タイミング（`poller_cycle.rs`）**：
  - `self.record_events(&events)` が成功し、`self.store.record_success(...)` を確定した直後に、`snapshot_store::save_project_snapshot(...)` で当該プロジェクトを SQLite へ原子的に UPSERT する。
  - 読み取り失敗（`apply_failure`）・書き込み割り込み破棄（`read_result_is_stale`）・出来事記録失敗時は UPSERT を呼ばず、前回の正常スナップショットを破壊しない。
  - UPSERT の I/O 失敗時は `tracing::warn!` を出してメモリ更新と配信を継続する（永続化の一時失敗でライブ画面を止めない）。
  - 設定変更でプロジェクトが削除・リセットされた場合（`reset_project_baseline` / `set_projects` の削除分）は、対応する `project_snapshots` 行を削除する。

```mermaid
stateDiagram-v2
  [*] --> Unread: 初回起動 / 破損フォールバック / 設定不一致
  [*] --> RestoredStale: 起動時復元成功 (restored_saved_at = Some, conn = None)

  Unread --> Unread: 読み取り失敗 (SQLite 未更新)
  Unread --> Live: 読み取り成功 (SQLite UPSERT)

  RestoredStale --> RestoredStale: 読み取り失敗 (conn: Delayed/Unresponsive, 前回スナップショット保持, SQLite 未更新)
  RestoredStale --> Live: 読み取り成功 (restored_saved_at = None, SQLite UPSERT)
  RestoredStale --> Unread: 設定変更リセット (行削除)

  Live --> Live: 読み取り成功 (SQLite UPSERT)
  Live --> Live: 読み取り失敗 (conn: Delayed/Unresponsive, メモリ/SQLite 非破壊)
  Live --> Unread: 設定変更リセット (行削除)
  Live --> [*]: backend 停止 (最新正常スナップショットが SQLite に残存)
```

---

## 5. proto 後方互換とフロントエンド表示設計

### 5.1 `proto/taktdash.proto` の拡張

`message Project` に 2 つの `optional` フィールドを追加する（`make proto-gen` で `frontend/web/src/proto/taktdash.ts` を同期）。

```protobuf
message Project {
  // ... 既存 field 1..10 ...
  // 再起動直後に永続化スナップショットを復元表示しており、まだ最新読み取りが成功していないとき true。
  optional bool restored_from_cache = 11;
  // 復元表示中の永続化スナップショットが最後に保存された時刻（restored_from_cache == true のとき設定）。
  optional google.protobuf.Timestamp persisted_at = 12;
}
```

- `DashboardState` 自体には冗長フィールドを増やさず、`Project.restored_from_cache` / `persisted_at` を単一真実源としてフロントエンドの純粋関数で集約する。
- `GetRunDetailResponse` は既に `server_connected = 23`・`server_last_read_at = 24` を持つ（issue #181 コメント R9/D9）。復元表示中の run 詳細でも鮮度を伝えられるよう `optional bool restored_from_cache = 35;` を追加し、応答なしまたは復元表示中のときに「○時○分時点の内容を表示しています」を表示できるようにする（R9/D9 の詳細 UI 改修と自然に接続可能）。

| backend | 旧 Web / BFF | 新 Web / BFF |
| --- | --- | --- |
| 旧 backend（field 11, 12 なし） | 従来表示 | `restoredFromCache = false`, `persistedAt = undefined` として復元（既存表示と完全一致） |
| 新 backend（復元中：`restored_from_cache = true`） | 未知フィールドを無視し前回状態を表示 | 「前回の保存状態を表示中」バナーと最終保存時刻を表示 |
| 新 backend（最新取得済み：`restored_from_cache = false`） | 従来表示 | バナー非表示・通常表示 |

### 5.2 UI 表示と `overview-layout.spec.ts` 非破壊契約

`e2e/tests/overview-layout.spec.ts` で固定されている以下のレイアウト契約を一切壊さない。

- `.tiles > .tile` は厳密に **3 枚**・幅 220.5px 以下（新規タイルは追加しない）。
- `#h-servers` と `#server-<id>` は 1280/1920/2560px で **同じ 1 行** に収まる（サーバー行へ折り返す長文を足さない）。
- `main.overview` の横はみ出し 0px（375〜2560px の全幅）。

配置と表示仕様：
1. **概要ページ（`header.page-head` 内の既存 `.stale-note` 領域）**：
   - 1 件以上のプロジェクトが `restoredFromCache === true` のとき、新規コンポーネント `<RestoredStateNotice>` を描画する（`role="status"`）。
   - 全プロジェクト復元中の文言例：`前回の保存状態を表示しています（最終保存: 11:30 / 2026-12-02 11:30）。最新の読み取りが完了すると自動で切り替わります。`
   - 一部プロジェクトのみ復元中の文言例：`一部のプロジェクト（<名前一覧>）は前回の保存状態を表示しています（最古の保存: 11:30）。最新の読み取りが完了すると自動で切り替わります。`
   - 全プロジェクトで最新読み取りが成功し `restoredFromCache === false` になった瞬間に即座に消える。
2. **サイドバーフッター（`sidebar.tsx` の `side-foot`）**：
   - 復元中プロジェクトがあるとき、`前回の保存状態を表示中（最終保存 HH:MM）` の注記を 1 行添え、`/projects`・`/goals`・`/decisions` など全ページで古い状態であることが視認できるようにする。
3. **オフライン書き込み制御（#307 との整合）**：
   - 復元直後は `connected = false`（`connectionState = UNSPECIFIED`）のため、判断待ち画面の書き込みボタンは既存のオフライン制御により自動的に保護される。

---

## 6. 形式検証（Quint モデル）の要否

**結論：Quint モデルを追加する（推奨）。**

- 理由：再起動をまたぐ永続化・復元・連続失敗・書き込み割り込み破棄（`read_result_is_stale`）・出来事記録失敗・設定変更リセットの相互作用は、状態組み合わせが多く単体テストだけでは境界漏れが起きやすい。本リポジトリは `specs/quint/ci-specs.json` で 16 本の Quint 仕様を CI 検証する運用が確立している。
- 対象：`specs/quint/state-persistence/statePersistence.qnt` + `statePersistence_test.qnt`（150〜250 行規模）を実装フェーズで追加し、`ci-specs.json` へ登録する。
- 検証する安全不変条件（`safety`）：
  1. **非破壊性**：読み取り失敗・書き込み割り込み破棄・出来事記録失敗では永続スナップショットが劣化・消失しない。
  2. **復元鮮度の正確性**：復元直後は初回読み取り成功まで必ず `restoredFromCache == true` かつ `connected == false`。
  3. **即時解除**：読み取り成功採用後は即座に `restoredFromCache == false` となり、永続スナップショットが最新へ更新される。
  4. **所属分離**：`server_id` / `file_host` 変更時は旧スナップショットを引き継がず `Unread` に戻る。
  5. **破損耐性**：破損状態からの再起動は常に `Unread` へフォールバックし、次の読み取り成功で正常化する。

---

## 7. `aislop` 400 行上限への分割方針と LAN / Tailscale / VPN 互換

### 7.1 `aislop` 400 行上限への分割方針

既存ファイルの現在行数は以下のとおり上限付近にあるため、**ロジックはすべて新規モジュールへ分離し、既存ファイルへの追記は薄い呼び出し口に留める**。

| 既存ファイル（現在行数） | 変更方針 | 新規分離モジュール（目標行数） |
| --- | --- | --- |
| `backend/src/activity.rs`（577 行） | WAL・`0600` 設定と `migrate` / `writer` 経由のフック追加（+15 行程度） | `backend/src/snapshot_store.rs`（DTO・SQLite 保存/復元・破損フォールバック、~300 行）＋ `snapshot_store_tests.rs` |
| `backend/src/store.rs`（680 行） | `restored_saved_at` フィールドと `restore_project_snapshot` 追加（+25 行程度） | 同上 |
| `backend/src/poller_cycle.rs`（552 行） | 成功確定時の保存呼び出し（+10 行程度） | 同上 |
| `frontend/web/src/components/overview-content.tsx`（398 行） | `<RestoredStateNotice>` 1 行呼び出しのみ（既存小ブロック整理で 400 行以下維持） | `frontend/web/src/components/restored-state-notice.tsx`（~80 行） |
| `frontend/web/src/state/dashboard.ts`（397 行） | 集計関数の呼び出し 2 行のみ（400 行以下維持） | `frontend/web/src/state/restored-cache.ts`（復元状態集約・文言生成の純粋関数、~100 行） |
| `frontend/web/src/state/restore-state.ts`（400 行） | `toProject` の 2 行追加に伴い小ヘルパ 1 つを `restored-cache.ts` へ委譲し 400 行以下維持 | 同上 |

### 7.2 LAN / Tailscale / VPN 互換

- 永続化ファイル（SQLite）は backend のローカルディスク（`--sqlite`）に閉じ、ホスト名・IP・Tailscale MagicDNS・ポート・プロキシ URL・認証ヘッダーは一切保存しない。
- クライアント（ブラウザ / BFF）は従来どおり gRPC / SSE 経由で `DashboardState` を受け取るため、LAN / Tailscale / VPN 経由のアクセスやネットワーク切替に対して完全に透過・互換である。
- VPN / Tailscale 越しに接続する遠隔 `takt-mcp`（`ServerHost::Remote`）が一時的に到達不能な状態で backend を再起動しても、前回の正常状態と保存時刻を即座に表示し、疎通回復後に自動更新される。

---

## 8. テスト計画と受け入れ検証

### 8.1 Backend 単体・統合テスト

1. **`snapshot_store` 単体テスト**：
   - `ProjectSnapshot` の保存 → 復元 round-trip 一致（`terminal_reads`・`proposals` が空で復元されることも検証）。
   - 保存 JSON に秘密・パス文字列（`authorization` / `cwd` / `env`）が含まれないこと。
   - 破損 JSON・未知 `schema_version`（例：`99`）・不正タイムスタンプ・不正ドメイン値でパニックせず `None`（フォールバック）を返すこと。
   - Unix 環境で SQLite ファイル権限が `0600` になること。
2. **`StateStore`・`StoreSignature` 単体テスト**：
   - `restore_project_snapshot` 直後は `restored_saved_at.is_some()`・`connection_state.is_none()`・`is_connected() == false`。
   - `record_failure` を繰り返しても `snapshot`・`last_read_at`・`restored_saved_at` が保持されること。
   - `record_success` で `restored_saved_at` が `None` に変わり、`StoreSignature` が差分を検出すること（スナップショット内容が同一でも `WatchState` へ配信されること）。
3. **再起動模擬統合テスト（`backend/tests/`）**：
   - 起動 1 回目で `read_cycle_once` 成功 → SQLite に保存。
   - 起動 2 回目（新しい `ActivityStore::open` + `StateStore::new` + 復元）で、**初回 `read_cycle_once` を実行する前**に `GetOverview` / `WatchState` が前回のゴール・run・判断待ちと `restored_from_cache = true`・`persisted_at` を返すこと。
   - 起動 2 回目で読み取り失敗が継続しても前回状態が維持されること。
   - 起動 2 回目で読み取り成功すると最新状態へ更新され、`restored_from_cache = false` へ切り替わること。
   - プロジェクトの `server_id` や `file_host` を変更して再起動した場合、旧スナップショットが復元されないこと。
   - `project_snapshots` に破損 JSON を直接注入した状態での再起動が失敗せず空状態で起動し、次の読み取り成功で正常データに上書き回復すること。

### 8.2 Frontend 単体テスト

- `restore-state`：`restoredFromCache` / `persistedAt` の復元、およびフィールド欠落（旧 backend）時の安全なデフォルト復元。
- `restored-cache` / `overview-content` / `sidebar`：
  - 全プロジェクト復元中・一部プロジェクト復元中でバナーと最終保存時刻が表示されること。
  - 通常状態（`restoredFromCache: false`）へ切り替わるとバナーが即座に消えること。
  - 復元中（`connected: false`）に判断待ちの書き込み操作が無効のままであること。

### 8.3 E2E・実測受け入れ検証（issue #181 完了条件）

- `e2e/tests/overview-layout.spec.ts` が全幅（375〜2560px）で通過すること。
- 実測手順：backend を起動し 1 サイクル成功させた後に停止し、`takt-mcp` を遅延／停止した状態で backend を再起動する。初回読み取り完了前に `GetOverview` およびブラウザ概要画面で前回の状態と「前回の保存状態を表示中（最終保存時刻）」が表示され、`takt-mcp` 復旧後の初回読み取り成功で最新状態へ切り替わり古い状態表示が解除されることを実測ログで記録する。
