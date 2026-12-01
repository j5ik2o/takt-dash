# issue #281 の候補比較と設計案：直接読み廃止と MCP 移行の切り分け

対象の issue：[j5ik2o/takt-dash#281](https://github.com/j5ik2o/takt-dash/issues/281)
照合基点：`origin/main` `685b6d20`（PR #491「#80 A1」合流後）
一次資料：
- 隔離比較報告（2026-12-01 09:46）：`/Users/j5ik2o/orca/workspaces/takt-dash/weever/target/item-281-isolated/report.md`（dash 基点 `f5477910`、実 TAKT HTTP `0661608b`）
- 既存 #281 境界設計書：`/Users/j5ik2o/orca/workspaces/takt-dash/issue-281-read-boundary-design/docs/design/issue-281.md`（`07410605`）
- `j5ik2o/takt` 現行 MCP 実装：`e0f266905` 基準（`src/features/mcp/server.ts`, `operations.ts`, `goalResponse.ts`, `src/features/interactive/runSessionReader.ts`）
- 要件定義：`docs/requirements.md`（要件 2.1・2.4〜2.7・4章）

本設計書は候補比較と設計案の整理のみを扱い、本番コード・テスト・Quint は変更しない。

---

## 1. 背景と隔離比較（候補 B）不採用の原因

2026-12-01 の隔離比較で、現行の HTTP 比較鍵（A）と「比較鍵を外して既存 MCP を毎周期全読みする案」（B）を 6 リポジトリ・活動中ゴール 4 件・完了タスク 60 件ずつで比較した結果、候補 B は以下の理由で不採用となった。

| 指標（1秒要求 1 本） | 現行 A（ローカル比較鍵あり） | 候補 B（鍵なし全読み） | 差分・影響 |
| --- | ---: | ---: | --- |
| MCP 呼出件数 / 秒 | 37.60 | 55.97 | 約 1.49 倍（`takt_list_tasks` 80→560、`takt_list_goals` 0→240） |
| 周期所要 p50 / p95 ms | 46.0 / 64.0 | 116.0 / 150.0 | p50 約 2.5 倍・p95 約 2.3 倍 |
| TAKT 親 CPU % | 6.34 | 13.35 | 約 2.1 倍（1 論理コア = 100%） |
| backend CPU % | 1.78 | 2.68 | 約 1.5 倍 |
| 既存マージ待ちゴール変更 → PR `CLOSED` 再確認 | 1.0 秒（次周期） | 28.1 秒（30 秒間隔待ち） | 変更直後の判断待ち表示が残存 |

### 1.0 秒 → 28.1 秒悪化の直接原因（コード照合）

1. **`poller_gh.rs` の再確認トリガがローカル `goals_key` に依存している**：
   `backend/src/poller_gh.rs:58-74` の `refresh_pull_request_states` は、`newly_waiting || key_changed || due`（`config_interval` = 30 秒）で `gh pr view` の実行を間引いている。このうち `key_changed` は `prev.terminal_reads.goals_key` と `snapshot.terminal_reads.goals_key` の stat 鍵比較のみを見るため、鍵採取を止めた候補 B では常に `false` になり、30 秒周期の `due` まで再確認が遅延した。
2. **現行 `takt_list_goals` 応答には「ゴール全体の変更検知印」が無い**：
   `j5ik2o/takt` の `goalSummary`（`src/features/mcp/goalResponse.ts:43-69`）は `objective` を 256 バイトに切詰め、`acceptanceCriteria` / `constraints` / `outOfScope` / `specifications` の本文を省略し、`questions`・`workLog` も先頭/末尾 3 件のみ返す。`revision` / `etag` / `updatedAt` / 内容ダイジェストに相当するフィールドが存在しないため、`takt-dash` 側で `takt_list_goals` の応答同士を比べても `goal.json` の全変更を漏れなく検知できない。
3. **現行 `takt_list_tasks` / `takt_list_goals` は毎周期全読みに重い**：
   - `listTaktTasks`（`src/features/mcp/operations.ts:204-220`）はページ内全タスクに対して `getTaskGoalIntegrations`（Git 実行）と `readRunMetaBySlug`（`meta.json` 読込）を行う。
   - `listTaktGoals`（同 `:82-127`）はページ内で `pullRequest` を持つ全ゴールに対して `readGoalPullRequestStatus`（GitHub / `gh` 照会）を実行する。

---

## 2. `origin/main`（`685b6d20`）における直接読み残存箇所の分類

PR #491（#80 A1）合流後の `backend/src/` にある直接ファイル読み・プロジェクト `cwd` 依存を、要件 2.4（2026-11-18 オーナー決定・案 Y の 8 種）と用途に照らして 4 区分に整理する。

| 分類 | 対象ファイル・操作 | `backend/src/` の箇所（`685b6d20`） | 要件 2.4（8種）との位置づけ | 既存 `takt-mcp` 相当 |
| --- | --- | --- | --- | --- |
| **分類1：run 系 8 種の直接読み** | `.takt/tasks.yaml`（run 解決のみ）、`meta.json`、本体ログ `logs/*.jsonl`、`reports/*.md`、プロジェクト側 `interventions.jsonl`、`logs/phase1-execution/*.jsonl`（活動集計のみ） | `run_log/mod.rs`（`resolve`:484 / `:810`, `read_meta`:508, `read_body_log`:541, `latest_log_update`:767, `list_reports`:794）、`run_log/content.rs`（`:53`, `:141`, `:164`）、`run_log/session.rs`（`read_session_activity`:242）。呼び手：`run_progress/`, `grpc/run_detail.rs`, `grpc/run_updates/mod.rs`, `grpc/run_content.rs`, `poller_cycle.rs`, `mcp/tools/mod.rs` | **許可範囲内**（ただし `latest_log_update` と `phase1` が非 JSONL 通常ファイルも拾う点は 8 種規則に合わせて絞る必要あり。`RunFileSource` へ閉じ込め、Remote/Unknown はローカル I/O 0 回とする） | `takt_get_run`（要約・`view: task/log/report/instructions`）がフォールバックとして稼働済み。ただし `phase1` 活動集計とバイトオフセット追記は未提供 |
| **分類2：A1（PR #491）で増えた境界上の付随ログ読み** | `logs/phase1-execution/*.jsonl`（v1 記録行の供給）、`prompts`、`usage-events.phase`（`otel` は除外済み） | `run_log/session.rs`（`read_session_records`:343-481）、`run_progress/progress.rs` | **`prompts` / `usage-events.phase` は 8 種の外**。`phase1` は 8 種では活動集計に限定されており、v1 記録行の供給は用途外（隔離比較では活動専用化で初回公開窓 7→4 行、活動件数・直近名は不変） | なし（Remote v1 は `takt_get_run` ページから記録窓を構成） |
| **分類3：#40 高速化用の比較鍵（用途外・対象外）** | `.takt/tasks.yaml`（stat 5 成分・本文読み・`local_task_names` 比較・周期末 `symlink_metadata`）、`.takt/goals/` 列挙および `goal.json`（stat・unsettled 時本文読み） | `mcp/tools/read_keys.rs`（`:50-166`, `:171`）、`mcp/tools/scoped.rs`（`read_tasks_recording`:161, `tasks_phase`:180, `read_snapshot_scoped_body`:306-322 / `:568-602`）、`poller_gh.rs`（`goals_key` 比較:58-66） | **8 種の外／用途外**（`goal.json` は対象外、`tasks.yaml` の比較・省略用途は run 解決外）。**今回の候補比較の主対象** | **不足**（Git・`gh`・`meta.json` 読込を伴わない軽量変更検知・比較鍵ツールが無い） |
| **分類4：run 以外の設定・外部プロセス・会話** | `.takt/config.yaml`（`concurrency`）、`gh pr view` の `project.cwd` 起動、stdio 子プロセスの `project.cwd` 起動、manager 会話（`~/.takt/conversations/manager-*.json`, `opencode.db`） | `config.rs`（`read_project_concurrency`:311-317）、`pull_request.rs`（`:37-59`）、`grpc/lanes.rs` / `mcp/client.rs`、`conversation.rs`（`:180-210`） | `config.yaml` は 8 種外（#281 で接続先は「不明」）。`gh`・stdio の `cwd` 依存は Remote/Unknown でローカル接触を生む。会話は要件 4 章の別系統で `RunFileSource` 外（`config.rs:299`・`main.rs:70` の自前設定/SQLite も境界外） | `concurrency` を返す MCP ツール無し。PR 状態は `takt_list_goals` / `takt_get_goal` の `pullRequest.state` があるが自動終了根拠としては未承認 |

---

## 3. `takt-mcp` 現状能力と不足ギャップの整理

`j5ik2o/takt`（`e0f266905`）が提供する読み取り系ツールと、直接読み廃止に向けた不足は以下のとおり。

| 用途 | 既存 `takt-mcp` ツール | 取得できるもの | 不足しているもの（直接読みをやめる障壁） |
| --- | --- | --- | --- |
| タスク一覧・変更検知 | `takt_list_tasks` | ページ単位のタスク要約・`goalIntegration`（Git）・`currentStep`（`meta.json`） | `tasks.yaml` の軽量な世代印・ダイジェスト。Git / `meta.json` 負荷なしで「前回と同じ」を判定できない |
| ゴール一覧・変更検知 | `takt_list_goals`、`takt_get_goal` | 256B 切詰め要約・件数メタ・確認できた場合の `pullRequest.state`（GitHub 照会） | 各 `goal.json` 単位の変更検知印（digest / revision / mtime）。本文や省略項目の変更を軽量に検知できず、`poller_gh.rs` の 1 秒級 PR 再確認トリガを代替できない |
| 問い合わせ・登録案 | `takt_list_goal_questions`、`takt_list_standalone_inquiries`、`takt_list_goal_proposals` | 質問一覧・独立問い合わせ・保留中登録案（登録案のみ `revision` 付き） | 現行でも直接読みしておらず、そのまま利用可能 |
| run 詳細・ログ・成果物 | `takt_get_run` | `meta`・`stepLogs`・`reports` 一覧・`liveIntervention`・`view: task/log/report/instructions` | `phase1-execution` の活動件数/直近道具名、本体ログのバイトオフセット追記（8 種を残す方針なら当面不要） |
| プロジェクト設定上限 | なし | — | `.takt/config.yaml` の `concurrency` 取得手段が無い |
| PR 状態確認（表示補正・自動終了） | `takt_list_goals` / `takt_get_goal` の `pullRequest.state` | `open` / `merged` / `closed`（確認不能時は省略） | 現行契約は「その周期に backend が同じ PR 番号を `gh` で確認した状態のみを終了根拠とする」。`takt-mcp` 側の `pullRequest.state` はキャッシュ有無や確認時点の契約が未合意 |

---

## 4. 候補案の比較（3 案）

現行の読取許可（要件 2.4 の 8 種）、PR 確認根拠（「同周期に同一 PR 番号を `gh` で確認」）、1 秒級の確認鮮度（28.1 秒劣化の回避）、および #40/#130 の負荷条件を基準に 3 案を比較する。

### 候補 1：`takt-dash` 単独案（境界確立 + MCP 応答差分による PR 早期化代替、または Local 鍵の暫定維持）

`j5ik2o/takt` を変更せず `takt-dash` だけで完結させる案。Local の比較鍵の扱いで 2 つの下位案に分かれる。
- **1a（全読み + MCP 応答差分比較）**：比較鍵を完全廃止し、`poller_gh.rs` で `takt_list_goals` の要約およびメタ件数（`omissions` バイト数・`workLogCount`・`notificationCount`・`questionCount` 等）のハッシュ変化を `key_changed` の代わりにする。
- **1b（境界確立のみ先行 + Local 比較鍵は暫定例外で維持）**：`ServerHost` と `RunFileSource` を導入して Remote/Unknown のローカル I/O を 0 回にし、Local のみ現行の `read_keys.rs` を暫定維持する。

### 候補 2（推奨）：協調型 2 段階移行案（`takt-dash` 境界確立 + `j5ik2o/takt` へ軽量変更検知 MCP ツール追加）

`takt-dash` で完結できる境界確立をフェーズ 1 として切り分け、比較鍵の完全廃止をフェーズ 2 として `j5ik2o/takt` に **1 つの軽量変更検知ツール（例：`takt_get_project_digest`）** を追加して置き換える案。
- フェーズ 1（`takt-dash` 単独）：`ServerHost`（Local / Remote / Unknown）、`RunFileSource` 閉じ込め、Remote/Unknown のローカル I/O 0 回、設定世代管理、`config.yaml` の「既知 / 不明」対応、静的検査を導入。
- フェーズ 2（`j5ik2o/takt` 1 ツール追加 + `takt-dash` 切替）：`takt-mcp` が Git・`gh`・`meta.json` 全読込を一切行わずに `tasksDigest` と `goals: { [goalId]: goalDigest }`（および任意で `concurrency`）を 1 呼出で返す。`takt-dash` は速い段の冒頭でローカル `stat`/`read_dir` の代わりにこの 1 ツールを呼び、一致時は `takt_list_tasks` / `takt_list_goals` を省略、個別 `goalDigest` 変化時は全部読み昇格と `poller_gh.rs` の 1 秒級 `gh` 再確認を同時に発火する。

### 候補 3：全面 MCP 委譲案（比較鍵 + PR 確認 + run 8 種ログまで `takt-mcp` へ統合）

候補 2 の軽量ダイジェストに加え、`poller_gh.rs` の `gh` 確認を `takt-mcp` の `pullRequest.state` へ委譲し、さらに `takt_get_run` に `phase1` 活動集計とバイトオフセット追記を追加して要件 2.4 の 8 種直接読み自体も全面廃止する案。

### 比較表

| 評価軸 | 候補 1a（単独・全読み＋応答差分） | 候補 1b（単独・Local 鍵暫定維持） | **候補 2（推奨：2 段階＋軽量ダイジェスト MCP）** | 候補 3（全面 MCP 委譲） |
| --- | --- | --- | --- | --- |
| 要件 2.4（8 種）の厳守 | **満たす**（用途外読み 0） | **満たさない**（Local に `goal.json`・`tasks.yaml` 比較が残る） | **フェーズ 2 完了で完全に満たす**（Local / Remote とも用途外読み 0） | 8 種自体を廃止（2026-11-18 案 Y の再改訂が必要） |
| 1 秒要求時の負荷・CPU（#40/#130） | **悪化**（TAKT 親 CPU 6.34→13.35%、MCP 37.6→56.0/s、周期 p50 46→116ms） | 現行 A と同等 | **現行 A に近い低負荷を維持**（軽量 1 RPC/リポ = +6 件/s、Git/`gh`/`meta` 負荷 0、不変時は `list_tasks`/`list_goals` 省略） | 要全面再計測（run 1 秒ポーリングの MCP 負荷増大リスク大） |
| PR 再確認の鮮度（1.0 秒級） | **不完全**（256B 超の同長変更など省略領域の変化を検知漏れ） | 維持（Local のみ。Remote は 30 秒） | **Local / Remote 双方で 1.0 秒級を完全維持**（`goal.json` 1 バイト変化で `goalDigest` 変化） | `takt` 側の PR キャッシュ設計に依存 |
| PR 自動終了根拠の契約維持 | 維持 | 維持 | **維持**（同周期の同一 PR 番号 `gh` 確認を変更しない） | **変更が必要**（`takt-mcp` の `pullRequest.state` を終了根拠化） |
| `j5ik2o/takt` 側の変更範囲 | なし | なし | **最小**（軽量読取ツール 1 本の新設のみ。既存ツール非破壊） | **大**（PR 状態契約 + `takt_get_run` 追記/phase1 拡張 + 複数ツール） |
| `config.yaml` 上限の扱い | Remote/Unknown は「不明」 | Remote/Unknown は「不明」 | フェーズ 1 は「不明」、フェーズ 2 で MCP 同梱すれば Remote も既知化可能 | MCP 取得へ統一 |
| Remote プロジェクトの速い段対応 | 不可（常に全読み） | 不可（常に全読み） | **可能**（同じ 1 ツールで Local と同一経路に統一） | 可能 |
| 着手までのリードタイム | 即時（ただし性能・鮮度で不合格） | 即時（ただし最終解ではない） | **フェーズ 1 は即時着手可**、フェーズ 2 は `takt` 1 PR 完了後に切替 | 長期（要件再裁定と両リポジトリ大型改修が前提） |

---

## 5. 推奨案（候補 2）の詳細設計

### 5.1 責務と段階の切り分け

1. **フェーズ 1（`takt-dash` 側のみで完結する範囲）**
   - 既存境界設計書（`issue-281.md`）の第 1〜3 段階を `origin/main`（`685b6d20`）へ適用する。
     - 読み取り server ID ごとの所属宣言（`fileHost` → `ServerHost::{Local, Remote(RemoteHost), Unknown}`）と設定世代管理。
     - `backend/src/run_files/`（`local.rs` に `std::fs` を閉じ込め、`DirectReadTarget` 7 種 + `tasks.yaml` 解決メソッド）と `make done` の静的照合。
     - Remote / Unknown では設定ロード・定期取得・画面要求のすべてでプロジェクト側ローカル I/O を 0 回とし、MCP 相当がある要求は `ReadSource` へ、直接読み必須の境界呼出は `RunFileError::Unsupported`（gRPC `UNIMPLEMENTED` + 固定理由）へ流す。
     - `latest_log_update` と `phase1` 活動集計の対象を通常の `.jsonl` に限定する。
     - `config.rs::read_project_concurrency` の「既知の正数 / 不明」対応（proto 互換案：既存フィールド 8 維持 + 不明フラグ追加、Web/BFF 先行移行）。
     - A1（`run_log/session.rs::read_session_records`）から `prompts` と `usage-events.phase` を除外（`phase1` 記録行の扱いは 6 章の判断事項 3 に従う）。
   - この時点で Remote / Unknown の比較鍵は完全にオフになる。Local の比較鍵は、フェーズ 2 の切替完了までの扱い（暫定維持か、フェーズ 2 同時投入か）を 6 章の判断事項 1 で確定する。

2. **フェーズ 2（`j5ik2o/takt` 軽量ツール追加 → `takt-dash` の比較鍵完全廃止）**
   - **`j5ik2o/takt` 側で新設する MCP ツール**：`takt_get_project_digest`（`read-only`・`manager`・`all` すべての tool-set に登録）
     - **入力**：`{ cwd: string }`（既存の `assertCwdAllowedByMcpRoot` を通す）
     - **処理制約（性能保証）**：Git コマンド、`gh` / GitHub 照会、`meta.json` 読込、ワークツリー走査を**一切行わない**。対象は `.takt/tasks.yaml`、`.takt/goals/*/goal.json`、（同梱承認時は `.takt/config.yaml`）のファイル読込とハッシュ計算のみ。
     - **応答スキーマ（案）**：
       ```json
       {
         "tasks": {
           "exists": true,
           "digest": "sha256:..."
         },
         "goals": {
           "goal-id-1": "sha256:...",
           "goal-id-2": "sha256:..."
         },
         "goalErrors": ["broken-goal-id"],
         "concurrency": {
           "configured": 3,
           "effective": 3
         }
       }
       ```
       - `tasks.digest`：`.takt/tasks.yaml` 生バイト列の SHA-256（不在時は `exists: false, digest: null`）。
       - `goals`：`.takt/goals/` 配下の各ゴール ID をキー、該当 `goal.json` 生バイト列の SHA-256（または読込不可時は `goalErrors` へ分類）を値とするマップ。ファイルの中身が 1 バイトでも変われば必ず値が変わるため、現行 `read_keys.rs` の `settle`（mtime 粗粒度対策の待機・再読込）も不要になる。
       - `concurrency`（同梱する場合）：`.takt/config.yaml` から解決した上限。未設定時は `configured: null, effective: 1` とし、`takt-dash` 側の直接 `.takt/config.yaml` 読み自体を Local 含めて完全廃止できる。
       - 64 KiB 応答上限への配慮：ゴール数が極端に多い場合は `goals` マップではなく `goalsDigest`（全 `goalId + digest` をソート連結した集約ハッシュ）＋ `changedSince` 比較、またはページングを併用できるが、通常運用（数件〜数十件のゴール）では 1 ゴール約 80 バイト × 50 件 ≒ 4 KiB で 1 応答に十分収まる。
   - **`takt-dash` 側の変更**：
     - `backend/src/mcp/tools/read_keys.rs` と `scoped.rs` のローカル `std::fs`（`capture_tasks`, `capture_goals`, `symlink_metadata`）を削除する。
     - `TerminalReads` の `tasks_key` / `goals_key` を `tasks_digest: Option<String>` / `goals_digests: Option<BTreeMap<String, String>>` に置換する。
     - 速い段の冒頭で `takt_get_project_digest(cwd)` を 1 回だけ呼び、以下の判定を Local / Remote 共通で行う：
       1. `goals_digests` が前回と完全一致 → `takt_list_goals` と通知読みを省略（速い段を維持）。
       2. `goals_digests` に差分あり（追加・削除・個別 `goalId` の digest 変化） → 全部読みへ昇格し、かつ `poller_gh.rs` で差分のある `goalId` に対して `key_changed = true` を渡す → **次周期（1 秒級）で `gh pr view` 再確認**。
       3. `tasks_digest` が前回と一致 → `takt_list_tasks` を省略（`running` タスクの `current_step` 補完は従来どおり `get_running_runs` から反映）。
       4. `takt_get_project_digest` 自体が失敗・未実装エラーのときは、鍵なし全部読みへ安全にフォールバックし、前周期のダイジェストを破棄する（旧 `takt-mcp` との段階移行も無停止で可能）。
     - 全部読みの前後で `takt_get_project_digest` を採取し（または全部読みの開始時ダイジェストを保持し、次周期で一致しなければ全部読みする保守的運用とし）、途中書換による取りこぼしを防ぐ。

### 5.2 検証計画（フェーズ 2 完了時）

隔離比較報告（`weever/target/item-281-isolated/report.md`）と同じ治具・入力（6 リポジトリ、活動中ゴール 4 件、完了タスク 60 件ずつ、1 秒要求 0/1/3 本、5 反復）で **A（現行ローカル鍵）vs 候補 2（`takt_get_project_digest`）** を対照計測し、以下を合格条件とする：
1. プロジェクト側の `tasks.yaml` 比較読み・`goal.json` 読み・`config.yaml` 読みのローカル I/O が Local / Remote ともに **0 回**。
2. 既存マージ待ちゴール変更後の PR `CLOSED` 再確認が **次周期（1 秒級）** で完了し、確認不能時の終了依頼が 0 件、`CLOSED` 確認時のみ 1 件であること。
3. 1 秒要求 1 本時の `takt_list_tasks` / `takt_list_goals` 呼出が定常区間で 0 回（詳細呼出除く）に戻り、TAKT 親 CPU・周期所要 p50/p95 が現行 A 相当（候補 B の 13.35% / 116ms から大幅改善）で収まること。

---

## 6. 元帥への事前判断事項

本設計の実装着手前に、公開契約・読取許可・リポジトリ間連携に関わる以下の 4 点について元帥の判断が必要である。

1. **フェーズ 1（`takt-dash` 先行）期間中の Local 比較鍵の扱い**：
   - **選択肢 A（2 段階先行）**：フェーズ 1 で `RunFileSource` と Remote/Unknown の I/O 0 回化を先に完了させ、フェーズ 2（`takt_get_project_digest` 導入）まで Local の比較鍵のみ要件 2.4 の暫定経過措置として残す。
   - **選択肢 B（フェーズ 2 先行・一括切替）**：`j5ik2o/takt` に `takt_get_project_digest` を先に入れてから、`takt-dash` で境界確立と比較鍵廃止を一括実装する（要件 2.4 に暫定例外を作らない）。
2. **`j5ik2o/takt` への軽量 MCP ツール（`takt_get_project_digest`）追加の承認**：
   - バグ修正モード中の `j5ik2o/takt` に対して、この 1 ツール追加を許可するか。
   - 応答に `.takt/config.yaml` 由来の `concurrency` を同梱するか（同梱すれば `takt-dash` の `.takt/config.yaml` 直接読みを Local 含め完全廃止できる）。
3. **PR #491（#80 A1）の `phase1-execution` v1 記録供給と要件 2.4（8 種）の整合**：
   - `prompts` と `usage-events.phase` は 8 種外として遮断する前提で、`phase1-execution` からの v1 公開記録行の供給について：
     - **選択肢 A（8 種厳守）**：活動集計（件数・直近道具名）のみに縮退する（初回公開窓 7→4 行の表示差と既存 A1 試験期待値の更新を承認）。
     - **選択肢 B（用途追加）**：要件 2.4 の (5) セッションログの許可用途に「v1 公開記録の構築」を明示追加する。
4. **Remote / Unknown における `config.yaml`・stdio・`gh` の公開契約と互換差**：
   - **`concurrency` の proto 互換**：フェーズ 2 で MCP 同梱するなら既存 proto のまま既知値を返せるが、旧 `takt-mcp` や未接続時の「不明」表示（既存フィールド 8 維持 + 不明フラグ追加、新 Web/BFF 先行移行）をフェーズ 1 で入れるか。
   - **stdio の起動起点と `gh` のリポジトリ特定**：Remote/Unknown で `project.cwd` に一切触れない場合、相対パス指定の stdio 設定は動かず、`gh pr view` もリポジトリ特定根拠が無いため確認不能（終了依頼停止）となる。この互換差を受容するか、あるいは将来的に `takt-mcp` の `pullRequest.state` を終了根拠へ昇格させる（候補 3 的拡張）を別 issue として切り出すか。
