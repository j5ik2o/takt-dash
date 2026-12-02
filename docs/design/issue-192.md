# issue #192 設計：サーバーカードへのホスト負荷（CPU 使用率・メモリ使用量・load average）表示

対象の issue：[j5ik2o/takt-dash#192](https://github.com/j5ik2o/takt-dash/issues/192)
照合基点：`origin/main` `83ee069`
一次確認資料：
- issue 本文：`j5ik2o/takt-dash#192`（2026-11-17 障害の経緯・対応方針・受け入れ条件・範囲外）
- 設定例：`taktdash.config.example.json`（`mcpServers` と `servers` のキー構造・HTTP 読み構成）
- proto 契約：`proto/taktdash.proto`（`Server` L163-175、`DashboardState` L450-460、`WatchState` L45-46）
- Backend 実装：`backend/Cargo.toml`、`backend/src/domain.rs`（`ServerHost` L144-181）、`backend/src/config.rs`（`Config.server_hosts` L74-105、`parse_config` L570-631、`parse_server_host` L706-748）、`backend/src/store.rs`（`StateStore` L149-468）、`backend/src/poller.rs`、`backend/src/poller_cycle.rs`（`read_cycle_once_on` L52-518）、`backend/src/poller_signature.rs`（`StoreSignature` L28-106）、`backend/src/grpc/assembly.rs`（`assemble_servers` L31-57、`assemble_state_for` L229-252）、`backend/src/grpc/mapping.rs`、`backend/src/grpc/mod.rs`（`WATCH_RESEND_INTERVAL` L87）
- Frontend 実装：`frontend/web/src/components/overview-content.tsx`（398 行、L218-259）、`frontend/web/src/components/live-overview.tsx`、`frontend/web/app/api/state/route.ts`、`frontend/web/src/grpc/public-projection.ts`、`frontend/web/src/state/dashboard.ts`（397 行）、`frontend/web/src/state/restore-state.ts`（400 行）、`frontend/web/src/state/proto-values.ts`、`frontend/web/src/state/format.ts`、`frontend/web/app/globals.css`（L402-439）、`frontend/cli/src/render.rs`
- macOS SDK ヘッダ実測：`/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk/usr/include/mach/{vm_statistics.h,host_info.h}`、実機 `sysctl` / `top -l 1 -n 0` / `vm_stat` 同時刻計測
- CI / 品質ゲート：`.github/workflows/ci.yml`（`ubuntu-latest`）、`Makefile`（`make done`・`cargo llvm-cov --fail-under-lines 80`・`c8 --lines 80`）、`scripts/aislop-accepted.json`（`complexity/file-too-large`：limit 400 行・441 行超で検出）

---

## 1. 背景と目的

2026-11-17 の障害では、backend が動作する Mac mini の load average が 53 まで上昇し、共有 daemon が CPU 約 200% で空転していた。taktDash の定期読み取りはタイムアウトで失敗したが、概要画面のサーバーカードは「応答なし」と表示するだけでホストの逼迫が分からず、takt-mcp 側の異常かホスト過負荷かを画面から切り分けられなかった。

本設計は、backend が動作するローカルホスト（Mac mini）の負荷指標（CPU 使用率・メモリ使用量・load average・論理コア数・取得時刻）を定期読み取りサイクルごとに 1 回・読み取り専用・極低負荷で取得し、gRPC / SSE を経由して概要画面のサーバーカードへ表示する仕組みを定義する。

### 対象範囲と範囲外

- **対象**：
  - backend と同一ホスト（ローカル所属と判定されたサーバー）の負荷取得と状態公開。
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
2. **キー空間の分離（`mcpServers` ID と `servers` 表示 ID）**：
   - `backend/src/config.rs:570-587` および `taktdash.config.example.json` のとおり、設定ファイルでは `mcpServers`（`Config.servers` / `Config.server_hosts` のキー）と `servers`（`Config.server_meta` のキー、`assemble_servers` が反復する表示サーバー ID）が独立したマップとして定義される。
   - `fileHost` は `mcpServers.<id>.fileHost` に対して定義され、`ServerHost::{Local, Remote(RemoteHost), Unknown}` へ解決される（`config.rs:706-748`、`domain.rs:144-181`）。
   - HTTP 読み構成では、プロジェクトが `server: "mac-mini-read"`（HTTP 読み取り専用、`fileHost: "local"`）と `writeServer: "mac-mini"`（stdio 書き込み専用、`fileHost` 未宣言の場合あり）を参照し、`servers`（表示カード）には `"mac-mini"` のみ、または `"mac-mini"` と `"mac-mini-read"` の双方が並ぶ構成があり得る。単純な `server_hosts.get(display_server_id)` だけでは書き込み専用表示カード側で `host_load` が黙って欠落するため、§3 で明確な解決規則を定める。
3. **定期読み取りサイクルと `WatchState` 配信**：
   - `backend/src/poller_cycle.rs::read_cycle_once_on` が 1 サイクルごとに設定を再読み込みし、各プロジェクトを並列読み取りし、末尾で `StoreSignature::capture` の前後比較を行って変化があれば `self.changes.send(())` を送る。
   - `backend/src/grpc/mod.rs:87` の `WATCH_RESEND_INTERVAL` は 15 秒であり、状態変化がなくても 15 秒ごとに `assemble_state_for` で最新状態が再配信される。
4. **Web の投影・復元・公開境界とファイル行数制約**：
   - `frontend/web/app/api/state/route.ts:18-19` および `frontend/web/src/grpc/client.ts:178-210` は `toPublicState`（`frontend/web/src/grpc/public-projection.ts`）を通して `publicProjectionVersion !== 1` の `Run` を縮退させる。`Server` は自由文を持たない構造化メタデータであり、本件で追加する `HostLoad` も純粋な数値・enum・タイムスタンプのみで構成するため、`toPublicState` の縮退対象外として安全に通過する。
   - 既存の `overview-content.tsx`（398 行）・`restore-state.ts`（400 行）・`dashboard.ts`（397 行）は `aislop` の `complexity/file-too-large`（上限 400 行・441 行超で検出）に近接しているため、新規モジュール・コンポーネントへ分離する（§9.2）。
5. **CLI と CI 制約**：
   - `frontend/cli/src/render.rs:40-53` と `frontend/cli/src/tests/fixtures.rs` は `proto::v1::Server` を参照・構築しているため、proto フィールド追加時は CLI フィクスチャも追随する。
   - GitHub Actions の `done` ジョブは `ubuntu-latest`（Linux）で `make done` を実行し、`cargo llvm-cov -p takt-dash-backend --fail-under-lines 80` と `c8 --lines 80`、および `aislop` 検査を強制する。

---

## 3. ローカルサーバーの判定規則（キー空間整合・誤紐付け防止）

リモートサーバー（DGX Spark 等）や所属未宣言のサーバーに Mac mini の負荷を誤って表示せず、かつ HTTP 読み構成の表示サーバーカードで `host_load` が黙って欠落することも防ぐため、`assemble_servers`（`backend/src/grpc/assembly.rs`）における表示サーバー `server_id`（`Config.server_meta` のキー）のローカル判定を以下の **2 段フェイルクローズ規則**（純粋関数 `is_local_display_server(server_id, server_hosts, views) -> bool`）で定義する。

### 3.1 判定規則

1. **規則 1（`server_hosts` 直接照合・最優先）**：
   - `server_hosts.get(server_id)` が `Some(ServerHost::Local)` → **`true`（ローカル対象）**。
   - `server_hosts.get(server_id)` が `Some(ServerHost::Remote(_))` → **`false`（即座に除外。規則 2 へ進まない）**。
   - `server_hosts.get(server_id)` が `Some(ServerHost::Unknown)` または `None` → 規則 2 へ進む。
2. **規則 2（書き込み専用表示サーバーの読み取り先継承・フェイルクローズ）**：
   - 対象 `server_id` が書き込み専用表示サーバー（`server_projects` が空、かつ `views` の中に `view.write_server_id == server_id` を満たすプロジェクト集合 `W` が 1 件以上存在）である場合：
     - **`W` の全プロジェクトについて `view.host == ServerHost::Local` が成立する場合のみ `true`**。
     - `W` に 1 件でも `Remote(_)` または `Unknown` が混在する場合は **`false`（フェイルクローズ）**。
   - 上記以外（読み取りプロジェクトを持つが `server_hosts.get(server_id)` が `Unknown`/`None`、または読み取りも書き込みも持たない表示サーバー）→ **`false`**。

### 3.2 構成パターン別の解決結果

| 構成パターン | `servers` 表示 ID | `mcpServers` の `fileHost` | `projects` 参照 | 判定結果 |
| --- | --- | --- | --- | --- |
| stdio ローカル構成 | `mac-mini` | `mac-mini: "local"` | `server: "mac-mini"` | 規則 1 → **`true`** |
| HTTP 読み構成（読みカード） | `mac-mini-read` | `mac-mini-read: "local"` | `server: "mac-mini-read"`, `writeServer: "mac-mini"` | 規則 1 → **`true`** |
| HTTP 読み構成（書込専用カード・`fileHost` 省略） | `mac-mini` | `mac-mini-read: "local"`, `mac-mini`: 省略(`Unknown`) | `server: "mac-mini-read"`, `writeServer: "mac-mini"` | 規則 2（`W` 全件 `Local`）→ **`true`** |
| HTTP 読み構成（書込専用カード・混在） | `shared-writer` | `mac-mini-read: "local"`, `spark-read: "dgx"` | 両方から `writeServer: "shared-writer"` | 規則 2（`W` に `Remote` 混在）→ **`false`** |
| リモートサーバー | `dgx-spark` | `dgx-spark: "dgx-spark"` | `server: "dgx-spark"` | 規則 1 → **`false`** |
| `fileHost` 全面省略（旧設定） | `mac-mini` | すべて省略 (`Unknown`) | `server: "mac-mini"` | 規則 1/2 とも不成立 → **`false`** |
| ローカル読取→リモート書込（書込側 `fileHost` 省略） | `remote-writer` | `mac-mini-read: "local"`, `remote-writer`: 省略(`Unknown`) | `server: "mac-mini-read"`, `writeServer: "remote-writer"` | 規則 2 が `true` になり得るため、リモート書込サーバーには必ず `fileHost: "<host-id>"`（または `{ "remote": "<host-id>" }`）を明示宣言する |

### 3.3 判定上の追加不変条件

- **推測の禁止**：表示用の `kind`（`"Mac mini"` 等）、`server_id` の文字列、ループバック URL、プロジェクト `cwd` の実在有無をローカル判定の根拠にしない（`domain.rs:146-147` と同一原則）。
- **`StateStore` での保持と即時追随**：`StateStore` に `server_hosts: BTreeMap<String, ServerHost>` を保持し、起動時と毎サイクルで `set_server_hosts(config.server_hosts.clone())` を同期する。設定変更で `Local` → `Remote`/`Unknown` へ変わった場合、次の投影から即座に `host_load = None` となり残留しない。
- **採取スキップ条件の整合**：規則 1 または規則 2 が `true` になるのは `config.server_hosts.values().any(ServerHost::is_local)` が真のときに限られるため、ローカル所属の `mcpServers` エントリが 0 件なら採取自体をスキップし `store.set_host_load(None)` にクリアする。
- **複数ローカル表示サーバーの扱い**：同一 Mac mini 上で複数カードが `true` となる場合も、負荷採取は **1 サイクル 1 回だけ** 行い、同一スナップショットを共有投影する。
- **takt-mcp 障害時との独立性**：負荷採取はプロジェクト読み取りの成否や `Server.connected`（`down`）と独立して毎サイクル実行する。takt-mcp がタイムアウトして `down` になっても、最新負荷と高負荷警告を表示し原因切り分けを可能にする。
- **運用設定の推奨**：ローカル Mac mini の `mcpServers` エントリ（`mac-mini` と `mac-mini-read`）には明示的に `"fileHost": "local"` を記載することを推奨する。

---

## 4. ホスト負荷の取得方式とプラットフォーム抽象化

### 4.1 対象指標と実機実測によるメモリ定義の裏取り

| 指標 | 内部型 | 算出定義 |
| --- | --- | --- |
| CPU 使用率 | `Option<f64>`（`0.0..=100.0`） | 前回サイクルの累積 CPU ticks との差分 `(Δuser + Δsystem + Δnice) / Δtotal * 100.0`。初回サイクル・`Δtotal == 0` 時は `None`（未確定） |
| 実効メモリ使用量 | `u64`（バイト） | Activity Monitor 準拠：`((u64::from(internal_page_count).saturating_sub(u64::from(purgeable_count))) + u64::from(wire_count) + u64::from(compressor_page_count)) * page_size`（`memory_total_bytes` で上限クランプ） |
| 物理メモリ総量 | `u64`（バイト） | `sysctlbyname("hw.memsize")`（`u64`） |
| メモリ使用率 | 導出値（`f64`） | `memory_used_bytes / memory_total_bytes * 100.0`（`memory_total_bytes == 0` なら `0.0`） |
| load average | `[f64; 3]` | 1 分・5 分・15 分（POSIX `libc::getloadavg`） |
| CPU 論理コア数 | `u32` | `sysctlbyname("hw.logicalcpu")`（失敗時 `hw.ncpu`、いずれも `i32` から正値検証後 `u32` 変換） |
| 取得時刻 | `DateTime<Utc>` | サンプル取得（または試行）時点の UTC 時刻 |

#### 実機 Mac mini 同時刻実測による数値裏取り（2026-12-02 10:09 JST）

実機 Mac mini（`hw.logicalcpu = 14`、`hw.memsize = 68,719,476,736 B = 64.0 GiB`、`page_size = 16,384 B`）で `top -l 1 -n 0` と `vm_stat` を同時刻に計測した一次結果：

- **`top -l 1 -n 0`**：
  - `Load Avg: 8.85, 7.61, 6.43`
  - `CPU usage: 22.37% user, 16.31% sys, 61.31% idle`（非 idle 合計 `38.68%`）
  - `PhysMem: 58G used (4126M wired, 4382M compressor), 5501M unused.`
- **`vm_stat` との検算（すべて 1024 進 MiB / GiB）**：
  - `wired`: `264,071 * 16,384 = 4,326,539,264 B = 4,126.1 MiB` → `top` の `4126M wired` と一致
  - `compressor`: `280,431 * 16,384 = 4,594,581,504 B = 4,381.7 MiB` → `top` の `4382M compressor` と一致
  - `unused`: `(free 342,557 + speculative 9,204) * 16,384 = 5,763,252,224 B = 5,496.3 MiB` → `top` の `5501M unused` と一致（瞬間差のみ）
  - `top` の `PhysMem used`（ファイルキャッシュ込み）: `(active 1,628,073 + inactive 1,623,329 + wired 264,071 + compressor 280,431) * 16,384 = 62,191,271,936 B = 57.92 GiB (90.5%)` → `top` の `58G used` と一致
  - **本設計の採用式（Activity Monitor 準拠の実効メモリ使用量・ファイルキャッシュ除外）**：
    - `App Memory = (Anonymous 1,968,032 - Purgeable 11,117) * 16,384 = 32,062,095,360 B = 29.86 GiB`
    - `Wired = 4.03 GiB`、`Compressed = 4.28 GiB`
    - **合計 = `40,983,216,128 B = 38.17 GiB (59.6%)`**（`top` との差 `19.72 GiB` は `File-backed pages = 1,292,574` のページキャッシュ）

**設計判断と受け入れ条件との整合**：
- 上記実測のとおり、`top` の `PhysMem used` は OS が即座に解放可能なファイルキャッシュを含むため平常時（実効 59.6%）でも `58G / 64G (90.5%)` を示し、異常閾値（90%）の判定に使うと常時誤報する。
- そのため本システムは **Activity Monitor 準拠の実効メモリ使用量（`App + Wired + Compressed`）** を採用し、UI 上の項目名も「実効メモリ」ではなく既存用語に合わせつつ `title` 属性で「使用済みメモリ（App + Wired + Compressed、ファイルキャッシュ除く）」と明示する。
- issue #192 受け入れ条件の実機照合では、`load average` は `uptime` / `top`、`CPU 使用率` は `top` の `100 - idle%`（サイクル平均と瞬間窓の差を考慮）、メモリ使用量は `vm_stat` の `(Anonymous - Purgeable + Wired + Compressor) * page_size`（および `top` の `wired`/`compressor` 内訳・Activity Monitor「使用済みメモリ」）と一致することを検証する（§8.3）。

### 4.2 取得方式の比較と選定

| 方式 | 採否 | 理由 |
| --- | --- | --- |
| **A. macOS カーネル API 直接呼び出し（`libc` + `macos.rs` の最小限の手書き `extern "C"` / `#[repr(C)]` 宣言、`mach2` 追加なし）** | **採用** | 外部プロセス（`fork`/`exec`）を一切起動せずマイクロ秒単位で完結。load average 53 のような極限過負荷時でも `EAGAIN` やタイムアウトを起こさない。プロセス一覧・引数・環境変数を一切読まない。新規サードパーティ依存は `Cargo.lock` 既存の `libc = "0.2"` のみ（macOS 限定依存）。 |
| B. `mach2` クレート追加 | 不採用 | 必要なのは Darwin ABI で長期固定された 4 関数と 2 構造体のみであり、外部クレート追加の必要性が薄い。 |
| C. `sysctl` + `vm_stat` サブプロセス起動 | 不採用 | macOS には `sysctl kern.cp_time` が存在しない（一次確認済み：`sysctl: unknown oid 'kern.cp_time'`）ため CPU 使用率が取れない。高負荷時の `fork`/`exec` 遅延リスクもある。 |
| D. `top -l 2 -n 0` 外部コマンド | 不採用 | 1 秒以上のブロッキング待機とプロセス走査コストが高く、高負荷時にタイムアウトしやすい。 |
| E. `sysinfo` クレート導入 | 不採用 | 依存ツリーが増大し、macOS メモリ算出式の透明性・制御性が低下する。 |

### 4.3 macOS 固有実装・FFI 境界・`unsafe` 責務（`backend/src/host_load/macos.rs`）

`backend/Cargo.toml` に `[target.'cfg(target_os = "macos")'.dependencies]` として `libc = "0.2"` のみを追加する。`libc` には Mach の `host_statistics` 系シンボルが含まれないため、**`#[cfg(target_os = "macos")]` 配下の `backend/src/host_load/macos.rs` 1 ファイルのみ**に最小限の手書き `extern "C"` と `#[repr(C)]` 構造体を閉じ込め、それ以外の全モジュールを 100% safe Rust とする。

#### 1. `libc` 経由の呼び出し（`sysctlbyname` 型・サイズ厳密検証）

- **load average**：`libc::getloadavg(buf.as_mut_ptr(), 3)`。戻り値 `< 3` またはいずれかが `!v.is_finite() || v < 0.0` なら `Err`。
- **CPU 論理コア数**：`libc::sysctlbyname` で `"hw.logicalcpu\0"`（失敗時 `"hw.ncpu\0"`）を読む。
  - 型は **`i32`（`libc::c_int`）**。`let mut val: i32 = 0; let mut len = std::mem::size_of::<i32>();` を渡し、`ret == 0 && len == std::mem::size_of::<i32>() && val > 0` を検証したうえで `u32::try_from(val)` へ変換する。
- **物理メモリ総量**：`libc::sysctlbyname` で `"hw.memsize\0"` を読む。
  - 型は **`u64`**。`let mut val: u64 = 0; let mut len = std::mem::size_of::<u64>();` を渡し、`ret == 0 && len == std::mem::size_of::<u64>() && val > 0` を検証する。
- **ページサイズ**：`libc::sysconf(libc::_SC_PAGESIZE)`。`<= 0` なら `Err`、`u64::try_from(v)` で変換。

#### 2. 手書き `extern "C"` / `#[repr(C)]` 宣言（Darwin `libSystem` 標準リンク）

macOS SDK ヘッダ（`<mach/host_info.h>`, `<mach/vm_statistics.h>`）で一次確認した ABI レイアウトに従う：

- **基本型・定数**：
  - `type KernReturn = libc::c_int;`（`const KERN_SUCCESS: KernReturn = 0;`）
  - `type MachPort = u32;`（`mach_port_t` = `natural_t` = `u32`）
  - `type HostFlavor = libc::c_int;`（`HOST_CPU_LOAD_INFO = 3`, `HOST_VM_INFO64 = 4`）
  - `type MachMsgTypeNumber = u32;`（`mach_msg_type_number_t` = `natural_t` = `u32`）
- **宣言するシンボル**：
  ```rust
  extern "C" {
    static mach_task_self_: MachPort;
    fn mach_host_self() -> MachPort;
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    fn host_statistics(
      host_priv: MachPort,
      flavor: HostFlavor,
      host_info_out: *mut libc::c_int,
      host_info_out_cnt: *mut MachMsgTypeNumber,
    ) -> KernReturn;
    fn host_statistics64(
      host_priv: MachPort,
      flavor: HostFlavor,
      host_info64_out: *mut libc::c_int,
      host_info64_out_cnt: *mut MachMsgTypeNumber,
    ) -> KernReturn;
  }
  ```
- **構造体レイアウトとコンパイル時検証**：
  - `HostCpuLoadInfoData`（`#[repr(C)]`）：`cpu_ticks: [u32; 4]`（`USER=0, SYSTEM=1, IDLE=2, NICE=3`）。`HOST_CPU_LOAD_INFO_COUNT: MachMsgTypeNumber = 4`。`const _: () = assert!(std::mem::size_of::<HostCpuLoadInfoData>() == 16);`。
  - `VmStatistics64Rev1`（`#[repr(C)]`）：`<mach/vm_statistics.h>` の `struct vm_statistics64` の rev1 末尾（`total_uncompressed_pages_in_compressor` まで、`offsetof(swapped_count) == 152` バイト、パディングなし）。`HOST_VM_INFO64_REV1_COUNT: MachMsgTypeNumber = 38`（`152 / 4`）。
    - `const _: () = assert!(std::mem::size_of::<VmStatistics64Rev1>() == 152);` でサイズ不変をコンパイル時検証する。
    - `host_statistics64` は呼び出し側が渡した `count`（`38`）までの先頭フィールドのみを書き込むバージョン付き ABI であり、将来の macOS で rev7 以降が追加されてもバッファオーバーランせず互換性を維持する。戻り値が `KERN_SUCCESS` かつ返却 `count >= HOST_VM_INFO64_REV1_COUNT` であることを検証する。
- **`u32` カウンタの `u64` キャスト（オーバーフロー防止）**：
  - `VmStatistics64Rev1` の `internal_page_count`, `purgeable_count`, `wire_count`, `compressor_page_count` はいずれも `u32`（`natural_t`）である。
  - **ページ数の加減算および `page_size` 乗算の前に必ず `u64::from(...)` へキャスト**し、飽和演算（`saturating_sub` / `saturating_add` / `saturating_mul`）で 32 ビット・64 ビットオーバーフローを構造的に防ぐ。
- **Mach ポート解放と `unsafe` 境界・ABI 維持責務**：
  - `mach_host_self()` の戻り値は RAII ガード `struct MachHostPort(MachPort)` でラップし、`Drop` 実装で `mach_port_deallocate(mach_task_self_, self.0)` を必ず呼ぶ（エラー早期リターン時のリークを防止）。
  - すべての `unsafe` ブロックは `macos.rs` 内の各 FFI 呼び出し 1 回ごとに局所化し、`// SAFETY:` コメントでポインタ有効性・バッファサイズ・返却 `count` 検証を明記する。
  - ABI 維持責務：macOS メジャーアップデート時は §8.1 の `#[cfg(target_os = "macos")]` 実機テストで `sample_raw()` の成功と値域（`cores > 0`, `total > 0`, `used <= total`, 有限 `load_avg`）を検証する。

### 4.4 初回サイクルの CPU 使用率の意味論

初回サイクルの CPU 使用率は **`None`（未計測）** に統一し、**2 サイクル目以降から前回サイクルの CPU ticks との差分で算出する**。

- `Poller::new` 構築時に OS 呼び出し（副作用）は行わず、`HostLoadCollector` は `prev_ticks: Option<CpuTicks> = None` で初期化する。これにより `Poller::with_host_load_sampler` によるテスト差し替えと完全に整合し、起動直後の極短時間窓によるノイズも避けられる。
- **1 サイクル目**：`prev_ticks` を記録し、`cpu_usage_percent = None` で `HostLoadSample::Ok` を返す（load average・実効メモリ使用量・論理コア数・取得時刻は 1 サイクル目から即表示され、CPU 欄のみ「CPU 計測中」と表示される）。
- **2 サイクル目以降**：前回 `prev_ticks` との差分（`u32::wrapping_sub` によるラップアラウンド対応）で `(Δuser + Δsystem + Δnice) / Δtotal * 100.0` を算出する。`Δtotal == 0` の場合のみ `None` に倒す。

### 4.5 プラットフォーム抽象化と Linux CI 互換

```rust
// backend/src/host_load/mod.rs（プラットフォーム非依存・safe Rust）

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTicks {
  pub user:   u32,
  pub system: u32,
  pub idle:   u32,
  pub nice:   u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawHostMetrics {
  pub cpu_ticks:          Option<CpuTicks>,
  pub memory_used_bytes:  u64,
  pub memory_total_bytes: u64,
  pub load_avg:           [f64; 3],
  pub cpu_logical_cores:  u32,
}

pub trait HostLoadSampler: Send {
  fn sample_raw(&mut self) -> Result<RawHostMetrics, HostLoadError>;
}
```

- **Linux CI（`ubuntu-latest`）**：
  - `#[cfg(not(target_os = "macos"))]` では `UnsupportedHostLoadSampler`（常に `Err(HostLoadError::UnsupportedPlatform)`）を既定実装とする。
  - CPU 差分計算・メモリ計算（`u32 -> u64` キャスト含む）・異常水準判定・フォールバック・`StateStore` / `Poller` / `gRPC` 統合はすべてプラットフォーム非依存の safe Rust であり、Linux CI で完全にテストされる。
  - `macos.rs` は `#[cfg(target_os = "macos")]` のため Linux CI の `cargo llvm-cov --fail-under-lines 80` 母数に入らず、80% 基準を安定して満たす。

### 4.6 失敗時フォールバックと読み取りサイクルからの完全分離

- `HostLoadSampler::sample_raw()` が失敗した場合：
  - `tracing::warn!` にエラー種別のみを記録（秘密情報なし）。
  - `StateStore` には `HostLoadSample::Unavailable { sampled_at }` を記録する（古い成功値を黙って残さず、取得失敗中であることを明示する）。
  - **読み取りサイクル（`read_cycle_once_on`）自体は絶対に失敗させない**。プロジェクト読み取り・出来事記録・`WatchState` 通知は通常どおり完走する。

---

## 5. `proto/taktdash.proto` 契約と前後方互換性

### 5.1 追加定義

`proto/taktdash.proto` に以下を追加し、`make proto-gen` で `frontend/web/src/proto/taktdash.ts` を同期する。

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

`message Server` にフィールド `8` を追加する：

```protobuf
message Server {
  string server_id = 1;
  string name = 2;
  string kind = 3;
  bool connected = 4;
  google.protobuf.Timestamp last_read_at = 5;
  bool write_only = 7;
  optional HostLoad host_load = 8;  // ローカルホストの負荷。リモート・未宣言サーバーでは省略する。

  reserved 6;
  reserved "concurrency";
}
```

### 5.2 前後方互換マトリクス

| backend | 旧 Web / BFF / CLI | 新 Web / BFF / CLI |
| --- | --- | --- |
| 旧 backend（field 8 なし） | 従来表示 | `hostLoad === undefined` → 負荷欄を非表示（既存表示と完全一致） |
| 新 backend（リモート / `Unknown`：`host_load = None`） | 従来表示 | `hostLoad === undefined` → 負荷欄を非表示（誤紐付けゼロ） |
| 新 backend（ローカル：`status = OK`） | unknown field 8 を無視し従来表示 | CPU・メモリ・load average・取得時刻を表示。`level = HIGH` なら異常強調 |
| 新 backend（ローカル：`status = UNAVAILABLE`） | unknown field 8 を無視し従来表示 | 「ホスト負荷を取得できません」を表示 |
| 将来の未知 enum 値（`status` / `level`） | 無視 | 寛容デコードで `UNSPECIFIED (0)` へフォールバックし、画面復元を落とさない |

### 5.3 `publicProjectionVersion` 境界との関係

`toPublicState`（`frontend/web/src/grpc/public-projection.ts`）は `Run` の自由文・ログ保護境界であり、`Server` は縮退対象外である。`HostLoad` は自由文・エラー文字列を一切持たず（数値・固定 enum・タイムスタンプのみ）、`toPublicState` を通過しても未検証テキストや秘密情報が漏洩しない。

---

## 6. `StateStore`・`Poller`・`StoreSignature`・gRPC 組み立て

1. **`StateStore`（`backend/src/store.rs`）**：
   - `StoreInner` に `server_hosts: BTreeMap<String, ServerHost>` と `host_load: Option<HostLoadSample>` を追加する。
   - `set_server_hosts` / `server_hosts`、`set_host_load` / `host_load` メソッドを追加する（`StateStore::new` は空マップ・`None` で初期化し既存シグネチャを維持）。
2. **`Poller`（`backend/src/poller.rs`, `poller_cycle.rs`）**：
   - `host_load: HostLoadCollector` を保持し、テスト用 `with_host_load_sampler(Box<dyn HostLoadSampler>)` を提供する。
   - `read_cycle_once_on` で `store.set_server_hosts(config.server_hosts.clone())` を同期し、プロジェクト読み取り回収後・`StoreSignature::capture` 直前に 1 サイクル 1 回採取する（`config.server_hosts.values().any(ServerHost::is_local)` が偽なら採取を省き `set_host_load(None)`）。
3. **`StoreSignature`（`backend/src/poller_signature.rs`）**：
   - `server_hosts: BTreeMap<String, ServerHost>` と `host_load_state: Option<(HostLoadStatus, HostLoadLevel)>` を指紋に含め、生の数値と `sampled_at` は除外する。
   - 異常発生・異常解消・取得失敗・取得復帰・`fileHost` 変更時は即座に `changes.send(())` が発火し、平常時の微小な数値変化は既存の `WATCH_RESEND_INTERVAL`（15 秒）と他状態変化に相乗りする。
4. **gRPC 組み立て（`backend/src/grpc/assembly.rs`, `mapping.rs`）**：
   - `assemble_servers` が §3.1 の `is_local_display_server(server_id, server_hosts, views)` を用いて、ローカルと確定した表示サーバーにのみ `host_load.map(mapping::host_load)` を設定する。

---

## 7. 異常水準の閾値と UI 表示仕様

### 7.1 異常水準の最終閾値

backend の純粋関数 `evaluate_host_load_level` で判定し、`HostLoad.level` として公開する：

| 指標 | 正常（`NORMAL`） | 高負荷・異常（`HIGH`） | 根拠 |
| --- | --- | --- | --- |
| **load average（1分 または 5分）** | `load_1m <= cores` かつ `load_5m <= cores` | `load_1m > cores` **または** `load_5m > cores` | issue #192 の目安どおり。実行待ちキューが論理コア数を超過。15分平均は回復後も長く残るため単独トリガーにしない。 |
| **CPU 使用率（%）** | `< 90.0%`（または未確定 `None`） | `>= 90.0%` | サイクル平均 90% 以上は持続的な CPU 飽和を示す。 |
| **実効メモリ使用率（%）** | `< 90.0%` | `>= 90.0%` | ファイルキャッシュ除外の実効使用量で 90% 以上はコンプレッサ・スワップ逼迫の危険域。 |

- 上記 3 条件のうち 1 つ以上を満たせば `HIGH`、いずれも満たさなければ `NORMAL`。取得失敗時は `UNSPECIFIED`。

### 7.2 Frontend 復元境界（`proto-values.ts` / `host-load.ts` / `restore-state.ts`）

- `proto-values.ts` に `HOST_LOAD_STATUS` / `HOST_LOAD_LEVEL` と `ENUM_NAME_TO_NUMBER` エントリを追加。
- 新規 `frontend/web/src/state/host-load.ts` に `toHostLoad(raw: unknown): HostLoad | undefined` を実装し、`restore-state.ts::toServer` から呼び出す：
  - `status` / `level` は寛容デコード（未知文字列・未知数値は `UNSPECIFIED (0)` へフォールバック）。
  - `sampledAt` は `toDate` で復元。
  - 浮動小数（`cpuUsagePercent`, `loadAvg*`）は有限数かつ `>= 0` のみ受理（`NaN` / `Infinity` / 負数は `undefined`）。
  - `uint64`（`memoryUsedBytes`, `memoryTotalBytes`）および `cpuLogicalCores` は proto JSON の文字列化表現にも対応し、非負の有限整数のみ受理する。

### 7.3 概要画面サーバーカード（`.server-line`）の表示仕様

新規コンポーネント `frontend/web/src/components/host-load-summary.tsx` を作成し、`overview-content.tsx` の `.server-line` 内で `flex-basis: 100%` の行として描画する。

| ケース | 条件 | 表示内容 |
| --- | --- | --- |
| **1. 非表示** | `hostLoad === undefined` または `status === UNSPECIFIED` | 負荷欄を描画しない（リモート・`Unknown`・旧 backend）。 |
| **2. 正常表示** | `status === OK` かつ `level !== HIGH` | `CPU 38.7%`（初回未確定時は `CPU 計測中`） ／ `メモリ 38.2 / 64.0 GiB (60%)` ／ `load 8.85 / 7.61 / 6.43（コア 14）` ／ `取得 10:09` |
| **3. 高負荷・異常強調** | `status === OK` かつ `level === HIGH` | `.server-line` に `.host-load-high` を付与。負荷行先頭に `<span className="host-load-alert" role="status">高負荷</span>`、閾値超過指標に `.metric-high` を付与。概要上部 `.health.attention` バナーに `{server.name} のホスト負荷が高水準です。` を追加（`OverviewView.highLoadServers` / `hasAnomalies` へ反映）。 |
| **4. 取得失敗表示** | `status === UNAVAILABLE` | `<p className="host-load host-load-unavailable" role="status">ホスト負荷を取得できません（10:09 時点）</p>`（時刻無ければ省略）。サーバー接続バッジは変えない。 |

- **取得時刻**：`formatClock(sampledAt)`（JST `HH:MM`）＋ `<time dateTime={sampledAt.toISOString()} title={formatDateTime(sampledAt)}>`。
- **アクセシビリティ**：色だけに依存せず「高負荷」ラベルと `role="status"` を併記。コントラストは既存 `globals.css` の警告トークン（issue #312 基準）に従う。

---

## 8. テスト計画と受け入れ条件

### 8.1 Backend 単体テスト（Linux CI / macOS 共通）

1. **計算・異常判定（`backend/src/host_load/tests.rs`）**：
   - CPU 差分：初回 `None`、正常差分、0%、100%、`u32` ラップアラウンド、`Δtotal == 0` → `None`。
   - 実効メモリ：`u32 -> u64` 変換で `page_size = 16384` かつ 64 GiB 超のページ数でもオーバーフローしないこと、`purgeable > internal` の飽和減算、`used > total` のクランプ。
   - 異常判定：`load_1m == cores` → `NORMAL`、`load_1m > cores` → `HIGH`、`load_5m > cores` → `HIGH`、`load_15m > cores` のみ → `NORMAL`、`cpu >= 90.0` / `memory >= 90.0%` の境界。
2. **フォールバックとサイクル分離**：
   - `HostLoadSampler` が `Err` を返しても `read_cycle_once` が `Ok` で完走し `Unavailable` が記録されること。
   - 全プロジェクト読み取り失敗（`Unresponsive`）時でもローカルサーバーの `host_load` が最新値で公開されること。
3. **キー空間整合・ローカル / リモート判定（§3.2 全パターン）**：
   - stdio ローカル、HTTP 読み（読みカード / 書込専用カード・`fileHost` 省略 / 書込専用カード・混在 / 書込専用カードに `Remote` 明示宣言）、リモート、全面省略の各パターンで `assemble_servers` の `host_load` 有無を検証。
   - 設定リロードで `Local → Remote` に変わった際に即座に `host_load = None` になること。
   - `StoreSignature`：`NORMAL ↔ HIGH` / `OK ↔ UNAVAILABLE` で変化検知し、正常時の数値微変動では不要発火しないこと。
4. **macOS 実機テスト（`#[cfg(target_os = "macos")]`）**：
   - `MacOsHostLoadSampler::sample_raw()` が成功し、`cpu_logical_cores > 0`, `memory_total_bytes > 0`, `memory_used_bytes <= memory_total_bytes`, 全 `load_avg` が非負有限数であることを検証。

### 8.2 Frontend 単体テスト（`npm --prefix frontend/web run test`）

1. **`host-load.test.ts` / `restore-state.test.ts`**：`OK` / `UNAVAILABLE` / `HIGH` / 省略 / `uint64` 文字列 / 未知 enum / `NaN`・負数フォールバック。
2. **`dashboard.test.ts`**：`highLoadServers` と `hasAnomalies` の反映。
3. **`overview-content.test.ts`**：正常表示、CPU 計測中、高負荷強調＋異常バナー、取得失敗表示、未設定時非表示の 5 ケース。

### 8.3 実機受け入れ照合手順

Mac mini 実機で taktDash を起動し、同じ時刻にターミナルで以下と照合する：

1. **load average**：`uptime` および `top -l 1 -n 0` の `Load Avg:` とサーバーカードの `load X.XX / Y.YY / Z.ZZ` が一致すること。
2. **CPU 論理コア数**：`sysctl -n hw.logicalcpu` と `（コア N）` が一致すること。
3. **CPU 使用率**：`top -l 2 -n 0 | grep "CPU usage"` の `100 - idle%` と同水準であること（サイクル平均と瞬間窓の差を考慮）。
4. **実効メモリ使用量**：`vm_stat` の `((Anonymous pages - Pages purgeable) + Pages wired down + Pages occupied by compressor) * page_size` および `sysctl -n hw.memsize`（かつ `top` の `wired` / `compressor` 内訳と Activity Monitor「使用済みメモリ」）がサーバーカードの `使用量 / 総量 GiB (%)` と一致すること。
5. **ゲート通過**：`make done`（`proto-check`, `fmt`, `clippy`, `test`, `typecheck`, `lint`, `coverage`）および `aislop` 検査がすべて成功すること。

---

## 9. セキュリティ・運用上の確認とファイル分割方針

### 9.1 セキュリティ・運用上の不変条件

- **秘密情報の非読み取り・非公開**：使用するカーネル API（`getloadavg`, `sysctlbyname`, `host_statistics`, `host_statistics64`）はシステム全体の数値統計のみを返し、プロセス一覧・コマンドライン引数・環境変数・トークン・ファイルパスを一切読まない。`HostLoad` proto にも自由文・エラー文字列を含めない。
- **ネットワーク経路の非破壊**：既存の gRPC (`DashboardState`) と Next.js BFF（RSC / `/api/state` SSE）経路のみを使用するため、新規ポート・エンドポイント・Host/Origin 規則の変更はなく、LAN・Tailscale・SoftEther VPN からの利用を一切壊さない。

### 9.2 実装変更ファイルと `aislop` 行数上限（400 行）への分割方針

`scripts/aislop-accepted.json` で確認した `complexity/file-too-large`（上限 400 行、441 行超で検出）に収めるため、既存の大規模ファイル（`overview-content.tsx` 398 行、`restore-state.ts` 400 行、`dashboard.ts` 397 行）へ直接ロジックを肥大化させず、以下のとおり責務ごとに分割する：

- **Proto**：
  - `proto/taktdash.proto`、`frontend/web/src/proto/taktdash.ts`（`make proto-gen`）
- **Backend**：
  - `backend/Cargo.toml`（`[target.'cfg(target_os = "macos")'.dependencies]` に `libc = "0.2"` 追加）
  - `backend/src/host_load/mod.rs`（新規・~200 行：型、`HostLoadSampler` trait、計算・閾値判定純粋関数、`HostLoadCollector`、`UnsupportedHostLoadSampler`）
  - `backend/src/host_load/macos.rs`（新規・~180 行：`#[cfg(target_os = "macos")]` の FFI 宣言・RAII ポートガード・`MacOsHostLoadSampler`）
  - `backend/src/host_load/tests.rs`（新規・~200 行：`#[cfg(test)]` 単体テストを分離し `mod.rs` を 400 行未満に維持）
  - `backend/src/lib.rs`、`backend/src/main.rs`、`backend/src/store.rs`、`backend/src/poller.rs`、`backend/src/poller_cycle.rs`、`backend/src/poller_signature.rs`、`backend/src/grpc/mapping.rs`、`backend/src/grpc/assembly.rs`
- **Frontend (Web)**：
  - `frontend/web/src/state/host-load.ts`（新規・~150 行：`toHostLoad` 復元、指標フォーマット、高負荷判定ヘルパー。`restore-state.ts` からは 1 行呼び出しのみ）
  - `frontend/web/src/components/host-load-summary.tsx`（新規・~100 行：サーバーカード内の負荷表示コンポーネント。`overview-content.tsx` からは `<HostLoadSummary>` を 1 行呼び出しのみ）
  - `frontend/web/src/state/proto-values.ts`、`frontend/web/src/state/restore-state.ts`、`frontend/web/src/state/dashboard.ts`（数行の配線追加のみ）、`frontend/web/src/components/overview-content.tsx`、`frontend/web/app/globals.css`、`frontend/web/src/proto-contract.test.ts` および各単体テスト
- **Frontend (CLI)**：
  - `frontend/cli/src/tests/fixtures.rs`（`Server` 構造体リテラルへ `host_load: None` 追加）
