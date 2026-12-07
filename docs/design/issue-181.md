# issue #181 設計：backend の状態永続化と再起動直後の前回状態表示

対象の issue：[j5ik2o/takt-dash#181](https://github.com/j5ik2o/takt-dash/issues/181)（backend の状態を永続化し、再起動直後でも前回の状態を表示する）
照合基点：`origin/main` `c4fd453`
一次資料（実ファイル照合）：
- `backend/src/main.rs`（起動順序 L66–133）
- `backend/src/store.rs`（`StateStore` / `ProjectSlot` / `GoalTermination` / `project_views` L25–522）
- `backend/src/activity.rs`（`ActivityStore` / `ReaderPool` / `events` スキーマ L48–375）
- `backend/src/authority.rs`（`ActivityAuthority` / `0600` 原子的更新 / `scope_for` L1–281）
- `backend/src/poller.rs`・`backend/src/poller_cycle.rs`・`backend/src/poller_gh.rs`（定期読み取り・採用確定・削除検出・`auto_terminate_closed_goals`・失敗処理）
- `backend/src/poller_signature.rs`（`WatchState` 変化検出指紋 L39–106）
- `backend/src/model.rs`（`ProjectSnapshot`・`ProjectView` L544–564・`RegistrationProposalEntry`・`TerminalReads`）
- `backend/src/events.rs`（差分検出の基準化契約）
- `backend/src/grpc/assembly.rs`（`assemble_projects` L60–81）・`backend/src/grpc/mapping.rs`・`backend/src/grpc/run_detail.rs`（L162–163）
- `proto/taktdash.proto`（`Project` L178–195、`DashboardState` L450–460、`GetRunDetailResponse` L550–580、`GetRunUpdatesResponse` L637–652）
- `frontend/web/src/components/overview-content.tsx`（398 行）・`sidebar.tsx`（181 行）・`run-detail-content.tsx`（246 行）
- `frontend/web/src/state/dashboard.ts`（397 行）・`restore-state.ts`（400 行）・`read-coverage.ts`（56 行）
- `e2e/tests/overview-layout.spec.ts`（概要レイアウト契約）
- `docs/rollback.md`、`scripts/aislop-accepted.json`、`specs/quint/ci-specs.json`

---

## 1. 背景と目的

現行の backend は集約状態（`StateStore` 内の `ProjectSlot`）をメモリのみに保持しており、自動デプロイや障害による再起動のたびに空になる。

- 2026-11-16 の障害では、読み取り失敗が継続した間や再起動後の初回読み取り完了まで（実測約 80 秒）画面に状態が表示されなかった。
- 本設計は、プロジェクト単位の正常読み取りスナップショットを SQLite に永続化し、再起動直後の初回読み取り完了前でも前回の状態を表示できるようにする。
- 同時に、表示中の内容が「前回の保存状態（古い状態）」であることとデータの最終読み取り時刻を UI 上で明確に示し、新しい読み取りが成功した時点で即座に最新状態へ切り替えて古い状態表示を解除する。

---

## 2. 既存コードの一次確認

### 2.1 ファイル構成と実態の照合

| 概念 | 実ファイル | 確認した現状 |
| --- | --- | --- |
| 状態ストア | `backend/src/store.rs`（`state.rs` は存在しない） | `StateStore` はインメモリ専用（SQLite ハンドルを持たない）で `Arc<Mutex<StoreInner>>` を保持。各プロジェクトの `ProjectSlot` は `ProjectSlot::unread()`（`connection_state: None`, `last_read_at: None`, `snapshot: None`）で初期化され、`project_views()`（L430–458）が `ProjectView` へ投影する。 |
| アクティビティ永続化 | `backend/src/activity.rs`（`activity_store.rs` は存在しない） | `ActivityStore` が 1 本の `writer: Mutex<Connection>` と 4 本の `SQLITE_OPEN_READ_ONLY` な `ReaderPool` を持つ。`events` テーブルのみ作成。`configure()` は `busy_timeout(5s)` のみで、`journal_mode` は既定の `DELETE`、ファイル権限 `0600` は未明示。 |
| 権威ファイル（#79） | `backend/src/authority.rs` | `activity-authority.json` と `.lock` を `0o600` + 一時ファイル原子的リネームで管理。`scope_for(&config)` は非秘密ハッシュ、`fingerprint_for(&config)` は秘密を含むためメモリ内比較専用。 |
| 起動シーケンス | `backend/src/main.rs` | `load_config` → `TcpListener::bind` → `authority.start("applying")` → `ActivityStore::open` → `StateStore::new` → `authority.confirm_initial("active")` → `TaktDashServiceImpl::new` / `Poller::new` → `tokio::join!(server, poll)`。 |
| 定期読み取り | `backend/src/poller.rs`・`poller_cycle.rs`・`poller_gh.rs` | プロジェクトごとに `read_snapshot_scoped` を実行し、書き込みゲート内で `read_result_is_stale` を確認、出来事記録（`record_events`）成功時のみ `store.record_success` と `self.previous.insert` を進める。設定変更による削除・所属変更の検出は `poller_cycle.rs:84-99` と `reset_project_baseline`（`poller.rs:685-699`）が担う。 |
| 変化検出 | `backend/src/poller_signature.rs` | `StoreSignature::capture`（L66–106）は `store.project_views()` の結果のみから `ProjectSignature` を構築し、`WatchState` の配信要否を決める。`last_read_at` と `terminal_reads` は指紋から除外されている。 |

### 2.2 既存 SQLite テーブル追加案 vs 別ファイル案の比較

| 比較項目 | 案 A：既存 SQLite にテーブル追加（**採用**） | 案 B：別 JSON ファイル（例：`state-snapshot.json`） | 案 C：別 SQLite ファイル（例：`state-snapshot.sqlite`） |
| --- | --- | --- | --- |
| 配置・CLI 互換 | 既存 `--sqlite`（既定 `data/taktdash.sqlite`）のみで完結。テストの `tempfile` 分離もそのまま利用可。 | 新規パス解決・ロックファイル・`0600` 原子的リネーム管理が別途必要。 | `--sqlite` 以外に第 2 の DB パス管理とマイグレーション・接続管理が増える。 |
| ロールバック互換（`docs/rollback.md`） | `events` テーブルを変更しない別テーブル追加のため、旧版 backend でも `events` の読み書きは正常に動作する。WAL 化は DB ヘッダーに永続するため、`docs/rollback.md` に補足追記を行う（後述）。 | 旧版 backend に影響なし。 | 旧版 backend に影響なし。 |
| 並行読み取り・WAL 競合 | `ActivityStore::open` で `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;` を有効化（`:memory:` 除く）すれば、スナップショット書き込み中も 4 本の `ReaderPool` はブロックされない。 | 全プロジェクト分の JSON を毎回一括シリアライズ・fsync・rename する必要があり、プロジェクト単位の部分更新ができない。 | 競合しないが接続プールと WAL ファイルが 2 系統に増える。 |
| 原子性・破損耐性 | プロジェクト単位の `INSERT ... ON CONFLICT DO UPDATE` が SQLite トランザクションで原子的。部分更新や途中クラッシュで壊れない。 | temp 作成＋rename で原子的だが、1 プロジェクト更新ごとに全プロジェクト分を書き直す必要がある。 | SQLite トランザクションで原子的。 |
| 権限 `0600` | `ActivityStore::open` 時に本体へ `0o600` を先に適用してから WAL を有効化し、さらに既存の `-wal` / `-shm` にも `0o600` を適用して最小権限を保証する（Unix）。 | `authority.rs` と同様に自前で `0o600` 実装が必要。 | 自前で `0o600` 実装が必要。 |
| 秘密情報非保存 | 専用 DTO（`PersistedProjectSnapshotV1`）経由のホワイトリスト直列化で構造的に秘密を除外。 | 同左。 | 同左。 |

**採用理由（案 A）**：issue #181 の方針（「置き場所は既存のアクティビティ保存と同じ SQLite を候補にする」）と合致し、`events` テーブル非変更によるロールバック互換性、プロジェクト単位の原子的 UPSERT、WAL 有効化による `ReaderPool` 非ブロック化、`--sqlite` 単一パス運用を同時に満たせるため。

> **WAL 有効化・`0600` 権限・ロールバック手順書の注意点**：
> 1. **初期化順序**：`ActivityStore::open`（`:memory:` を除く）では、① `writer`（RW）で本体を開く → ② 本体ファイルへ `0o600` を設定（Unix） → ③ `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;` を実行 → ④ 生成された `-wal` / `-shm`（存在する場合）にも `0o600` を設定（既存の `0644` DB からの移行ケースでも補助ファイルの権限漏れを防ぐ） → ⑤ `migrate` → ⑥ `ReaderPool::open`（`SQLITE_OPEN_READ_ONLY`）の順で初期化する。
> 2. **`docs/rollback.md` への追記**：`PRAGMA journal_mode = WAL` は DB ヘッダーに永続し、旧版 backend（`journal_mode` 未指定）もロールバック後は WAL モードのまま動作する（機能上の支障なし）。実装フェーズで `docs/rollback.md` に「`project_snapshots` テーブルは旧版 backend では未使用であり無害」「WAL モードは DB ヘッダーに永続するが旧版の読み書きに影響しない」旨を追記する。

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

- 複合主キー `(server_id, project_name)` によりプロジェクト単位で原子的に UPSERT / DELETE できる。
- `saved_at` / `last_read_at` は既存の `activity::format_timestamp` と同じミリ秒固定幅 RFC3339 UTC 文字列（`%Y-%m-%dT%H:%M:%S%.3fZ`）。
  - **`last_read_at`**：`takt-mcp` から最後に正常読み取りできた「データの鮮度時刻」。
  - **`saved_at`**：backend が SQLite へスナップショットを書き込んだ「永続化時刻」（通常は `last_read_at` と同時刻帯だが、`auto_terminate_closed_goals` 後の再保存などで数秒後になりうる）。UI の鮮度表示には `last_read_at` を使い、`saved_at` は監査・デバッグ用メタデータとして分離する（§5.2 で確定）。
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
| **保存する** | `terminations`（`BTreeMap<GoalId, PersistedGoalTermination>`：`pull_request: Option<ConfirmedPullRequest>` と `finish_request_requested: bool`） | ① `gh` 等で確認済みの `CLOSED`/`MERGED` PR が再起動直後にマージ待ちへ復活する誤表示を防ぐ（#498 整合）。② PR がまだ `OPEN` のまま終了依頼を投函済み（`FinishRequest::Requested`）のゴールが再起動直後にマージ待ちへゴースト復活する問題、および初回読み取りの `auto_terminate_closed_goals`（`poller_cycle.rs:466`）による二重終了依頼を防ぐ。なお `FinishRequest::Failed(String)` のエラー文面自体は保存せず、復元時は `finish_request_requested == true` なら `FinishRequest::Requested`、それ以外は `FinishRequest::NotRequested` とする（`Failed` は表示抑制せず次サイクルで再評価される契約 `store.rs:114-129` と整合し、外部エラー文面のディスク流出も防ぐ）。 |
| **保存しない** | 認証情報・環境変数（HTTP `authorization`、`stdio.env`、`ActivityAuthority::fingerprint`） | 秘密情報のディスク出力禁止（`authority.rs` と同一原則）。 |
| **保存しない** | 接続先・パス情報（MCP URL、起動コマンド・引数、`project.cwd`、`ProposalSource`） | 環境依存・機微パスを永続化しない。 |
| **保存しない** | `proposals`（ゴール登録承認待ち） | `RegistrationProposalEntry` が `ProposalSource { connection, cwd }` と `repository_directory` を保持し、承認/却下は接続先一致を要求するため。復元時は空とし、初回読み取り成功で最新を取得する。 |
| **保存する** | `terminal_reads` のうち `questions`・`notification_counts`（#576。`reads_version` と一緒に、形を決めない JSON の値として持つ） | 再起動の後の最初の周期も、終わって状態の変わらないゴールの質問と、件数が記録と同じゴールの通知を省けるようにする（`docs/design/issue-576.md` §4）。版が今と違う記録や読めない記録は、行を捨てずに記録だけを空にする。未回答の質問を持つゴールは、復元のときに `questions` から外す。 |
| **保存しない** | `terminal_reads` のうち `notifications`・`tasks_key`・`goals_key`、`workflow_progress`、`RunLogHandles`、`workflows_cache`、`McpClientRegistry`、`WriteLedger` | プロセス固有の一時ハンドル・導出キャッシュ。再起動後の初回読み取りは必ず `ReadScope::Full` で検証・再構築する。 |
| **保存しない** | `connection_state`、`consecutive_failures`、`unresponsive_since`、`FinishRequest::Failed(reason)` | 再起動後の接続状態・失敗理由の再評価は新プロセスで行う。 |

---

## 4. ライフサイクルと状態遷移

### 4.1 起動順序（`backend/src/main.rs`）

1. `load_config` → `sqlite_path` 親ディレクトリ作成 → `TcpListener::bind(listen)`（重複起動をここで遮断）
2. `ActivityAuthority::new` → `authority.start(&authority_scope)`（`status = "applying"` 確定）
3. `ActivityStore::open(&sqlite_path)`（本体 `0600` 適用 → WAL 有効化 → `-wal`/`-shm` `0600` 適用 → `events` および `project_snapshots` マイグレーション → `ReaderPool` オープン）
4. `StateStore::new(config.server_meta, config.projects, config.thresholds)`
5. **状態スナップショット復元**（新規ステップ）：
   - `snapshot_store::restore_into_state_store(&activity, &store, &config, &authority_scope)`
   - `authority.confirm_initial` より**前**に完了させることで、gRPC サーバー起動・BFF の `active` 権威観測の時点で前回状態が `StateStore` に載っている状態を保証する。
6. `authority.confirm_initial(&authority_scope, initial_fingerprint)`（`status = "active"` 確定）
7. `TaktDashServiceImpl::new` / `Poller::new` → `tokio::join!(server, poll)`

### 4.2 復元条件・設定変更・破損データ時のフォールバック

起動時復元は「表示キャッシュの復元」であるため、権威ファイル（#79、フェイルクローズ）とは異なり、**異常時は起動を落とさず空状態（`ProjectSlot::unread()`）へフォールバックし警告ログを出す**。

1. **プロジェクト単位の整合照合と残留行の掃除**：
   - 現行 `config.projects` の各プロジェクトについて、`(project.server, project.name)` で保存行を引く。
   - 以下のすべてを満たす行のみ `StateStore::restore_project_snapshot` で復元する（`snapshot`, `last_read_at`, `saved_at`, `terminations` を一括設定）：
     - `schema_version == 1`
     - `write_server_id == project.write_server`
     - `file_host == config.host_for_project(project).generation_key()`（Local / Remote / Unknown の所属世代が一致すること、#281 整合）
     - `saved_at`・`last_read_at` が妥当な RFC3339 時刻であり、`snapshot_json` が `PersistedProjectSnapshotV1` としてデコード・ドメイン検証（`GoalId`, `TaskName`, `RunSlug` 等）を通過すること。
   - `authority_scope` が現行の `ActivityAuthority::scope_for(&config)` と異なる場合（例：別プロジェクトの追加・削除で全体 `scope` が変化した場合）でも、上記プロジェクト単位キーが一致するプロジェクトは復元対象としつつ、`tracing::info!` で `scope` 変化を記録する。
   - 現行 `config.projects` に存在しない行、および `write_server_id`・`file_host` が不一致の行は復元せず警告ログを出したうえで、起動時に `project_snapshots` から削除し、ゴミ行の残留を防ぐ。
2. **破損・未知版・I/O エラー時のフォールバック**：
   - 破損行ごとに `tracing::warn!`（`server_id`, `project`, 理由分類のみ。生 JSON は出力しない）を記録し、そのプロジェクトは `ProjectSlot::unread()` のまま開始する。
   - テーブル読取自体が失敗した場合も `tracing::warn!` を記録し、全プロジェクトを空状態で起動継続する。
3. **`Poller.previous` との分離（出来事の重複・誤発火防止）**：
   - 復元したスナップショットは `StateStore` のスロット（表示・投影用）のみに載せ、**`Poller.previous` は起動時空のまま**にする。
   - これにより、`events.rs` の現行契約（起動直後の初回読み取りは基準化のみとし、停止期間中の古い変化を現在時刻の出来事として大量誤発火させない）と、`poller_cycle.rs` の初回 `ReadScope::Full` 強制（`prev.is_none()`）をそのまま維持できる。
   - なお、`terminal_reads` のうち `questions`・`notification_counts` は保存して戻し、`notifications`・`tasks_key`・`goals_key` は保存せず空で戻す（#576。`docs/design/issue-576.md` §4.3・§4.5）。そのため、`poller_cycle.rs:167` の `read_baseline` が古い `tasks_key`/`goals_key` を誤用することはない。

### 4.3 `ProjectSlot` → `ProjectView` → proto / `StoreSignature` の伝播と状態遷移

`restored_saved_at` は以下の全段を通して一貫して伝播する。

1. **`backend/src/store.rs`（`ProjectSlot`）**：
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
   - `ProjectSlot::unread()` は `restored_saved_at: None`。
   - `StateStore::restore_project_snapshot(project, snapshot, last_read_at, saved_at, terminations)` は `snapshot = Some(snapshot)`, `last_read_at = Some(last_read_at)`, `restored_saved_at = Some(saved_at)`, `connection_state = None`, `consecutive_failures = 0`, `unresponsive_since = None` を設定し、`inner.terminations` に復元した `terminations` を入れる。
   - `StateStore::record_success` は `slot.restored_saved_at = None` に戻す。
   - `StateStore::reset_project` は `ProjectSlot::unread()` へ戻すため `restored_saved_at = None` になり、あわせて `inner.terminations.remove(project)` も行う。
2. **`backend/src/model.rs`（`ProjectView` L544–564）および `backend/src/store.rs`（`project_views` L430–458）**：
   - `ProjectView` に `pub restored_saved_at: Option<DateTime<Utc>>` を追加する。
   - `StateStore::project_views()`（L430–458）で `restored_saved_at: slot.restored_saved_at` を写す。
3. **`backend/src/grpc/assembly.rs`（`assemble_projects` L60–81）および `backend/src/grpc/run_detail.rs`（L162–163）**：
   - `assemble_projects` は `ProjectView.restored_saved_at` を読み、`restored_from_cache: Some(view.restored_saved_at.is_some())` および `persisted_at: optional_timestamp(view.restored_saved_at)` を proto `Project` へ設定する。
   - `run_detail.rs` は `target.view.restored_saved_at.is_some()` を `GetRunDetailResponse.restored_from_cache` へ設定する。
4. **`backend/src/poller_signature.rs`（`ProjectSignature` L39–55・`StoreSignature::capture` L66–106）**：
   - `ProjectSignature` に `restored_from_cache: bool` を追加し、`StoreSignature::capture` で `view.restored_saved_at.is_some()` を設定する（L84–86 の `view.snapshot` 再構成と並列）。
   - これにより、再起動直後の初回読み取り結果が前回スナップショットと内容完全同一であっても、`restored_from_cache: true -> false` の遷移が `StoreSignature` の差分として検出され、`WatchState` 購読者へ即座に配信・古い状態表示が解除される。

### 4.4 保存・削除の責務分離と配線

**責務分離の原則**：`StateStore` はインメモリ状態のみを管理し、`ActivityStore`（SQLite）への参照を持たない。`StateStore::set_projects` や `StateStore::reset_project` は DB へアクセスしない。永続化の保存・削除はすべて `ActivityStore` を保持する `Poller`（および起動時の `main.rs`）が `snapshot_store` モジュール経由で行う。

- **保存（UPSERT）の呼び出し箇所**：
  1. `poller_cycle.rs`（L376–418）：`self.record_events(&events)` 成功・`self.store.record_success(...)`・確認済み PR 状態記録（`record_pull_request`）が完了した直後に、`snapshot_store::save_project_snapshot(&self.activity, ...)` で当該プロジェクトを原子的に UPSERT する。
  2. `poller_gh.rs`（`auto_terminate_closed_goals` で `FinishRequest::Requested` を記録した直後）：終了依頼済みになったゴールが直後の再起動でマージ待ちへ復活しないよう、当該プロジェクトの `project_snapshots` 行を最新 `terminations` 付きで再 UPSERT する。
  3. **非破壊契約**：読み取り失敗（`apply_failure`）・書き込み割り込み破棄（`read_result_is_stale`）・出来事記録失敗時は UPSERT を呼ばず、前回の正常スナップショットを破壊しない。UPSERT の I/O 失敗時は `tracing::warn!` を出してメモリ更新と配信を継続する。
- **削除（DELETE）の呼び出し箇所**：
  - `snapshot_store::delete_project_snapshot(&self.activity, server_id, project_name)` および `snapshot_store::delete_project_snapshots_by_name(&self.activity, project_name)` を用意し、以下から呼ぶ（I/O エラー時は `tracing::warn!` のみで処理継続）：
    1. `poller_cycle.rs:84-88`（設定再読み込みで削除または `server_id` が変更されたプロジェクト検出ループ）：`delete_project_snapshot(&self.activity, &previous.server_id, &previous.name)` を呼ぶ。
    2. `poller.rs:685-699`（`reset_project_baseline`：所属 `hosts` 切替、`sync_reads` の接続先・`cwd` 変更、`discard_rebuilt_stdio_baselines` で呼ばれる）：`delete_project_snapshots_by_name(&self.activity, project)` を呼んで旧世代の保存行を即時削除する。
    3. 起動時復元（`snapshot_store::restore_into_state_store`）：設定に無い・所属不一致の残留行を掃除する。

- **復元直後の接続状態**：
  - `connection_state = None`（`slot.is_connected() == false`）を維持するため、オフライン／未確認状態で誤って「接続中」表示になったり、判断待ち書き込みボタン（#307）が有効化されたりしない。
  - 初回読み取り失敗継続時（`record_failure`）：`connection_state` は `Delayed` → `Unresponsive` へ遷移するが、`snapshot`・`last_read_at`・`restored_saved_at` はすべて保持され、SQLite も更新しない。

```mermaid
stateDiagram-v2
  [*] --> Unread: 初回起動 / 破損フォールバック / 設定不一致
  [*] --> RestoredStale: 起動時復元成功 (restored_saved_at = Some, conn = None, terminations 復元)

  Unread --> Unread: 読み取り失敗 (SQLite 未更新)
  Unread --> Live: 読み取り成功 (SQLite UPSERT)

  RestoredStale --> RestoredStale: 読み取り失敗 (conn: Delayed/Unresponsive, 前回状態保持, SQLite 未更新)
  RestoredStale --> Live: 読み取り成功 (restored_saved_at = None, StoreSignature 変化配信, SQLite UPSERT)
  RestoredStale --> Unread: 設定変更リセット (Poller が SQLite 行削除)

  Live --> Live: 読み取り成功 / 終了依頼確定 (SQLite UPSERT)
  Live --> Live: 読み取り失敗 (conn: Delayed/Unresponsive, メモリ/SQLite 非破壊)
  Live --> Unread: 設定変更リセット (Poller が SQLite 行削除)
  Live --> [*]: backend 停止 (最新正常スナップショットが SQLite に残存)
```

---

## 5. proto 後方互換とフロントエンド表示設計

### 5.1 `proto/taktdash.proto` の拡張

`message Project` に 2 つの `optional` フィールド、`GetRunDetailResponse` に 1 つの `optional` フィールドを追加する（`make proto-gen` で `frontend/web/src/proto/taktdash.ts` を同期）。

```protobuf
message Project {
  // ... 既存 field 1..10 ...
  // 再起動直後に永続化スナップショットを復元表示しており、まだ最新読み取りが成功していないとき true。
  optional bool restored_from_cache = 11;
  // 復元表示中の永続化スナップショットが SQLite へ保存された時刻（監査・デバッグ用。UI 鮮度表示は last_read_at を使用）。
  optional google.protobuf.Timestamp persisted_at = 12;
}

message GetRunDetailResponse {
  // ... 既存 field 1..34 ...
  // この run の所属プロジェクトが永続化スナップショットの復元表示中であるとき true。
  optional bool restored_from_cache = 35;
}
```

- `DashboardState` 自体には冗長フィールドを増やさず、`Project.restored_from_cache` を単一真実源としてフロントエンドの純粋関数で集約する。
- **`GetRunUpdatesResponse` の扱い（スコープ明示）**：`GetRunUpdates` はライブの run ログファイル（または遠隔 `takt-mcp`）を直接読む RPC であり、`StateStore` の復元スナップショットを返すものではない。ダウンタイム中に終了した run を復元直後に開いた場合、メタデータが前回保存状態由来であることは `GetRunDetailResponse.restored_from_cache = true`（および既存の `server_connected` / `server_last_read_at`）により run 詳細ヘッダーで明示する。`GetRunUpdatesResponse` への鮮度フィールド追加は本 issue のスコープ外とし、ログ追記側は既存の `logs_removed` / `tail_unconfirmed` 契約で扱う。

| backend | 旧 Web / BFF | 新 Web / BFF |
| --- | --- | --- |
| 旧 backend（field 11, 12 なし） | 従来表示 | `restoredFromCache = false`, `persistedAt = undefined` として復元（既存表示と完全一致） |
| 新 backend（復元中：`restored_from_cache = true`） | 未知フィールドを無視し前回状態を表示 | 「前回の保存状態を表示中」バナーと最終読み取り時刻（`lastReadAt`）を表示 |
| 新 backend（最新取得済み：`restored_from_cache = false`） | 従来表示 | バナー非表示・通常表示 |

### 5.2 UI 表示・時刻表現の統一と `overview-layout.spec.ts` 非破壊契約

**二重タイムスタンプ（`last_read_at` vs `saved_at`）の UI 表示ルールを以下に確定する**：
- UI 上でユーザーに提示する「いつ時点の状態か」の時刻は、既存の `Sidebar`（「最終読み取り時刻」）および `OverviewContent`（`lastReadText`）と一貫して **データの鮮度を表す `last_read_at`（`Project.lastReadAt` の最古値）** に統一する。
- `persisted_at`（`saved_at`）は SQLite 永続化時刻の監査・デバッグ用メタデータとして proto / SQLite に保持するが、概要バナーやサイドバーに `last_read_at` と並べて 2 種類の時刻を表示して利用者を混乱させることはしない。

`e2e/tests/overview-layout.spec.ts` で固定されている以下のレイアウト契約を一切壊さない。
- `.tiles > .tile` は厳密に **3 枚**・幅 220.5px 以下（新規タイルは追加しない）。
- `#h-servers` と `#server-<id>` は 1280/1920/2560px で **同じ 1 行** に収まる（サーバー行へ折り返す長文を足さない）。
- `main.overview` の横はみ出し 0px（375〜2560px の全幅）。

配置と表示仕様：
1. **概要ページ（`header.page-head` 内の既存 `.stale-note` 領域）**：
   - 1 件以上のプロジェクトが `restoredFromCache === true` のとき、新規コンポーネント `<RestoredStateNotice>` を描画する（`role="status"`）。
   - 全プロジェクト復元中の文言例：`前回の保存状態を表示しています（最終読み取り: 11:30 / 2026-12-02 11:30）。最新の読み取りが完了すると自動で切り替わります。`
   - 一部プロジェクトのみ復元中の文言例：`一部のプロジェクト（<名前一覧>）は前回の保存状態を表示しています（最古の最終読み取り: 11:30）。最新の読み取りが完了すると自動で切り替わります。`
   - 全プロジェクトで最新読み取りが成功し `restoredFromCache === false` になった瞬間に即座に消える。
2. **サイドバーフッター（`sidebar.tsx` の `side-foot`）**：
   - 復元中プロジェクトがあるとき、`前回の保存状態を表示中（最終読み取り HH:MM）` の注記を 1 行添え、`/projects`・`/goals`・`/decisions` など全ページで古い状態であることが視認できるようにする。
3. **run 詳細（`run-detail-content.tsx`）**：
   - `detail.restoredFromCache === true` のとき、`page-head` 内に「前回の保存状態をもとに表示しています（最終読み取り: HH:MM）。」の注記を添える。
4. **オフライン書き込み制御（#307 との整合）**：
   - 復元直後は `connected = false`（`connectionState = UNSPECIFIED`）のため、判断待ち画面の書き込みボタンは既存のオフライン制御により自動的に保護される。

---

## 6. 形式検証（Quint モデル）の要否

**結論：Quint モデルを追加する（推奨）。**

- 理由：再起動をまたぐ永続化・復元・連続失敗・書き込み割り込み破棄（`read_result_is_stale`）・出来事記録失敗・終了依頼確定（`FinishRequest::Requested`）・設定変更リセットの相互作用は、状態組み合わせが多く単体テストだけでは境界漏れが起きやすい。本リポジトリは `specs/quint/ci-specs.json` で 16 本の Quint 仕様を CI 検証する運用が確立している。
- 対象：`specs/quint/state-persistence/statePersistence.qnt` + `statePersistence_test.qnt`（150〜250 行規模）を実装フェーズで追加し、`ci-specs.json` へ登録する。
- 検証する安全不変条件（`safety`）：
  1. **非破壊性**：読み取り失敗・書き込み割り込み破棄・出来事記録失敗では永続スナップショットが劣化・消失しない。
  2. **復元鮮度の正確性**：復元直後は初回読み取り成功まで必ず `restoredFromCache == true` かつ `connected == false`。
  3. **即時解除**：読み取り成功採用後は即座に `restoredFromCache == false` となり、永続スナップショットが最新へ更新される。
  4. **判断待ち整合・二重依頼防止**：復元直後の判断待ち集合は停止直前の状態（`ConfirmedPullRequest` および `FinishRequest::Requested` による抑制を含む）と一致し、終了依頼済みゴールがゴースト復活・二重終了依頼されない。
  5. **所属分離**：`server_id` / `file_host` 変更時は旧スナップショットを引き継がず `Unread` に戻り、永続行も削除される。
  6. **破損耐性**：破損状態からの再起動は常に `Unread` へフォールバックし、次の読み取り成功で正常化する。

---

## 7. `aislop` 400 行上限への分割方針と LAN / Tailscale / VPN 互換

### 7.1 `aislop` 400 行上限への分割方針

`scripts/aislop-accepted.json` で確認したとおり、`aislop` の `complexity/file-too-large` は 400 行上限（441 行超で検出）であり、Frontend の TypeScript/JavaScript ファイルが厳格な検査対象である。一方、Backend の `store.rs`（680 行）・`activity.rs`（577 行）・`poller_cycle.rs`（552 行）は既に 400 行を超過している。

本設計では **新規・変更する Frontend モジュールは 400 行以下を厳守**し、**Backend でも新規ロジックは 400 行以下の専用モジュールへ分離**して、既存超過ファイルへの変更は薄い呼び出し口のみに留める（既存超過ファイルの分割自体は本 issue のスコープ外）。

| 既存ファイル（現在行数） | 変更方針 | 新規分離モジュール（目標行数） |
| --- | --- | --- |
| `backend/src/activity.rs`（577 行・既存超過） | `0600`・WAL 設定と `migrate` / `writer` 経由の薄い呼び出し口（+20 行程度） | `backend/src/snapshot_store.rs`（DTO・SQLite 保存/復元/削除・破損フォールバック、~320 行）＋ `snapshot_store_tests.rs` |
| `backend/src/store.rs`（680 行・既存超過） | `restored_saved_at` フィールド・`project_views` 伝播・`restore_project_snapshot` 追加（+30 行程度） | 同上 |
| `backend/src/poller.rs`・`poller_cycle.rs`・`poller_gh.rs`（既存超過） | 成功確定時・終了依頼確定時の保存呼び出し、削除検出・`reset_project_baseline` での削除呼び出し（各 +5〜10 行程度） | 同上 |
| `frontend/web/src/components/overview-content.tsx`（398 行） | `<RestoredStateNotice>` 1 行呼び出しのみ（既存小ブロック整理で **400 行以下厳守**） | `frontend/web/src/components/restored-state-notice.tsx`（~80 行） |
| `frontend/web/src/state/dashboard.ts`（397 行） | 集計関数の呼び出し 2 行のみ（**400 行以下厳守**） | `frontend/web/src/state/restored-cache.ts`（復元状態集約・最古 `lastReadAt` 算出・文言生成の純粋関数、~100 行） |
| `frontend/web/src/state/restore-state.ts`（400 行） | `toProject` の 2 行追加に伴い小ヘルパ 1 つを `restored-cache.ts` へ委譲し **400 行以下厳守** | 同上 |

### 7.2 LAN / Tailscale / VPN 互換

- 永続化ファイル（SQLite）は backend のローカルディスク（`--sqlite`）に閉じ、ホスト名・IP・Tailscale MagicDNS・ポート・プロキシ URL・認証ヘッダーは一切保存しない。
- クライアント（ブラウザ / BFF）は従来どおり gRPC / SSE 経由で `DashboardState` を受け取るため、LAN / Tailscale / VPN 経由のアクセスやネットワーク切替に対して完全に透過・互換である。
- VPN / Tailscale 越しに接続する遠隔 `takt-mcp`（`ServerHost::Remote`）が一時的に到達不能な状態で backend を再起動しても、前回の正常状態と最終読み取り時刻を即座に表示し、疎通回復後に自動更新される。

---

## 8. テスト計画と受け入れ検証

### 8.1 Backend 単体・統合テスト

1. **`snapshot_store` 単体テスト**：
   - `ProjectSnapshot` + `GoalTermination`（`ConfirmedPullRequest`・`FinishRequest::Requested`）の保存 → 復元 round-trip 一致（`terminal_reads`・`proposals` が空、`FinishRequest::Failed` が `NotRequested` として復元されることも検証）。
   - 保存 JSON に秘密・パス文字列（`authorization` / `cwd` / `env`）が含まれないこと。
   - 破損 JSON・未知 `schema_version`（例：`99`）・不正タイムスタンプ・不正ドメイン値でパニックせず `None`（フォールバック）を返すこと。
   - Unix 環境で SQLite 本体ファイルおよび WAL 補助ファイル（`-wal` / `-shm`）の権限が `0600` になること（既存 `0644` DB からの移行ケースも含む）。
2. **`StateStore`・`ProjectView`・`StoreSignature` 単体テスト**：
   - `restore_project_snapshot` 直後は `ProjectView.restored_saved_at.is_some()`・`connection_state.is_none()`・`connected == false`、かつ `FinishRequest::Requested` のゴールが `pending_decisions` から除外されていること。
   - `record_failure` を繰り返しても `snapshot`・`last_read_at`・`restored_saved_at` が保持されること。
   - `record_success` で `restored_saved_at` が `None` に変わり、`StoreSignature` がスナップショット内容同一でも差分を検出すること。
3. **再起動模擬統合テスト（`backend/tests/`）**：
   - 起動 1 回目で `read_cycle_once` 成功 → SQLite に保存。
   - 起動 2 回目（新しい `ActivityStore::open` + `StateStore::new` + 復元）で、**初回 `read_cycle_once` を実行する前**に `GetOverview` / `WatchState` が前回のゴール・run・判断待ちと `restored_from_cache = true`・`last_read_at` を返すこと。
   - 起動 1 回目で `FinishRequest::Requested` になったゴールが、起動 2 回目の復元直後にマージ待ちへ復活せず、初回読み取りでも二重終了依頼されないこと。
   - 起動 2 回目で読み取り失敗が継続しても前回状態が維持されること。
   - 起動 2 回目で読み取り成功すると最新状態へ更新され、`restored_from_cache = false` へ切り替わること。
   - 稼働中の設定変更（プロジェクト削除・`server_id` 変更・`file_host` 変更）で `project_snapshots` の該当行が SQLite から削除され、再起動時に復元されないこと。
   - `project_snapshots` に破損 JSON を直接注入した状態での再起動が失敗せず空状態で起動し、次の読み取り成功で正常データに上書き回復すること。

### 8.2 Frontend 単体テスト

- `restore-state`：`restoredFromCache` / `persistedAt` の復元、およびフィールド欠落（旧 backend）時の安全なデフォルト復元。
- `restored-cache` / `overview-content` / `sidebar` / `run-detail-content`：
  - 全プロジェクト復元中・一部プロジェクト復元中でバナーと最終読み取り時刻（`lastReadAt`）が表示されること。
  - 通常状態（`restoredFromCache: false`）へ切り替わるとバナーが即座に消えること。
  - 復元中（`connected: false`）に判断待ちの書き込み操作が無効のままであること。

### 8.3 E2E・実測受け入れ検証（issue #181 完了条件）

- `e2e/tests/overview-layout.spec.ts` が全幅（375〜2560px）で通過すること。
- 実測手順：backend を起動し 1 サイクル成功させた後に停止し、`takt-mcp` を遅延／停止した状態で backend を再起動する。初回読み取り完了前に `GetOverview` およびブラウザ概要画面で前回の状態と「前回の保存状態を表示しています（最終読み取り時刻）」が表示され、`takt-mcp` 復旧後の初回読み取り成功で最新状態へ切り替わり古い状態表示が解除されることを実測ログで記録する。
