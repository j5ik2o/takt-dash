# issue #177 設計：互換性を壊す変更を CI と machine_gate で止める

対象の issue：[j5ik2o/takt-dash#177](https://github.com/j5ik2o/takt-dash/issues/177)
照合基点：`origin/main` `2d9b882`
関連：[#174](https://github.com/j5ik2o/takt-dash/issues/174)（オリジン検査の不具合）、[#176](https://github.com/j5ik2o/takt-dash/issues/176)（起動時の版一致の関門）、[#190](https://github.com/j5ik2o/takt-dash/pull/190)（#174 の修正）、[#544](https://github.com/j5ik2o/takt-dash/pull/544)（Buf の互換性検査）、[#545](https://github.com/j5ik2o/takt-dash/pull/545)（#544 の失敗の実測）

一次資料：
- CI：`.github/workflows/ci.yml`（`ci-revision`・`done` の「Check proto compatibility」・`e2e`・`required-ci`）、`buf.yaml`、`scripts/check-proto-compatibility.sh`
- Make：`Makefile`（`proto-check`・`done`・`e2e`・`e2e-build`）
- e2e：`e2e/support/stack.ts`、`e2e/tests/flow-3-decisions-answer.spec.ts`、`e2e/tests/flow-4-csrf-boundary.spec.ts`、`e2e/tests/issue-304-merge-confirm-target.spec.ts`
- 書き込みの境界：`frontend/web/app/api/decisions/_shared.ts`（`requestOriginIsAllowed`）
- takt：`.takt/workflows/taktdash-change.yaml`（`machine_gate`）、`tools/repo-gate/{gate_common,gate_machine_gate_rules,gate_makefile,gate_workflow,gate_ci}.py`
- 共有 TAKT（フォーク）：`src/core/workflow/engine/SystemStepExecutor.ts`（`system_inputs` の実行順）、`src/infra/task/clone-exec.ts`（タスクのクローンの作り方）
- 必須検査：`main` のルールセット（`gh api repos/j5ik2o/takt-dash/rules/branches/main`）

---

## 1. 結論

issue の3点のうち、1点目（proto の破壊的変更の検出）と2点目（本番と同じ起動形の e2e）は、#544 と #190 で大部分が入っています。この設計は、すでにある部分を一次資料で確かめたうえで、残っている穴を埋める差分の設計です。

残っている穴は次の5つです。

1. machine_gate が proto の破壊的変更を検査しない。takt のタスク経由の変更は、PR の CI まで破壊的変更に気づかない。
2. machine_gate が e2e を流さない。#174 と同じ種類の不具合は、takt のタスクの中では見つからない。
3. LAN の IP で開いた画面からの書き込みの e2e は、ループバック以外のアドレスが無いと注記を残して成功で終わる。必須検査が試験をせずに通る経路がある。
4. listen 名と違う「ホスト名」（IP ではない名前）で開いた画面から、ブラウザが書き込む e2e が無い。
5. 「Check proto compatibility」の手順や `required-ci` の `e2e` を CI から外しても、どの検査も気づかない。

この設計では、穴ごとに次の手段で塞ぎます。

| 穴 | 塞ぎ方 | 節 |
| --- | --- | --- |
| 1 | `make proto-breaking` を足し、machine_gate の検査に `proto_breaking` を加える | §3.3、§5 |
| 2 | machine_gate の検査に `e2e`（`make e2e`）を加える | §5 |
| 3 | `stack.ts` がループバック以外のアドレスを必須にし、無ければ起動で失敗する | §4.2 |
| 4 | Chrome の名前解決の規則で `.lan` の名前と `localhost` から書き込む e2e を足す | §4.3 |
| 5 | repo-gate に CI の互換性の関門の配線を検査する `ci-compat` を足す | §3.4 |

次の2つは範囲の外にします（§7）。版の違う frontend と backend を組み合わせた e2e は、#176 の起動時の版一致の関門で扱います。本番の LaunchAgent の plist をリポジトリで管理することも、この issue では扱いません。

---

## 2. 現状の確認（一次資料と実測）

### 2.1 proto の破壊的変更の検出（#544）

- `buf.yaml` は Buf v2 の形式です。モジュールは `proto` の1つで、`breaking.use` は `FILE` です。
- 対象の proto ファイルは `proto/taktdash.proto` の1つだけです（`proto/` には ほかに `README.md` があるだけです）。サービスは `TaktDashService` の1つで、RPC は 18 個です。frontend の生成物は `frontend/web/src/proto/taktdash.ts` と `frontend/web/src/proto/google/` です。Web は `frontend/web/src/grpc/client.ts` から gRPC で backend を呼びます。gRPC の契約は、この proto がすべてです。
- Web と backend の間には、proto の外の契約が1つあります。backend（`backend/src/authority.rs`）が書くアクティビティの権威ファイル `activity-authority.json` を、Web（`frontend/web/src/server/activity-authority.ts`）が読みます。場所は環境変数 `TAKTDASH_ACTIVITY_AUTHORITY_PATH` と `TAKTDASH_DASHBOARD_ID` で両方に渡し、形の版は記録の `version`（いまは 1）で照合します。版が合わなければ Web はフェイルクローズします。Buf はこの契約を検査しません（§7）。
- CI の `done` ジョブの「Check proto compatibility」は、`make done` より前に流れます。PR では、`ci-revision` が親の順まで確かめた試験マージを、イベントの base と比べます。`main` への push では、`github.event.before` と比べます。
- 比較の方針（`buf.yaml` と `scripts/check-proto-compatibility.sh`）は、比較元のコミットから `git cat-file` で取り出します。PR が `buf.yaml` を書き換えても、その PR の検査は緩みません。最初の比較元 `475234b` に限り、採用 SHA の2つの blob を固定値と照合して使います。
- buf は `bufbuild/buf-action` を公式リリースのコミット SHA で固定し、版 1.50.0 を入れます。
- `main` のルールセットの必須検査は、`takt-dash required CI`・`Check unresolved comments`・`Quint Verify Gate` の3つです。`required-ci` は `ci-revision`・`done`・`e2e`・`quint`・`quint-mbt` のすべての成功を要求します。

#545（使い捨ての PR）は、`Server.kind` の削除で `done` の「Check proto compatibility」が `FIELD_NO_DELETE` を出し、exit 100 で失敗することを CI で実測しました（run 47336206441）。ただし、次の2点はまだ実測していません。

- 比較元が最初の基点 `475234b` だったため、方針を比較元から読む通常の経路は、失敗する場面を CI でまだ見ていません。
- 同じ PR では `e2e`・`quint-mbt`・`coverage` も落ちています。`required-ci` が赤いことだけでは、Buf が止めた証拠になりません。

### 2.2 issue の4種類と buf 1.50.0 の規則（手元で実測）

`main` `2d9b882` の `proto/` と `buf.yaml`・`scripts/check-proto-compatibility.sh` を一時リポジトリにコミットし、1つずつ書き換えて CI と同じスクリプトで比べました。buf は npm の `@bufbuild/buf@1.50.0` です。

| 変更 | 例 | 終了コード | 報告された規則 |
| --- | --- | --- | --- |
| フィールドの削除 | `string kind = 3;` を消す | 100 | `FIELD_NO_DELETE` |
| 削除して番号と名前を予約 | `reserved 3; reserved "kind";` に置き換える | 100 | `FIELD_NO_DELETE` |
| フィールド番号の再利用 | `string kind = 3;` を `int32 cores = 3;` に置き換える | 100 | `FIELD_SAME_NAME`・`FIELD_SAME_JSON_NAME`・`FIELD_SAME_TYPE` |
| 型の変更 | `string kind = 3;` を `bytes kind = 3;` に置き換える | 100 | `FIELD_SAME_TYPE` |
| RPC の削除 | `rpc ListGoalRegistrationProposals` を消す | 100 | `RPC_NO_DELETE` |
| フィールドの追加（互換） | `Server` に `string label = 9;` を足す | 0 | なし |

issue が挙げる4種類は、いまの `FILE` 方針ですべて失敗します。`FILE` 方針では、番号を予約してもフィールドを削除できません。不要になったフィールドは、残したまま使わない形にします。この厳しさは #544 の方針のままとし、この issue では変えません。

### 2.3 本番と同じ起動形の e2e（#190）

- 本番の Web は `next start -H 0.0.0.0 -p 3000` で待ち受けます（#174 の調査のコメント。launchd の `-H 0.0.0.0` が `request.url` に入ることを実測している）。backend は `target/debug/takt-dash-backend --config … --listen 127.0.0.1:50051 --sqlite …` で動きます（`README.md`、`scripts/deploy-backend.sh`）。
- `e2e/support/stack.ts` の `startStack` は、backend を `--config <一時> --listen 127.0.0.1:<空き番号> --sqlite <一時>` で起動します。Web は `next start -H 0.0.0.0 -p <空き番号>` で起動し、`TAKTDASH_BACKEND_ADDR`・`TAKTDASH_ACTIVITY_AUTHORITY_PATH`・`TAKTDASH_DASHBOARD_ID` を渡し、`TAKTDASH_ALLOWED_HOSTS` を消します。backend にも `TAKTDASH_ACTIVITY_AUTHORITY_PATH` と `TAKTDASH_DASHBOARD_ID` を渡します。固定の 3000・50051 は使わないので、e2e が本番の LAN と VPN からの利用を壊すことはありません。
- 画面を開く URL は `http://127.0.0.1:<番号>` で、listen 名の `0.0.0.0` と違います。ループバック以外の IPv4 があれば、`lanWebUrl` として `http://<LAN の IP>:<番号>` も用意します。
- #174 の回帰テストは次の3か所にあります。
  - `flow-3-decisions-answer.spec.ts`：ブラウザが `127.0.0.1` と LAN の IP の画面から回答を送ります。`Origin` ヘッダが開いた URL と同じであることと、モックの takt-mcp に `takt_answer_goal_question` が1件届くことを確かめます。
  - `flow-4-csrf-boundary.spec.ts`：同じ URL の `Origin` 付きの書き込みは 200 でモックまで届き、別のオリジン・`sec-fetch-site: cross-site`・DNS リバインディング・`Origin` 無しは 403 になることを確かめます。
  - `frontend/web/test/api/decisions-routes.test.ts`：単体テストで、LAN の IP 宛ての3つの場合を確かめます（`make test`）。
- 書き込みの API は `answer`・`withdraw`・`merge`・`goal-registration/approve`・`goal-registration/reject` の5つで、どれも `_shared.ts` の同じ境界を通ります。ブラウザからの操作は `issue-304`・`issue-307`・`issue-308`・`issue-311` の e2e が `127.0.0.1` の画面から確かめています。
- `e2e` ジョブは `required-ci` の必須で、`make e2e` の成功を要求します。直近の `main` の run 47626383361 では 120 件が 10.1 分で通りました。

ただし、ループバック以外のアドレスが無いときに、注記を残して成功で終わる試験が3つあります。`flow-3` の LAN の場合と `flow-4` の2つ目の試験は、`stack.lanWebUrl` が無いときに抜けます。`issue-304` の LAN と VPN の場合は、試験の中の `nonLoopbackWebUrls`（spec の 55-69 行）が空のときに抜けます。`line` の出力には注記が出ません。各試験の所要時間（約 6.5 秒）は分離したスタックの起動が大半を占めるため、CI で LAN の場合が実際に走ったかを、記録からは判別できませんでした。

### 2.4 machine_gate（`.takt/workflows/taktdash-change.yaml`）

- `machine_gate` は `mode: system` で、`fmt`・`clippy`・`test`・`typecheck`・`lint`・`proto_check` の6つを `system_inputs` の `command` として流します。失敗した検査ごとに `fix_machine_gate_<名前>` へ進み、6つの `exit_code == 0` がそろったときだけ `aislop_gate` へ進みます。
- 共有 TAKT の `SystemStepExecutor` は、`system_inputs` を `for … await` で上から順に1つずつ流します。並行には流しません。`proto-check` が `frontend/web/src/proto` を消して作り直しても、ほかの検査と取り合いにはなりません。
- 共有 TAKT（`dist/infra/task/clone.js` の 303-335 行）は、タスクのクローンを次のどれかの形で作ります。どの形でも `cloneAndIsolate` が `git clone --no-local [--reference … --dissociate]` で複製し、そのあと `git remote remove origin` で `origin` を消します（`clone-exec.js` の 290 行、`clone.js` の 335 行）。浅いクローンではありません。
  - タスクのブランチが元のリポジトリにあれば、そのブランチを複製します。
  - 無ければ、ベースのブランチ（`--branch <ベースのブランチ>`）か、取り寄せたベースのコミットから複製し、`git checkout -b <タスクのブランチ>` で枝を作ります。取り寄せた場合は、ベースの先端を `refs/takt/base/<ベースのブランチ>`（`gitBranchValidation.js` の 64 行）に置きます。
  - タスクのクローンには `origin/main` がありません。ベースのブランチはゴールのブランチのこともあるので、`main` も `refs/takt/base/main` もあるとは限りません。
- 共有 TAKT は、ステップの中で `git add` と `git commit` を禁じています（`src/shared/prompts/ja/parts/git_rules.md` の 1-3 行）。コミットはワークフローが終わったあとにだけ行われます（`postExecution.js` の 49 行）。machine_gate が流れる時点では、タスクの変更は作業ツリーに未コミットのまま（未追跡のファイルを含む）あります。
- repo-gate は machine_gate の形を固定しています。
  - `gate_common.GATE_TARGETS` が6つの検査名を持ちます。この一覧は、machine_gate の `system_inputs`（`gate_machine_gate_rules`）と、`make done` が流すターゲット（`gate_makefile.check_machine_gate_declarations`）の両方の正本です。
  - `gate_machine_gate_rules.MACHINE_GATE_COMMANDS` が、各検査のコマンドの全文を固定しています。
  - 成功の条件は、全検査の `exit_code == 0` を `&&` でつないだ形だけを受け付けます。
- `loop_monitors` の `ignore_steps` に、6つの `fix_machine_gate_*` が並んでいます。

### 2.5 §3.3 の手順の手元での実測

§3.3 の手順（作業ツリーのコミット・試験マージ・proto の外の衝突の扱い）を、2026-12-07 に一時リポジトリで実測しました。buf は npm の `@bufbuild/buf@1.50.0`、git は 2.56.1 です。比べる proto は `main` `2d9b882` の `proto/taktdash.proto` で、方針は同じコミットの `buf.yaml` と `scripts/check-proto-compatibility.sh` です。proto ファイル1つの一時リポジトリで数秒で終わる確認なので、`heavy-queue` は通していません。

| 番号 | 場合 | 期待 | 結果 |
| --- | --- | --- | --- |
| 1 | §2.2 の6つの場合を、作業ツリーのコミット経由で比べる | §2.2 と同じ規則と終了コード | 一致。削除と予約した削除は 100 で `FIELD_NO_DELETE`、再利用は 100 で `FIELD_SAME_NAME`・`FIELD_SAME_JSON_NAME`・`FIELD_SAME_TYPE`、型の変更は 100 で `FIELD_SAME_TYPE`、RPC の削除は 100 で `RPC_NO_DELETE`、追加は 0 |
| 1b | §6.1 の4つの変更を1つのコミットに入れる | フィールドごとに §6.1 の表の規則 | 一致。`Server` の番号 2 に `FIELD_NO_DELETE`、番号 3 に `FIELD_SAME_NAME`・`FIELD_SAME_JSON_NAME`・`FIELD_SAME_TYPE`（`string` → `int32`）、番号 4 に `FIELD_SAME_TYPE`（`bool` → `string`）、`TaktDashService.ListGoalRegistrationProposals` に `RPC_NO_DELETE` |
| 2a | `main` と proto の外で衝突する枝に、未コミットの番号の再利用を置き、`HEAD` だけを試験マージする（直す前の手順） | 0 で通ってしまう（穴の再現） | `merge-tree` は 1（衝突は `other.txt` だけ）、buf は 0。未コミットの番号の再利用を見逃すことを再現した |
| 2b | 2a と同じ状態で、作業ツリーのコミットを試験マージする（直した手順） | `merge-tree` は 1 で、衝突は `other.txt` だけ。buf は 100 | 一致。buf は 100 で `FIELD_SAME_NAME`・`FIELD_SAME_JSON_NAME`・`FIELD_SAME_TYPE` |
| 2c | 2b から破壊的変更を除く（`main` は分岐のあとに `Server.label = 9` を足している） | 0 | 一致。`merge-tree` は 1（衝突は `other.txt` だけ）、buf は 0 |
| 2d | 2c と同じ状態で、作業ツリーの `proto/` を `main` の先端と比べる（レビューの代案） | `main` が足した `label` を削除と見て 100 | 一致。buf は 100 で `FIELD_NO_DELETE`（誤った失敗） |
| 2e | 枝も `Server` に番号 9 を別の型で足し、proto の中で衝突させる | `NG:` | 一致。衝突は `other.txt` と `proto/taktdash.proto` で、`NG` |
| 3 | 流したあとのリポジトリ | index・作業ツリー・参照が変わっていない | 一致。`git status --porcelain` は空、参照は `main` と `topic` だけ |

2a と 2b の差が、レビューの致命的 1 の穴とその直しです。2c と 2d の差が、proto の外の衝突のときに試験マージの `proto/` を使う理由です。

---

## 3. proto の破壊的変更の検出

### 3.1 道具と方針

道具は Buf（`buf breaking`）のまま変えません。方針は `buf.yaml` の `FILE` のままにし、比較の方法は `scripts/check-proto-compatibility.sh`（比較元の `proto/` を `git archive` で渡す）のままにします。CI の「Check proto compatibility」も変えません。

この issue で足すのは、CI の外（手元と machine_gate）で同じ検査を流す入口と、CI の配線が外されたことに気づく repo-gate の検査です。

### 3.2 buf の版の正本

machine_gate を流す takt の機械にも、開発者の手元にも、buf は入っていません。そこで、ルートの `package.json` の `devDependencies` に `@bufbuild/buf` を版 `1.50.0` ちょうどで足します。版の正本は `package-lock.json` の完全性ハッシュになり、`npm ci` で入ります。

CI の「Check proto compatibility」は、今のまま `bufbuild/buf-action` で版 1.50.0 を入れます。この手順は信頼の起点として `make done` と `npm ci` より前に置いてあるので、動かしません。そのかわり、§3.4 の `ci-compat` で、`buf-action` の `version` と `package.json` の `@bufbuild/buf` の版が同じであることを検査します。片方だけを上げる変更は `make test` で落ちます。

### 3.3 `make proto-breaking`

`Makefile` に次のターゲットを足します。中身は `scripts/proto-breaking-local.sh` に置き、`Makefile` からはこのスクリプトを呼ぶだけにします。

```make
# proto の破壊的変更を、main へ試しにマージした proto と main の先端の proto で比べる（CI の「Check proto compatibility」と同じ比べ方）。
# make done には入れない（CI では done ジョブの専用の手順が流す）。machine_gate の proto_breaking が流す。
proto-breaking:
	test -x node_modules/.bin/buf || npm ci
	PATH="$(CURDIR)/node_modules/.bin:$$PATH" bash scripts/proto-breaking-local.sh
```

`scripts/proto-breaking-local.sh` の手順は次の通りです。

1. `main` の先端を取ります。`PROTO_BREAKING_MAIN` が与えられていればそれを使い、無ければ `git fetch --no-tags --quiet https://github.com/j5ik2o/takt-dash.git main` の `FETCH_HEAD` を使います。takt のタスクのクローンには `origin` が無いので、公開のリポジトリの URL から直接取ります。リポジトリは公開なので、認証は要りません。
2. 作業ツリーをそのまま表すコミットを作ります。§2.4 の通り、machine_gate の時点ではタスクの変更は未コミットなので、`HEAD` だけを使うと変更の前を比べてしまい、破壊的変更を常に見逃します。一時の index で次のように作り、本物の index・ブランチ・作業ツリーには触れません。
   ```sh
   idx="$tmp/index"
   GIT_INDEX_FILE="$idx" git read-tree HEAD
   GIT_INDEX_FILE="$idx" git add -A          # 未追跡のファイルも含める。.gitignore は守る
   tree=$(GIT_INDEX_FILE="$idx" git write-tree)
   work=$(git commit-tree -p HEAD -m proto-breaking "$tree")   # どの参照からも指されない
   ```
   作者の名前とメールは、`GIT_AUTHOR_*`・`GIT_COMMITTER_*` に固定の値を渡します。クローンの設定に頼りません。
3. CI と同じく、試験マージを `main` の先端と比べます。`git merge-tree --write-tree --name-only --no-messages <main の先端> "$work"` で、作業ツリーを変えずに試験マージの木を作ります。比較元は `main` の先端です。
   - 衝突が無ければ（終了コード 0）、その木を使います。
   - 衝突があっても（終了コード 1）、衝突したファイルの一覧に `proto/` の下のファイルが無ければ、その木を使います。`merge-tree` は衝突したファイルにだけ衝突の印を書き、ほかのファイルは通常のマージの結果を木に入れるので、木の `proto/` はきれいにマージされています。`main` から離れたゴールのブランチのタスクが、proto と関係の無い衝突で止まることはありません。
   - `proto/` の下のファイルが衝突したときだけ、手順 6 の `NG:` で終わります。この場合は、`main` を取り込んでから比べる必要があります。
   - 終了コードが 0 と 1 以外のとき（共通の祖先が無い、`merge-tree` の内部の誤りなど）は、木を使わずに手順 6 の `NG:` で終わります。

   その木の `proto/` を `git archive` で一時ディレクトリへ展開し、検査の入力にします。分岐点と比べる形にすると、分岐のあとで `main` と枝の両方が同じ番号のフィールドを足したときに、枝の側だけを見て通してしまいます。レビューで挙がった代案の「衝突したら作業ツリーの `proto/` を `main` の先端と比べる」形は、分岐のあとで `main` が足したフィールドが枝の側に無いので、それを削除と見て誤って落ちます（§2.5 の 2d）。試験マージの `proto/` と比べれば、CI と同じ差分を見ます。
4. 方針（`buf.yaml` と `scripts/check-proto-compatibility.sh`）は、`main` の先端から `git cat-file` で一時ディレクトリへ取り出します。作業ツリーの `buf.yaml` は使いません。修正の手順が `buf.yaml` や `check-proto-compatibility.sh` を書き換えても、関門は緩みません。ただし、`scripts/proto-breaking-local.sh` と `Makefile` の `proto-breaking` は作業ツリーのものが流れます。修正の手順がこの2つを書き換えれば、machine_gate は緩みえます。その場合も、PR の CI の「Check proto compatibility」は比較元の方針で流れるので、マージは止まります。machine_gate は CI の手前の関門で、最後の砦は CI です。PR の CI も base の先端（`main` の先端）から方針を読むので、手元と CI は同じ方針で比べます。
5. 試験マージの `proto/` を展開した一時ディレクトリで、`GIT_DIR` にリポジトリを指定して、取り出した `check-proto-compatibility.sh <main の先端> <一時の buf.yaml>` を流します。スクリプトは比較元を `git archive` で取り、入力に一時ディレクトリ（`.`）を使います。終了コードはそのまま返します。buf が破壊的変更を見つけたときは 100 です。手順 2 から 5 の組み合わせを、§2.5 の通り手元で確かめました。
6. 比較元を解決できないとき（取得の失敗、`proto/` の下の衝突、`merge-tree` の終了コードが 0 と 1 以外、`main` の先端に `buf.yaml` が無い）は、`NG: 比較元を解決できません: <理由>` を出して 2 で終わります。

GNU make はレシピの失敗の終了コードを一律に 2 へ変えます（`Makefile` の `prod-check` の注記の通り）。`make proto-breaking` と machine_gate のコマンドの終了コードは、どちらの失敗でも 2 になります。2つの失敗は終了コードではなく出力で区別します。比較元を解決できないときは出力に `NG: 比較元を解決できません` で始まる行が出（make がレシピの行を先に表示するので、出力の先頭とは限りません）、破壊的変更のときは buf の JSON の行（`"type":"FIELD_NO_DELETE"` など）が出ます。

`git fetch` の取得先は `FETCH_HEAD` だけで、ローカルのブランチ・index・設定は変えません。手順 2 のコミットと手順 3 の木は、どの参照からも指されないオブジェクトとして残り、git の掃除で消えます。何度流しても同じ結果になります。

`refs/takt/base/<ベース>` は使いません。ベースのブランチがゴールのブランチのことがあり、`main` の先端とは限らないからです。

### 3.4 CI の配線を固定する repo-gate の `ci-compat`

`tools/repo-gate/gate_ci_compat.py` を足し、`repo_gate.py` の検査に `ci-compat` として加えます（`make test` で実リポジトリに流れます）。検査する内容は次の通りです。

- `.github/workflows/ci.yml` の `done` ジョブに、`check-proto-compatibility.sh` を比較元のコミットから取り出して流す手順があり、`make done` より前にある。その手順に `continue-on-error` も、常に偽の `if` も無い。
- `done` ジョブの `buf-action` の `version` が、ルートの `package.json` の `@bufbuild/buf` の版と同じである。
- `e2e` ジョブが `make e2e` を流す。
- `required-ci` の `needs` に `done` と `e2e` があり、両方の `result` が `success` であることを要求している。

repo-gate の行カバレッジは 80% 以上が必要なので、`repo_gate_test.py` に、各条件を1つずつ壊した入力で失敗することを確かめる試験を足します。

`ci-compat` は PR 自身の木の `ci.yml` と repo-gate で流れます。配線を外す PR が `gate_ci_compat.py` も同時に書き換えれば、`ci-compat` は通ります。止められるのは、うっかり配線を外した変更だけです。意図して外す変更は、PR のレビューで止めます。

---

## 4. frontend と backend の組の e2e

### 4.1 本番と同じ起動形

起動形は §2.3 の通り、すでに本番と同じです（Web は `0.0.0.0` で待ち受け、backend は `--config`・`--listen 127.0.0.1:…`・`--sqlite`）。この issue では起動の引数を変えません。`stack.ts` のコメント「本番と同じく Web は 0.0.0.0 で待ち受け」を根拠に、起動の引数を変える変更は、この設計を更新する変更として扱います。

### 4.2 LAN の IP の場合を必須にする

`stack.ts` の `Stack.lanWebUrl` の型を `string | undefined` から `string` に変えます。ループバック以外の IPv4 が無いときは、`startStack` が「ループバック以外の IPv4 アドレスがありません。LAN の IP で開いた画面の書き込みを確かめられません。」で失敗します。

次の3か所の、注記を残して成功で終わる分岐を消します。

- `e2e/tests/flow-3-decisions-answer.spec.ts`（LAN の IP で開いた画面から回答できる）：`stack.lanWebUrl === undefined` の分岐
- `e2e/tests/flow-4-csrf-boundary.spec.ts`（`Origin` の無い書き込みが LAN の IP 宛てでも拒否される）：`stack.lanWebUrl === undefined` の分岐
- `e2e/tests/issue-304-merge-confirm-target.spec.ts`（LAN や VPN のアドレスで開いた画面）：`nonLoopbackWebUrls` が空のときの分岐。`startStack` がアドレスを必須にしても、この試験は自分でアドレスを挙げるので、空なら失敗するように直します。

`startStack` は、撮影の手順の `e2e/screenshot/capture.spec.ts`（`make e2e-screenshots`）も使います。LAN を必須にすると、ループバック以外のアドレスが無い機械では撮影も起動で落ちます。撮影は CI と machine_gate には入っていないので、関門には影響しません。撮影の手順を流す人は、ネットワークにつながった機械で流します。この影響を `docs/layout.md` の「撮影」に書き足します。

takt を流す Mac mini には LAN のアドレスがあります。GitHub の `ubuntu-latest` にもループバック以外のアドレスがあるはずですが、§2.3 の通り記録からは確かめられていません。実装の PR の `e2e` ジョブが起動で落ちないこと（§6.3 の 2 の出力）で確かめます。ネットワークにつながっていない手元の機械では e2e が起動で落ちますが、関門の合格条件を緩めないことを優先します。

### 4.3 listen 名と違うホスト名から書き込む

`e2e/tests/issue-177-hostname-write.spec.ts` を足します。Chrome の起動の引数に `--host-resolver-rules=MAP taktdash-e2e.lan 127.0.0.1` を渡し、DNS を使わずに名前を `127.0.0.1` へ向けます。`.lan` は `_shared.ts` の `PRIVATE_NAME_SUFFIXES` にある私設の名前なので、`TAKTDASH_ALLOWED_HOSTS` を設定しなくても通るはずの名前です。

試験は次の2つの URL で、同じ手順を流します。

- `http://taktdash-e2e.lan:<番号>/decisions`
- `http://localhost:<番号>/decisions`

手順は `flow-3` の LAN の場合と同じです。判断待ちの質問に回答を入力して「回答する」を押し、次の3つを確かめます。

1. 書き込みの要求の `Origin` ヘッダが、開いた URL のオリジンと同じである。
2. 「回答を送信しました。」の状態表示が出る。
3. モックの takt-mcp に `takt_answer_goal_question` が1件届く。

Chrome は、DNS で引ける名前への `http` の遷移を `https` へ上げようとすることがあります。上げる試みが失敗すれば `http` に戻りますが、時間がかかります。この試験に限り、起動の引数に `--disable-features=HttpsUpgrades` も渡します。どちらの引数も `test.use({ launchOptions: { args: [...] } })` でこのファイルだけに効かせ、ほかの試験の起動の条件は変えません。

### 4.4 #174 の回帰テストの置き場所

#174 の回帰テストは、§2.3 の3か所と、§4.3 の新しい試験です。置き場所はどれも `e2e/tests/` と `frontend/web/test/api/` のままにします。`make e2e` と `make test` から外れる置き方はしません。

### 4.5 必須検査としての配線

`e2e` ジョブと `required-ci` の配線は変えません。§3.4 の `ci-compat` で、この配線が外されたら `make test` が落ちるようにします。`make e2e` の `e2e-skip-only-check` は、`test.skip` と `test.only` が残ることを、これまで通り止めます。

---

## 5. machine_gate への反映

### 5.1 検査の追加

`machine_gate` の `system_inputs` の末尾に、次の2つを足します。`proto_check` は `frontend/web/src/proto` を作り直すので、`e2e` はその後ろに置きます。`system_inputs` は上から順に流れるので、取り合いにはなりません。

```yaml
      - type: command
        as: proto_breaking
        command: "bash -o pipefail -c 'make proto-breaking 2>&1 | tail -c 60000'"
        timeout_ms: 600000
      - type: command
        as: e2e
        command: "bash -o pipefail -c 'make e2e 2>&1 | tail -c 60000'"
        timeout_ms: 2700000
```

- `make e2e` は `e2e-build`（`cargo build -p takt-dash-backend` と `next build`）と 120 件の試験を流します。CI では試験だけで 10.1 分かかったので、上限は 45 分にします。共有 TAKT の `timeout_ms` の上限は 2147483647 なので、45 分は受け付けられます。時間切れのときは、共有 TAKT の `runBoundedCommand` がコマンドを止めて `timed_out` を立て、`exit_code` は 0 になりません。時間切れが合格として扱われることはありません。
- e2e の Playwright は `channel: "chrome"` を使います。takt を流す Mac mini には Chrome が入っている前提です。実装の PR で、Mac mini の Chrome で `make e2e` が通ることを確かめます（§6.4）。
- e2e は空きポートを使い、固定の 3000・50051 を使いません。takt のタスクの e2e が本番の Web と backend を止めることはありません。
- 機械を占有する時間は、1周あたり15分から25分ほど延びます。takt の `concurrency` が並べるタスクの数だけ e2e が同時に走ります。

成功の条件は、8つの検査の `exit_code == 0` を `&&` でつないだ形にします。失敗したときは、`proto_breaking` なら `fix_machine_gate_proto_breaking` へ、`e2e` なら `fix_machine_gate_e2e` へ進みます。どちらにも当てはまらなければ、今まで通り `ABORT` へ進みます。`loop_monitors` の `ignore_steps` に、新しい2つの修正の手順を足します。いまの repo-gate は `ignore_steps` を検査しないので、§5.3 で検査を足します。

### 5.2 修正の手順

`fix_machine_gate_proto_breaking` は、ほかの `fix_machine_gate_*` と同じ形にします。指示には次のことを書きます。

- 互換性を保つ形に直してください。フィールドを消さずに残す、番号を使い回さずに新しい番号のフィールドを足す、型を変えずに新しいフィールドを足す、RPC を消さずに残す、の形です。
- `buf.yaml`・`scripts/check-proto-compatibility.sh`・`scripts/proto-breaking-local.sh`・`Makefile` の `proto-breaking` を書き換えてはなりません。方針は `main` の先端から読むので、前の2つを書き換えても関門は緩みません。後の2つを書き換えて machine_gate を通しても、PR の CI で止まります。
- 出力に `NG: 比較元を解決できません` で始まる行があるときは、コードの問題ではありません。「裏付けられた原因を安全に修正または検証できない」として `ABORT` へ進んでください。

`fix_machine_gate_e2e` の指示には、次のことを書きます。

- `test.skip`・`test.only` を足したり、試験の期待を緩めたりして通してはなりません。
- `e2e/support/stack.ts` の起動の引数（`-H 0.0.0.0`・`--listen`）を変えて通してはなりません。
- 失敗の原因がコードではなく環境のとき（Chrome が無い・起動できない、ループバック以外のアドレスが無い、`npm ci` やビルドの依存の取得の失敗、時間切れ）は、直せる問題ではありません。「裏付けられた原因を安全に修正または検証できない」として `ABORT` へ進んでください。この行き先は、ほかの `fix_machine_gate_*` と同じ ABORT の規則を使います。

互換性を壊す変更を意図して入れる場合は、takt のタスクの中では扱いません。先に `main` の `buf.yaml` を変える PR を、レビューを通してマージする必要があります。方針は比較元から読むので、同じ PR の中で方針を緩めても効きません。

### 5.3 repo-gate の変更

`GATE_TARGETS` は、machine_gate の検査と `make done` のターゲットの両方の正本になっています。`make done` には e2e と `proto-breaking` を入れないので、一覧を2つに分けます。

| 名前 | 中身 | 使う検査 |
| --- | --- | --- |
| `DONE_TARGETS` | `fmt`・`clippy`・`test`・`typecheck`・`lint`・`proto_check` | `gate_makefile.check_machine_gate_declarations` |
| `MACHINE_GATE_TARGETS` | `DONE_TARGETS` と `proto_breaking`・`e2e` | `gate_machine_gate_rules`、`gate_workflow` |

あわせて、次を変えます。

- `GATE_MAKE_TARGETS` に `"proto_breaking": "proto-breaking"` を足します。
- `MACHINE_GATE_COMMANDS` に、§5.1 の2つのコマンドの全文を足します。
- 関数名 `check_machine_gate_five_checks` と、メッセージの「6検査」を、数に依らない名前と言い回しに直します。
- `loop_monitors` の `cycle: [machine_gate]` の `ignore_steps` が、すべての `fix_machine_gate_<名前>` を含むことを検査します。
- `repo_gate_test.py` に、8つのうち1つを欠いた場合、コマンドを変えた場合、成功の条件から1つ外した場合、`ignore_steps` から修正の手順を1つ外した場合に落ちる試験を足します。

### 5.4 共有 TAKT が止まっている間の確かめ方

共有 TAKT は再開するまで run を流せません。そのため、machine_gate を takt の run として流す確かめは、実装の PR ではできません。実装の PR では、次の3つで関門の正しさを保証します。

1. **形の検査**：repo-gate（`make test`）が、8つの検査・コマンドの全文・失敗の行き先・成功の条件を検査します。CI の `done` で流れます。
2. **コマンドの再現**：takt のタスクのクローンと同じ条件を手で作り、machine_gate の `proto_breaking` と `e2e` のコマンドの全文をそのクローンで流します。手順は次の通りです。
   1. `git clone --no-local <作業ツリー> <一時ディレクトリ>/clone` でクローンし、`git -C <一時ディレクトリ>/clone remote remove origin` で `origin` を消す。
   2. `.takt/workflows/taktdash-change.yaml` から `as: proto_breaking` と `as: e2e` の `command` を読み、クローンの直下で `bash -c` に渡す（重い処理なので `heavy-queue run --` で包む）。
   3. 次の4つの場合を流し、結果を実装の PR の本文に記録する。
      - 互換の変更をコミットしたブランチ：`proto_breaking` と `e2e` が 0 で終わる。
      - 破壊的変更をコミットしたブランチ：`proto_breaking` が 0 以外で終わり、出力に buf の規則が出る。
      - 破壊的変更を**コミットせずに**作業ツリーに置いた状態（takt の machine_gate と同じ状態）：`proto_breaking` が 0 以外で終わり、出力に buf の規則が出る。手順 2 の穴の回帰を見る場合で、これが通れば関門は takt の中で働いていない。
      - `main` と proto の外のファイルだけが衝突するブランチに、破壊的変更を置いた状態：`NG:` で止まらず、buf の規則が出て 0 以外で終わる。
3. **CI の実測**：§6 の通り、同じ方針と同じスクリプトが CI で失敗と成功を出すことを実測します。

共有 TAKT が再開したあと、最初の taktdash-change の run の `machine_gate` の記録で、8つの検査が流れたことを確かめます。これは実装の PR の完了条件には入れず、再開後の確認として #177 に記録します。

---

## 6. 完了条件の実測方法

### 6.1 proto の破壊的変更で CI が落ちる

実装の PR をマージしたあとに流します。通常の経路（方針を比較元の `main` から読む経路）を確かめるためです。

1. `main` から使い捨てのブランチ `verify/issue-177-proto-breaking` を作る。
2. 1つのコミットで、`proto/taktdash.proto` に次の4つの変更を入れる。それぞれ別のフィールドか RPC に入れる。続けて `make proto-gen` で生成物をそろえる。
   - フィールドの削除（例：`Server.name = 2` を消す）
   - フィールド番号の再利用（例：`Server.kind = 3` を `int32 cores = 3` に置き換える）
   - 型の変更（例：`Server.connected = 4` を `string` にする）
   - RPC の削除（例：`ListGoalRegistrationProposals` を消す）
3. draft の PR を開く（本文は `Refs #177`、検証の専用であることを書く）。
4. 次の3つを観測し、run の URL とログの行を #177 に記録する。
   - `done` の最初に失敗した手順が「Check proto compatibility」で、終了コードが 100 である。
   - その出力に、変更ごとに次の規則がそろっている。4つを1つのコミットに入れるので、buf の各行の `message`（フィールドの番号と名前、RPC の名前）で、どの変更がどの規則を出したかを対応づけて記録する。

     | 変更 | 対象 | 出るはずの規則 |
     | --- | --- | --- |
     | フィールドの削除 | `Server.name`（2） | `FIELD_NO_DELETE` |
     | フィールド番号の再利用 | `Server.kind`（3）→ `int32 cores = 3` | `FIELD_SAME_NAME`・`FIELD_SAME_JSON_NAME`・`FIELD_SAME_TYPE` |
     | 型の変更 | `Server.connected`（4）`bool` → `string` | `FIELD_SAME_TYPE` |
     | RPC の削除 | `TaktDashService.ListGoalRegistrationProposals` | `RPC_NO_DELETE` |

     `FIELD_SAME_TYPE` は再利用と型の変更の両方で出るので、規則の名前だけでなく `message` の番号（3 と 4）で区別する。この対応は §2.5 の 1b で手元で確かめた。
   - `Proto policy` の行の `policy_revision` が PR の base（`main`）の SHA である。
5. 同じブランチの手元で `make proto-breaking` を流し、0 以外で終わって同じ規則が出ることを記録する（make を通すので終了コードは 2 になる）。続けて、同じ4つの変更を `main` の上で**コミットせずに**置いた作業ツリーでも流し、同じ結果になることを記録する。§5.4 の 2 の4つの場合も、このとき流す。
6. 記録したら PR を閉じ、ブランチを消す。

`e2e`・`quint-mbt` などがあわせて落ちても、観測は 4 の3点で判断します。

### 6.2 通常の変更で CI が通る

1. `main` から使い捨てのブランチ `verify/issue-177-proto-additive` を作り、`Server` に新しい番号のフィールドを1つ足して `make proto-gen` を流す。backend と Web はそのフィールドを使わなくてよい。
2. draft の PR で、「Check proto compatibility」が 0 で終わり、`takt-dash required CI` が成功することを記録する。
3. 実装の PR そのもの（proto に触れない変更）の CI が成功することも、あわせて記録する。

### 6.3 本番と同じ起動形の e2e が書き込みまで通る

1. 実装の PR の `e2e` ジョブの記録で、次の試験が通ったことを確かめる。§4.2 で注記だけの成功の経路は無くなるので、通ったことがそのまま書き込みまで届いた証拠になる。
   - `flow-3` の `127.0.0.1` と LAN の IP の場合
   - `flow-4` の2つの試験
   - `issue-177-hostname-write` の `taktdash-e2e.lan` と `localhost` の場合
2. 起動したスタックが使った LAN の IP を、`startStack` が1行だけ出力する（IP アドレスだけを出し、環境変数やログの本文は出さない）。この行を記録に残す。
3. e2e が #174 を止められることを、使い捨てのブランチ `verify/issue-177-origin-regression` で確かめる。`_shared.ts` の `requestOriginIsAllowed` を #174 の不具合の形（`new URL(origin).origin === new URL(request.url).origin`）に戻し、`e2e` ジョブで `flow-3` と `issue-177-hostname-write` が 403 で落ちることを記録する。`done` の単体テストもあわせて落ちるが、観測は `e2e` ジョブの失敗した試験の名前で判断する。記録したら PR を閉じ、ブランチを消す。

### 6.4 machine_gate の e2e が takt の機械で流れる

Mac mini の作業ツリーで、§5.4 の 2 の手順で `e2e` のコマンドを流し、0 で終わることと所要時間を記録します。上限の 45 分に対して余裕があることを確かめます。

---

## 7. 範囲の外と役割分担

| 項目 | 扱い |
| --- | --- |
| 版の違う frontend と backend を組み合わせた e2e（片方だけ古い版） | 範囲の外。gRPC の契約の後方互換は、この issue の Buf の検査で止める。実行時に版が混ざることは、#176 の起動時の版一致の関門で止める。#176 が版の違う組の書き込みを拒む設計になれば、版の混ざった組で書き込みが通ることを確かめる e2e は、#176 の関門と矛盾する。残る穴として、Buf は proto の外の契約（§2.1 の `activity-authority.json`）と、proto の形を変えない意味の変更（必須として扱い始めた値など）を検査しない。前者は記録の `version` の照合で Web がフェイルクローズし、後者は #176 の版一致で止める。 |
| 本番の LaunchAgent の plist をリポジトリで管理する | 範囲の外。e2e の起動形は §4.1 の通り本番に合わせ、`stack.ts` のコメントと、この設計を根拠にする。 |
| Tailscale の `*.ts.net` の名前（公開の DNS で引ける名前）からの書き込み | 範囲の外。`TAKTDASH_ALLOWED_HOSTS` の単体テストが扱う。e2e は `TAKTDASH_ALLOWED_HOSTS` を消して起動するので、設定なしで通る名前（IP・`.lan`・`localhost`）だけを確かめる。 |
| Tailscale の IP（`100.x`）からの書き込み | IP の値そのものは、LAN の IP と同じ規則で判定される（`hostnameIsLocallyResolved` の IP の扱い）。LAN の IP の e2e で代表させる。 |
| `FILE` 方針を緩める（予約したフィールドの削除を許す、など） | 範囲の外。方針の変更は `main` の `buf.yaml` を変える別の PR で扱う。 |
| 展開済みの本番への読み取りの確認（`make e2e-prod`） | 変えない。 |

---

## 8. 変更するファイルの一覧（実装の PR）

| ファイル | 変更 |
| --- | --- |
| `package.json`・`package-lock.json` | `@bufbuild/buf` `1.50.0` を `devDependencies` に足す |
| `Makefile` | `proto-breaking` を足す。`.PHONY` に足す |
| `scripts/proto-breaking-local.sh` | 新規。§3.3 の手順 |
| `.takt/workflows/taktdash-change.yaml` | `machine_gate` に2つの検査、成功の条件、失敗の行き先、2つの修正の手順、`ignore_steps` |
| `tools/repo-gate/gate_common.py` | `DONE_TARGETS` と `MACHINE_GATE_TARGETS` に分ける。`GATE_MAKE_TARGETS` に足す |
| `tools/repo-gate/gate_machine_gate_rules.py` | `MACHINE_GATE_COMMANDS` に足す。名前と言い回しを直す。`loop_monitors` の `ignore_steps` の検査（§5.3）を足す |
| `tools/repo-gate/gate_makefile.py`・`gate_workflow.py` | 新しい一覧の名前を使う。`gate_workflow.py` から `ignore_steps` の検査を呼ぶ |
| `tools/repo-gate/gate_ci_compat.py`・`repo_gate.py` | 新規の `ci-compat` と、その登録 |
| `tools/repo-gate/repo_gate_test.py` | §3.4 と §5.3 の試験 |
| `e2e/support/stack.ts` | `lanWebUrl` を必須にする。LAN の IP を1行出力する |
| `e2e/tests/flow-3-decisions-answer.spec.ts`・`flow-4-csrf-boundary.spec.ts`・`issue-304-merge-confirm-target.spec.ts` | 注記だけで成功する分岐を消す |
| `e2e/tests/issue-177-hostname-write.spec.ts` | 新規。§4.3 |
| `docs/layout.md` | 「撮影」に、ループバック以外のアドレスが無い機械では撮影も起動で落ちることを書き足す（§4.2） |
| `AGENTS.md` | 対応表に、proto の破壊的変更の検査（ゲート + CI：`done` の「Check proto compatibility」・`make proto-breaking`・`ci-compat`）と、machine_gate が CI と同じ検査を流すこと（ゲート：`gate_machine_gate_rules`）の行を足す |
| `README.md` | `make proto-breaking` の使い方と、互換性を壊す変更を入れる手順（§5.2 の最後） |

`.github/workflows/ci.yml` は変えません。

aislop の検査の範囲（`scripts/aislop-accepted.json` の `scope.paths`）は `e2e/smoke` だけです。上の表のファイルはどれも範囲の外なので、`maxLines` の上限には当たりません。`e2e/support/stack.ts` は 601 行ありますが、この issue での変更は数行です。

実装の PR は次の2つに分けると、レビューしやすくなります。

1. e2e の強化（§4.2・§4.3・§6.3 の 1 と 2、`docs/layout.md`）
2. `proto-breaking`・machine_gate・repo-gate・`AGENTS.md`（§3.2〜§3.4・§5）

§6.1・§6.2・§6.3 の 3 の使い捨てのブランチは、2つ目の PR をマージしたあとに流します。

---

## 9. 決めたことと残る危険

- **手元でも作業ツリーの試験マージを `main` の先端と比べる**：CI は試験マージを base の先端と比べ、方針も base の先端から読みます。手元では、未コミットの変更を含む作業ツリーを一時の index でコミットにし、`git merge-tree --write-tree` で同じ試験マージを作り、比較元も方針も `main` の先端にします。takt の中ではタスクの変更が未コミットなので、`HEAD` だけを比べる形は採りません。分岐点と比べる形と、作業ツリーの `proto/` をそのまま比べる形も、§3.3 の理由で採りません。
- **衝突は `proto/` の下だけを止める**：proto と関係の無い衝突では止めず、試験マージの `proto/` で比べます。
- **CI の「Check proto compatibility」は変えない**：信頼の起点を `make done` と `npm ci` の前に置く #544 の構成を保ち、版の一致は repo-gate で検査します。
- **e2e を `make done` に入れない**：CI では `e2e` ジョブが別に流すので、`make done` に入れると CI で2回流れます。machine_gate には、`make done` とは別の検査として入れます。
- **危険：machine_gate の所要時間**：e2e で1周が15分から25分ほど延びます。修正の周回が3周に達すると `loop_monitors` の判定が入るので、周回の上限は今のままにします。
- **危険：`git fetch` の失敗**：ネットワークが無いと `proto_breaking` が 2 で終わり、修正の手順は `ABORT` へ進みます。関門を通さずに先へ進むことはありません。
- **危険：Chrome の `https` への引き上げ**：§4.3 の `--disable-features=HttpsUpgrades` が効かない版の Chrome では、試験が遅くなるか落ちるおそれがあります。実装の PR で、CI と Mac mini の両方で通ることを確かめます。
