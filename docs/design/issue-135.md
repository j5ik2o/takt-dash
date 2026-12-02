# issue #135 設計：マージ可能なプルリクエストの滞留検知と概要画面表示

対象の issue：[j5ik2o/takt-dash#135](https://github.com/j5ik2o/takt-dash/issues/135)（「マージ可能なプルリクエストが滞留しても taktDash が検知しない」）
照合基点：`origin/main` `c4fd453`
一次資料：
- `docs/design/issue-498.md`（`pullRequest.state` の公開契約と Local / Remote / Unknown 境界）
- `backend/src/pull_request.rs`、`backend/src/poller_gh.rs`、`backend/src/poller_cycle.rs`、`backend/src/poller.rs`、`backend/src/poller_signature.rs`、`backend/src/mcp/tools/goal.rs`、`backend/src/store.rs`、`backend/src/config.rs`、`backend/src/domain.rs`、`backend/src/grpc/assembly.rs`
- `proto/taktdash.proto`
- `frontend/web/src/components/overview-content.tsx`、`frontend/web/src/state/dashboard.ts`、`frontend/web/src/state/restore-state.ts`、`frontend/web/src/state/pull-request.ts`、`frontend/web/src/state/decision-action-builders.ts`、`frontend/web/app/globals.css`
- `e2e/tests/overview-layout.spec.ts`
- `gh pr list --json help` / `gh pr view --json help` / `gh api --help` の実機出力

---

## 1. 背景と目的

issue #135 で報告された実測事例（2026-11-16）では、PR #131 で仕上げタスク `merge-pr-131` が `failed` になった後、先端コミット `05b8306` で「全チェック成功・未解決スレッド 0 件・`mergeStateStatus == CLEAN`」に到達したにもかかわらず、マージ担当が残っておらず、オーナーが指摘して GitHub を確認するまで taktDash 上で気づく手段が無かった。

本設計は、各プロジェクトの開いているプルリクエストについて「全チェック成功・未解決スレッド 0 件・競合なし（`CLEAN` 相当）」の状態が一定時間続いているものを backend で検知し、proto 経由で概要画面へ異常（滞留）として表示する仕組みを定める。

---

## 2. 既存コードの一次確認と不足データ

issue #135 の本文には「判定に使う情報は、すでに backend が読み取っているプルリクエストの状態とチェックの結果で足りる見込みだが、保持しているかは実装時に確かめる」とある。`origin/main`（`c4fd453`）の一次コードを照合した結果、**既存実装は判定に必要な情報を取得も保持もしていない**ことが判明した。

### 2.1 現行コードの取得・保持状況（一次確認）

| 箇所 | 現行の取得・保持内容 | #135 に対する不足 |
| --- | --- | --- |
| `backend/src/mcp/tools/goal.rs::parse_goal`（L142–169） | `takt_list_goals` から `pullRequest.number`・`pullRequest.url`・`pullRequest.state`（`OPEN` / `CLOSED` / `MERGED`、#498 / PR #511 で追加）のみを解析 | `isDraft`・`mergeable`・`mergeStateStatus`・チェック結果・未解決スレッド数・ゴール非紐づけの開いている PR は取得していない |
| `backend/src/pull_request.rs::probe_pull_request_with`（L37–59） | `gh pr view <number> --json state` のみを実行し、`PullRequestProbe::{Confirmed(PullRequestState), Unknown}` を返す | `state` 以外の項目を一切要求していない |
| `backend/src/poller_gh.rs::refresh_pull_request_states`（L53–144） | `ServerHost::Local` のプロジェクトに限り、かつ `goal.status == AwaitingMerge && is_human_merge_wait && pull_request_number.is_some() && !already_requested` のゴールだけを対象に `gh pr view` を間引き実行。Remote / Unknown では `gh` を起動せず `takt-mcp` の `pullRequest.state` のみ取り込む | ゴールが `completed` / `aborted` / 対象外になった PR や、ゴールに紐づかない開いている PR は観測対象外 |
| `backend/src/store.rs`（L86–147） | `GoalTermination { pull_request: Option<ConfirmedPullRequest>, finish_request }`（`ConfirmedPullRequest { number, state }`）のみ保持 | マージ可能判定結果・起点時刻（`mergeable_since`）・先端コミット SHA（`head_oid`）を保持していない |

### 2.2 追加取得経路の選定（`gh api graphql` の採用理由）

ローカル実機で `gh pr list --json help` および `gh pr view --json help` を確認したところ、**`gh pr list --json` / `gh pr view --json` のいずれも `reviewThreads` フィールドを公開していない**（公開フィールドは `isDraft`・`mergeable`・`mergeStateStatus`・`statusCheckRollup`・`reviewDecision` 等のみで、未解決レビュースレッド一覧が含まれない）。

したがって、**`ServerHost::Local` のプロジェクトに限り、`gh api graphql` による単一クエリでプロジェクトの開いている PR 一覧と判定項目を一括取得する**。

- **起動方法（既存 `pull_request.rs` の安全原則を継承）**：
  - シェルを介さず `Command::new(&self.gh_program)` の引数配列で起動する。
  - 引数は `["api", "graphql", "-F", "owner={owner}", "-F", "repo={repo}", "-f", "query=..."]`（`gh api` の `-F` は `current_dir(&project.cwd)` のリポジトリから `{owner}` / `{repo}` を自動解決する。`.git/config` の自前解析は不要）。
  - `current_dir(&project.cwd)`、`stdin(Stdio::null())`、`stdout(Stdio::piped())`、`stderr(Stdio::null())`、`kill_on_drop(true)`、タイムアウト `GH_TIMEOUT`（10 秒）を適用する。
  - 認証は `gh` 自身の設定へ委ね、backend は GitHub トークンを保持・参照・ログ出力しない。
- **ページングと上限（フェイルクローズ）**：
  - 1 ページあたり `pullRequests(states: OPEN, first: 50, after: $cursor)` とし、ページ追従は最大 `MAX_PR_PAGES = 4`（最大 200 件）に上限を設ける。
  - 上限を超えて `hasNextPage == true` が残る場合や、個別 PR で `reviewThreads(first: 100)` の `pageInfo.hasNextPage == true` の場合は、取りこぼした未解決スレッドを見落とさないよう**フェイルクローズ（その PR をマージ可能とみなさない）**とする。
- **取得する GraphQL フィールド**：
  ```graphql
  query($owner: String!, $repo: String!, $cursor: String) {
    repository(owner: $owner, name: $repo) {
      pullRequests(states: OPEN, first: 50, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          number
          url
          title
          state
          isDraft
          mergeable
          mergeStateStatus
          headRefOid
          reviewThreads(first: 100) {
            pageInfo { hasNextPage }
            nodes { isResolved }
          }
          commits(last: 1) {
            nodes {
              commit {
                statusCheckRollup {
                  state
                }
              }
            }
          }
        }
      }
    }
  }
  ```
- **実行タイミングとロック境界**：
  - `gh api graphql` の実行は**書き込みゲート（`write_gate`）の外側**で行う。マージ可能 PR の滞留検知は読み取り専用の異常観測であり、最大 10 秒の外部ネットワーク呼び出しでユーザーの `AnswerInquiry` / `ApproveGoalMerge` を待たせてはならない。
  - 実行間隔はプロジェクトごとに間引き、前回の実行から `pr_readiness_interval = max(config_interval, 60s)`（テスト時は注入可能）以上経過した `ReadScope::Full` 周期でのみ実行する。これにより 1 秒〜2 秒の高速画面更新需要が GitHub GraphQL レート制限を圧迫するのを防ぐ。

### 2.3 Remote / Unknown 接続先での扱い（#281 / #498 境界の厳守）

| 接続先（`ServerHost`） | ローカル `gh` 起動 | 滞留 PR 検知の動作 |
| --- | --- | --- |
| **`Local`** | あり（`gh api graphql`、間引きあり） | 本設計の判定仕様に従って検知し、`DashboardState.stale_mergeable_prs` へ載せる |
| **`Remote(_)` / `Unknown`** | **0 回（#281 / #498 厳守）** | `takt-mcp` は現時点で `isDraft` / `mergeStateStatus` / `reviewThreads` / `statusCheckRollup` を返さないため、**フェイルクローズ（滞留 0 件）**とする。`pullRequest.state == OPEN` だけから推測しない |

将来、`j5ik2o/takt` 側の `takt-mcp` で PR のマージ可能性・未解決スレッド数・チェック結果が公開契約として追加された場合は、Remote / Unknown からも同一の状態遷移器（§3.2）へ入力するだけで、proto や UI を変えずに拡張できる。

---

## 3. 「マージ可能 PR の滞留」判定仕様と状態遷移

### 3.1 マージ可能判定（純粋関数・フェイルクローズ）

1 件の PR が **マージ可能（`is_mergeable == true`）** と判定されるのは、以下の **6 条件をすべて同時に満たす場合のみ** とする。1 つでも欠損・`null`・未知値・条件外があれば `false`（フェイルクローズ）とする。

| # | 項目 | 成立条件 | 誤検知防止の対象（`false` に倒すケース） |
| --- | --- | --- | --- |
| 1 | `state` | `"OPEN"` のみ | `CLOSED`、`MERGED`、欠損、未知文字列 |
| 2 | `isDraft` | `false` のみ | `true`（Draft PR）、欠損、`null` |
| 3 | `mergeable` | `"MERGEABLE"` のみ | `"CONFLICTING"`（競合あり）、`"UNKNOWN"`（GitHub 計算中）、欠損 |
| 4 | `mergeStateStatus` | `"CLEAN"` のみ | `"BEHIND"`、`"BLOCKED"`、`"DIRTY"`、`"DRAFT"`、`"HAS_HOOKS"`、`"UNKNOWN"`、`"UNSTABLE"`、欠損 |
| 5 | `reviewThreads` | `pageInfo.hasNextPage == false` かつ `nodes` 全件が `isResolved == true`（`nodes` が空配列なら 0 件として成立） | 未解決スレッドが 1 件以上、`hasNextPage == true`（100 件超で未確認）、`nodes` / `isResolved` の欠損 |
| 6 | `statusCheckRollup.state` | 先端コミット（`commits.nodes` 末尾）の `statusCheckRollup.state == "SUCCESS"` のみ | `statusCheckRollup == null`（チェック未登録・push 直後の起動待ち）、`"PENDING"` / `"EXPECTED"`（チェック実行中）、`"FAILURE"` / `"ERROR"`（失敗）、`commits.nodes` が空 |

**補足**：
- `statusCheckRollup.state` は GitHub サーバー側で全 `CheckRun` / `StatusContext` を集約した値であり、`CheckRun` が 100 件を超えるリポジトリでもページング欠落なく全チェックの成否を反映する（`SUCCESS` / `NEUTRAL` / `SKIPPED` のみで `SUCCESS`、1 件でも実行中や失敗があれば `PENDING` / `FAILURE` / `ERROR`）。
- 仕上げタスク（`merge_task`）が実行中の PR をあえて除外しない。正常な仕上げタスクは数分で完了し既定閾値（30 分）に達する前にマージされる一方、仕上げタスク自体が `Pending` のまま長時間放置された場合は滞留として検知できる方が安全であるためである。ゴールとの対応付け（`goal_id`）は表示上の補助情報として付与する。

### 3.2 閾値・起点時刻・状態遷移

#### 閾値と設定
- 設定ファイル（`Config.thresholds`）に `mergeablePrStaleMinutes`（任意項目、単位：分）を追加する。
- **既定値**：`DEFAULT_MERGEABLE_PR_STALE_MINUTES: u32 = 30`（30 分）。
  - 判断待ち滞留（既定 240 分）より短く、通常のマージ実行時間（数分）より十分長い値として 30 分を既定とする。
- **型と検証**：`backend/src/domain.rs` の既存 `minutes_value!` マクロで `MergeablePrStaleMinutes`（`0..=i32::MAX`、`0` はテストおよび即時検知用途で許容）を定義し、`config.rs` の読み込み境界で一度だけ検証する。

#### 状態保持と遷移規則
プロジェクトごとにメモリ上（`StateStore`）へ以下の構造を保持する。
- `tracked: BTreeMap<PullRequestNumber, TrackedMergeablePr>`
  - `number: PullRequestNumber`
  - `url: String`
  - `title: String`
  - `head_oid: String`
  - `mergeable_since: DateTime<Utc>`（連続してマージ可能と確認した起点時刻）
  - `last_confirmed_at: DateTime<Utc>`
- `consecutive_probe_failures: u32`（直近の連続 `gh` 失敗回数）

各イベントに対する遷移は以下のとおり。

| イベント | 遷移規則 |
| --- | --- |
| **`gh` 確認成功（`observed_at`）**：PR が一覧にあり `is_mergeable == true` | プロジェクトの `consecutive_probe_failures = 0`。<br>・未追跡なら `TrackedMergeablePr { head_oid, mergeable_since: observed_at, last_confirmed_at: observed_at, .. }` を新規登録。<br>・追跡中かつ `tracked.head_oid == pr.head_oid` なら **`mergeable_since` を維持**（単調保持）し、`url`・`title`・`last_confirmed_at` のみ更新。<br>・追跡中かつ `tracked.head_oid != pr.head_oid`（新規 push / rebase 後）なら **`mergeable_since = observed_at` へリセット**し `head_oid` を更新。 |
| **`gh` 確認成功**：PR が一覧にあるが `is_mergeable == false` | 追跡中であっても**即座に削除**する（Draft 化・未解決スレッド追加・CI 実行中/失敗・競合発生）。次回再びマージ可能になったときは新しい起点から数え直す。 |
| **`gh` 確認成功**：PR が開いている一覧に無い | マージ済みまたはクローズ済みとみなし、**即座に削除**する。 |
| **`gh` 確認失敗**（タイムアウト・非ゼロ終了・ネットワーク断・JSON 破損・`errors` 応答） | 新規登録は一切しない（フェイルクローズ）。`consecutive_probe_failures` を +1 する。<br>・`< 3`（一時的な瞬断、最大 2 回まで）は既存の追跡記録を保持し、`mergeable_since` を維持する（1 回のネットワーク瞬断で滞留カウントがリセットされるのを防ぐ）。<br>・`>= 3`（継続的な取得不能）に達した時点で、そのプロジェクトの追跡記録を**全件破棄**する（確認不能な PR を滞留として表示し続けないフェイルクローズ）。 |
| **`takt-mcp` または `gh pr view` で `CLOSED` / `MERGED` を確認** | `gh api graphql` の成否にかかわらず、該当 `PullRequestNumber` を追跡記録から**即座に削除**する。 |
| **プロジェクト削除・`ServerHost` 変更（例：`Local → Remote`）・`reset_project_baseline`** | そのプロジェクトの追跡記録・失敗回数・間引きタイマーを**全件破棄**する。 |
| **backend 再起動** | 追跡記録はメモリ上（`StateStore`）のみに持ち、SQLite へ永続化しない。再起動後は空から開始し、再起動後の初回確認時刻 `observed_at` を新しい `mergeable_since` とする。PR の `updatedAt` 等から過去の起点を推測・捏造しない（`updatedAt` はコメント・ラベル変更・チェック開始でも動き、連続マージ可能期間と一致しないため）。 |

#### 滞留判定（投影）
- 時刻 `now` において、`now.signed_duration_since(tracked.mergeable_since) >= chrono::Duration::minutes(i64::from(threshold.get()))` を満たす追跡中 PR のみを `StaleMergeablePullRequest` として投影する。
- 並び順は `mergeable_since` の昇順（最も長く滞留している PR が先頭）、同値なら `(project, number)` の昇順で決定的に並べる。
- プロジェクトの最新 `ProjectSnapshot.goals` に `goal.pull_request_number == Some(tracked.number)` かつ `goal.status != GoalStatus::Completed` のゴールがあれば `goal_id` を付与する（複数一致時は `goal_id` 昇順の先頭、無ければ `None`）。
- **`StoreSignature`（`backend/src/poller_signature.rs`）**：プロジェクト指紋に投影済みの `stale_mergeable_prs`（`(number, mergeable_since, title, url, goal_id)`）を含める。これにより、PR の属性が変わらなくても時刻経過で閾値を跨いだサイクルで `WatchState` 購読者へ確実に配信される。
- **`Poller::should_idle_wait`（`backend/src/poller_cycle.rs`）**：追跡中のマージ可能 PR（未滞留・滞留中を含む）が 1 件以上ある間は `idle_wait = false` とし、長い `idleIntervalSeconds` に入って検知や解消反映が遅れるのを防ぐ。

### 3.3 Quint 仕様（`specs/quint/`）への影響と新規モデルの要否

#### 既存 16 仕様への影響
`specs/quint/` 配下の全 16 仕様を照合した結果、**既存 16 仕様および既存 MBT ハーネスへの変更は不要**である。

| # | 既存 Quint 仕様 | #135 の影響 |
| --- | --- | --- |
| 1–8 | `activity-failure-events`, `backend-shutdown-deadline`, `decision-offline-actions`, `decision-pending-check`, `decision-write-retry`, `mcp-child-process`, `mcp-http-session`, `mcp-http-session-endpoint` | なし（PR マージ可能状態非参照） |
| 9 | `merge-wait-start` | なし（ゴールの `awaiting_merge_at` 起点計算のみ対象） |
| 10–16 | `poller-event-recording`, `poller-tiers`, `refresh-demand`, `review-thread-ack`, `run-detail-deadline`, `state-stream-relay`, `state-stream-watchdog` | なし（`poller-tiers` は `gh` 確認を明示的にモデル外としている） |

#### 新規 Quint モデルの要否判定
- 本機能の状態遷移は「1 PR あたり `Untracked ↔ Tracked(head_oid, mergeable_since)` ＋プロジェクト単位の `consecutive_probe_failures`（3 回で全破棄）」であり、`merge-wait-start`（#90）と同様に**起点の単調保持・`head_oid` 変更時リセット・連続失敗時のフェイルクローズ破棄・再起動時の起点非捏造**という時間不変条件を持つ。
- ただし、外部依存のない純粋な状態遷移器 `MergeablePrTracker` としてモジュール分離するため、**第 1 実装 PR では Rust の網羅的単体テスト＋状態遷移テストを必須ゲートとし、新規 Quint モデル（`specs/quint/mergeable-pr-stale/`）の追加は必須ブロッカーにしない**（必要に応じて後続 PR で `MergeablePrTracker` に対応するモデル＋`mutants.sh` を追加できるよう、状態遷移を純粋関数として独立させておく）。

---

## 4. `proto/taktdash.proto` 後方互換拡張と API 契約

### 4.1 proto 定義（既存フィールド番号照合済み）

`origin/main` の `proto/taktdash.proto` を実ファイル確認した結果、`AnomalyThresholds` は 1〜2、`DashboardState` は 1〜9 が使用済みである。以下のとおり末尾へ新フィールドを追加する（既存番号の変更・再利用なし）。

```protobuf
// 異常判定の基準を表す。
message AnomalyThresholds {
  int32 pending_decision_stale_minutes = 1;       // 判断待ちの滞留の基準（分）
  int32 run_log_silent_minutes = 2;               // ログの無音の基準（分）
  // マージ可能 PR の滞留の基準（分）。旧 backend 互換のため optional とし、
  // 未設定は frontend 側で既定値（30 分）へ解決する（issue #135）。
  optional int32 mergeable_pr_stale_minutes = 3;
}

// マージ可能な状態のまま滞留しているプルリクエストを表す（issue #135）。
message StaleMergeablePullRequest {
  string server_id = 1;                           // サーバー ID
  string project = 2;                             // プロジェクト名
  int64 number = 3;                               // プルリクエスト番号
  string url = 4;                                 // プルリクエストの URL
  string title = 5;                               // プルリクエストのタイトル
  optional string goal_id = 6;                    // 紐づくゴール ID（ゴール非紐づけは省略）
  google.protobuf.Timestamp mergeable_since = 7;  // 連続してマージ可能と確認した起点時刻
}

// 集約した状態のまとまりを表す。
message DashboardState {
  google.protobuf.Timestamp read_at = 1;
  repeated Server servers = 2;
  repeated Project projects = 3;
  repeated Goal goals = 4;
  repeated Run runs = 5;
  repeated PendingDecision pending_decisions = 6;
  AnomalyThresholds thresholds = 7;
  BuildInfo build_info = 8;
  uint32 applied_refresh_interval_ms = 9;
  // マージ可能な状態のまま滞留しているプルリクエストの一覧（issue #135）。
  repeated StaleMergeablePullRequest stale_mergeable_prs = 10;
}
```

### 4.2 前後方互換マトリクス

| backend | 旧 Web / BFF | 新 Web / BFF |
| --- | --- | --- |
| 旧 backend（`thresholds.3`・`DashboardState.10` なし） | 従来どおり | `mergeablePrStaleMinutes` は既定値 30 分へ解決、`staleMergeablePrs` は空配列 `[]` として復元し、概要画面の既存表示と完全一致 |
| 新 backend（滞留 PR 0 件） | 新フィールドを無視 | `staleMergeablePrs` は `[]`、概要画面の既存表示と完全一致 |
| 新 backend（滞留 PR 1 件以上） | 新フィールドを無視して正常動作 | 概要画面の異常バナーと滞留 PR パネルへ表示 |

`make proto-gen` で `frontend/web/src/proto/taktdash.ts` を同期する。新規 RPC は追加せず、既存の `GetOverview` および `WatchState` ストリーム（SSE 含む）経由で自動配信する。

---

## 5. 概要画面 UI・レイアウト契約・アクセシビリティ

### 5.1 既存レイアウト契約（`e2e/tests/overview-layout.spec.ts`）の保全

`e2e/tests/overview-layout.spec.ts` および `frontend/web/src/components/overview-content.tsx`（L41–43）の既存契約を一次確認した。

1. **上部タイル数は 3 枚固定**：`e2e/tests/overview-layout.spec.ts:121` が `expect(page.locator(".tiles > .tile")).toHaveCount(3)` を検証しているため、**`.tiles` へ 4 枚目のタイルは追加しない**。
2. **異常時のみ表示（通常時は非描画）**：滞留 PR が 0 件のときは DOM を一切増やさず、既存の幅 375px〜2560px の全レイアウトテストに影響を与えない。
3. **狭い幅（375px / 768px / 900px / 1000px）で横はみ出しゼロ**：`overview-layout.spec.ts:167–197` の `documentElement.scrollWidth <= clientWidth` および `.callout .proj` / `.callout .view` 契約を壊さないよう、新規パネルは判断待ち `.callout` の**直後**へ配置し、独立クラス `.stale-pr-callout` と `container-type: inline-size` / `min-width: 0` / `overflow-wrap: anywhere` を適用する。

### 5.2 表示位置・文言・リンク・アクセシビリティ

1. **ヘッダ異常バナー（`.health.attention`、`role="status"`）**：
   - `OverviewView.hasAnomalies` に `staleMergeablePrs.length > 0` を加える。
   - `view.staleMergeablePrs.length > 0` のとき、バナー内に以下を追加する。
     - 文言：`マージ可能なまま滞留しているプルリクエストが {count}件あります。`
2. **滞留 PR パネル（判断待ち `.callout` の直後、`#h-servers` の直前）**：
   - `view.staleMergeablePrs.length > 0` のときのみ描画する。
   - 要素構造：
     - `<section className="callout stale-pr-callout" aria-labelledby="h-stale-mergeable-prs">`
     - 見出し `<h2 id="h-stale-mergeable-prs" className="callout-title">マージ可能なまま滞留しているプルリクエスト</h2>`
     - リスト `<ul className="callout-list">` の各 `<li>` に以下を表示する：
       - プロジェクト名（`<span className="proj">{item.project}</span>`）
       - PR 番号とタイトル（`<span className="pr-title">PR #{item.number} {item.title}</span>`）
       - 滞留時間（`<span className="wait">{formatDuration(Math.round(item.staleMinutes * 60))} 滞留</span>`、既存の `formatDuration` を再利用）
       - 直接リンク：既存の `pullRequestLinkUrl(item.url)`（`frontend/web/src/state/decision-action-builders.ts`、`https?://` かつ非空ホストのみ許可）を通した安全な URL がある場合のみ、`<a className="view" href={safeUrl} target="_blank" rel="noopener noreferrer" aria-label={`${item.project} のプルリクエスト #${item.number} を GitHub で開く`}>PR #{item.number} を開く</a>` を描画する。URL が不正・空の場合はリンクを描画せずテキストのみとする。
   - アクセシビリティ：
     - バナーは既存 `role="status"` によりライブリージョン通知される。
     - パネルは `aria-labelledby` によるランドマークと `<ul><li>` 構造を持ち、外部リンクには PR 番号・プロジェクト名を含む一意な `aria-label` を付与してスクリーンリーダーで複数行を識別可能にする。

---

## 6. セキュリティ・LAN/Tailscale/VPN 互換・`aislop` 400 行上限への分割方針

### 6.1 セキュリティと秘密情報非露出

- **認証情報の非保持**：`gh` 実行は `gh` 自身の認証へ委ね、backend の設定・メモリ・ログ・proto 応答へ GitHub トークンや認証ヘッダを持ち込まない。
- **コマンドインジェクション防止**：`Command::new(&self.gh_program)` の引数配列のみを使い、シェルは一切起動しない。
- **ログ・応答の最小化**：`gh` の `stderr` は `Stdio::null()`、`stdout` 生本文はログへ出さない。proto 応答には公開 PR メタデータ（`server_id`, `project`, `number`, `url`, `title`, `goal_id`, `mergeable_since`）のみを含め、ローカル `cwd` や生 GraphQL 応答は含めない。
- **XSS / 不正スキーム防止**：Web 側の PR リンクは既存 `pullRequestLinkUrl` で `http://` / `https://` 絶対 URL 以外を拒否する（`javascript:` や相対パスを遮断）。

### 6.2 LAN / Tailscale / VPN 互換

- ブラウザは既存の Next.js BFF → gRPC `TaktDashService`（`GetOverview` / `WatchState` SSE）のみと通信し、GitHub へ直接通信しない。追加ポート・追加 CORS・ブラウザ側トークンは不要。
- Remote / Unknown 接続先ではローカル `gh` を 0 回に制限するため、Tailscale / VPN 越しのマルチホスト構成でも他ホストの `cwd` をローカル参照する事故が起きない。

### 6.3 `aislop` 400 行上限への分割方針

`origin/main` の現行行数を実測した結果、関連する主要 TypeScript ファイルはいずれも 400 行上限直前（397〜400 行）である。

| ファイル | 現行行数 | 分割・抑制方針 |
| --- | --- | --- |
| `frontend/web/src/state/restore-state.ts` | **400 行** | 新規デコーダ `toStaleMergeablePullRequest` と既存 `toPullRequest` を `frontend/web/src/state/pull-request.ts`（現行 46 行）へ集約し、`restore-state.ts` を **390 行以下**に減らしたうえで呼び出し 1 行のみ追加する |
| `frontend/web/src/components/overview-content.tsx` | **398 行** | 滞留 PR パネルを新規 **`frontend/web/src/components/stale-mergeable-prs-section.tsx`** へ分離し、`overview-content.tsx` は import と 1 行レンダリング（必要に応じて `.health.attention` を小コンポーネント化）で **400 行以下**を厳守する |
| `frontend/web/src/state/dashboard.ts` | **397 行** | 滞留 PR のビュー変換・ソート（`buildStaleMergeablePrViews`）を **`frontend/web/src/state/pull-request.ts`**（または新規 `stale-mergeable-prs.ts`）へ配置し、`dashboard.ts` の差分を最小化して **400 行以下**を維持する |
| `backend/src/pull_request.rs` | 99 行 | 既存 `probe_pull_request_with` は維持し、GraphQL 取得・JSON 解析・`is_mergeable` 判定・`MergeablePrTracker` 状態遷移器は新規 **`backend/src/mergeable_pr.rs`**（250 行目安）へ独立させる |
| `backend/src/poller.rs`（736 行） / `poller_cycle.rs`（552 行） / `store.rs`（680 行） / `config.rs`（791 行） | 400 行超既存 | ロジックを直接増やさず、`mergeable_pr.rs` の純粋関数・型への委譲（数行の配線のみ）に留める |

---

## 7. テスト計画（RED テスト入口）

### 7.1 Backend 単体・結合テスト（Rust）

1. **GraphQL 応答解析とマージ可能判定の誤検知防止テスト（`backend/src/mergeable_pr.rs`）**：
   - 全 6 条件（`OPEN`, `isDraft: false`, `MERGEABLE`, `CLEAN`, 未解決スレッド 0 件, `statusCheckRollup.state == SUCCESS`）成立時のみ `is_mergeable == true`。
   - Draft PR、`CONFLICTING` / `UNKNOWN`、`BEHIND` / `BLOCKED` / `DIRTY` / `UNSTABLE`、未解決スレッド 1 件、`reviewThreads.pageInfo.hasNextPage == true`（フェイルクローズ）、`statusCheckRollup == null` / `PENDING` / `FAILURE` / `ERROR`、`CLOSED` / `MERGED`、JSON 破損・`errors` 配列ありのすべてで `false` / 失敗となること。
2. **状態遷移テスト（`MergeablePrTracker`）**：
   - 初回観測で `mergeable_since = t0`、同一 `head_oid` の再観測で `mergeable_since` が `t0` のまま進まないこと。
   - `t0 + 29m` は非滞留、`t0 + 30m`（閾値境界）で滞留投影に現れること。
   - `head_oid` 変更時に `mergeable_since` が新観測時刻へリセットされること。
   - 一度 `is_mergeable == false` または一覧から消失（マージ/クローズ）した後に再出現した場合、旧起点が復活しないこと。
   - `gh` 失敗 1〜2 回は既存追跡を維持し、3 回連続失敗で全件フェイルクローズ破棄されること。
   - `evict_closed` 呼び出し時は `gh` 失敗中でも該当 PR が即時削除されること。
   - 再起動相当（空のトラッカー）では初回観測時刻が起点になり過去時刻を捏造しないこと。
3. **Poller / gRPC 結合テスト（偽 `gh` バイナリ使用、`backend/tests/issue_135_stale_mergeable_pr_test.rs`）**：
   - `ServerHost::Local` で偽 `gh` が `CLEAN` PR を返し、固定時刻を 30 分進めると `GetOverview` / `WatchState` の `stale_mergeable_prs` に現れること（`StoreSignature` が閾値跨ぎを検知すること）。
   - `ServerHost::Remote` / `Unknown` では偽 `gh` が 0 回起動で `stale_mergeable_prs` が空であること（#281 / #498 厳守）。
   - 設定 `thresholds.mergeablePrStaleMinutes` の既定値（30）およびカスタム値が `AnomalyThresholds.mergeable_pr_stale_minutes` へ反映されること。
   - プロジェクト削除・`Local → Remote` 切替時に滞留 PR が即座に消えること。

### 7.2 Frontend 単体テスト（TypeScript）

1. **寛容復元・旧 backend 互換テスト（`frontend/web/test/state/pull-request.test.ts`・`restore-state.test.ts`）**：
   - 旧 backend 応答（`staleMergeablePrs` 欠落、`thresholds.mergeablePrStaleMinutes` 欠落）がエラーなく `[]` および既定値 `30` へ復元されること。
   - `staleMergeablePrs` ありの JSON / proto 双方で `mergeableSince` が `Date` として復元され、不正要素は安全に検証されること。
2. **概要画面表示・アクセシビリティ・リンク安全性テスト（`frontend/web/test/components/`）**：
   - 滞留 PR 0 件時はバナー・パネルを描画せず、上部タイルは 3 枚のままであること。
   - 滞留 PR 1 件以上時は `.health.attention` に件数文言が出て、`.stale-pr-callout` にプロジェクト名・PR 番号・タイトル・滞留時間・`target="_blank" rel="noopener noreferrer"` の直接リンクが描画されること。
   - `url` が `javascript:alert(1)` や相対パスのときは `<a>` を描画せずテキスト表示へフェイルクローズすること。
3. **E2E レイアウト回帰確認**：
   - `e2e/tests/overview-layout.spec.ts`（幅 375px〜2560px、タイル 3 枚固定、横はみ出しゼロ）が全件緑であることを実装 PR で確認する。
