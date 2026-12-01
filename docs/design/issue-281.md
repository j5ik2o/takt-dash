# issue #281 本設計：直接読みの境界閉じ込め（フェーズ 1）と軽量 MCP 移行（フェーズ 2）

対象の issue：[j5ik2o/takt-dash#281](https://github.com/j5ik2o/takt-dash/issues/281)
照合基点：`origin/main` `685b6d20`（PR #491「#80 A1」合流後）
根拠・裁定：
- 2026-11-18 オーナー決定（案 Y）：要件 2.4 の直接読みを 8 種に限定し、`RunFileSource` 境界へ閉じ込める
- 2026-12-01 隔離比較報告：`/Users/j5ik2o/orca/workspaces/takt-dash/weever/target/item-281-isolated/report.md`（比較鍵を外す全読み案 B は PR 再確認が 1.0 秒→28.1 秒に悪化し不採用）
- 2026-12-01 候補比較書：`docs/design/issue-281-candidates.md`（`639515f`）
- 2026-12-01 元帥裁定（`msg_488195cd5411`）：**候補 2（2 段階移行）および 4 論点すべての推奨案＋付帯条件を承認**

本書は、上記裁定と付帯条件をすべて反映した **フェーズ 1 の確定設計** と **フェーズ 2 の必須仕様** を定義する。

---

## 1. 全体方針とフェーズ切り分け

| フェーズ | 対象リポジトリ | 実施内容 | 完了時の到達状態 |
| --- | --- | --- | --- |
| **フェーズ 1（本書の本設計）** | `takt-dash` のみ | `ServerHost` 所属宣言、`backend/src/run_files/` 境界閉じ込め、Remote/Unknown のローカル I/O 0 回化、設定世代管理、`concurrency` 不明表現（proto＋Web）、A1 付随ログ遮断と `phase1` 秘密境界、静的検査 | 接続先・所属未確定への誤読経路を完全に塞ぎ、run 系の直接読みを 8 種＋境界内へ閉じ込める。Local の HTTP 比較鍵のみ暫定経過措置として維持（追跡 issue [j5ik2o/takt-dash#497](https://github.com/j5ik2o/takt-dash/issues/497)） |
| **フェーズ 2（後続）** | `j5ik2o/takt` ＋ `takt-dash` | `j5ik2o/takt` へ軽量変更検知 MCP ツール `takt_get_project_digest` を追加し、`takt-dash` の `read_keys.rs` / `scoped.rs` の比較鍵（および任意で `config.yaml` 読み）を完全廃止 | Local / Remote 双方で用途外・対象外の直接読みが 0 回となり、1 秒級 PR 確認鮮度と #40 低負荷を維持したまま比較鍵を完全撤去 |

---

## 2. 直接読み 8 種の確定対象と用途（PR #491 合流後の照合）

`docs/requirements.md` 要件 2.4 に記載する直接読み対象 8 種と、`origin/main`（`685b6d20`）における用途・制約を下表に確定する。

| # | 対象 | `DirectReadTarget` / 入口 | 許可される用途と制約 |
| --- | --- | --- | --- |
| 1 | run の本体ログ | `BodyLog` | `logs/` 直下の本体 JSONL を追記読みする（付随 5 種の接尾辞を除外）。初回の末尾読みと続き位置を保つ。 |
| 2 | provider-events | `ProviderEvents` | `logs/<session>-provider-events.jsonl`。A1 の v1 公開記録の入力として許可（本体ログとは区別する）。 |
| 3 | usage-events | `UsageEvents` | `logs/<session>-usage-events.jsonl`。A1 の v1 公開記録の入力として許可（24 時間トークン集計は要件 2.5・#76 により実装しない）。 |
| 4 | run の状態 | `RunMeta` | `meta.json` から状態・現在のステップ等を読む。 |
| 5 | セッションログ | `SessionLog` | `logs/phase1-execution/*.jsonl`（通常の `.jsonl` に限定）。用途は **(a) 道具の呼出件数と直近名の活動集計** および **(b) v1 公開記録の構築** に限る。**本文・プロンプト・機密値を公開せず、`#80` で許可されたメタデータ・検証済み項目のみを抽出する**（生本文取得の入口は設けない）。 |
| 6 | run 置き場の対応表 | `RunFileSource::resolve_run`（独立メソッド） | プロジェクトの `.takt/tasks.yaml` から `run_slug`、次に `source_run_slug` を照合して run 置き場を解決する入口に限定する。 |
| 7 | レポート | `Report` | 解決済み run の `reports/*.md` の一覧と、公開別名解決後の指定本文を上限付きで読む。 |
| 8 | 指示書 | `Instructions` | 書き手の保存規約に合わせ、同じ所属の**プロジェクト側** `.takt/runs/<slug>/interventions.jsonl` の畳み込み状態一覧と指定 ID の本文を読む。 |

### 8 種外ファイルの遮断（PR #491 差分・付随ログ・非 JSONL）

- `backend/src/run_log/session.rs::read_session_records`（`:352-358`）は現在 `SESSION_LOG_SIDECAR_SUFFIXES`（`backend/src/run_log/mod.rs:62-68`）から `-otel-session-shadow.jsonl` のみを除外しており、`-prompts.jsonl` と `-usage-events.phase.jsonl`（実名表記はワイルドカードなしの `-usage-events.phase.jsonl`）を開いている。フェーズ 1 では付随ファイルの許可を **`-provider-events.jsonl` と `-usage-events.jsonl` のホワイトリスト**へ改め、`-prompts.jsonl`・`-usage-events.phase.jsonl`・`-otel-session-shadow.jsonl` への `open` / `metadata` を 0 回とする。欠けた使用量を 0 とみなしたり二重計上したりしない。
- `latest_log_update`（`run_log/mod.rs:767`）と `phase1` 活動集計・記録構築の対象は、いずれも通常の `.jsonl` ファイルに限定する（現行の `regular_files` が拾う非 JSONL 通常ファイルを除外する）。
- `.takt/config.yaml`・`state.json` は 8 種に含めない。会話履歴（`backend/src/conversation.rs`：要件 4 章）と taktDash 自身の設定ファイル・SQLite（`config.rs:299`, `main.rs:70`）は別系統であり `RunFileSource` へ移さない。

### 暫定経過措置（フェーズ 1 期間中の Local 比較鍵）

- 所属が `Local` のプロジェクトの HTTP 定期取得に限り、`#40` の速い段と 1 秒級 PR 再確認を維持するため、`backend/src/mcp/tools/read_keys.rs` と `scoped.rs` による `.takt/tasks.yaml` 比較および `.takt/goals/*/goal.json` の stat/比較を暫定経過措置として残す（`docs/requirements.md` 2.4 に明記、追跡 issue [j5ik2o/takt-dash#497](https://github.com/j5ik2o/takt-dash/issues/497)）。
- 所属が `Remote` または `Unknown` のプロジェクトでは、フェーズ 1 の時点から `use_keys = false`・`scope = ReadScope::Full` を強制し、比較鍵によるローカル `stat` / `read_dir` / `open`（周期末の `tasks.yaml` `symlink_metadata` を含む）を **0 回** とする。

---

## 3. 所属判定（`ServerHost`）と設定世代管理

### 3.1 所属の宣言と 3 状態モデル

- 読み取り server ID の設定に省略可能な `fileHost` を追加する。
  - `"local"` → `ServerHost::Local`
  - 検証済みの接続先識別子（例：`{ "remote": "<host-id>" }` または検証済み識別文字列） → `ServerHost::Remote(RemoteHost)`
  - 省略時 → `ServerHost::Unknown`（設定エラーにせず受理し、安全側＝ローカル I/O 禁止へ倒す）
- `loopback URL`（`127.0.0.1`）、`cwd` の存在や文字列一致、輸送種別（HTTP/stdio）、表示用 `servers[].kind`、`writeServer` は一切所属の根拠にしない。
- 端末が自宅 LAN と Tailscale のどちらから画面を開くかも所属判定に関与しない。
- 既存 Mac mini の運用移行手順：新 backend 初回起動前に、ローカルファイルを読む読み取り server ID へ `fileHost: "local"` を投入して確認してから起動する。旧 backend へ戻した場合は `fileHost` による遮断保証が失われる点を運用上のロールバック制約として明記する。

### 3.2 `ProjectRuntime` による一括分岐

- 設定ロード時、プロジェクトの `cwd` に対する最初の I/O より先に読み取り server ID の `fileHost` を `ServerHost` へ変換する。
- `ProjectRuntime` の生成時の **1 箇所** でワイルドカードなしの `match server_host` を行い、`RunFileSource` と `ProjectConcurrency` の取得方法を確定する。
  - `ServerHost::Local`：`LocalRunFileSource` を生成し、`.takt/config.yaml` から上限を解決（既存どおり未設定時は既定値 1）。
  - `ServerHost::Remote(remote)` / `ServerHost::Unknown`：`UnsupportedRunFileSource(host)` を生成し、上限は `.takt/config.yaml` を開かずに `ProjectConcurrency::Unknown` を返す。`Unknown` へ架空の接続先名を割り当てない。
- 定期取得（`poller_cycle.rs` → `mcp/tools/mod.rs`）と画面要求（`grpc/resolve.rs`, `grpc/mod.rs::run_log_handle`, `grpc/run_detail.rs`, `grpc/run_updates/mod.rs`, `grpc/run_content.rs`）のすべてが同じ `RunFileSource` を受け取る。

### 3.3 所属を含む設定世代の管理

- 設定の読み直しごとに、プロジェクト単位の所属を含む設定世代（`ConfigGeneration` / `HostGeneration`）を照合する。
- 同じ server ID・プロジェクト名・`cwd` でも所属（`ServerHost`）が切り替わった場合、以下をすべて破棄する：
  - backend：前回の `ProjectSnapshot`・比較鍵・比較基準・workflow キャッシュ・`RunLogHandle` と読み位置・v1 状態窓・共有取得ジョブと待機者・`ReportRegistry` の公開レポート別名。
  - Web：応答・控えの識別に所属世代を含める。`run-detail-loader` が同一 `runSlug` で保存した詳細は、現在の `server`・`project`・所属世代の一致を確認できる場合のみ再表示する（通信失敗で世代確認できなければ控えを出さない）。`LiveRunLog` は世代変更時に旧ポーリングを終了し、v1 行・カーソル・末尾状態を捨てて新世代の初回応答から表示する。遅着した旧世代応答で控え・表示を更新しない。
- 一時的な MCP 失敗で前回値へ縮退できるのは、同一所属・同一世代の定期取得に限る。

---

## 4. `backend/src/run_files/` 境界設計と静的閉じ込め

### 4.1 ドメインプリミティブ（`backend/src/domain/`）

生の文字列や `PathBuf` を境界外へ出さないため、検証付きの値オブジェクトを `backend/src/domain/` に定義する（既存の `RunSlug`, `ReportFilename`, `InstructionId` は再利用）。

- `ServerHost`: `Local | Remote(RemoteHost) | Unknown`
- `RemoteHost`: 空文字・制御文字・区切り不正を拒否する検証済み識別子
- `DirectReadTarget`: `BodyLog | ProviderEvents | UsageEvents | RunMeta | SessionLog | Report | Instructions`
- `RunFileRef`: 所属（`ServerHost`）と検証済み `RunSlug` に結び付いた解決済み参照（生パス非公開）
- `ByteOffset` / `ReadLimit`: 開始位置と上限バイト数の検証済み型
- `RunFileError`: `Unsupported { host: ServerHost }` を含み、`Missing` / `NotListed` / `Unreadable` / `Rejected` と明確に区別する

### 4.2 `backend/src/run_files/` モジュール構成

- `backend/src/run_files/mod.rs`: `RunFileSource` トレイト（または enum ディスパッチ）と公開操作。`resolve_run`（`tasks.yaml` 解決）を `DirectReadTarget` の 7 種から独立したメソッドにする。
- `backend/src/run_files/local.rs`: 既存の `run_log/` にある `std::fs` 操作（open・列挙・metadata・実パス包含検査）をここへ閉じ込める。
  - 探索順：`resolve_run` は対応表から worktree → プロジェクトの順で候補を作り、許可ルート内で `meta.json` または本体ログがある候補を採る。
  - 指示書例外：指示書一覧は対応表解決を前提にせず、同じ所属の**プロジェクト側** `.takt/runs/<slug>/interventions.jsonl` から読む。指定 ID 本文は現行の `run_progress::read_instruction_body` に従い、`NotListed` / `Unreadable` なら MCP へ渡し、`Found` / `Missing` / `Rejected` ならプロジェクト側の指示書のみを独立解決する（`Rejected` の候補パスは使わない）。
  - レポート本文：解決済み run の `reports/` 内に限り、A1 の `ReportRegistry` で同じ所属・プロジェクト・run の公開別名を解決してから取得する。
  - 包含検査：プロジェクト起点・許可された worktree・`.takt`・`tasks.yaml`・run ディレクトリ・対象ファイルのすべてを実パス包含検査に通す（`meta.json` 存在確認・本体ログ列挙・指示書プロジェクト側起点も含む）。
- `backend/src/run_files/unsupported.rs`: Remote / Unknown 用。いかなるローカル I/O も行わず即座に `Err(RunFileError::Unsupported { host })` を返す。

### 4.3 静的閉じ込め検査（`make done`）

- `make done` のテストに、run の置き場に対するファイル操作（`std::fs` / `File::open` / `read_dir` / `metadata` / `symlink_metadata` / `canonicalize` 等）が `backend/src/run_files/local.rs` に閉じていることを検証する静的照合テストを 1 本追加する。
- 別用途として許可されるファイル操作は明示的な許可リストで区別する：
  - 恒久別用途：`config.rs`（taktDash 自身の設定ファイル読込および Local 限定の `read_project_concurrency`）、`main.rs`（SQLite 親ディレクトリ作成）、`conversation.rs`（要件 4 章の会話読込）。
  - 暫定許可（フェーズ 2 で削除対象）：`mcp/tools/read_keys.rs`、`mcp/tools/scoped.rs`（Local 限定の比較鍵）。

---

## 5. 失敗分類・MCP 経路の区別・Remote/Unknown 互換差

### 5.1 `Unsupported` の伝達契約

- `RunFileError::Unsupported { host }` は gRPC で `UNIMPLEMENTED` を返し、通常の機能未実装と区別するための固定メタデータ理由（例：`x-takt-dash-failure: run-files-unsupported-remote` / `run-files-unsupported-unknown`）を併送する。
- BFF（`run-detail-loader`、更新・本文 Route Handlers、Web gRPC unary 層）と画面は、この固定分類を引き継ぎ以下のように表示する：
  - `Remote`：「接続先のプロジェクトの run ログは、まだ読めません」
  - `Unknown`：「プロジェクトの所属が未設定のため、run ログはまだ読めません」
- 空の一覧、削除済み（`Missing`）、未発見（固定 404）、通信失敗（`upstream-slow` / `upstream-failed`）のいずれにも変換しない。

### 5.2 Remote / Unknown における既存 MCP 経路との振り分け

| 入口 | Remote / Unknown での動作 | 観測する結果 |
| --- | --- | --- |
| `GetRunDetail`、定期取得の `running` 進捗 | ローカル I/O 0 回で `ReadSource` の `takt_get_run` へ直接振り分け | `takt_get_run` の詳細・進捗、または固定上流エラー（`upstream-slow` / `upstream-failed`） |
| `GetRunUpdates` v0 | ローカル I/O 0 回で `takt_get_run` から行とカーソルを構成 | MCP 由来の更新行、または固定上流エラー |
| `GetRunUpdates` v1（A1） | ローカル I/O 0 回で `grpc/run_updates/remote.rs` のページ取得から記録窓を構成 | 記録窓（末尾未確認時の `tail_unconfirmed` は窓の鮮度であり、`Unsupported` や削除済みに変換しない） |
| `GetRunContent`（レポート・指示書） | レポートは `ReportRegistry` 照合失敗時に MCP 前で固定 404。通過後はローカル I/O 0 回で対応する MCP `view` へ振り分け | 本文、または固定 404 / 固定上流エラー |
| `RunFileSource` の対応表解決・直接ファイル取得 | ローカル I/O 0 回で `RunFileError::Unsupported { host }` | 合成対照で RPC → BFF → 画面までの未対応表示を確認（専用 RPC や強制モードは追加しない） |

- MCP で提供する操作が失敗しても、直接読みの未対応表示（`Unsupported`）へ置き換えない。Local では既存の `Missing` / `NotListed` / `Unreadable` / `Rejected` の分岐を保つ。

### 5.3 Remote / Unknown の互換差（元帥裁定 4 確定）

1. **stdio 子プロセスの起動起点**：
   - Remote / Unknown でローカルの `project.cwd` に触れないため、stdio 子プロセスは明示的に信頼したプロジェクト外の起点から起動し、対象 `cwd` は MCP ツール引数として渡す。
   - 隔離比較で確認したとおり、プロジェクト `cwd` 相対のコマンド／相対スクリプト指定は起動位置変更後に動かないため、Remote/Unknown の stdio 設定では絶対パス指定を前提とする互換差を明記する。
2. **`gh pr view` の PR 確認と自動終了（フェイルクローズ）**：
   - 現行の `poller_gh.rs` / `pull_request.rs` は `project.cwd` を作業ディレクトリとして `gh pr view <N> --json state` を起動する。
   - Remote / Unknown ではローカルの `project.cwd` を `gh` に渡さない。対象リポジトリを根拠付きで特定できない場合は **`PullRequestProbe::Unknown`（確認不能）** として扱い、表示は維持しつつ **manager への自動終了依頼（`takt_finish_goal`）を一切出さないフェイルクローズ** を現行互換差として受容する。
   - `takt-mcp` が返す `pullRequest.state` を表示補正・自動終了の根拠へ昇格させる検討は、本 issue（#281）のスコープ外とし **別 issue（[j5ik2o/takt-dash#498](https://github.com/j5ik2o/takt-dash/issues/498)）** へ切り出す。

---

## 6. 同時実行上限（`concurrency`）の「既知の正数 / 不明」表現と互換移行

`#222` は `NOT_PLANNED` で閉じているが、`#281` の要件である「接続先でローカルの `.takt/config.yaml` を読まず、誤った既定値 1 で表示・合計しない」をフェーズ 1 で確定実装する。

### 6.1 型とデータフロー

- backend 全体（`config.rs` → `model.rs` → `store.rs` → `poller_signature.rs` → `grpc/assembly.rs`）で `i32` の代わりにドメイン型 `ProjectConcurrency`（`Known(PositiveI32)` / `Unknown`）を運ぶ。
  - `ServerHost::Local`：`.takt/config.yaml` のトップレベル `concurrency`（無ければ既定値 1）→ `Known`
  - `ServerHost::Remote(_)` / `ServerHost::Unknown`：ファイルを開かずに `Unknown`

### 6.2 proto 互換設計と移行手順

`proto/taktdash.proto` の `message Project`（現在フィールド 1〜8）に以下を追加し、既存のフィールド 8 のコメントも「Local 所属の既知上限（キー無ければ既定値 1）であり、`concurrency_unknown` が `true` のときは `0`」へ更新する（フィールド番号・型は不変、生成コード `frontend/web/src/proto/taktdash.ts` も `make proto-gen` で同期する）：

```protobuf
message Project {
  // 1..7 既存維持
  int32 concurrency = 8;          // 既知の同時実行上限（Local の .takt/config.yaml、キー無ければ既定値 1）。concurrency_unknown が true のときは 0
  bool concurrency_unknown = 9;   // 接続先・所属未確定等により上限が不明なとき true
}
```

| backend の応答 | 旧 Web/BFF | 新 Web/BFF |
| --- | --- | --- |
| 旧版（フィールド 9 なし、正数） | 従来の正数を表示 | 従来の正数を表示（旧 backend が補った 1 を新 Web だけで不明にはしない） |
| 新版・既知（`concurrency_unknown = false`, 正数） | 従来の正数を表示 | 同じ正数を表示 |
| 新版・不明（`concurrency_unknown = true`, フィールド 8 は 0） | フィールド 9 を無視し 0 として表示・合計（移行時の制約） | 個別は「上限不明」。混在・全件不明ともサーバー別・全体の合計分母と割合バーを表示せず、実行中件数のみ残し、読み上げに「上限不明」を返す |

- **移行順**：新 Web/BFF（`restore-state.ts`, `overview-projects.ts`, `dashboard.ts`, `overview-content.tsx`）を先に配備し、次に新 backend を配備する。新 Web は `concurrency_unknown === true` の値を 0 や 1 に正規化しない。

### 6.3 Web 側の `RunLimit` 型変更先と複数プロジェクト合計時の分母の扱い

- **型の変更先**：
  - `frontend/web/src/state/domain-primitives.ts`：`RunLimit` 自体は既存の検証済み非負整数ブランド型（`number & { readonly __brand: "RunLimit" }`）として維持する（`0` や負数に「不明」を紛れ込ませない）。
  - `frontend/web/src/state/restore-state.ts`：`DashboardProject.concurrency` を `RunLimit | undefined`（`undefined` = 上限不明）とし、`concurrencyUnknown: boolean` を保持する。`toProject` では `value.concurrencyUnknown === true` のとき `concurrency: undefined` とし、`toRunLimit(0)` や `1` への正規化を行わない。
  - `frontend/web/src/state/overview-projects.ts`：`OverviewProjectView.concurrency` および `summarizeOverviewProjects` が返す `runLimit` を `RunLimit | undefined` に変更する。
  - `frontend/web/src/state/dashboard.ts`：`OverviewView.runLimit` を `RunLimit | undefined` に変更する。
- **複数プロジェクト合計時の分母の扱い**：
  - 対象プロジェクトが 0 件のときは `toRunLimit(0)`、1 件以上かつ**全件が既知**のときのみ合算した `toRunLimit(sum)` を返す。
  - 1 件でも `concurrency === undefined`（または `concurrencyUnknown === true`）を含む場合（**混在・全件不明の双方**）は、既知分だけの部分合計を分母にせず、合計の `runLimit` を **`undefined`（不明）** とする（サーバー別集計・全体集計で同一規則）。
- **表示と読み上げ（`frontend/web/src/components/overview-content.tsx`）**：
  - 全体 KPI カード：`view.runLimit === undefined` のとき、実行中件数（`view.runningRuns`）は残し、`/ N 件` の分母表記と割合バー（`runUsagePercent` による幅指定バー）を描画せず、「上限不明」を表示・読み上げ（`aria-label`）する。
  - プロジェクトカード：`project.concurrency === undefined` のとき、`{project.concurrency} 件`（0 件）と出さず、「同時実行の上限は不明です。」／「実行中の run は {project.runningRuns} 件で、同時実行の上限は不明です。」を表示する。

---

## 7. フェーズ 2 仕様：`j5ik2o/takt` `takt_get_project_digest` と比較鍵完全廃止

フェーズ 2（追跡 issue [j5ik2o/takt-dash#497](https://github.com/j5ik2o/takt-dash/issues/497)）では、`j5ik2o/takt`（提案 issue [j5ik2o/takt#325](https://github.com/j5ik2o/takt/issues/325)）へ軽量変更検知 MCP ツール **`takt_get_project_digest`** を 1 本追加し、`takt-dash` の Local 比較鍵（暫定経過措置）を完全撤去する。

### 7.1 `takt_get_project_digest` 仕様（`j5ik2o/takt` 側）

- **登録範囲**：`read-only`・`manager`・`all` すべての tool-set に登録する。
- **入力**：`{ cwd: string }`（既存の `assertCwdAllowedByMcpRoot` によるルート境界検証を通す）。
- **処理制約**：Git コマンド・`gh` / GitHub 照会・`meta.json` 全読込・worktree 走査を**一切行わない**。対象ファイルの生バイト列から SHA-256 ダイジェストを算出するのみ。
- **応答スキーマ**：
  ```json
  {
    "tasks": { "exists": true, "digest": "sha256:..." },
    "goals": { "goal-id-1": "sha256:...", "goal-id-2": "sha256:..." },
    "goalErrors": ["broken-goal-id"],
    "truncated": false,
    "concurrency": { "configured": 3, "effective": 3 }
  }
  ```
- **必須要件（元帥裁定 2 の付帯条件）**：
  1. **生情報非漏洩（条件 a）**：`goalErrors` には生エラー文面や生ファイルパスを一切出力せず、**検証済みのゴール ID のみ**を配列で返す。不正なディレクトリ名等 ID 検証を通らない項目がある場合は、ID 配列へ生文字列を入れず `truncated: true` 相当のフェイルクローズ（または固定件数 `invalidGoalCount` 等で全部読みへ誘導）とする。
  2. **64 KiB 上限超過時のフェイルクローズ（条件 b）**：ゴール多数等で応答が 64 KiB 上限を超える場合、暗黙に要素を切り詰めて正常応答を返してはならない。`truncated: true` を明示してフェイルクローズ応答を返し、呼び手（`takt-dash`）側が「ダイジェスト省略不可 → 全部読みへフォールバック」を確実に判定できるようにする。
- **`concurrency` 同梱**：`.takt/config.yaml` から解決した `{ configured: number | null, effective: number }` を同梱することで、フェーズ 2 完了後は `takt-dash` の `.takt/config.yaml` 直接読みも Local 含めて完全廃止可能とする（旧 `takt-mcp` または未接続時はフェーズ 1 の「不明」表現へフォールバック）。

### 7.2 `takt-dash` 側の切替仕様と合格条件

- `backend/src/mcp/tools/read_keys.rs` と `scoped.rs` のローカル `std::fs`（および静的検査の暫定許可リスト）を完全削除する。
- 速い段の冒頭で `takt_get_project_digest(cwd)` を 1 プロジェクトあたり 1 回呼び出す：
  - `truncated == true` またはツール未実装／失敗 → ダイジェストを破棄し全部読みへフェイルクローズ。
  - `goals` マップ一致 → `takt_list_goals` と通知読みを省略。差分あり → 全部読みへ昇格し、差分のある `goalId` について `poller_gh.rs` の `key_changed = true` を発火（次周期・1 秒級で `gh pr view` 再確認）。
  - `tasks.digest` 一致 → `takt_list_tasks` を省略。
- **隔離比較の合格条件**：`weever/target/item-281-isolated/report.md` と同一条件（6 リポジトリ、1 秒要求 0/1/3 本、5 反復）で、Local/Remote とも比較鍵のローカル I/O 0 回、PR `CLOSED` 再確認 1 秒級、TAKT 親 CPU・周期所要 p50/p95 が現行 A 相当へ収束すること。

---

## 8. フェーズ 1 の RED テスト対象一覧と完了条件

実装フェーズ（TDD）で最初に RED として固定すべきテスト対象を以下に定義する。

1. **静的閉じ込め検査（`make done` 組み込み）**：
   - `backend/src/run_files/local.rs` 以外のモジュールから run 置き場への `std::fs` 操作を書いた場合に失敗する静的照合テスト（恒久別用途とフェーズ 1 暫定許可リストを明示分離）。
2. **8 種対象・付随ログ遮断・`phase1` 秘密境界テスト**：
   - 合成プロジェクト／worktree に異なるデータを配置し、本体ログ・`meta.json`・`provider-events`・`usage-events`・`phase1` 活動集計＆v1 公開記録・レポート一覧＆本文・プロジェクト側指示書を照合。
   - `prompts`・`usage-events.phase`・`otel`・`phase1` 配下の非 JSONL 通常ファイルへの `open` が 0 回であり、表示・件数・`latest_log_update` に寄与しないこと。
   - `phase1` v1 公開記録に本文・プロンプト・機密値が露出せず、`#80` 許可メタデータのみが出ること。
3. **所属判定（`ServerHost`）と Remote / Unknown ローカル I/O 0 回テスト**：
   - 同一 `cwd` 表記の `Local`・`Remote`・`Unknown` に異なるローカルファイルと模擬 MCP 値を配置し、`Remote` / `Unknown` の設定ロード・定期取得（HTTP 速い段・比較鍵・周期末 `symlink_metadata` 含む）・画面要求の全段でプロジェクト側ローカル解決・列挙・`stat`・`open` が各 0 回であること。
   - `loopback URL` / `cwd` 存在 / `kind` / `writeServer` で `Local` に誤分類されないこと。
4. **所属・設定世代切替の遅着破棄テスト**：
   - 同一 `cwd` で所属を切り替えた際、旧世代の遅着応答が `ProjectSnapshot`・`ReportRegistry` 別名・Web `run-detail-loader` 控え・表示中 `LiveRunLog` v1 窓の旧行／カーソルを復活させないこと。
5. **`concurrency` 不明表現の proto / backend / Web 互換テスト**：
   - `Local` は既知の正数、`Remote` / `Unknown` は `concurrency_unknown = true`・`concurrency = 0`。
   - 旧応答（フラグなし正数）・新版既知・新版不明（全件既知／混在／全件不明）の各組合せで、個別表示・サーバー別／全体合計の分母非表示・割合バー非表示・読み上げ「上限不明」が一致すること。
6. **`Unsupported` 伝達・MCP 経路区別・Remote `gh` フェイルクローズテスト**：
   - `RunFileSource` の `Unsupported { host }` が gRPC `UNIMPLEMENTED`＋固定理由 → BFF → 画面の 2 文言（Remote / Unknown）へ伝わり、空・削除済み・404・上流通信失敗へ化けないこと。
   - Remote / Unknown で既存 MCP 相当がある RPC（`GetRunDetail`, `GetRunUpdates` v0/v1, `GetRunContent`）は模擬 MCP 応答・`tail_unconfirmed`・固定上流エラー（`upstream-slow` / `upstream-failed`）を返し、`Unsupported` に誤変換しないこと。
   - Remote / Unknown のマージ待ちゴールで `gh` がローカル `cwd` を使わず `Unknown` となり、自動終了依頼（`takt_finish_goal`）が 0 件に留まること。

### 実装完了条件

- 上記 1〜6 のテストがすべて GREEN であること。
- `#281` 指定の `make done` の 6 検査、`aislop check`、`make e2e` がすべて通ること。
