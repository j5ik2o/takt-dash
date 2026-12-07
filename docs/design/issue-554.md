# issue #554 展開用ブランチの .takt/ の差分をどう扱うか

対象: [j5ik2o/takt-dash#554](https://github.com/j5ik2o/takt-dash/issues/554)。関連は [j5ik2o/takt-dash#318](https://github.com/j5ik2o/takt-dash/issues/318) の P1 と、[j5ik2o/takt-dash#302](https://github.com/j5ik2o/takt-dash/issues/302) の反映の仕組み。

この文書は 2026-12-08 に Mac mini の上で読んだものだけを根拠にする。展開場所のファイルは書き換えていない（`git diff`・`git status`・`git rev-parse` で読んだだけ）。

## 結論：main を直接展開する。展開場所だけの .takt/ の設定は要らない

- 展開の手順は「main を直接展開する」にする。この形は、#302 の移行（2026-12-07 15:02 JST）ですでに動いている。展開用ブランチはそれ以降使っていない。
- issue の前提（「展開場所の HEAD は 20f4474 で、`.takt/` の 35 ファイルが main と違う」）は、2026-12-06 の時点の記述で、いまは当たらない。いまの展開場所は main のコミット `8969c30` そのもので、`.takt/` は main と同じ。
- 35 ファイルの差分は、展開場所だけが必要とする設定ではなかった。2026-11-19 の main の `.takt/`（`3daf5dc`）を、反映のたびに「.takt は … のまま維持」で残し続けた古い写しだった。展開場所で `.takt/` を読むものは無く、takt もそこで動いていない（§1.5）。
- そのため、展開場所だけの設定を main に入れる作業も、展開の外で用意する仕組みも要らない。

## 1. 現状

### 1.1 移行の前の展開用ブランチの作り方と反映の流れ

- 2026-12-07 の移行までは、担当が手で反映していた。`~/local/takt-dash-app` が git のチェックアウトで、そのブランチ `deploy-goal-6cdd6540` へ main を取り込むマージコミットを作り、同じディレクトリの中で build して、launchd のジョブを起こし直していた（`docs/design/issue-302.md:21`・`22`・`62`、#302 の 2026-11-26 のコメント）。
- マージの解決で `.takt/` だけを前の版のまま残し、件名に「.takt は … のまま維持」と書いた（§1.4）。このマージコミットは GitHub に push していないので、CI を通っていない。
- backend の起こし直しは `scripts/deploy-backend.sh`（`README.md:34`〜`54`）で行っていた。このスクリプトは今も `deploy.py` が backend の起こし直しに使う（`docs/design/issue-302.md:207`）。`.takt/` には触らない。

### 1.2 いまの展開の仕組み（#302 の `tools/deploy/deploy.py`）

- 候補は `origin/main` の first-parent のコミットだけから選ぶ（`tools/deploy/deploy_host.py:76` の `first_parent`、`tools/deploy/deploy_ci.py:48` の `select_candidate`）。CI の判定は、`main` への push で動いた run だけを見る（`deploy_ci.py:25` の `head_branch == "main"`）。
- 版のディレクトリは、`git worktree add --detach <版のディレクトリ> <SHA>` で作る（`deploy_host.py:117` の `create_release`）。`.takt/` を含む作業ツリーは、その SHA の中身そのものになる。反映用のマージコミットは作らない（`docs/design/issue-302.md:123`、§3.3）。
- 版のディレクトリの外に置くのは、`data` と `taktdash.config.json` の 2 つだけ。どちらも `shared/` を指すリンクとして版のディレクトリに置く（`tools/deploy/deploy_engine.py:51` の `make_release_links`）。`.takt/` は共有しない。
- 反映を始めるとき、いまの版のディレクトリの作業ツリーに変更があると、`deploy.py` は「手で直した本番」として止まる（`deploy_engine.py:145` の `worktree_clean`、`deploy_host.py:145`、`deploy_engine.py:162`）。
- 本番の入口 `~/local/takt-dash-app` は、`~/local/takt-dash-releases/releases/<40 桁の SHA>` を指すリンクになっている。

### 1.3 展開用ブランチから移した記録

- 移行は 2026-12-07 15:02 JST に `deploy.py migrate`（`tools/deploy/deploy_migrate.py:40`）で行い、`0bcc1cc` に替えた（`~/local/takt-dash-releases/state/reports/20261207T061709Z.md`）。
- 移行の直前の HEAD は `25bab17`（`deploy: main 7a90221 を反映する（… .takt は e40feb4 のまま維持）`）だった（控え `~/local/takt-dash-app-backup-20261207T060229Z/HEAD.txt`）。
- 前の配置先は `~/local/takt-dash-app.pre-302` に改名して残っている（`deploy_migrate.py:44`、`105`）。ブランチは `deploy-goal-6cdd6540` で、このローカルのリポジトリにしか無い。`git ls-remote origin 'refs/heads/deploy*'` は空だった。
- 状態ファイル `~/local/takt-dash-releases/state/deploy-state.json` は、`current` が `8969c30…`、`previous` が `0bcc1cc…`、`phase` が `Idle`。

### 1.4 issue の 35 ファイルの内訳

issue の時点の組（main `0344442` と展開用ブランチ `20f4474`）を、`~/local/takt-dash-app.pre-302` で比べた。`git diff --shortstat 0344442 20f4474` は 35 ファイル、41 行の追加、1948 行の削除で、`.takt/` の外の差分は無い。

`20f4474` と `25bab17` の `.takt` のツリーはどちらも `ef0f3f8` で、`e40feb4`・`43ebe57`・`637b0ad`・`887633d` も同じツリーだった。main で `.takt/` を最後にこのツリーにしていたコミットは `3daf5dc`（2026-11-19 14:49）。main はその後 `31ab284`（2026-11-21）から `.takt/` を変え始め、展開用ブランチはそれを取り込まなかった。

差分の向きは「main にあって展開用ブランチに無い」か「展開用ブランチが古い版のまま」のどちらかで、展開用ブランチにしか無い新しい設定は 1 つも無い。

| まとまり | ファイル | 展開用ブランチの側の中身 |
| --- | --- | --- |
| 終了の通知（`task_finish_hook` 用） | `scripts/notify_orca.py`、`scripts/notify_orca_test.py`、`notify-orca.json`、`README.md`、`.gitignore` | 5 つとも main で足したもの。展開用ブランチには無い（`.gitignore` は `scripts/` と `README.md` を除外から外す行が無い） |
| マージの関門 | `workflows/peer-review-merge-gate.yaml`、`workflows/review-fix-simple-merge-gate.yaml`、`facets/instructions/taktdash-merge-final-gate.md`、`facets/output-contracts/taktdash-merge-supervisor-summary.md`、`facets/output-contracts/taktdash-merge-supervisor-validation.md`、`workflows/merge-review-fix-simple-thread-gate.yaml` | 前の 5 つは無い。最後の 1 つは、main で足した `loop_monitors` と `max_steps: 96` の無い古い版（`max_steps: 86`） |
| 実装のワークフロー | `workflows/development-implement-dynamic.yaml` と `workflows/development-implementation-facets/` の下の 18 ファイル | 19 ファイルとも無い |
| ループの判定 | `facets/personas/taktdash-loop-judge.md` | 無い |
| 設定と規則 | `config.yaml`、`runtime.yaml`、`facets/knowledge/taktdash-rules.md`、`workflows/taktdash-change.yaml` | 古い版。`config.yaml` は `concurrency: 2`（main は #336 で 1）で `caccia` が無い。`runtime.yaml` の既定は `interim-ollama`（コメントは「リセットは 2026-11-15」）。`taktdash-rules.md` は Mac Studio を集約の対象に書く |

計 35 ファイル（5 + 6 + 19 + 1 + 4）。

古い `.takt/` を残した理由は、リポジトリにも反映のコミットにも書かれていない。#302 の設計も「見えない」と書き、移行の前に確かめるとしていた（`docs/design/issue-302.md:128`、`448`）。移行の報告にも、確かめた記録は無い。理由は推測しない。ただし、次の §1.5 のとおり、展開場所でこの `.takt/` を読むものは無かったので、理由が何であれ本番の動きには関わらない。

### 1.5 展開場所の .takt/ を読むものは無い

- backend が `.takt/` を読むパスは、どれも設定のプロジェクトの `cwd` から作る。`backend/src/run_log/mod.rs:807`・`811`・`829`、`backend/src/run_log/content.rs:144`、`backend/src/config.rs:346`、`backend/src/mcp/tools/read_keys.rs:97`・`120`・`162`、`backend/src/mcp/tools/scoped.rs:192`・`604`。プロセスの作業ディレクトリを使うのは、相対パスを絶対パスにするとき（`run_log/mod.rs:935`、`conversation.rs:619`）と、リモートの stdio の起点（`mcp/client.rs:342`）だけで、`.takt/` は組み立てない。`conversation.rs:39` は `~/.takt/conversations` で、展開場所ではない。
- 本番の設定（`~/local/takt-dash-releases/shared/taktdash.config.json`）の 5 プロジェクトの `cwd` は、どれも `~/Sources/` の下のチェックアウトで、展開場所を指すものは無い（値はパスの形だけを確かめた）。
- 本番の設定の `mcpServers` は HTTP の接続先 1 つだけで、stdio の子プロセスは無い。そのため、子プロセスを `config.cwd` かプロセスの作業ディレクトリで起こす経路（`mcp/client.rs:434`）は本番では通らない。
- Web は `.takt/` を読まない。`git grep -n '\.takt' -- frontend/web` の当たりは、proto の生成物のコメント（`frontend/web/src/proto/taktdash.ts:945`）と、`.takt` を直接読まない境界のコメント（`frontend/web/src/state/activity-store.mjs:2`）だけだった。規則としては `.takt/facets/knowledge/taktdash-rules.md` の「フロントエンドが takt-mcp や .takt のファイルへ直接触れる実装は作りません」。
- `deploy.py` が流す prod-check は、`--main-checkout`（既定は `~/Sources/j5ik2o.github.com/j5ik2o/takt-dash`、`tools/prod-check/prod_check.py:324`）の `.takt/tasks.yaml` を読む（`prod_check.py:229`）。展開場所ではない。`deploy_host.py:259` も `--main-checkout` を渡さない。
- 残りの `.takt` を読む道具（`tools/repo-gate/gate_workflow.py:18`、`tools/workflow-inspect/`、`tools/project-status/task_context.py:36`〜`38`、`tools/measure-refresh/measure_refresh.py:97`、`Makefile:31`）は、開発のチェックアウトか CI か、設定の `cwd` で動く。展開場所で動くものは無い。
- takt-mcp の launchd のジョブ（`com.ideoplus.taktdash-mcp-http-single`）の `WorkingDirectory` は `~/Sources` で、展開場所ではない。
- takt が展開場所で動いた跡も無い。`~/local/takt-dash-app.pre-302/.takt/` には `tasks.yaml` も `runs/` も無く、追跡していないものは空の `scripts/` だけだった。今の 3 つの版のディレクトリの `.takt/` も、`git status --porcelain --ignored -- .takt` は空だった。

### 1.6 #318 の P1 の記述

`docs/design/issue-318.md:267`〜`279`。テスト 2 ファイルの差分は解消済みとし、`.takt/` の 35 ファイルは「展開場所で takt を動かすための設定」で、P1 とは別の問題として #554 に回した。§1.5 のとおり、実際には「展開場所で takt を動かすための設定」ではなかった。

## 2. 2 案の比べ

| 観点 | 展開用ブランチを使い続ける | main を直接展開する（いまの形） |
| --- | --- | --- |
| 差分がどこに残るか | ローカルにしか無いブランチ `deploy-goal-6cdd6540` の反映用マージコミット。GitHub に無く、CI も通らない（`docs/design/issue-302.md:21`） | 残らない。版のディレクトリは main の SHA の worktree で、`git diff --stat 8969c30 origin/main -- .takt` は空 |
| 誰がいつ更新するか | 担当が手で反映するたびに、マージの解決で `.takt/` を古いまま残す。2026-11-24 の `8aa6081` から 13 回の反映でそうしていた（`git log --first-parent 25bab17` の件名の「.takt は … のまま維持」） | 誰も更新しない。main に入った `.takt/` が、次の反映でそのまま届く |
| 反映のたびの `.takt/` の扱い | 保持（マージの解決で古い版を残す） | 上書き（新しい worktree を作る）。手で書き換えると、次の反映が「手で直した本番」で止まる（`deploy_engine.py:145`） |
| #318 P1 の目的にどこまで近づくか | 満たさない。HEAD が main に無いコミットなので、画面の版・CI・prod-check の基準の SHA がそろわない | 満たす。HEAD は main の SHA で、`.takt/` も含めて main と同じ |
| `deploy.py` との両立 | できない。`deploy.py` は `origin/main` の first-parent のコミットしか候補にせず、`resolve_sha` も `origin/main` に含まれないコミットを断る（`deploy_host.py:76`・`85`）。マージコミットを反映する経路は無い | `deploy.py` の形そのもの |
| 展開場所だけの設定の供給 | ブランチの中に持つ | 要らない（§1.5）。将来要るようになったら、版のディレクトリの外の `shared/` に置き、`make_release_links` に足す（#302 §3.3 の方針） |

展開用ブランチを使い続ける案は、`deploy.py` を捨てて手の反映に戻すことになる。守るはずの差分にも、守る理由が無かった。この案を採る根拠は無い。

## 3. 決めた手順

1. 本番への反映は `tools/deploy/deploy.py` だけで行う（`tools/deploy/README.md`、`docs/design/issue-302.md`）。反映する版は main のコミットそのもので、反映用のマージコミットは作らない。
2. 展開場所の `.takt/` は、反映した main のコミットの `.takt/` そのものとする。展開場所で `.takt/` を書き換えない。書き換えると、次の反映は止まる。
3. 展開場所では takt を動かさない。takt が読む `.takt/` は、設定のプロジェクトの `cwd`（`~/Sources/` の下のチェックアウト）にある。
4. 展開場所だけが必要とする設定が将来出てきたら、`.takt/` に混ぜず、版のディレクトリの外の `shared/` に置く。リンクを足す変更は `make_release_links` と `release_dir_problems`（`deploy_engine.py:51`・`102`）に入れ、別の issue で扱う。
5. 展開場所の `.takt/` と main の差は、次のコマンドで出るものだけとする。出たものは、いまの版より後に main に入り、まだ反映していないコミットの差である。コマンドは開発のチェックアウト（このリポジトリの clone か worktree）で流す。展開場所では `git fetch` を流さない。

	```sh
	cur=$(git -C ~/local/takt-dash-app rev-parse HEAD)
	git fetch origin main
	git diff --stat "$cur" origin/main -- .takt               # 未反映の main のコミットの差
	git log --oneline "$cur"..origin/main -- .takt            # その差を入れたコミット
	git -C ~/local/takt-dash-app status --porcelain --ignored -- .takt  # 空でなければ手で直した本番か、展開場所で takt が動いた跡
	```

## 4. 手順に照らした確かめ（2026-12-08）

| 確かめること | コマンド | 結果 |
| --- | --- | --- |
| 展開場所が版のディレクトリか（§3 の 5 の 1 行目の前提） | `readlink ~/local/takt-dash-app` | `~/local/takt-dash-releases/releases/8969c30d5f3a608acccd9136dac7076a57a7e9c7` |
| HEAD が main のコミットか | `git -C ~/local/takt-dash-app rev-parse HEAD`、`git merge-base --is-ancestor 8969c30 origin/main` | `8969c30…`、main に含まれる |
| `.takt/` と main の差 | `git diff --stat 8969c30 origin/main -- .takt`（`origin/main` は `147e827`） | 空 |
| 未反映の `.takt/` の変更 | `git log --oneline 8969c30..origin/main -- .takt` | 空 |
| 手で直していないか | `git -C <版のディレクトリ> status --porcelain --ignored -- .takt` | 空 |
| 過去の 35 ファイルの正体 | `git rev-parse 20f4474:.takt` と、main の `.takt` を触ったコミットのツリーの比べ | `ef0f3f8` で、main の `3daf5dc` と同じ |

展開場所の `.takt/` と main の差は、§3 の 5 のコマンドで説明できる。いまはその差が 0 ファイルで、issue の完了の条件の 2 つ目を満たす。過去の 35 ファイルも、§1.4 の「2026-11-19 の main の写しを残し続けた」で説明できる。

## 5. 残っている片付け（この設計では行わない）

- `~/local/takt-dash-app.pre-302` とローカルのブランチ `deploy-goal-6cdd6540` は、戻し先としてもう使わない。#302 の戻しは `releases/` と `state/backups/` で行い、`tools/` の下で `pre-302` を使うのは移行の改名（`deploy_migrate.py:44`）だけだった。ただし、このディレクトリは `20f4474`・`25bab17` と 13 回の反映のコミットの唯一の写しで、消すと §1.4 の根拠を確かめ直せなくなる。消すかはオーナーが決める。消すなら、先に `git bundle` などで反映のコミットを残す。
- 同じリポジトリにある `deploy-goal-546`（作業ツリー `~/local/takt-dash-deploy-546`）も、main を通らない修正の経路の名残。#302 §3.3（`docs/design/issue-302.md:130`）は、この経路をスクリプトで扱わず、修正は main へ入れてから反映するとした。扱いは上と同じ。
- `docs/design/issue-302.md` §12 の「`.takt` を `e40feb4` に固定している理由。移行の前に確かめます」は、この文書の §1.4・§1.5 で閉じる。§12 から参照を張るかは、採用のときに決める。

## 6. 範囲の外で見つかったこと

- takt-dash のプロジェクトの `cwd`（`~/Sources/j5ik2o.github.com/j5ik2o/takt-dash`、takt と backend が実際に読む `.takt/`）は、`main` が `origin/main` より 199 コミット遅れている。`.takt/config.yaml` と `.takt/runtime.yaml` には、コミットしていない変更がある（DGX の切替先を外す、`claude-only` と `opus-standard` の割り当てを足す。2026-11-24 の日付のコメント付き）。`origin/main` との `.takt/` の差は 4 ファイル。最後の run は 2026-11-24 で、いま takt がこのチェックアウトで動いているかは確かめていない。backend はここの `.takt/config.yaml` から同時実行の上限を読む（`backend/src/config.rs:346`）。展開場所の話ではないので、#554 では扱わない。直すなら別の issue にする。
- `worktree_clean`（`deploy_host.py:145`）は `git status --porcelain` に `--ignored` を付けない。`.takt/.gitignore` は既定ですべてを無視するので、誰かが版のディレクトリで takt を動かして `tasks.yaml` や `runs/` ができても、「手で直した本番」として止まらない。いまは起きていない（§4）。§3 の 3 を守る限り害は無いので、直すかは別に決める。

## 7. 範囲の外

- 展開の実体の変更（`.takt/` の書き換え、`deploy.py` の変更、前の配置先の削除）。
- コードとテストの変更。
