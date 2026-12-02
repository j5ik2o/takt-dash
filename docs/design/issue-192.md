# issue #192 設計：サーバーカードへのホスト負荷（CPU 使用率・メモリ使用量・load average）表示

対象の issue：[j5ik2o/takt-dash#192](https://github.com/j5ik2o/takt-dash/issues/192)
照合基点：`origin/main` `83ee069`
一次確認資料：
- issue 本文：`j5ik2o/takt-dash#192`（2026-11-17 障害の経緯・対応方針・受け入れ条件・範囲外）
- proto 契約：`proto/taktdash.proto`（`Server` L163-175、`DashboardState` L450-460、`WatchState` L45-46）
- Backend 実装：`backend/Cargo.toml`、`backend/src/domain.rs`（`ServerHost` L144-181）、`backend/src/config.rs`（`Config.server_hosts` L74-105、`parse_server_host` L706-748）、`backend/src/store.rs`（`StateStore` L149-468）、`backend/src/poller.rs`、`backend/src/poller_cycle.rs`（`read_cycle_once_on` L52-518）、`backend/src/poller_signature.rs`（`StoreSignature` L28-106）、`backend/src/grpc/assembly.rs`（`assemble_servers` L31-57、`assemble_state_for` L229-252）、`backend/src/grpc/mapping.rs`、`backend/src/grpc/mod.rs`（`WATCH_RESEND_INTERVAL` L87）
- Frontend 実装：`frontend/web/src/components/overview-content.tsx`（L218-259）、`frontend/web/src/components/live-overview.tsx`、`frontend/web/app/api/state/route.ts`、`frontend/web/src/grpc/public-projection.ts`、`frontend/web/src/state/dashboard.ts`、`frontend/web/src/state/restore-state.ts`、`frontend/web/src/state/proto-values.ts`、`frontend/web/src/state/format.ts`、`frontend/web/app/globals.css`（L402-439）、`frontend/cli/src/render.rs`
- CI / ゲート：`.github/workflows/ci.yml`（`ubuntu-latest`）、`Makefile`（`make done`・`cargo llvm-cov --fail-under-lines 80`・`c8 --lines 80`）

---

## 1. 背景と目的

2026-11-17 の障害では、backend が動作する Mac mini の load average が 53 まで上昇し、共有 daemon が CPU 約 200% で空転していた。taktDash の定期読み取りはタイムアウトで失敗したが、概要画面のサーバーカードは「応答なし」と表示するだけでホストの逼迫が分からず、takt-mcp 側の異常かホスト過負荷かを画面から切り分けられなかった。

本設計は、backend が動作するローカルホスト（Mac mini）の負荷指標（CPU 使用率・メモリ使用量・load average・論理コア数・取得時刻）を定期読み取りサイクルごとに 1 回・読み取り専用・極低負荷で取得し、gRPC / SSE を経由して概要画面のサーバーカードへ表示する仕組みを定義する。

### 対象範囲と範囲外

- **対象**：
  - backend と同一ホスト（`fileHost: "local"`）の負荷取得と状態公開。
  - 概要画面のサーバーカードへの現在値・取得時刻・高負荷強調・取得失敗フォールバックの表示。
  - 異常水準時の概要上部バナーでの通知。
- **範囲外（本 issue では実装しない）**：
  - DGX Spark など backend が動作していないリモートホストの負荷取得。
  - 負荷の履歴保存（SQLite 蓄積）および時系列グラフ表示。
  - サイドバーへの負荷数値表示（幅が狭いため概要画面のサーバーカードのみを対象とする）。

---

## 2. 既存コードの一次確認と設計上の前提

1. **`proto/taktdash.proto` の `Server` と `DashboardState`**：
   - `message Server`（L163-175）は `1..=5`, `6 (reserved "concurrency")`, `7 (write_only)` を使用しており、**次の空きフィールド番号は `8`**。
   - `GetOverview`（`returns (DashboardState)`）、`GetProjects`、`GetPendingDecisions`、`GetActivity`、`WatchState`（`returns (stream DashboardState)`）のすべてが `DashboardState.servers` を共有し、組み立ては `backend/src/grpc/assembly.rs::assemble_state_for` の 1 箇所に集約されている。
2. **ローカル / リモートの権威判定（issue #281）**：
   - `backend/src/config.rs:76-78, 571-577` と `backend/src/domain.rs:144-181` により、`mcpServers` の各エントリは `fileHost` から `ServerHost::{Local, Remote(RemoteHost), Unknown}` へ解決され、`Config.server_hosts: BTreeMap<String, ServerHost>` に保持されている。
   - `domain.rs:146-147` は「省略された所属は `Unknown` とし、ローカルのファイルを読まない安全側へ倒す。ループバック URL・cwd の一致・輸送の種類・表示用の `kind`・`writeServer` を所属の根拠にしない」と規定している。
   - 現状 `StateStore` は `servers: BTreeMap<String, ServerMeta>` のみを保持し、`server_hosts` は `Project.host` 経由でしか持っていない（プロジェクト 0 件のサーバーや `write_only` サーバーでは `StateStore` から直接 `ServerHost` を引けない）。
3. **定期読み取りサイクルと `WatchState` 配信**：
   - `backend/src/poller_cycle.rs::read_cycle_once_on` が 1 サイクルごとに設定を再読み込みし、各プロジェクトを並列読み取りし、末尾で `StoreSignature::capture` の前後比較を行って変化があれば `self.changes.send(())` を送る。
   - `backend/src/grpc/mod.rs:87` の `WATCH_RESEND_INTERVAL` は 15 秒であり、状態変化がなくても 15 秒ごとに `assemble_state_for` で最新状態が再配信される。
4. **Web の投影・復元・公開境界**：
   - `frontend/web/app/api/state/route.ts:18-19` および `frontend/web/src/grpc/client.ts:178-210` は `toPublicState`（`frontend/web/src/grpc/public-projection.ts`）を通して `publicProjectionVersion !== 1` の `Run` を縮退させる。`Server` は自由文を持たない構造化メタデータであり、本件で追加する `HostLoad` も純粋な数値・enum・タイムスタンプのみで構成するため、`toPublicState` の縮退対象外として安全に通過する。
   - SSE の JSON は `frontend/web/src/state/restore-state.ts::toServer` で内部型 `DashboardServer` へ復元され、`frontend/web/src/state/dashboard.ts::buildOverviewView` を経て `frontend/web/src/components/overview-content.tsx:218-259` の `.server-line` に描画される。
5. **CLI と CI 制約**：
   - `frontend/cli/src/render.rs:40-53` と `frontend/cli/src/tests/fixtures.rs` は `proto::v1::Server` を参照・構築しているため、proto フィールド追加時は CLI フィクスチャも追随する（CLI の表示拡張自体は本 issue の必須対象外だがコンパイル互換を維持する）。
   - GitHub Actions の `done` ジョブは `ubuntu-latest`（Linux）で `make done` を実行し、`cargo llvm-cov -p takt-dash-backend --fail-under-lines 80` と `c8 --lines 80` を強制する。

---

## 3. ローカルサーバーの判定規則（誤紐付け防止）

リモートサーバー（DGX Spark 等）や所属未宣言のサーバーに Mac mini の負荷を誤って表示しないため、issue #281 と同一のフェイルクローズ原則を適用する。

| `Config.server_hosts.get(server_id)` | `Server.host_load` の出力 | 理由 |
| --- | --- | --- |
| `Some(ServerHost::Local)` | `Some(HostLoad)`（取得成功なら `OK`、失敗なら `UNAVAILABLE`） | 設定で明示的にローカル所属と宣言されたサーバーのみに紐付ける |
| `Some(ServerHost::Remote(_))` | `None`（省略） | リモートホストに backend のローカル負荷を載せてはならない |
| `Some(ServerHost::Unknown)` / `None` | `None`（省略） | `fileHost` 省略・未登録は安全側へ倒し、推測で紐付けない |

### 判定上の追加不変条件

- **推測の禁止**：表示用の `kind`（`"Mac mini"` 等）、`server_id` の命名、ループバック URL、プロジェクトの `cwd` の存在有無をローカル判定の根拠にしない。
- **`StateStore` での保持**：`StateStore` に `server_hosts: BTreeMap<String, ServerHost>` を保持し、`poller_cycle.rs` で設定再読み込みのたびに `store.set_server_hosts(config.server_hosts.clone())` で同期する。設定変更で `Local` → `Remote`/`Unknown` になった場合、次の投影から即座に `host_load = None` となり残留しない。
- **複数 `Local` サーバー ID の扱い**：同一 Mac mini 上で複数の `mcpServers` エントリが `fileHost: "local"` を持つ場合（例：読み取り用 HTTP と書き込み用 stdio）、ホスト負荷の採取は **1 サイクルに 1 回だけ** 行い、その結果を `ServerHost::Local` に該当するサーバーへ共有投影する。
- **takt-mcp 障害時との独立性**：ホスト負荷の採取は、プロジェクトの takt-mcp 読み取り成否や `Server.connected`（`down`）状態とは完全に独立して毎サイクル実行する。これにより、Mac mini の過負荷で takt-mcp が応答不能（`down`）になっても、サーバーカードに最新のホスト負荷と高負荷警告が表示され、原因切り分けが可能になる。

---

## 4. ホスト負荷の取得方式とプラットフォーム抽象化

### 4.1 対象指標と定義

| 指標 | 型（内部） | 算出定義 |
| --- | --- | --- |
| CPU 使用率 | `Option<f64>`（`0.0..=100.0`） | 前回サイクルからの累積 CPU ticks 差分 `(Δuser + Δsystem + Δnice) / Δtotal * 100.0`。`Δtotal == 0` または巻き戻し時は `None`（未確定） |
| 実効メモリ使用量 | `u64`（バイト） | macOS Activity Monitor 準拠：`((internal_page_count - purgeable_count) + wire_count + compressor_page_count) * page_size`（`memory_total_bytes` で上限クランプ） |
| 物理メモリ総量 | `u64`（バイト） | `hw.memsize` |
| メモリ使用率 | 導出値（`f64`） | `memory_used_bytes / memory_total_bytes * 100.0`（`memory_total_bytes == 0` なら `0.0`） |
| load average | `(f64, f64, f64)` | 1 分・5 分・15 分（POSIX `getloadavg`） |
| CPU 論理コア数 | `u32` | `hw.logicalcpu`（取得不能時は `hw.ncpu` へフォールバック） |
| 取得時刻 | `DateTime<Utc>` | サンプル取得（または試行）時点の UTC 時刻 |

> **macOS メモリ算出式の選定理由（`top` の `PhysMem used` との差異）**：
> 実機 macOS での一次確認（`hw.memsize = 64 GiB`、`page_size = 16384 B`）では、`top` の `PhysMem used`（`active + inactive + wired + compressor`）は OS が即座に解放可能なファイルキャッシュ（`File-backed pages`）を含むため、平常時でも 95% 前後（例：`62G / 64G`）を示す。これを異常判定に使うと平常時から誤報し続ける。
> 一方、Activity Monitor の「使用済みメモリ」式（`App Memory (Anonymous - Purgeable) + Wired + Compressed`）はファイルキャッシュを除外した実効的なメモリ圧迫度を表し（同実測で `35.7 GiB / 64.0 GiB = 55.7%`）、異常閾値（90%）が実運用で正しく機能する。

### 4.2 取得方式の比較と選定

| 方式 | 採否 | 理由 |
| --- | --- | --- |
| **A. macOS カーネル API 直接呼び出し（`libc` + Darwin `libSystem` の Mach `host_statistics` / `host_statistics64`）** | **採用** | 外部プロセス（`fork`/`exec`）を一切起動せずマイクロ秒単位で完結。load average 53 のような極限過負荷時でもプロセス生成待ち・`EAGAIN`・タイムアウトを起こさない。プロセス一覧・引数・環境変数を一切触らない。新規依存は `Cargo.lock` 既存の `libc` のみ（`[target.'cfg(target_os = "macos")'.dependencies]`）。 |
| B. `sysctl` + `vm_stat` サブプロセス起動 | 不採用 | macOS には `sysctl kern.cp_time` が存在しない（一次確認済み：`sysctl: unknown oid 'kern.cp_time'`）ため CPU 使用率が取れない。また高負荷時の子プロセス起動自体が遅延・失敗要因になる。 |
| C. `top -l 2 -n 0` 外部コマンド | 不採用 | サンプリングに 1 秒以上ブロックしプロセス走査コストも高く、高負荷時にタイムアウトしやすい。 |
| D. `sysinfo` クレート導入 | 不採用 | 依存ツリーが増大し、macOS メモリ算出式の透明性・制御性が低下する。 |

### 4.3 macOS 固有実装の詳細（`backend/src/host_load/macos.rs`）

`#[cfg(target_os = "macos")]` 配下の薄い FFI 境界に `unsafe` を閉じ込め、純粋な計算ロジックはプラットフォーム非依存モジュール（`backend/src/host_load/mod.rs`）へ分離する。

1. **load average**：`libc::getloadavg(buf.as_mut_ptr(), 3)`（戻り値 `< 3` または非有限値なら失敗）。
2. **CPU 論理コア数・物理メモリ総量**：`libc::sysctlbyname` で `hw.logicalcpu`（失敗時は `hw.ncpu`）と `hw.memsize` を取得（`0` は失敗）。
3. **ページサイズ**：`libc::sysconf(libc::_SC_PAGESIZE)`（`<= 0` は失敗）。
4. **CPU 累積 ticks**：Darwin `libSystem` の `mach_host_self()` + `host_statistics(host, HOST_CPU_LOAD_INFO, ...)` で `[user, system, idle, nice]`（`[u32; 4]`）を取得。
5. **仮想メモリ統計**：`host_statistics64(host, HOST_VM_INFO64, ...)` で `vm_statistics64_data_t`（`internal_page_count`, `purgeable_count`, `wire_count`, `compressor_page_count`）を取得。
6. **Mach ポート解放**：`mach_host_self()` で取得したポートは、成否に関わらず `mach_port_deallocate(mach_task_self(), host)` で確実に解放し、ポートリークを防ぐ。
7. **初回サイクルの CPU 使用率**：
   - `Poller` 構築時にサンプラのベースライン CPU ticks を 1 回だけ採取しておく（失敗時は無視して次回に委ねる）。
   - 最初の `read_cycle_once` で採取する時点で既にベースラインとの差分が取れるため、起動直後の初回表示から CPU 使用率が表示可能になる。
   - もしベースライン採取に失敗していた場合や `Δtotal == 0` の場合でもエラーにはせず、`cpu_usage_percent = None` として load average とメモリ使用量を正常表示する（次サイクルから CPU 使用率も埋まる）。
   - `u32` ticks カウンタのラップアラウンドには `wrapping_sub` を使用し、合計差分が 0 のときは `None` を返す。

### 4.4 プラットフォーム抽象化と Linux CI 互換

```rust
// backend/src/host_load/mod.rs（プラットフォーム非依存・safe Rust）

/// 生のカーネル統計から取り出した中間スナップショット（テストで直接注入可能）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawHostMetrics {
  pub cpu_ticks:               Option<CpuTicks>,
  pub memory_used_bytes:       u64,
  pub memory_total_bytes:      u64,
  pub load_avg:                [f64; 3],
  pub cpu_logical_cores:       u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTicks {
  pub user:   u32,
  pub system: u32,
  pub idle:   u32,
  pub nice:   u32,
}

/// ホスト負荷の採取口。本番は macOS カーネル実装、非 macOS は Unsupported 実装、テストはフェイク実装を差し込む。
pub trait HostLoadSampler: Send {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError>;
}
```

- **Linux CI（`ubuntu-latest`）での動作**：
  - `#[cfg(not(target_os = "macos"))]` では `UnsupportedHostLoadSampler`（常に `Err(HostLoadError::UnsupportedPlatform)`）を既定実装としてコンパイルする。
  - 計算（`compute_cpu_usage_percent`、`compute_memory_used_bytes`、`evaluate_host_load_level`）、フォールバック（`HostLoadCollector::sample_at`）、`StateStore` / `Poller` / `gRPC` 統合テストはすべてプラットフォーム非依存コードとして Linux CI で実行・検証される。
  - `macos.rs` は `#[cfg(target_os = "macos")]` のため Linux CI の `cargo llvm-cov --fail-under-lines 80` 母数に影響せず、非依存モジュールの高カバレッジにより 80% 基準を安定して満たす。

### 4.5 失敗時フォールバックと読み取りサイクルからの分離

- ホスト負荷採取が失敗した場合（権限・カーネルエラー・異常値・非対応 OS など）：
  - `tracing::warn!` に構造化ログ（エラー種別のみ、秘密情報なし）を記録する。
  - `StateStore` には `HostLoadSample::Unavailable { sampled_at }` を記録する（前回の古い成功値を黙って残し続けないことで、負荷取得が止まっている事実を利用者へ隠さない）。
  - **読み取りサイクル（`read_cycle_once_on`）は絶対にエラー終了させない**。プロジェクト読み取り・出来事記録・`WatchState` 通知は通常どおり完走する。
- カーネル API 直接呼び出しは非ブロッキングかつマイクロ秒単位で完了するため、外部コマンドのようなタイムアウト監視やプロセス強制終了の複雑さは不要である（将来の拡張でブロッキング I/O が入る場合も `HostLoadSampler` 境界で閉じられる）。

---

## 5. `proto/taktdash.proto` 契約と前後方互換性

### 5.1 追加定義

`proto/taktdash.proto` に以下を追加し、`make proto-gen` で `frontend/web/src/proto/taktdash.ts` を再生成する。

```protobuf
// ホスト負荷の取得状態を表す（issue #192）。
enum HostLoadStatus {
  HOST_LOAD_STATUS_UNSPECIFIED = 0;  // 未指定・未知の値（旧 backend 互換）
  HOST_LOAD_STATUS_OK = 1;           // 取得成功
  HOST_LOAD_STATUS_UNAVAILABLE = 2;  // ローカルホストだが取得に失敗した
}

// ホスト負荷の異常水準を表す（issue #192）。
enum HostLoadLevel {
  HOST_LOAD_LEVEL_UNSPECIFIED = 0;  // 未判定（取得失敗時・旧 backend 互換）
  HOST_LOAD_LEVEL_NORMAL = 1;       // 正常
  HOST_LOAD_LEVEL_HIGH = 2;         // 高負荷（異常水準）
}

// backend が動作するローカルホストの負荷スナップショット（issue #192）。
// 秘密情報やプロセス情報を含まないシステム全体の数値指標と取得時刻のみを持つ。
message HostLoad {
  HostLoadStatus status = 1;                 // 取得状態（OK / UNAVAILABLE）
  google.protobuf.Timestamp sampled_at = 2;  // 負荷を取得（または試行）した時刻
  HostLoadLevel level = 3;                   // 異常水準の判定結果（NORMAL / HIGH）
  optional double cpu_usage_percent = 4;     // CPU 使用率（0.0〜100.0%。初回など未確定時は省略）
  optional uint64 memory_used_bytes = 5;     // 実効メモリ使用量（バイト。App + Wired + Compressed）
  optional uint64 memory_total_bytes = 6;    // 物理メモリ総量（バイト）
  optional double load_avg_1m = 7;           // load average（1分）
  optional double load_avg_5m = 8;           // load average（5分）
  optional double load_avg_15m = 9;          // load average（15分）
  optional uint32 cpu_logical_cores = 10;    // CPU 論理コア数（load average 異常判定の基準）
}
```

`message Server` にフィールド 8 を追加する：

```protobuf
message Server {
  string server_id = 1;                        // 識別子
  string name = 2;                             // 名前
  string kind = 3;                             // 表示用の機種ラベル（"Mac mini" など）
  bool connected = 4;                          // 応答の有無
  google.protobuf.Timestamp last_read_at = 5;  // 最後に読めた時刻
  bool write_only = 7;                         // 書き込み専用（読み取りプロジェクトを持たず、書き込み先としてだけ使われる）
  optional HostLoad host_load = 8;             // ローカルホスト（fileHost: "local"）の負荷。リモート・未宣言サーバーでは省略する。

  reserved 6;
  reserved "concurrency";
}
```

### 5.2 前後方互換マトリクス

| backend | 旧 Web / BFF / CLI | 新 Web / BFF / CLI |
| --- | --- | --- |
| 旧 backend（field 8 なし） | 従来表示 | `hostLoad === undefined` → 負荷欄を非表示（既存表示と完全一致） |
| 新 backend（リモート / `Unknown` サーバー：`host_load = None`） | 従来表示 | `hostLoad === undefined` → 負荷欄を非表示（誤紐付けゼロ） |
| 新 backend（ローカルサーバー：`status = OK`） | unknown field 8 を無視し従来表示 | CPU・メモリ・load average・取得時刻を表示。`level = HIGH` なら異常強調 |
| 新 backend（ローカルサーバー：`status = UNAVAILABLE`） | unknown field 8 を無視し従来表示 | 「ホスト負荷を取得できません」を表示 |
| 将来の未知 enum 値（`status` / `level`） | 無視 | 寛容デコードで `UNSPECIFIED (0)` へフォールバックし、画面復元を落とさない |

### 5.3 `publicProjectionVersion` 境界との関係

`frontend/web/src/grpc/public-projection.ts::toPublicState` は `Run` の自由文・ログ保護境界であり、`Server` 自体は変換対象外である。`HostLoad` は自由文やエラー文字列を一切持たず（数値・固定 enum・タイムスタンプのみ）、`toPublicState` を通過しても秘密情報や未検証テキストが漏洩しないことを設計上の不変条件とする。

---

## 6. `StateStore`・`Poller`・`StoreSignature`・gRPC 組み立て

### 6.1 `StateStore`（`backend/src/store.rs`）

- `StoreInner` に以下を追加する：
  - `server_hosts: BTreeMap<String, ServerHost>`（`set_server_hosts` で更新、`server_hosts()` で取得）
  - `host_load: Option<HostLoadSample>`（`set_host_load` で更新、`host_load()` で取得）
- `StateStore::new` の既存シグネチャ破壊を最小限にするため、`server_hosts` は空（全サーバー `Unknown` の安全側既定値）で初期化し、起動時（`main.rs`）および毎サイクル（`poller_cycle.rs`）で `set_server_hosts(config.server_hosts.clone())` を呼ぶ。

### 6.2 `Poller`（`backend/src/poller.rs`, `poller_cycle.rs`）

- `Poller` に `host_load: HostLoadCollector`（内部に `Box<dyn HostLoadSampler>` と前回 `Option<CpuTicks>` を保持）を持たせ、テスト用の注入メソッド `pub fn with_host_load_sampler(mut self, sampler: Box<dyn HostLoadSampler>) -> Self` を用意する。
- `read_cycle_once_on` 内での実行位置：
  - 設定再読み込み・`store.set_servers(...)`・`store.set_server_hosts(config.server_hosts.clone())` の直後、またはプロジェクト読み取り回収後に **1 サイクルにつき 1 回** `let sample = self.host_load.sample_at(Utc::now()); self.store.set_host_load(sample);` を実行する。
  - **推奨位置**：プロジェクト読み取りの回収後・`StoreSignature::capture` の直前。理由：① 初回サイクルで `Poller` 構築時ベースラインから十分な経過時間（プロジェクト読み取り所要時間）が確保され CPU 差分が安定しやすい、② すべてのプロジェクトが失敗・タイムアウトしても必ず到達する位置にある。
  - なお、設定に `ServerHost::Local` のサーバーが 1 つも無い場合は、不要なカーネル呼び出しを省いて `set_host_load(None)` とすることもできる（あるいはローカルが 0 台なら `assemble_servers` でそもそもどのサーバーにも付かないため、採取自体をスキップするのが最も低負荷）。**`config.server_hosts.values().any(ServerHost::is_local)` が真のときだけ採取し、偽なら `store.set_host_load(None)` にクリアする**。

### 6.3 `StoreSignature`（`backend/src/poller_signature.rs`）

- ホスト負荷の数値は毎サイクル微小に変動するため、生の数値を `StoreSignature` に入れると毎サイクル `changes.send(())` が発火して不要な SSE 配信が増え、既存の「内容不変サイクルで通知しない」契約とも衝突する。
- 一方、`NORMAL ↔ HIGH` の異常遷移や `OK ↔ UNAVAILABLE` の取得状態遷移、`server_hosts` の変更は即座に画面へ伝える必要がある。
- したがって、`StoreSignature` には以下のみを含める：
  - `server_hosts: BTreeMap<String, ServerHost>`
  - `host_load_state: Option<(HostLoadStatus, HostLoadLevel)>`（数値・`sampled_at` は除外）
- これにより：
  - 異常発生・異常解消・取得失敗・取得復帰・`fileHost` 変更時は **即座に `WatchState` へプッシュ配信** される。
  - 平常時の数値更新は既存の `WATCH_RESEND_INTERVAL`（15 秒）および他の状態変化・画面の `refreshRate` 要求に相乗りして自然に最新化される。

### 6.4 gRPC 組み立て（`backend/src/grpc/assembly.rs`, `mapping.rs`）

- `assemble_servers` に `server_hosts: &BTreeMap<String, ServerHost>` と `host_load: Option<&HostLoadSample>` を渡す。
- 各 `server_id` について `server_hosts.get(server_id).is_some_and(ServerHost::is_local)` が真のときのみ `host_load.map(mapping::host_load)` を `Server.host_load` へ設定し、偽のときは `None` を設定する。

---

## 7. 異常水準の閾値と UI 表示仕様

### 7.1 異常水準の最終閾値

issue #192 の目安（`load average > CPU コア数`）を踏まえ、以下の閾値を本設計で確定する。判定は backend の純粋関数 `evaluate_host_load_level` で行い、`HostLoad.level` として公開する。

| 指標 | 正常（`NORMAL`） | 高負荷・異常（`HIGH`） | 根拠 |
| --- | --- | --- | --- |
| **load average（1分 または 5分）** | `load_1m <= cpu_logical_cores` かつ `load_5m <= cpu_logical_cores` | `load_1m > cpu_logical_cores` **または** `load_5m > cpu_logical_cores` | 実行待ちキューが論理コア数を超過し CPU 競合が発生している状態。15分平均は回復後も長く残るため単独トリガーにしない。 |
| **CPU 使用率（%）** | `< 90.0%`（または未確定 `None`） | `>= 90.0%` | サイクル平均 90% 以上は持続的な CPU 飽和を示す。 |
| **メモリ使用率（%）** | `< 90.0%` | `>= 90.0%` | ファイルキャッシュ除外の実効メモリ使用量で 90% 以上はコンプレッサ・スワップ逼迫の危険域。 |

- 上記 3 条件のうち **1 つ以上** を満たせば `HOST_LOAD_LEVEL_HIGH`、いずれも満たさなければ `HOST_LOAD_LEVEL_NORMAL`。
- 取得失敗時（`HOST_LOAD_STATUS_UNAVAILABLE`）は `HOST_LOAD_LEVEL_UNSPECIFIED`。

### 7.2 Frontend 復元境界（`restore-state.ts` / `proto-values.ts`）

- `proto-values.ts` に `HOST_LOAD_STATUS`（`UNSPECIFIED: 0, OK: 1, UNAVAILABLE: 2`）と `HOST_LOAD_LEVEL`（`UNSPECIFIED: 0, NORMAL: 1, HIGH: 2`）を追加し、`ENUM_NAME_TO_NUMBER` にも登録する（`test/state/proto-values.test.ts` で生成コードと一致検査）。
- `restore-state.ts` に `toHostLoad(raw: unknown): HostLoad | undefined` を追加する：
  - `raw` が `undefined` / `null` / 非オブジェクトなら `undefined`。
  - `status` / `level` は `pullRequestStateFromWire` と同様の寛容デコード（未知文字列・未知数値は `UNSPECIFIED (0)` へフォールバック）。
  - `sampledAt` は既存の `toDate` で復元。
  - `cpuUsagePercent` / `loadAvg1m` / `loadAvg5m` / `loadAvg15m` は有限数かつ `>= 0` のみ受理（`NaN` / `Infinity` / 負数 / 非数値は `undefined` に倒す）。
  - `memoryUsedBytes` / `memoryTotalBytes` / `cpuLogicalCores` は proto JSON で文字列化され得る `uint64`（ts-proto の `toJSON` 仕様）にも対応し、非負の有限整数として安全にパースする。

### 7.3 概要画面サーバーカード（`.server-line`）の表示仕様

`frontend/web/src/components/overview-content.tsx:221-257` の各 `.server-line` 内に、`.stale-note` と同様に `flex-basis: 100%` のホスト負荷行（`.host-load`）を配置する。

| ケース | 条件 | 表示内容 |
| --- | --- | --- |
| **1. 非表示（対象外・旧 backend）** | `server.hostLoad === undefined` または `status === UNSPECIFIED` | 負荷欄を描画しない（リモートサーバー・`Unknown`・旧 backend）。 |
| **2. 正常表示** | `status === OK` かつ `level !== HIGH` | `CPU 16.7%` ／ `メモリ 35.7 / 64.0 GiB (56%)` ／ `load 5.47 / 4.74 / 5.32（コア 14）` ／ `取得 10:03` |
| **3. 高負荷・異常強調** | `status === OK` かつ `level === HIGH` | サーバーカード（`.server-line`）に `.host-load-high` クラスを付与（左アクセント線＋警告背景）。負荷行の先頭に `<span className="host-load-alert" role="status">高負荷</span>` バッジを出し、閾値超過した個別指標にも `.metric-high` を付与。さらに概要上部の `.health.attention` バナーに `{server.name} のホスト負荷が高水準です。` を追加する。 |
| **4. 取得失敗表示** | `status === UNAVAILABLE` | `<p className="host-load host-load-unavailable" role="status">ホスト負荷を取得できません（10:03 時点）</p>`（`sampledAt` が無ければ時刻部分を省略）。サーバーの接続バッジ（動作中 / 接続中）は維持する。 |

#### 細部のフォーマット・アクセシビリティ規則

- **CPU 使用率**：小数第 1 位まで（例：`16.7%`）。初回など `cpuUsagePercent === undefined` のときは `CPU 計測中`。
- **メモリ使用量**：1024 進 GiB で小数第 1 位まで（例：`35.7 / 64.0 GiB (56%)`）。使用率は四捨五入整数 `%`。`memoryTotalBytes === 0` や欠損時は `メモリ 不明`。
- **load average**：1分・5分・15分を小数第 2 位固定で `/` 区切り（例：`load 5.47 / 4.74 / 5.32`）。論理コア数が存在すれば `（コア 14）` を併記。
- **取得時刻**：既存の `formatClock(sampledAt)`（JST `HH:MM`）で `取得 10:03` と表示し、`<time dateTime={sampledAt.toISOString()} title={formatDateTime(sampledAt)}>` で ISO 時刻と完全な JST 日時を提供する。
- **アクセシビリティ**：色だけで異常を伝えず、「高負荷」テキストラベルと `role="status"` を必ず併記する。コントラスト比は既存 `globals.css` の警告トークン（issue #312 で検証済みのコントラスト基準）に従う。

---

## 8. テスト計画と受け入れ条件

### 8.1 Backend 単体テスト（Linux CI / macOS 共通で実行）

1. **計算・異常判定（`backend/src/host_load/mod.rs`）**：
   - CPU ticks 差分計算：正常差分、0%（全 idle）、100%（idle=0）、`u32` ラップアラウンド（`wrapping_sub`）、`Δtotal == 0` 時の `None`、初回サンプル時の `None`。
   - 実効メモリ計算：`App (internal - purgeable) + wired + compressor` の正常計算、`purgeable > internal` 時の飽和減算（アンダーフロー防止）、`used > total` 時のクランプ。
   - 異常水準判定：
     - `load_1m == cores` → `NORMAL`、`load_1m > cores` → `HIGH`（境界値）
     - `load_5m > cores` → `HIGH`、`load_15m > cores` のみ → `NORMAL`
     - `cpu >= 90.0` → `HIGH`、`89.9` → `NORMAL`、`None` → `NORMAL`
     - `memory >= 90.0%` → `HIGH`、`89.9%` → `NORMAL`
2. **フォールバックとサイクル分離（`poller_cycle` / `host_load` テスト）**：
   - `HostLoadSampler` がエラーを返しても `read_cycle_once` が `Ok` で完走し、`StateStore` に `HostLoadSample::Unavailable` が記録されること。
   - 全プロジェクトの読み取りが失敗（`Unresponsive`）しても、ローカルサーバーの `host_load` が最新値で更新・公開されること。
3. **ローカル / リモート紐付けと設定変更（`assembly` / `poller` テスト）**：
   - `fileHost: "local"` サーバーにのみ `Server.host_load` が設定され、`Remote` および `Unknown`（未宣言）サーバーでは常に `None` になること。
   - 設定リロードで `Local` → `Remote` へ変わった際に `host_load` が即座に `None` へ落ちること。
   - `StoreSignature`：`NORMAL → HIGH`・`OK → UNAVAILABLE` で変化検知（`changes` 発火）され、正常時の数値微変動のみでは不要発火しないこと。
4. **macOS 実機テスト（`#[cfg(target_os = "macos")]`）**：
   - 実際の `MacOsHostLoadSampler` で `sample_raw()` が成功し、`cpu_logical_cores > 0`・`memory_total_bytes > 0`・`memory_used_bytes <= memory_total_bytes`・全 `load_avg` が非負有限数であることを検証。

### 8.2 Frontend 単体テスト（`npm --prefix frontend/web run test`）

1. **`restore-state.test.ts`**：
   - `hostLoad` あり（`OK` / `UNAVAILABLE` / `HIGH`）、`hostLoad` 省略（旧 backend / リモート）、`uint64` の文字列表現、未知 enum 値・`NaN` / 負数の安全なフォールバックを検証。
2. **`dashboard.test.ts`**：
   - `highLoadServers` の抽出と `hasAnomalies` への反映、`level !== HIGH` や `UNAVAILABLE` で誤って `highLoadServers` に入らないこと。
3. **`overview-content.test.ts`（またはコンポーネントテスト）**：
   - 正常表示（CPU・メモリ・load average・論理コア数・取得時刻）。
   - CPU 未確定時（「CPU 計測中」）。
   - 高負荷時（「高負荷」バッジ、`.host-load-high`、異常バナーの文言）。
   - 取得失敗時（「ホスト負荷を取得できません」＋取得試行時刻）。
   - リモート / `hostLoad === undefined` 時に負荷欄が出ないこと。

### 8.3 実機受け入れ照合手順

Mac mini 実機上で taktDash を起動し、同じ時刻にターミナルで以下を実行して画面表示と照合する：

1. **load average 照合**：`uptime`（および `sysctl -n vm.loadavg`）の 1分・5分・15分値が、サーバーカードの `load X.XX / Y.YY / Z.ZZ` と一致すること。
2. **CPU 論理コア数照合**：`sysctl -n hw.logicalcpu` が `（コア N）` と一致すること。
3. **CPU 使用率照合**：`top -l 2 -n 0 | grep "CPU usage"` の `100 - idle%` と同水準であること（サイクル平均と瞬間サンプルの窓差を考慮）。
4. **メモリ使用量照合**：`vm_stat` の `((Anonymous pages - Pages purgeable) + Pages wired down + Pages occupied by compressor) * page_size` および `sysctl -n hw.memsize` がサーバーカードの `使用量 / 総量 GiB (%)` と一致すること。
5. **ゲート通過**：`make done`（`proto-check`, `fmt`, `clippy`, `test`, `typecheck`, `lint`, `coverage`）が全項目成功すること。

---

## 9. セキュリティ・運用上の確認と実装影響範囲

### 9.1 セキュリティ・運用上の不変条件

- **秘密情報の非読み取り・非公開**：使用するカーネル API（`getloadavg`, `sysctlbyname`, `host_statistics`, `host_statistics64`）はシステム全体の数値統計のみを返し、プロセス一覧・コマンドライン引数・環境変数・トークン・ファイルパスを一切読まない。`HostLoad` proto にも自由文・エラー文字列を含めない。
- **ネットワーク経路の非破壊**：既存の gRPC (`DashboardState`) と Next.js BFF（RSC / `/api/state` SSE）の経路のみを使用するため、新規ポート・新規エンドポイント・Host/Origin 規則の変更はなく、LAN・Tailscale・SoftEther VPN からの利用を一切壊さない。

### 9.2 実装フェーズの変更予定ファイル一覧

- **Proto**：`proto/taktdash.proto`、`frontend/web/src/proto/taktdash.ts`（`make proto-gen`）
- **Backend**：
  - `backend/Cargo.toml`（macOS 限定の `libc = "0.2"` 追加）
  - `backend/src/host_load/mod.rs`（新規：型・計算・閾値判定・trait・collector・単体テスト）
  - `backend/src/host_load/macos.rs`（新規：`#[cfg(target_os = "macos")]` の FFI 実装）
  - `backend/src/lib.rs`、`backend/src/main.rs`
  - `backend/src/store.rs`、`backend/src/poller.rs`、`backend/src/poller_cycle.rs`、`backend/src/poller_signature.rs`
  - `backend/src/grpc/mapping.rs`、`backend/src/grpc/assembly.rs`
- **Frontend (Web)**：
  - `frontend/web/src/state/proto-values.ts`、`frontend/web/src/state/restore-state.ts`、`frontend/web/src/state/dashboard.ts`
  - `frontend/web/src/components/overview-content.tsx`、`frontend/web/app/globals.css`
  - `frontend/web/src/proto-contract.test.ts` および各単体テスト
- **Frontend (CLI)**：
  - `frontend/cli/src/tests/fixtures.rs`（`Server` 構造体リテラルへ `host_load: None` 追加）
