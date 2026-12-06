# AGENTS.md

`takt-dash` で作業するエージェント向けの入口と、ルールごとの機械強制対応表です。

## 正本と前提

- 要件の正本: `docs/requirements.md`
- 製品・運用・レビュー方針の要約: `.takt/facets/knowledge/taktdash-rules.md`
- ドメインプリミティブの適用方針と優先順: `docs/domain-primitives.md`
- ローカル完了ゲート: `RUST_TEST_THREADS=1 make done`（`proto-check`・`fmt`・`clippy`・`test`・`typecheck`・`lint`・`coverage`・`aislop`）
- 追加ゲート:
  - Quint MBT: `make quint-mbt`
  - aislop 自己テスト・検査: `npm run test:aislop` / `npm run check:aislop`
  - Quint 仕様検査: `bash scripts/quint-check-specs.sh`

## ルールと強制手段の対応表

各ルールを強制する最も上位の仕組み（構造 → 型 → lint・CI・ゲート → テスト → 文書のみ）を対応づけます。
文書のみ（判断基準）のルールで同じミスが 2 回発生した場合は、修正と同じ変更でより上位の強制手段へ引き上げ、構造や型で表現不能になったルールはこの表から削除します。

| ルール | 強制レベル | 強制する仕組み（ファイル・コマンド） |
| --- | --- | --- |
| ワークスペース構成は `backend`（lib）・`frontend/cli`（bin）・`frontend/web`・`proto/` を維持し、フロントエンドから `backend` 内部へ直接依存しない | 構造 + ゲート | `Cargo.toml` / `tools/repo-gate/gate_repository.py`（`workspace-layout`、`make test` で実リポジトリ実行） |
| `.proto` と `frontend/web/src/proto` の生成物を常に一致させる | ゲート + CI | `Makefile` `proto-check`（`make done` / CI `done`） |
| proto の破壊的変更（フィールドの削除・番号の再利用・型の変更・RPC の削除）を入れない。方針は比較元の `main` の `buf.yaml` から読む | ゲート + CI | CI `done` の「Check proto compatibility」・`Makefile` `proto-breaking`（`scripts/proto-breaking-local.sh`、machine_gate の `proto_breaking`）・`tools/repo-gate/gate_ci_compat.py`（`ci-compat`、`make test` / CI `done`） |
| machine_gate は `make done` の検査に加えて、CI と同じ proto の破壊的変更の検査と e2e を流し、失敗を検査ごとの修正へ回す | ゲート | `tools/repo-gate/gate_machine_gate_rules.py`（`workflow-machine-gate`、`make test` / CI `done`） |
| `#[cfg(feature = "quint-mbt")]` を含む全 feature ターゲットを `make done` でコンパイル・lint 検査し、`E0063` 等の追随漏れを防ぐ | 型 + ゲート | `Makefile` `clippy`（`cargo clippy --workspace --all-targets --all-features -- -D warnings`）+ `tools/repo-gate/gate_makefile.py`（`--all-features` 必須検査） |
| `make done` と CI で `repo_gate`（実リポジトリ構造検査）および `npm run test:aislop` / `aislop-check` を抜けなく実行する | ゲート + CI | `Makefile` `test`（`python3 tools/repo-gate/repo_gate.py --root . --skip-make`）・`Makefile` `aislop`（`make done` から実行）+ `tools/repo-gate/gate_makefile.py` + `tools/repo-gate/gate_ci.py` + `.github/workflows/ci.yml` |
| `scripts/aislop-accepted.json` の例外は解消 issue URL とエントリ階層の `maxLines` を持ち、対象ファイルの実測行数が上限以下である | ゲート + テスト | `tools/repo-gate/gate_aislop_accepted.py` + `npm run test:aislop`（`make test` / CI `done`） |
| Rust の文字列リテラル行継続 `\` で ASCII トークン同士を無空白連結しない（GraphQL・SQL 等の破壊防止） | ゲート | `tools/repo-gate/gate_rust_strings.py`（`rust-string-continuation`、`make test` / CI `done`） |
| フロントエンドの CSS・コンポーネントで生のハードコード色や固定列グリッドを使わず CSS 変数とレスポンシブ列を使う | ゲート | `tools/repo-gate/gate_frontend_style.py`（`frontend-style`、`make test` / CI `done`） |
| ドメイン上の値（サーバー ID・ゴール ID・PR 状態・閾値など）は生成時検証済みの値オブジェクトで受け渡す | 型 + テスト | `backend/src/domain/`・`frontend/web/src/domain/`（`docs/domain-primitives.md` の順で移行中） |
| Rust・Web・`tools/repo-gate` の行カバレッジを 80% 以上に保つ | ゲート + CI | `Makefile` `coverage` + `tools/coverage/coverage_threshold.py`（`make done` / CI `done`） |
| Quint 仕様（`specs/quint/`）と `ci-specs.json`・各 `README.md` のコマンド・不変条件を一致させ、MBT ハーネスで実装と照合する | ゲート + テスト | `scripts/quint-check-specs.sh`（CI `quint`）+ `make quint-mbt`（CI `quint-mbt`） |
| E2E テストに `test.skip` / `test.only` を残さない | ゲート + CI | `Makefile` `e2e-skip-only-check`（`make e2e` / CI `e2e`） |
| PR のレビューボット指摘は修正するか根拠を示して反論し、未解決スレッドを残さない | ゲート + CI | `.github/workflows/review-thread-resolution.yml` |
| ドキュメント・UI 文言は主語・動詞・目的語を省かない日本語で書き、例外承認は対象行に理由・期限・承認者を記す | 文書のみ（判断基準） | `.takt/facets/knowledge/taktdash-rules.md` |
