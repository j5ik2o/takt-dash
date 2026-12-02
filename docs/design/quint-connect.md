# 設計：`quint-connect` / `quint-connect-ts` による Quint MBT（Model-Based Testing）の導入

`specs/quint/` 配下の Quint 仕様（`.qnt`）から `--mbt` トレース（ITF）を生成し、Rust（`backend/`）および TypeScript（`frontend/web/`）の実コードへリプレイして「仕様と実装の適合」を機械的に検証するための調査結果および導入設計書である。

## 1. 背景と目的

現在 `takt-dash` では `specs/quint/` 配下に 16 件の Quint 仕様があり、`.github/workflows/ci.yml` の `quint` ジョブ（`scripts/quint-check-specs.sh`）で全仕様の `typecheck`・`test`・`run` を自動検査している（設計：`docs/design/quint-ci.md`）。

しかし、`quint` ジョブが確かめるのは仕様ファイル（`.qnt`）自身の整合性までであり、各仕様の `README.md` にも明記されているとおり、仕様と Rust / TypeScript 実装のあいだには機械的な接続がない。実装変更で状態遷移やガード条件が仕様から乖離しても、既存の単体テストや手動 PBT がたまたまその経路を踏まなければ検出できない。

本設計では、次の 2 つの MBT ドライバを導入し、Quint 仕様のトレースを実コードへ直接リプレイして状態一致・不変条件を検証する仕組みを整える。

- Rust 向け：[`quint-co/quint-connect`](https://github.com/quint-co/quint-connect)（crates.io：`quint-connect`）
- TypeScript 向け：[`dearlordylord/quint-connect-ts`](https://github.com/dearlordylord/quint-connect-ts)（npm：`@firfi/quint-connect`）

## 2. 未使用確認（一次資料）

2026-12-01 時点の `origin/main` に対して以下を検索し、両ライブラリとも未導入であることを確認した。

- リポジトリ全体検索：`rg -i "quint-connect|quint_connect" .` → **0 件**
- 確認対象ファイル：
  - Rust：`Cargo.toml`、`backend/Cargo.toml`、`frontend/cli/Cargo.toml`、`Cargo.lock`（未記載）
  - Node / TS：`package.json`、`package-lock.json`、`frontend/web/package.json`、`frontend/web/package-lock.json`、`e2e/package.json`、`e2e/package-lock.json`（未記載。なお本リポジトリは `pnpm-lock.yaml` を持たず、**`npm` + `package-lock.json`（`npm ci`）運用**である）
  - Quint 仕様：`specs/quint/` 全 16 ディレクトリ、`specs/quint/ci-specs.json`、`scripts/quint-check-specs.sh`（未記載。一部 `mutants.sh` が `quint run --mbt --out-itf` を action 到達確認にのみ使用）
  - CI：`.github/workflows/ci.yml`、`.github/workflows/review-thread-resolution.yml`（未記載）

## 3. 2 リポジトリの一次調査と互換性検証

### 3.1 `quint-co/quint-connect`（Rust）

| 項目 | 一次確認結果 |
| --- | --- |
| リポジトリ / HEAD | `quint-co/quint-connect`（default branch: `main`, HEAD: `3b9eab8d817cbcd6de64ca1b05a20f18b96797ef`, 2026-11-25）。旧 `informalsystems/quint-connect` からの org 移行先。 |
| 構成 | Cargo workspace（`connect` クレート `quint-connect` + proc-macro `connect-macros` クレート `quint-connect-macros`） |
| ライセンス | `Apache-2.0` |
| 配布・最新版 | crates.io：`quint-connect = "0.1.2"`（2026-05-25 公開）。`0.1.2` 以降の `main` 差分は PR #13（Bluespec タグ除去）のみで機能差なし。 |
| Rust 要件 | `edition = "2024"`, `resolver = "3"`（Rust 1.85+ 必要）。`takt-dash` は `rust-toolchain.toml` が `channel = "stable"`（手元 `rustc 1.100.0`、CI `dtolnay/rust-toolchain@stable`）であり互換。`backend`（`edition = "2021"`, workspace `resolver = "2"`）から dev-dependency として問題なくビルド可能。 |
| 依存クレート | `quint-connect-macros 0.1.2`, `anyhow 1.0`, `itf 0.4`, `serde 1.0`, `serde_json 1.0`, `tempfile 3.0`, `colored 3.0`, `rand 0.9`, `similar 2.7` |
| `quint` CLI 呼び出し | `connect/src/trace/generator/utils.rs` が `Command::new("quint")` で `PATH` から解決（`QUINT_BIN` 等のカスタムパス指定は非対応）。`run.rs` は `quint run <spec> --seed <seed> --max-samples <n> --n-traces <n> --out-itf <tmpdir>/run_{seq}.itf.json --mbt --verbosity 0` に加え、`max_steps` 指定時は `--max-steps <k>`、`main` 指定時は `--main <mod>` を付与して実行する（`max_samples` が `--max-samples` と `--n-traces` の両方に使われる）。`--backend` 未指定のため Quint 0.32.0 既定の Rust evaluator を使用。 |
| seed 固定・決定性 | `#[quint_run(..., seed = "0x...")]` でマクロ属性に固定可能。注意：`connect/src/runner/seed.rs` の `QUINT_SEED` は `option_env!("QUINT_SEED")`（**コンパイル時評価**）のため、実行時環境変数だけでは切り替わらない。CI の決定性は属性の `seed = "0x..."` 固定で担保する。 |
| `takt-dash` Quint 0.32.0 互換 | 手元の `quint 0.32.0` + Rust evaluator `v0.6.0` で `specs/quint/decision-write-retry/writeRetry.qnt --main=fixed --max-steps=20 --max-samples=100 --n-traces=100 --mbt --out-itf=... --seed=0x305` を実機実行し、全ステップで名前付き `mbt::actionTaken` と `mbt::nondetPicks`（例：`{"id":{"tag":"Some","value":{"#bigint":"0"}},"k":{"tag":"Some","value":"k1"}}`）が出力されることを確認済み。なお、`writeRetry.qnt` のように有限手数で全試行が完了して終了するモデルでは、Quint 0.32.0 Rust evaluator が 2 本目以降のトレース先頭（`index: 0`）の `mbt::actionTaken` に `"step"` を残す挙動があるため、ドライバ側では初期状態（`attempts` 空）における `init` と `step` の双方を初期化として受ける。 |

### 3.2 `dearlordylord/quint-connect-ts`（TypeScript）

| 項目 | 一次確認結果 |
| --- | --- |
| リポジトリ / HEAD | `dearlordylord/quint-connect-ts`（default branch: `master`, HEAD: `fb164066d8d06bae001809422694868c1177872a`, 2026-11-17） |
| npm パッケージ名 / 最新版 | **`@firfi/quint-connect`**（`2.1.1`, 2026-11-17 公開）。※ `quint-connect-ts` 名義では npm 未公開。 |
| ライセンス | `Apache-2.0` |
| Node / モジュール要件 | `engines.node >= 22`、ESM（`"type": "module"`）。`takt-dash` CI は Node 22（手元 Node 24）であり互換。 |
| 依存関係 | `dependencies`: `@firfi/itf-trace-parser 0.1.2`, `@standard-schema/spec ^1.1.0`, `cross-spawn ^7.0.6`, `effect ^3.19.15`。`peerDependencies`（`effect`, `vitest`, `zod`）はすべて `optional: true`。 |
| 対応 Quint バージョン | 同リポジトリの `devDependencies` が `"@informalsystems/quint": "0.32.0"` を厳密固定しており、`takt-dash` ルート `package.json` の `"@informalsystems/quint": "0.32.0"` と完全一致。 |
| `quint` CLI 呼び出し | `quintBin` オプション（または `QUINT_BIN` 環境変数）で実行パスを厳密指定でき、`npx` フォールバックを抑止できる。`backend: "rust"` / `"typescript"` を明示指定可能（既定は `"typescript"` だが、単一ボディの `step` で `mbt::actionTaken` が `"init"` に壊れる Quint TS シミュレータの既知不具合があるため、**`backend: "rust"` を明示指定**する）。 |
| seed 固定・決定性 | `run({ seed: "0x...", ... })`（および実行時 `QUINT_SEED` フォールバック）で決定的に固定可能。 |
| `frontend/web` テスト基盤との整合 | `frontend/web` のテストランナーは `node --experimental-transform-types --import ./test/support/register.mjs --test`（`node:test`）。`@firfi/quint-connect` の Simple API（`defineDriver`, `run`, `stateCheck`）は Vitest も Zod も不要で、そのまま `node:test` から `import` できる。注意点：`frontend/web/tsconfig.json` は `target: "ES2017"` のため、`bigint` リテラル（`0n`）を使う場合は `tsconfig.test.json` に `"target": "ES2020"` を指定するか `BigInt(...)` を使用する。また `defineDriver` の pick スキーマは Standard Schema v1 準拠のため、Zod を追加せず数行の軽量ヘルパで `bigint -> number` 変換を行える。 |
| `takt-dash` Quint 0.32.0 互換 | 手元の `quint 0.32.0` + Rust evaluator `v0.6.0` で `stateStreamWatchdog.qnt`・`stateStreamRelay.qnt` ともに `--mbt --out-itf=...` を実機実行し、名前付き `mbt::actionTaken`・`mbt::nondetPicks` が出力されることを確認済み。 |

### 3.3 `takt-dash` 既存ツールチェーンとの整合まとめ

- **Quint バージョン**：ルート `package.json` の `"@informalsystems/quint": "0.32.0"` と Rust evaluator `v0.6.0`（`.github/workflows/ci.yml` で sha256 固定）をそのまま共用する。新規の Quint バイナリ導入は不要。
- **ロック・オフライン運用**：
  - Rust：crates.io の `quint-connect = "0.1.2"` と `itf = "0.4"` を `backend/Cargo.toml` の `[dev-dependencies]` に追加し、`Cargo.lock` へ固定する（git 依存を使わないため `cargo test --locked --offline` と整合）。
  - TypeScript：npm の `"@firfi/quint-connect": "2.1.1"`（キャレットなし厳密固定）を `frontend/web/package.json` の `devDependencies` に追加し、`frontend/web/package-lock.json` を更新する（本リポジトリの標準である `npm --prefix frontend/web ci` で再現可能）。

## 4. 導入方針

### 4.1 依存追加とテスト分離

1. **Rust（`backend/`）**
   - `backend/Cargo.toml` の `[dev-dependencies]` に `quint-connect = "0.1.2"`、`itf = "0.4"` を追加する。本番バイナリ `takt-dash-backend` の実行時依存は増やさない。
   - `[features]` に `quint-mbt = []` を定義し、MBT テストを `#[cfg(all(test, feature = "quint-mbt"))]` でゲートする。
   - これにより、既存の `make done`（`cargo test --workspace`）や `cargo llvm-cov` は `quint` CLI なしで従来どおり高速に完走する（`docs/design/quint-ci.md` の「`make done` に Quint を強制しない」方針と一致）。
   - MBT テスト実行時は `PATH="$PWD/node_modules/.bin:$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt` を用いる。
2. **TypeScript（`frontend/web/`）**
   - `frontend/web/package.json` の `devDependencies` に `"@firfi/quint-connect": "2.1.1"` を厳密固定で追加する。
   - MBT テストは `frontend/web/test/mbt/*.mbt.test.ts` に配置し、通常の `npm --prefix frontend/web run test`（`'test/**/*.test.ts'`）の対象から外す（または `test/mbt/` を別ディレクトリとして `test:mbt` スクリプトから明示実行する。既存 glob `'test/**/*.test.ts'` に掛からないよう `frontend/web/mbt/*.test.ts` に置くのが最も安全で `c8` カバレッジ対象からも自然に分離できる）。
   - `frontend/web/package.json` に以下を追加する：
     - `"test:mbt": "node --experimental-transform-types --import ./test/support/register.mjs --test --test-reporter=spec 'mbt/**/*.test.ts'"`
   - 各ドライバは `quintBin: path.resolve(import.meta.dirname, "../../../node_modules/.bin/quint")` と `backend: "rust"` を明示指定し、`npx` フォールバックやグローバル `quint` 混入を防ぐ。

### 4.2 フレーク防止（seed 固定とサンプル数設計）

- **CI では seed を固定する**：
  - 仕様単体の `quint run`（`scripts/quint-check-specs.sh`）は反例が出れば常に仕様バグなので毎回乱数だが、MBT は実装・ドライバ・OS スケジューラの境界をまたぐため、まず再現性と決定性を最優先して `seed = "0x..."` をテストごとに固定する。
  - 仕様や実装を変更したときの手元検証では、複数 seed や seed 未指定（Rust は `seed` 未指定テストまたは `QUINT_SEED` 付き再ビルド、TS は `QUINT_SEED` 環境変数上書き）で広めに探索する運用を併用する。
- **トレース数と手数の目安**：
  - パイロットでは CI 実行時間 1 モデルあたり数秒〜10 秒以内に収まるよう、`max_samples` / `nTraces = 50〜100`、`max_steps = 20〜40` を基準とし、全 action が少なくとも 1 回以上カバーされる seed を選定する。

### 4.3 `Makefile` と CI（`.github/workflows/ci.yml`）への組み込み位置

- **`Makefile`**：
  - 任意実行ターゲット `quint-mbt` を追加する（`make done` には入れない）：
    - `test -x node_modules/.bin/quint || npm ci`
    - `test -d frontend/web/node_modules || npm --prefix frontend/web ci`
    - `PATH="$(CURDIR)/node_modules/.bin:$$PATH" cargo test -p takt-dash-backend --locked --features quint-mbt -- mbt`
    - `QUINT_BIN="$(CURDIR)/node_modules/.bin/quint" npm --prefix frontend/web run test:mbt`
- **`.github/workflows/ci.yml`**：
  - 既存の `quint` ジョブ（Node のみ、高速な仕様単体検査）と `done` ジョブ（Quint 非依存）を汚さず、**独立ジョブ `quint-mbt`** を新設する（`needs: ci-revision`, `timeout-minutes: 15`）。
  - `quint-mbt` ジョブの構成：
    1. `actions/checkout@v5`（`needs.ci-revision.outputs.sha`）
    2. `dtolnay/rust-toolchain@stable` + `arduino/setup-protoc@v3`（`backend` の `build.rs` に必要）
    3. `actions/setup-node@v4`（Node 22, `cache: npm`）
    4. ルート `npm ci` + `npm --prefix frontend/web ci`
    5. `quint` ジョブと共通化した composite action（`.github/actions/setup-quint-evaluator/action.yml`）で Rust evaluator `v0.6.0` のキャッシュ＋認証付き `gh release download`＋sha256 検証を実行（evaluator 更新時の同期漏れを防ぐ）
    6. `make quint-mbt` 実行
  - **必須チェック（`required-ci`）への組み込み（完了）**：パイロット PR および後続 MBT 展開 PR で `quint-mbt` ジョブの安定稼働を確認したうえで、`.github/workflows/ci.yml` の `required-ci` ジョブの `needs` および合否判定へ `quint-mbt` を追加し、必須チェックへ昇格済み。

## 5. パイロット 2 モデルの選定とドライバ契約

### 5.1 Rust パイロット：`decision-write-retry` ↔ `backend/src/grpc/write_ledger.rs`

#### 選定理由
1. **境界が最も純粋で独立している**：`WriteLedger`（`backend/src/grpc/write_ledger.rs`, 221 行）は SQLite・子プロセス・HTTP/gRPC ソケットに依存せず、`WriteLedger::run(rpc, key, request, prepare)` が任意の `Future<Output = Result<Reply, WriteFailure>>` を受け取るため、in-memory の単一スレッド Tokio ランタイムだけで全遷移を決定的に制御できる。
2. **`--mbt` トレースの適合を確認済み**：`specs/quint/decision-write-retry/writeRetry.qnt`（`--main=fixed`）は既に `mutants.sh` で `--mbt` 出力が検証されており、無名 action がなく全 8 action（`EXPIRY = false` のため `forget` を除く）がそのまま `quint-connect` の `switch!` で受け取れる。
3. **カプセル化を壊さずに接続できる**：`WriteLedger` と `WriteFailure` は `pub(super)` だが、`backend/src/grpc/write_ledger.rs` の末尾に `#[cfg(all(test, feature = "quint-mbt"))] #[path = "write_ledger_mbt_tests.rs"] mod mbt_tests;` として配置すれば、本番の可視性を一切広げずにドライバを実装できる。

#### ドライバ契約（`writeRetry.qnt` `--main=fixed` ↔ `WriteLedger`）

- 対象モジュール：`fixed`（`DEDUP = true, EXPIRY = false, EMPTY_REPLY_UNKNOWN = true`）
- 実行条件：`#[quint_run(spec = "../specs/quint/decision-write-retry/writeRetry.qnt", main = "fixed", max_samples = 100, max_steps = 20, seed = "0x305")]`
- テストハーネス構成：
  - `tokio::runtime::Builder::new_current_thread().build()` をドライバ内に保持し、各ステップで `rt.block_on(yield_until_idle())` により決定的に進行させる。
  - **apply / ack 二相写像の規律**：`WriteLedger::run` は takt の「適用→応答」を単一の `write` future の解決に畳み込んでいるため、ドライバは「擬似 takt の ground-truth（`applied[k]` カウンタ・試行ごとの `wrote` フラグ）」と「`write` future の解決チャネル（`oneshot::Sender<Result<String, WriteFailure>>`）」の **2 つを分離して保持**する。`taktApply` は `write` future を解決せず ground-truth のカウンタと `wrote` のみを更新し、`taktAck` / `taktReject` / `taktEmptyReply` / `taktTimeout` が初めて `write` future を解決する。`taktTimeout` 後（`Orphaned`）に `taktApply` が起きた場合も、future は既に `Unknown` で解決済みのため ground-truth のカウンタと `wrote` のみを更新する。
  - 各試行 `id`（`0..=3`）ごとに、`WriteLedger::run` を実行する `JoinHandle<Result<Response<String>, Status>>` と、擬似 takt の結果返却用 `oneshot::Sender<Result<String, WriteFailure>>` を管理する。
- **選定 seed の網羅性実測（`seed = "0x305"`, `max_samples = 100`, `max_steps = 20`）**：
  - `quint run --main=fixed --mbt` で生成された 100 トレースの `mbt::actionTaken` 実集計：`submit=400`, `receive=400`, `callerTimeout=254`, `taktApply=113`, `taktTimeout=77`, `taktEmptyReply=65`, `taktReject=52`, `taktAck=20`（`EXPIRY=false` のため `forget=0`、初期状態 `init=1` + `step=99`）。有効な全 8 action が複数回到達することを確認済み。

| Quint action（`mbt::actionTaken`） | 引数（`mbt::nondetPicks`） | 実コード（`WriteLedger`）への写像 |
| --- | --- | --- |
| `init` / 初期 `step` | — | `WriteLedger::default()`、`applied` カウンタマップ、試行テーブルを初期化（`attempts` が空の初期ステップのみ受理） |
| `submit` | `id: int`, `k: str` | 試行 `id` を `Arrived` として待機キューに登録（まだ `WriteLedger::run` を呼ばない） |
| `receive` | `id: int` | 試行 `id` に対し `WriteLedger::run("WriteDecision", Some(IdempotencyKey::try_from(k)), &req, prepare)` をタスク起動。`prepare` が呼ばれたか（`Fresh` → `Writing`）、待機に入ったか（`InFlight` → `Joined`）、即時返却されたか（`Replay` → `Finished` + `SawOk`/`SawUnknown`）を観測 |
| `taktApply` | `id: int` | **`write` future は解決しない**。擬似 takt の ground-truth である `applied[k]` を +1 し、試行 `id` の `wrote = true` を記録（`Writing` なら `Unacked`、`Orphaned` なら `Finished`） |
| `taktAck` | `id: int` | 試行 `id` の `write` future 用 `oneshot` へ `Ok("ok".to_owned())` を送信し、ランタイムをアイドルまで進める（`WriteLedger` が `Settled::Succeeded` を記録し、`Joined` 待機タスクへ配信） |
| `taktReject` | `id: int` | `write` future へ `Err(WriteFailure::Failed(Status::failed_precondition("rejected")))` を送信しアイドルまで進める（`WriteLedger` が台帳エントリを削除） |
| `taktEmptyReply` | `id: int` | `write` future へ `Err(WriteFailure::Unknown(Status::internal("empty reply")))` を送信しアイドルまで進める（#395 の `ToolCallError { refused: false }` → `WriteFailure::Unknown` に対応） |
| `taktTimeout` | `id: int` | `write` future へ `Err(WriteFailure::Unknown(Status::deadline_exceeded("takt timeout")))` を送信しアイドルまで進める（`WriteLedger` が `Settled::Unknown` を保持。`Writing` なら `Orphaned`、`Unacked` なら `Finished`） |
| `callerTimeout` | `id: int` | 呼び出しタスクの `JoinHandle::abort()` を実行（`WriteLedger::run` 内部の `tokio::spawn` された書き込みタスクは切り離されており継続する）。試行 `id` の利用者観測を `SawUnknown` と記録 |
| `forget` | `k: str` | `fixed`（`EXPIRY = false`）では発火しない（`switch!` で `unreachable!` 扱い） |

#### State 投影と不変条件アサーション

`impl State<WriteLedgerDriver> for WriteRetryState` で実装の観測状態を `writeRetry.qnt` の状態変数（`attempts`, `applied`, `ledger`）へ投影し、`quint-connect` のステップごとの完全一致検証にかける。

- `applied: BTreeMap<String, usize>`：擬似 takt が実際に適用した鍵ごとの回数（`<= 1` が `noDuplicateWrite` を直接担保）
- `attempts: BTreeMap<i64, AttemptView>`：各試行の `key`, `phase`, `view`（`Ok` → `SawOk`, `Err(FailedPrecondition)` → `SawRejected`, `Err(DeadlineExceeded | Internal)` または `abort` → `SawUnknown`, 未決着 → `Waiting`）, `wrote`
- `ledger: BTreeMap<String, LedgerState>`：MBT テストを `write_ledger.rs` と同一モジュール（`#[cfg(all(test, feature = "quint-mbt"))] #[path = "write_ledger_mbt_tests.rs"] mod mbt_tests;`）に配置し、既存テスト `write_ledger_tests.rs` と同じく `ledger.entries` をモジュール内から直接観測して `Absent` / `InFlight` / `Succeeded` / `Unknown` へ投影する。これにより本番コードへの観測メソッド追加や feature 無効時の `dead_code` 警告（`clippy -D warnings`）を一切発生させない。

---

### 5.2 TypeScript パイロット：`state-stream-watchdog` ↔ `frontend/web/src/components/state-stream.ts`

#### 選定理由（`state-stream-relay` との比較）

TypeScript 側には有力候補として `state-stream-watchdog`（`openStateStream`）と `state-stream-relay`（`relayStateStream` + `createScreenStreams`）の 2 つがある。最初のパイロットには **`state-stream-watchdog`** を選定し、`state-stream-relay` は Phase 3 の最優先第 2 弾とする。

| 観点 | `state-stream-watchdog`（パイロット採用） | `state-stream-relay`（第 2 弾） |
| --- | --- | --- |
| 実行の同期性・決定性 | **100% 同期**。`createEventSource`・`scheduleReconnect`・`scheduleWatchdog`・`now` がすべて `OpenStateStreamOptions` で注入可能。 | `ReadableStream` の `pull()` / `cancel()` が microtask 非同期で走るため、モデルの `nextReads` と `relayPulls` の分離と実 `ReadableStream` の自動 `pull` 発火を調停する薄いアダプタが必要。 |
| 仕様と実装の 1 対 1 性 | `openStateStream`（`state-stream.ts`）単体で全 10 action が直接対応し、既存の `FakeEventSource` / `FakeScheduler` パターンをそのまま流用できる。 | `state-relay.ts` + `screen-streams.ts` の 2 モジュール結合。 |
| 検証価値 | 単調時計と壁時計の 2 時計、部分スリープ、NTP 逆行、古い接続の遅延イベント遮断というバグの温床を 10 個の安全不変条件ごと実コードで照合できる。 | 付け替え・stale 拒否・conflate・二重解放防止を検証でき、第 2 弾として価値が高い。 |

#### ドライバ契約（`stateStreamWatchdog.qnt` `--main=fixed` ↔ `openStateStream`）

- 対象モジュール：`fixed`（`WATCHDOG = true, STALE_GUARD = true, REARM_ON_WAKE = true, WAKE_CUTOFF = 8, ALLOW_CLOSE = true`）
- 実行条件：`run({ spec: "../../../specs/quint/state-stream-watchdog/stateStreamWatchdog.qnt", main: "fixed", backend: "rust", quintBin: ..., nTraces: 50, maxSteps: 40, seed: "0x383", ... })`
- 時間スケール写像：仕様の 1 目盛り = 5 秒（`TICK_MS = 5_000`、`STALE_TIMEOUT = 8` → `staleTimeoutMs = 40_000`）。
- テストハーネス構成：
  - `FakeEventSource` の配列（インデックスが接続 ID `0, 1, 2, 3` に対応）と、`monoNow`・`wallNow` の 2 時計、`FakeScheduler`（`reconnect` 用と `watchdog` 用の 2 本）を保持する。
  - `onState` で最後に適用した接続 ID と `disconnected = false` を記録、`onError` で `disconnected = true` を記録する。
- **選定 seed の網羅性実測（`seed = "0x383"`, `nTraces = 50`, `maxSteps = 40`）**：
  - `quint run --main=fixed --mbt` で生成された 50 トレースの `mbt::actionTaken` 実集計：`init=50`, `deliverError=910`, `deliverMessage=825`, `tick=57`, `closeStream=50`, `watchdogFire=31`, `wakeFromSleep=30`, `receiveInvalidMessage=29`, `rewindWallClock=29`, `goHalfOpen=26`, `reconnectFire=13`。全 10 action + `init` が複数回到達することを確認済み。

| Quint action（`mbt::actionTaken`） | 引数（`mbt::nondetPicks`） | 実コード（`openStateStream`）への写像 |
| --- | --- | --- |
| `init` | — | `monoNow = 0, wallNow = 0` で `openStateStream({ url: "/api/state", staleTimeoutMs: 40_000, now: () => wallNow * 5_000, createEventSource, scheduleReconnect, scheduleWatchdog, onState, onError })` を起動 |
| `tick` | — | `monoNow += 1; wallNow += 1`（タイマーは自動発火させず、`watchdogFire` / `reconnectFire` の action に委ねる） |
| `goHalfOpen` | — | ハーネス側で現在の接続を `HalfOpen` 状態として記録（`onerror` を出さずに無音になる環境遷移） |
| `deliverMessage` | `id: bigint` | `sources[Number(id)].onmessage?.({ data: validPayloadJson(Number(id)) })` を呼び出す（`closed` や古い接続では `detachSource` 済みまたは `isCurrent` ガードで無視されることを検証） |
| `receiveInvalidMessage` | — | `try { sources[activeConn].onmessage?.({ data: "{invalid json" }); } catch { /* JSON.parse / DomainPrimitiveError を捕捉 */ }` として不正ペイロードを投入し、同期例外が送出されても状態・切断フラグ・見張り期限が変わらないことを検証 |
| `deliverError` | `id: bigint` | `sources[Number(id)].onerror?.(new Event("error"))` を呼び出す |
| `watchdogFire` | — | `watchdogScheduler` の現在有効な予約コールバックを実行（早期発火も含め、`judgeFreshness` による残り時間張り直しまたは切断が起きる） |
| `wakeFromSleep` | `jump: bigint` | `wallNow += Number(jump)`（`monoNow` は進めない）の直後に `stream.checkStale()` を呼び出す |
| `rewindWallClock` | `delta: bigint` | `wallNow -= Number(delta)`（`monoNow` は変えない） |
| `reconnectFire` | — | `reconnectScheduler` の現在有効な予約コールバックを実行（新しい `FakeEventSource` が生成される） |
| `closeStream` | — | `stream.close()` を呼び出す |

#### State 投影と `stateCheck` アサーション

`@firfi/quint-connect` の `stateCheck(deserialize, compare)` を用い、毎ステップ終了後に仕様の ITF 状態と実装ドライバの観測状態を照合する。

- **直接照合する実状態フィールド**：
  - `disconnected: boolean`（`onError` / `onState` コールバックから観測）
  - `activeConn: number`（未クローズの `FakeEventSource` ID、なければ `-1`）
  - `nextConn: number`（生成された `FakeEventSource` 総数）
  - `pendingReconnects: number`（`reconnectScheduler` の未取消・未発火予約数：`0` または `1`）
  - `watchdogArmed: boolean`（`watchdogScheduler` に有効な予約があるか）
  - `watchdogDeadlineMono: number`（`watchdogScheduler` に渡された `delayMs / 5_000 + monoNow`）
  - `lastAppliedConn: number`（`onState` が最後に受けたペイロードの接続 ID、未受信なら `-1`）
  - `conns`: 各接続の `Closed` 状態（`source.closed === true` がモデルの `Closed` と一致すること）
- **モデル専用の補助変数（`staleEventsIgnored`, `witness*` 系のカウンタ）** は比較対象から外し、実装の観測可能な振る舞いと不変条件（`atMostOneUnclosedConn`, `atMostOnePendingReconnect`, `noReconnectWhileConnected`, `watchdogMatchesActiveConn`, `nothingActiveWhenClosed`）に照準を合わせる。

## 6. 既存 `mutants.sh`・単体テスト・`quint-connect` の役割分担

| 検査層 | 道具・配置 | 検査対象 | 捕まえられる不具合 | 実行場所 |
| --- | --- | --- | --- | --- |
| **仕様の整合性** | `scripts/quint-check-specs.sh`（`quint typecheck` / `test` / `run`） | `.qnt` 仕様単体・`ci-specs.json`・`README.md` | 仕様の型誤り、不変条件違反、筋書き破綻、README 食い違い | CI `quint` ジョブ（必須） |
| **仕様の恒真防止** | `specs/quint/*/mutants.sh`（および `check_mutations.py`） | `.qnt` 仕様の変異体・witness・action 到達 | 不変条件が恒真で壊れた仕様を通してしまう欠陥、到達不能な action | 仕様変更時に手元実行 |
| **仕様↔実装の適合（新規）** | `quint-connect`（Rust） / `@firfi/quint-connect`（TS） | Quint `--mbt` トレース × 実コード（`backend/src/`, `frontend/web/src/`） | **仕様では守られているが実装が仕様と食い違っているバグ**（ガード漏れ、状態更新順序違い、再接続/台帳の後始末漏れ等） | CI `quint-mbt` ジョブ（必須）・`make quint-mbt` |
| **実装の契約・回帰** | `cargo test`, `npm run test`（単体・PBT）, `make e2e` | 実コードの詳細（SQL 実行計画、HTTP/gRPC 配線、UI 描画、時間制約） | 仕様にモデル化していない実装詳細（バックオフ ms 計算、エラー文言、SQL インデックス、DOM 描画） | CI `done`・`e2e` ジョブ（必須） |

**要点**：`mutants.sh` は「物差し（Quint 仕様）自体が壊れていないか」を確かめ、`quint-connect` は「その物差しで実コードを測ったときに一致するか」を確かめる。両者は置き換えではなく補完関係にあり、`mutants.sh` で action 到達（`--mbt`）が確認済みの仕様ほど `quint-connect` へそのまま接続しやすい。

## 7. 段階展開計画

### Phase 1：パイロット PR（基盤 + Rust 1 モデル + TS 1 モデル）
1. 依存追加：`backend/Cargo.toml`（`quint-connect = "0.1.2"`, `itf = "0.4"`, feature `quint-mbt`）、`Cargo.lock`、`frontend/web/package.json`（`"@firfi/quint-connect": "2.1.1"`, `test:mbt` スクリプト）、`frontend/web/package-lock.json`。
2. Rust パイロット実装：`backend/src/grpc/write_ledger_mbt_tests.rs`（`decision-write-retry` ↔ `WriteLedger`）。
3. TS パイロット実装：`frontend/web/mbt/state-stream-watchdog.mbt.test.ts`（`state-stream-watchdog` ↔ `openStateStream`）。
4. `Makefile` に `quint-mbt` ターゲット追加、`.github/workflows/ci.yml` に `quint-mbt` ジョブ追加（初期は `required-ci` 非必須で実測確認）。

### Phase 2：CI 必須化と運用定着（完了）
1. [x] パイロット PR および後続 MBT 展開 PR（全 7 モデル）を通じて、`quint-mbt` ジョブの実行時間・決定性・キャッシュヒット率を確認した。
2. [x] `.github/workflows/ci.yml` の `required-ci` ジョブの `needs` および合否判定に `quint-mbt` を追加し、必須チェックへ昇格した。
3. [x] 仕様変更時のチェックリストを以下に明記し、運用へ定着させた。

#### 仕様変更時のチェックリスト
`specs/quint/` 配下の Quint 仕様（`.qnt`）または対応する実装を変更した際は、以下を確認する。

- [ ] `bash scripts/quint-check-specs.sh` で全仕様の `typecheck`・`test`・`run` および `ci-specs.json` / `README.md` 整合を確認する。
- [ ] 変更した仕様に `mutants.sh`（または `check_mutations.py`）がある場合は手元実行し、不変条件の恒真化や到達不能 action がないことを確認する。
- [ ] 対応する MBT ドライバがあれば `make quint-mbt` で適合確認する（仕様の action 名・状態変数・`nondetPicks` を変えた場合はドライバ側の写像・投影と到達性 seed も合わせて更新する）。

### Phase 3：後続モデルの段階展開（全 16 仕様の分類）

| 優先度 | 対象仕様（`specs/quint/`） | 言語 | 接続先実装 | 状況・備考 |
| --- | --- | --- | --- | --- |
| **パイロット** | `decision-write-retry` | Rust | `backend/src/grpc/write_ledger.rs` | **導入済み**（`backend/src/grpc/write_ledger_mbt_tests.rs`, `seed=0x305`, 100 トレース） |
| **パイロット** | `state-stream-watchdog` | TS | `frontend/web/src/components/state-stream.ts` | **導入済み**（`frontend/web/mbt/state-stream-watchdog.mbt.test.ts`, `seed=0x383`, 50 トレース） |
| **高（次弾）** | `state-stream-relay` | TS | `frontend/web/src/server/state-relay.ts`, `screen-streams.ts` | **導入済み**（`frontend/web/mbt/state-stream-relay.mbt.test.ts`, `seed=0x386`, 1000 トレース、全 12 action 到達、`ReadableStream` の `pull` ゲート調停アダプタ付き） |
| **高（次弾）** | `refresh-demand` | Rust | `backend/src/refresh.rs`（`backend/src/refresh_mbt_tests.rs`） | **導入済み**（`--main=fixed`, `max_samples=50`, `max_steps=150`, `seed="0x40"`。全 14 action + `init` 到達確認済み） |
| **高（次弾）** | `poller-tiers` | Rust | `backend/src/poller.rs` / `poller_stop.rs` / `mcp/tools/scoped.rs` | **導入済み**（`backend/src/poller_tiers_mbt_tests.rs`, `seed=0x41`, 100 トレース × 80 ステップ、全 11 action + `init`・全 31 witness 到達） |
| **高（次弾）** | `decision-offline-actions` | TS | `frontend/web/src/components/decision-actions.tsx`, `decision-actions-view.tsx`, `confirm-dialog.tsx`, `frontend/web/src/state/decision-actions.ts` | **導入済み**（`frontend/web/mbt/decision-offline-actions.mbt.test.ts`, `seed=0x450`, 100 トレース、全 9 有効 action + 全 3 種別到達） |
| **中（導入済み）** | `decision-pending-check` | Rust | `backend/src/grpc/writes.rs`（`pending_check_mbt_tests.rs`） | `pendingCheck.qnt`（`fixed`, `seed = "0x319"`, 100 トレース × 20 ステップ）を `TaktDashServiceImpl` + `StateStore` + インプロセス HTTP fake takt-mcp へ接続済み |
| **中（導入済み）** | `activity-failure-events` | Rust | `backend/src/events.rs`, `poller.rs` / `poller_cycle.rs`（`poller_activity_failure_mbt_tests.rs`） | `activityFailureEvents.qnt`（`fixed`, `seed = "0x151"`, 100 トレース × 20 ステップ、全 5 action + `init` 到達）を `Poller::read_cycle_once_at` + `events` + `ActivityStore`（SQLite）+ インプロセス HTTP fake takt-mcp へ接続済み |
| **中（導入済み）** | `poller-event-recording` | Rust | `backend/src/poller.rs`, `poller_cycle.rs`, `events.rs`（`poller_event_recording_mbt_tests.rs`） | **導入済み**（`pollerEventRecording.qnt`, `fixed`, `seed = "0x26"`, 100 トレース × 25 ステップ、全 5 action + `init` 到達、`Poller` + `StateStore` + SQLite `ActivityStore` + インプロセス HTTP fake takt-mcp へ接続済み） |
| **中（導入済み）** | `merge-wait-start` | Rust | `backend/src/mcp/tools/goal.rs`（`merge_wait_start_mbt_tests.rs`）, `backend/src/store.rs` | **導入済み**：`mergeWaitStart.qnt`（`fixed`, `seed = "0x90"`, 100 トレース × 30 ステップ、全 9 action + `init` 到達）を `resolve_awaiting_merge_at` と `is_human_merge_wait` へ接続済み |
| **中（導入済み）** | `mcp-http-session-endpoint` | Rust | `backend/src/mcp/registry.rs`（`registry_mbt_tests.rs`）, `backend/src/mcp/http.rs` | **導入済み**：`sessionEndpoint.qnt`（`fixed`, `seed = "0x365"`, 200 トレース × 25 ステップ、全 5 action + `init` および V1〜V6b 全 8 変異到達）を `McpClientRegistry`（`http_session`・`retain_configured`）＋ `HttpSession`（`Drop` → 実 `DELETE`）へ接続済み（主テスト＋必須トークン単独変更テストの 2 本構成。設計：`docs/design/quint-connect-mcp-http-session-endpoint.md`） |
| **中（導入済み）** | `run-detail-deadline` | Rust（+ TS 定数） | `backend/src/grpc/detached_read.rs`, `run_detail.rs`, `mod.rs`（`run_detail_deadline_mbt_tests.rs`）, `frontend/web/src/grpc/client.ts` | **導入済み**：`runDetailDeadline.qnt`（`fixed`, `seed = "0x59"`, 100 トレース × 60 ステップ、全 7 有効 action + 両 witness 到達＋`CHECK_WAITER` 補完テスト）を `detached`・`AwaitedCaller`・`within_budget`・`RUN_DETAIL_BUDGET`・`RUN_DETAIL_DEADLINE_MS` へ接続済み（設計：`docs/design/quint-connect-run-detail-deadline.md`） |
| **低（外部プロセス・時間境界が重い）** | `mcp-child-process`, `mcp-http-session`, `backend-shutdown-deadline` | Rust | `backend/src/mcp/`, `termination.rs` | 子プロセス・HTTP セッション・実時間タイムアウトを抽象化する seam が必要なため、優先度高の展開後に検討 |
| **対象外** | `review-thread-ack` | Shell | `j5ik2o/ci` の `scripts/review-thread-resolution.sh` | 実装が別リポジトリ（`j5ik2o/ci`）にあるため `takt-dash` 内の `quint-connect` 対象外 |
