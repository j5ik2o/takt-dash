# issue #302 設計：本番の反映に、反映の前後の確認と前の版へ戻す仕組みを入れる

対象の issue：[j5ik2o/takt-dash#302](https://github.com/j5ik2o/takt-dash/issues/302)
照合基点：`origin/main` `46dd4ad`
関連：[#177](https://github.com/j5ik2o/takt-dash/issues/177)（CI で互換性を壊す変更を止める関門。マージ済み）、[#176](https://github.com/j5ik2o/takt-dash/issues/176)（起動時の版一致の関門）、[#402](https://github.com/j5ik2o/takt-dash/issues/402)（backend の起こし直しと Launch Constraint）、[#151](https://github.com/j5ik2o/takt-dash/issues/151)（出来事の種類が増えたあとの戻し）

一次資料：
- 反映と戻し：`scripts/deploy-backend.sh`、`README.md`「backend を反映する」、`docs/rollback.md`
- 本番の検査：`tools/prod-check/README.md`、`tools/prod-check/prod_check.py`（`check_versions`・`check_main_deployed`・`main`）、`Makefile` `prod-check`
- 版の埋め込み：`backend/build.rs`（`TAKTDASH_BUILD_COMMIT`）、`frontend/web/next.config.*`（`readGitBuildInfo`）
- CI：`.github/workflows/ci.yml`（`on.push.branches: [main]`・`required-ci`）、`.github/workflows/quint-verify.yml`（`on`）、`main` のルールセット
- 本番の機械（Mac mini、2026-12-07 に読み取りだけで確認）：launchd の plist のキー名と実行の形、配置先の git の履歴、手での反映の控え（§2.2）
- モデル：`specs/quint/deploy-rollback/`（§8）

---

## 1. 結論

issue の前提のうち、「main への変更は CI が落ちていても最大 15 分で本番に出る」は、いまは当たりません。2026-11-27 の issue のコメントと、2026-12-07 の確認（§2.1）のとおり、main を取り込んで反映する定期のジョブはありません。本番への反映は、担当が手で行っています。いま残っている問題は次の4つです。

1. 反映する版を CI の結果で絞っていない。本番の HEAD は、main のコミットに `.takt` の固定を足した反映用のマージコミット（`20f4474`）で、このコミットは CI を通っていない。
2. 新しい版を、動いているディレクトリの中で build している。前の版は、担当が毎回作る控えのディレクトリにしか残らない。
3. prod-check は不合格を報告するだけで（`tools/prod-check/README.md:30`）、前の版へ戻す手順は控えごとに手で書いた `ROLLBACK.md` しかない。
4. prod-check の「main の展開」の検査は、展開先が `origin/main` を含むことを求める。CI が緑の古い版を反映すると、この検査で必ず落ちる（§5.3）。

この設計は、反映を1本のスクリプト `tools/deploy/deploy.py` にまとめ、次の手順で動かします。

| 手順 | 中身 | 節 |
| --- | --- | --- |
| 候補を選ぶ | `origin/main` の first-parent の履歴から、`takt-dash required CI` が緑で、いまより新しく、戻したことのない最も新しいコミットを選ぶ | §3 |
| 別ディレクトリで build | `releases/<SHA>/` に `git worktree` で取り出し、backend と Web を build する。動いている版には触らない | §4.2 |
| 反映の前の確認 | いまの版で prod-check を流し、合格しなければ反映をやめる。権威の記録の形式の版が、いまの版と候補で違うときも断る | §5.1 |
| 止めて退避 | Web と backend のジョブを止め、SQLite を `.backup` で退避する | §4.3 |
| 切り替え | `~/local/takt-dash-app` のシンボリックリンクを新しい版へ付け替え、ジョブを起こす | §4.3 |
| 反映の後の確認 | 反映した SHA を基準に prod-check を期限まで流し、合格しなければ戻す | §5.2 |
| 前の版へ戻す | リンクを前の版へ戻し、SQLite を退避から戻して起こし、もう一度確かめる。それにも落ちたら止まって人へ渡す | §6 |

どの手順も、状態ファイルに書いた段から再開できます（§7）。この手順は Quint でモデルにし、不変条件と壊した版で確かめました（§8）。

「本番が常に確認済みの版を指す」という性質は、反映の後に確認する限り成り立ちません。切り替えてから後の確認が終わるまでは、確認していない版が動きます。この設計が保証するのは、次の弱い形です。

- 落ち着いた段では、本番は確認済みの版を指し、その版が動いている。
- 確認していない版が動くのは、切り替えてから戻しを終えるまでの窓だけで、窓の長さは後の確認の期限で決まる。
- 戻し先の版のディレクトリは、新しい版が確認を通るまで消さない。
- 戻すと、リンクも DB も前の版に戻る。

自動で動かすきっかけ（launchd の定期実行など）は、この issue の範囲の外にします（§11）。まずは担当が手でスクリプトを流し、手での反映をやめます。

---

## 2. 現状の確認（一次資料と実測）

### 2.1 本番の機械（2026-12-07、Mac mini、読み取りだけ）

この作業ツリーは本番と同じ Mac mini（ホスト名 `j5ik2o-mac-mini`）にあります。plist は `plutil -extract` でキーの名前と実行の形だけを読み、環境変数の値は読んでいません。

- launchd の takt-dash のジョブは `com.ideoplus.taktdash-backend`・`com.ideoplus.taktdash-web`・`com.ideoplus.taktdash-mcp-http-single` の3つです。3つとも `KeepAlive` と `RunAtLoad` が true で、`StartInterval` も `StartCalendarInterval` もありません。main を取り込んで反映する定期のジョブはありません。
- backend の `ProgramArguments` は `/Users/j5ik2o/local/takt-dash-app/target/debug/takt-dash-backend` の1つで、`WorkingDirectory` は `~/local/takt-dash-app`、ログは `~/local/takt-dash-app/data/backend-launchd{,.err}.log` です。`ExitTimeOut` は 25 秒です。環境変数のキーは `PATH`・`TAKTDASH_ACTIVITY_AUTHORITY_PATH`・`TAKTDASH_DASHBOARD_ID` です。
- Web の `ProgramArguments` は、mise の node 24.22.3 の絶対パスと `~/local/takt-dash-app/frontend/web/node_modules/next/dist/bin/next start -H 0.0.0.0 -p 3000` です。`WorkingDirectory` は `~/local/takt-dash-app/frontend/web`、ログは `~/local/takt-dash-app/data/web-launchd{,.err}.log` です。環境変数のキーは `NODE_ENV`・`TAKTDASH_ACTIVITY_AUTHORITY_PATH`・`TAKTDASH_ACTIVITY_VIEWS_DB`・`TAKTDASH_DASHBOARD_ID` です。
- takt-mcp のジョブの `WorkingDirectory` は `~/Sources` で、配置先の外にあります。この設計は takt-mcp に触りません。
- 配置先 `~/local/takt-dash-app` は git のチェックアウトで、ブランチは `deploy-goal-6cdd6540` です。HEAD は `20f4474`「deploy: main 0344442 を反映する」で、親は `40ef08b`（前の反映）と `0344442`（main）です。first-parent をたどると、`e40feb4` まで「deploy: main <SHA> を反映する」のマージが並びます。
- `0344442` と `20f4474` の差分は `.takt/` の 35 ファイルだけです。反映のコミットの件名には「.takt は e40feb4 のまま維持」とあります。`deploy-goal-6cdd6540` が main と別の中身を持ち始めたのは、さらに前の `887633d`（2026-11-20、main の取り込み）からです（独立レビューで確かめた）。
- 動いている版は `20f4474` です。`GET http://127.0.0.1:3000/` のサイドバーで、frontend と backend がどちらも `20f4474` でした。issue に書かれた本番の HEAD `887633d` は古い値です。
- 配置先には、git で追跡しないものが置かれています。SQLite（`data/taktdash.sqlite`・`data/activity-views.sqlite`）、アクティビティの権威ファイル（`data/activity-authority.json` とロック）、launchd のログ、前の戻しの控え（`data/rollback-20261124-item117`）、設定（`taktdash.config.json` とその控え）です。
- 配置先の大きさは、`target` が 8.9 GB、`frontend/web/.next` が 83 MB、`frontend/web/node_modules` が 499 MB です。ディスクの空きは 462 GB です。

### 2.2 手での反映と戻しの形

- 反映のたびに、担当が `~/local/takt-dash-app-backup-<UTC>/` を作っています（11 個）。中身は、backend と Web の plist、`HEAD.txt`、`.next` の写し（`next/`）、backend のバイナリとその sha256、設定、`ROLLBACK.md` です。
- 直近の `ROLLBACK.md`（`backup-20261205T233316Z`）の戻しは、`git reset --keep <前の HEAD>`、バイナリと `.next` の差し戻し、設定の差し戻し、`scripts/deploy-backend.sh --skip-build`、Web の `launchctl kickstart -k` の順です。SQLite には触りません（`docs/rollback.md` の判断を控えごとに書いています）。
- `~/local/takt-dash-deploy-546` は、動いている版 `20f4474` に #546 の修正を足した `38a95e0` のチェックアウトで、まだ本番には出ていません。main を通らない修正を本番の版に足す経路が、手での反映にはあります。
- `scripts/deploy-backend.sh` は、チェックアウトの `target/debug` に build してから、`launchctl bootout` と `bootstrap` で backend を起こし直します。plist の実行ファイルがそのチェックアウトのバイナリでなければ、ジョブに触らずに終わります。Web は扱いません。

### 2.3 CI と必須検査

- `ci.yml` は `push`（`main`）と `pull_request` で動きます。`required-ci`（名前は `takt-dash required CI`）は、`ci-revision`・`done`・`e2e`・`quint`・`quint-mbt` がすべて成功したときだけ成功します。取り消された run は `Reject workflow cancellation` で失敗にします。
- `main` のルールセットの必須検査は、`takt-dash required CI`・`Check unresolved comments`・`Quint Verify Gate` の3つです。`Quint Verify Gate` は `quint-verify.yml` の `pull_request`・`schedule`・`workflow_dispatch` でだけ動き、`main` への push では動きません。
- 直近 30 件の `main` への push の CI のうち、`43b284b`・`e153f84`・`035eabc` が失敗、`c6fca7c` が取り消しでした。`GET /repos/j5ik2o/takt-dash/commits/<SHA>/check-runs?check_name=takt-dash required CI` は、`43b284b` と `c6fca7c` で `conclusion: failure`、`608a1b8` で `success` を返し、どれも `app.slug` は `github-actions` でした。

### 2.4 prod-check

- 終了コードは、0 が合格、1 が不合格、2 が確認できずです。make を通すと 1 と 2 を区別できないので、判定には `python3 tools/prod-check/prod_check.py` を直接使います。
- 「版の一致」は、画面の frontend と backend のコミット、状態配信の `buildInfo`、展開先の HEAD の4つが一致することを求めます。
- 「main の展開」（`check_main_deployed`）は、展開先で `git fetch origin` を流し、`origin/main` が HEAD の祖先であることを求めます。
- 「データの鮮度」は、起動の直後は最初の読み取りが終わるまで不合格になります（最終読み取り時刻の無いプロジェクトを不合格にする）。
- 既定の展開先は `/Users/j5ik2o/local/takt-dash-app` です。

---

## 3. 反映する版の絞り方

### 3.1 候補

候補は、`origin/main` の first-parent の履歴（`git rev-list --first-parent origin/main`）にあるコミットのうち、次をすべて満たすものです。

- いまの版（状態ファイルの `current`）の子孫である。スクリプトが古い版へ下げるのは、§6 の戻しのときだけです。
- 戻したことがない（状態ファイルの `rejected` に無い）。`rejected` の版は、より新しい版が出れば飛ばされるだけです。環境の崩れで健全な版を戻したときのように、同じ版を出し直したいときは、人が原因を確かめてから `deploy.py unreject <SHA>` で外します。
- `takt-dash required CI` が緑である（§3.2）。

候補のうち最も新しいものを選びます。main は一直線ではありません。first-parent の直近 300 件のうち 104 件は merge コミットで、ルールセットにも linear history の条件はありません。それでも、first-parent の各コミットの push の CI は、そのコミットの木全体を確かめています。そのため、赤いコミットを飛ばして新しい緑のコミットを選んでも、選んだコミットの木は CI を通っています。先端がまだ CI 中なら、それより古い緑のコミットを選びます。先端を待つかどうかは、スクリプトの引数（`--require-tip`）で選べるようにし、既定は待たないことにします。

### 3.2 CI の判定

CI の結果は、GitHub Actions の API から読みます。CI 側にタグを打つ手順は足しません。タグを打つには CI に `contents: write` が要り、権限が広がるためです。

```
GET /repos/j5ik2o/takt-dash/actions/workflows/ci.yml/runs?head_sha=<40 桁の SHA>&event=push&branch=main
GET /repos/j5ik2o/takt-dash/actions/runs/<run の id>/attempts/<試行の番号>/jobs
```

次をすべて満たすときだけ緑とします。どれかが欠けたら、そのコミットを候補にしません。判定できないときは、緑でない側に倒します。

- `ci.yml` の run のうち、`event` が `push` で、`head_branch` が `main` で、`head_sha` が問い合わせた SHA と一致するものがある。PR の run は試験マージのコミットで動くので、`main` の SHA と一致しません。それでも `event` で絞るのは、手での `workflow_dispatch` などの別の起動を数えないためです。
- その run の最新の試行（`run_attempt` が最大のもの。再実行のときは最後の試行）の job `takt-dash required CI` の `status` が `completed` で、`conclusion` が `success` である。
- API の呼び出しが成功した。時間切れ、認証の失敗、429 は、緑ではなく「判定できず」とし、その回の反映をやめる。

この問い合わせは、§2.3 の3つの SHA で、`43b284b` を `failure`、`c6fca7c`（run は `cancelled`）を `failure`、`608a1b8` を `success` と返しました（2026-12-07）。

`Quint Verify Gate` は `main` への push で動かないので、判定に入れません。PR の段階でマージを止める必須検査なので、`main` に入ったコミットは通っています。

### 3.3 版の正体

反映する版は、`main` のコミットそのものです。反映用のマージコミットは作りません。いまの `.takt` の固定のように、`main` と違う中身を本番に足す経路はやめます。理由は2つです。

- 反映用のマージコミットは CI を通っていない。CI が緑のコミットだけを出すという条件と両立しない。
- backend（`build.rs`）と Web（`next.config`）は、build したディレクトリの git の HEAD を版として埋め込む。版のディレクトリの HEAD が `main` の SHA なら、画面の版と CI の結果と prod-check の基準が同じ SHA で一致する。

`.takt` を `e40feb4` に固定している理由（固定は `887633d` の main の取り込みまでさかのぼる）は、リポジトリにも反映のコミットにも書かれていません（見えない）。takt-mcp の `WorkingDirectory` は `~/Sources` で、配置先の `.takt` を読むジョブは §2.1 の3つには見当たりません。本番が `main` と違う `.takt` を要るなら、それは版のディレクトリの外（§4.1 の `shared/`）に置き、反映のコミットに混ぜません。この点は、独立レビューと移行（§10）の前に確かめます。

`~/local/takt-dash-deploy-546` のような、main を通らない修正を本番の版に足す経路は、スクリプトでは扱いません。修正は main へ入れてから反映します。緊急の手での修正は範囲の外にし、手で直した本番はスクリプトが止まる（§7.3）ようにします。

---

## 4. 別ディレクトリでの build と切り替え

### 4.1 置き場

```
~/local/takt-dash-releases/
  repo.git/                 # 取得だけに使う bare のリポジトリ（§4.2）
  releases/<40 桁の SHA>/   # git worktree --detach。build の成果物もこの中に置く
    data -> ../../shared/data
    taktdash.config.json -> ../../shared/taktdash.config.json
  shared/
    data/                   # SQLite・権威ファイル・launchd のログ
    taktdash.config.json
  state/
    deploy-state.json       # 状態ファイル（§7.1）
    lock/                   # 排他（§7.2）
    backups/<UTC>-<SHA>/    # 切り替えの前の DB の退避（§4.3）
    backups/launchd/<UTC>-<ラベル>.plist  # plist の鍵を揃える前の退避（§4.3、#576）
    reports/<UTC>.md        # 反映ごとの報告
~/local/takt-dash-app -> ~/local/takt-dash-releases/releases/<SHA>   # 付け替えるリンク
```

付け替えるリンクを、いまの配置先と同じパス `~/local/takt-dash-app` にします。こうすると、次のものを変えずに済みます。

- launchd の plist の `ProgramArguments`・`WorkingDirectory`・ログのパス・環境変数。plist は、`tools/deploy/deploy_host.py` の `JOB_PLIST_KEYS` の鍵（いまは `ProcessType`）だけを起こし直しの前に揃え（§4.3、#576。設計は `docs/design/issue-576.md` §2）、ほかの鍵は書き換えない。そのため、移行（§10）のときに出る plist の差分は `JOB_PLIST_KEYS` の鍵だけになる。
- `scripts/deploy-backend.sh` の、plist の実行ファイルとチェックアウトのバイナリの照合。スクリプトを `~/local/takt-dash-app/scripts/deploy-backend.sh` として呼ぶと、`pwd` はリンクのパスを返す。
- prod-check の既定の展開先 `/Users/j5ik2o/local/takt-dash-app`。

`.next` と backend のバイナリは、build したディレクトリの中で動かします。launchd はジョブを起こすときに `WorkingDirectory` のリンクをたどるので、Web の `process.cwd()` は `releases/<SHA>/frontend/web` の実のパスになります。build した場所と動く場所が同じなので、`.next` の中の絶対パスは崩れません。

リンクの付け替えは、一時のリンクを作ってから `rename(2)`（Python の `os.replace`）で置き換えます。`ln -sfn` は消してから作るので、途中でリンクの無い瞬間があります。`os.replace` はリンクそのものを置き換え、向き先のディレクトリの中へ移しません（手元の一時ディレクトリで確かめた。§9.1）。

### 4.2 build

1. `repo.git` で `git fetch origin` を流し、候補の SHA を `git worktree add --detach releases/<SHA> <SHA>` で取り出す。同じ名前のディレクトリが残っていれば、`git worktree remove --force` で消してから取り出す。こうすると、やり直しても同じ結果になる。
   `repo.git` は `git clone --bare` では作らない。`git clone --bare` は `refs/remotes/origin/main` を作らないので、§3.1 の `origin/main` も、prod-check の「main の展開」も読めない。`git init --bare` のあと、`origin` を足し、取得の refspec を `+refs/heads/main:refs/remotes/origin/main` にする。この形なら、版のディレクトリ（worktree）からも `origin/main` が読める（一時ディレクトリで確かめた。§9.1）。
2. 前の版の `target` を APFS の複製（`cp -c -R`）で写す。中身の同じブロックは共有されるので、8.9 GB の `target` を毎回まるごと増やさずに、増分の build で済む。
3. `cargo build --locked -p takt-dash-backend --target-dir releases/<SHA>/target` を流す。
4. `npm --prefix frontend/web ci` と `npm --prefix frontend/web run build` を流す。prod-check の e2e を流すときは `npm --prefix e2e ci` も流す。
5. `data` と `taktdash.config.json` のリンクを `shared/` へ向けて作る。`taktdash.config.json` は `.gitignore` にあるが、`data` は無い。そこで、すべての worktree が共有する `repo.git/info/exclude` に `/data` と `/taktdash.config.json` を書き、リンクが未追跡のファイルとして `git status` に出ないようにする。`data/` のように末尾に `/` を付けた形は、ディレクトリへのリンクに当たらないので使わない。
6. 次の「版のディレクトリの確かめ」を流す。

`data` のリンクが無いまま backend を起こすと、backend は SQLite の親のディレクトリを作り（`backend/src/main.rs:71`）、空の DB を新しく作ります（`backend/src/activity.rs:134` の `Connection::open`）。そうなると、本番の DB を読まない版が動きます。これを防ぐため、次の2つの確かめを分けて定めます。どちらも、欠けたものがあれば止まります。

版のディレクトリの確かめは、版のディレクトリそのものを見ます。build の終わり（手順 6）、切り替えの直前（§4.3 の手順 4 の前）、始めるときの確かめ（§7.3）で流します。

- `git -C releases/<SHA> rev-parse HEAD` が、その版の SHA と一致する。
- `codesign -v` がバイナリを通し、`frontend/web/.next/BUILD_ID` がある。
- `data` と `taktdash.config.json` がリンクで、`shared/data` と `shared/taktdash.config.json` を指し、`shared/taktdash.config.json` がある。

DB の本体の確かめは、`shared/data/taktdash.sqlite` と `shared/data/activity-views.sqlite` の本体があることを見ます。ジョブを起こす直前（§4.3 の手順 5 と §6.1 の手順 7 の前）と、始めるときの確かめ（§7.3）で流します。ただし、始めるときの確かめでは、`RollingBack` で `restored` が偽の場合に限って、この確かめを外します。戻しの途中（§6.1 の手順 3 で DB を移したあと、手順 5 で写し戻す前）は、DB の本体が無いのが正しい状態だからです。

build のどこかで落ちたら、そのディレクトリを捨てて終わります。動いている版にもジョブにも触りません。build の重い処理は、この機械の決まりに合わせて `heavy-queue run --` で包めるよう、包むコマンドを引数で渡せるようにします。

### 4.3 切り替え

切り替えは、反映の前の確認（§5.1）に合格したあとに、次の順で進めます。各手順の前に状態ファイルの段を書きます（§7.1）。

1. 段を `Ready` にし、候補と戻し先（いまの `current`）を書く。
2. Web、backend の順に `launchctl bootout` する。`bootout` は終わるのを待たずに戻るので、`launchctl print` でジョブが消えるまで待つ（上限 60 秒。backend は `ExitTimeOut` の 25 秒を過ぎれば launchd が SIGKILL する）。消えていれば `bootout` の終了コードによらず止まったとみなし、60 秒たっても消えなければ止める（`JobStopFailed`。`docs/design/issue-583.md` §3.2）。読み込まれていないジョブは飛ばす。
3. 止まったあとの DB を `state/backups/<UTC>-<戻し先の SHA>/` へ退避する。SQLite は `sqlite3 <DB> ".backup <退避先>"` で、`taktdash.sqlite` と `activity-views.sqlite` を写す。どちらも WAL のモードで動いているが、`.backup` は `-wal` の中身も読み、副ファイルを持たない1つのファイルとして書き出す。それぞれの sha256 を `manifest.json` に書く。`activity-authority.json` も調べのために写すが、戻しでは使わない（§6.2）。写し終えたら段を `Stopped` にする。
4. 候補の版のディレクトリに §4.2 の「版のディレクトリの確かめ」を流し、通ったら `~/local/takt-dash-app` のリンクを候補へ付け替える（§4.1）。通らなければ、リンクはまだ戻し先を指しているので、戻し先の版のディレクトリに「版のディレクトリの確かめ」と「DB の本体の確かめ」を流す。どちらも通れば、戻し先の版を下の「ジョブの起こし直し」で起こし、候補を捨てて段を `Idle` に戻し、報告に理由を書く。DB は止める前の状態のままなので、戻す必要はない。戻し先の確かめも通らなければ、段を変えずに止め、人へ渡す。
   手順 2 から手順 4 の付け替えまで（段 `Ready` と、リンクが戻し先を指す `Stopped`）で、プロセスの中の例外（launchctl の失敗、退避の書き込みの失敗など）が出たときも、同じく戻し先の版のディレクトリと DB の本体を確かめ、戻し先の版を「ジョブの起こし直し」で起こし、候補を捨てて段を `Idle` に戻す（終了コード 2）。戻し先の版も起きなければ `Halted` にする。候補は `rejected` に入れない。ただし、人へ渡す知らせ（`NeedsHuman`）と、60 秒たっても消えないジョブ（`JobStopFailed`）は受けずに、段を変えずに止める（`docs/design/issue-583.md` §3.3）。
5. §4.2 の「DB の本体の確かめ」を流し、通ったら、backend、Web の順に、下の「ジョブの起こし直し」で起こす。通らなければ、空の DB で起きるのを防ぐため、段を変えずに止め、人へ渡す。
6. 段を `Verifying` にし、`current` を候補に書き換え、後の確認の期限（§5.2）を書く。

ジョブの起こし直しは、ジョブがいま読み込まれていてもいなくても、同じ結果になるように作ります。手順の途中で落ちて流し直したときに、読み込み済みのジョブへの `bootstrap` が失敗して先へ進めなくなることを防ぐためです。

0. plist の `JOB_PLIST_KEYS` の鍵（いまは `ProcessType = Standard`）を揃える（#576。`align_plist_keys`）。plist の `Label` がジョブのラベルと違えば書かない。揃っていれば何もしない。違えば、揃える前の plist を `state/backups/launchd/<UTC>-<ラベル>.plist` へ退避してから、鍵だけを書き換えて置き換える。揃えられなくても警告を報告に書いて 1 へ進む（plist は触る前のまま）。揃えた値は 2 の `bootstrap` で効く。版の戻し（§6.1）でも同じ手順を通るので、戻しで plist は戻らない。
1. `launchctl print gui/<uid>/<ラベル>` でジョブが読み込まれていれば、`launchctl bootout` で止め、`launchctl print` でジョブが消えるまで待つ（手順 2 と同じ。上限 60 秒）。
2. `launchctl bootstrap gui/<uid> <plist>` で読み直す。失敗したら 1 秒おいて 10 回まで繰り返す。
3. 3 秒のあいだ、最初の pid のまま動き続け、`last exit code` が `(never exited)` であることを確かめる。

backend は `~/local/takt-dash-app/scripts/deploy-backend.sh --label com.ideoplus.taktdash-backend --skip-build` で起こします。このスクリプトは、上の 1〜3 に加えて、plist の実行ファイルがリンクの先のバイナリであることも確かめます。`deploy.py` は、スクリプトを流す前に、plist の `Label`・実行ファイル（`Program`、無ければ `ProgramArguments` の先頭）・`codesign -v` を同じく確かめ、通ったら待つ `bootout` で backend を止めてから、スクリプトを流します。リンクの先が直す前の版のスクリプト（`bootout` のあと待たない）でも、スクリプトに届くときには backend は launchd から消えています。確かめに落ちたら、backend を止めずに起こし直しをやめます（`docs/design/issue-583.md` §3.2・§3.4）。Web は、`deploy.py` の中で同じ 1〜3 を行います。`kickstart -k` は使いません。`kickstart` は launchd が覚えている前の設定のまま起こし直すため、plist を読み直す `bootstrap` に揃えます。

止めてから起こすまでの間、本番は応答しません。止まっている時間は、`bootout` の待ちと退避と起動の合計で、§9.2 の予行で測ります。

新しい版の backend は、起動のときに SQLite のスキーマを進めることがあります（#181 の `project_snapshots` など）。前の版がその DB を読めるとは限らないので、戻すときは DB も退避から戻します（§6.2）。

---

## 5. 確認

### 5.1 反映の前の確認

切り替えの前に、いまの版を基準にして prod-check を流します（`--expect-commit <いまの SHA>`、§5.3）。接続先は、`127.0.0.1:3000` と LAN の IP と VPN の IP の3つです（引数 `--base-url` を繰り返して渡す）。LAN と VPN の IP で開いた画面からの書き込みの境界も、この3つで確かめます。

1つでも合格しなければ（不合格も確認できずも）、反映をやめます。候補のディレクトリは捨て、ジョブには触りません。理由は2つです。

- 反映の前から落ちている本番では、後の確認が落ちても、新しい版のせいか環境のせいかを分けられない。環境の崩れ（takt-mcp の停止など）で、健全な版を無駄に戻すことになる。
- 戻したあとの確認も同じ理由で落ち、人へ渡す（§6.3）ことになる。

読み取りサイクルの検査は直近の窓で判定するので、窓より前に止んだ高負荷では反映をやめない（`docs/design/issue-579.md`）。

前の確認も、後の確認（§5.2）と同じく、軽い検査がすべて合格したら `--with-e2e` を付けて1回流し、両方の合格を求めます。後の確認が e2e まで求める以上、前の確認も e2e まで求めないと、後の確認の落ちが候補のせいだと言えないためです。e2e の依存が無いときの確認できずも、ここで不合格になり、ジョブに触る前に反映をやめます（`docs/design/issue-583.md` §4）。

build は数分かかるので、前の確認は build のあと、止める直前に流します。

反映の前の確認には、権威の記録の形式の版の比べも含めます。この比べは `repo.git` の `git show` だけで済むので、prod-check と違って build の前（候補を選んだすぐあと）に流し、断る候補を毎回 build しないようにします。`git show <SHA>:backend/src/authority.rs` の `const RECORD_VERSION` と、`git show <SHA>:frontend/web/src/server/activity-authority.ts` の `const RECORD_VERSION` を、いまの版と候補の両方で読みます。4つの値が1つでも違うか、読み取れなければ、自動の反映を断ります。理由は §6.2 のとおり、戻しでは `activity-authority.json` を戻さないためです。新しい版が形式の版を上げたあとに戻すと、前の版の backend は `read_generation`（`backend/src/authority.rs:258`）で知らない版としてエラーにし、`authority.start`（`backend/src/main.rs:82`）で起動に失敗します。Web も同じ記録を拒みます（`frontend/web/src/server/activity-authority.ts:84`）。この形で戻すと、戻したあとの確認が落ちて `Halted` になり、本番が止まります。

断るときは、候補を `rejected` にせず、段を `Idle` に戻して報告に理由を書きます。この候補より新しい版も、いまの版と形式の版が違うので、人が形式の移行と戻しの手順を用意して手で反映するまで、自動の反映は進みません。戻しのときに、前の版の形式で `generation` を「新しい版の値 + 1」として書き直す案もあります。しかし、スクリプトが記録の形式を知る必要があり、形式が変わるたびにスクリプトも直すことになるので、採りません。

### 5.2 反映の後の確認と期限

起こしたあと、反映した SHA を基準に prod-check を流します（`--expect-commit <候補の SHA>`、接続先は §5.1 と同じ3つ）。

- 起動の直後は、データの鮮度が最初の読み取りまで不合格になる。そこで、合格するまで 30 秒ごとに流し直す。不合格も確認できずも、期限までは流し直す。
- 期限は、既定で起こしてから 15 分（900 秒）にする。期限を引数で変えられるようにする。当初は 5 分としたが、本番の実測のサイクルの間隔は約 90 秒で、起動直後の高負荷の失敗で不要な戻しが起きたため、`docs/design/issue-573.md` §4.3 で決め直した。読み取りサイクルの検査は、起動後の最初の成功より前の失敗を数えない（同 §4.1）。長く動いた backend では直近の窓（40 サイクルか 60 分）で判定する。後の確認の間は窓が何も切らない（`docs/design/issue-579.md`）。
- 軽い検査がすべて合格したら、`--with-e2e` を付けて1回流す（e2e-prod の smoke）。e2e の依存が無いときの確認できずも、不合格として扱う。
- 期限までに合格しなければ、戻します（§6）。最後の prod-check の報告と、backend と Web のログの抜粋を `state/reports/` に残します。

確認していない版が動くのは、切り替えから期限までと、そのあとの戻しの手順の間だけです。この窓の長さは、期限と戻しの時間の和で上限が決まります。

### 5.3 prod-check の変更

今の「main の展開」の検査を後の確認にそのまま使うと、先端がまだ CI 中のときや、赤い先端を飛ばして古い緑の版を出したときに、健全な版を不合格にします。戻したあとの確認でも、前の版は `origin/main` を含まないので必ず落ちます。そのまま使うと、戻しと人への引き渡しが繰り返されます（§8 の I08 の変異で再現）。

そこで、prod-check に `--expect-commit <SHA>` を足します。

- この引数があるときは、「main の展開」の代わりに「期待した版の展開」を検査する。展開先の HEAD が期待した SHA と一致すれば合格、違えば不合格にする。`git fetch` は流さない。
- 「版の一致」は、frontend と backend と `buildInfo` が期待した SHA の短縮形と一致することも求める。
- 引数が無いときの振る舞い（定期の検査）は変えない。そのため、戻したあとや、赤い先端を飛ばして古い緑の版を出したあとは、定期の検査が「main の展開」で不合格を出し続ける。これは、本番に出ていない main のコミットがあることを知らせる信号として残す。定期の検査には `--deploy-state <状態ファイル>` を足せるようにし、渡したときは、出ていない理由（戻した版、CI が赤い先端、CI 中の先端）を報告に書く。

「run 詳細」の検査は、run の選び方を変えます。これまでは main のチェックアウトの `.takt/runs` の名前順で最後の run を選んでいました。しかし、そこには本体の消えた run（タスクの clone ごと消えたもの）や、もう配信していないプロジェクトの run が残り、最新でも 2026-11-24 の古い run しかありません。そこで、展開先の backend が記録した出来事（`data/taktdash.sqlite` の `events`）から、状態配信に載っているプロジェクトの run を、出来事の新しい順に直近 20 件とります。各 run の詳細ページを Web → backend → 本番の takt-mcp の経路で開き、200 でエラーの文言が無い最初の run を合格とします。20 件のうち読める run が1つも無いとき、または候補が1件も無いときは不合格にします。run を1つも読めない本番を、反映の前後の確認で通さないためです。本体が無い run の確かめを省く形は採りません（`tools/prod-check/prod_runs.py`）。

`tools/prod-check/README.md` の「呼び出し方」は次のとおりに直します。反映のスクリプトの後の確認で不合格なら、スクリプトが前の版へ戻す。定期の検査で不合格なら、今までどおり報告だけを行う。定期の検査で戻さないのは、どの変更のせいで落ちたかを決められないためです。

---

## 6. 前の版へ戻す

### 6.1 手順

1. 段を `RollingBack` にし、候補を `rejected` に書き、`restored` を偽にして書く。前の戻しで真になった `restored` を、この戻しへ持ち越さないためです。
2. Web、backend の順に `bootout` する。
3. 新しい版が書いた2つの SQLite を、本体と `-wal` と `-shm` の副ファイルをまとめて `state/backups/<UTC>-failed-<候補の SHA>/` へ移す。人があとで行を取り出せるように残す（いまの `data/rollback-20261124-item117` と同じ考え）。
4. `shared/data/` に、2つの SQLite の本体と `-wal` と `-shm` が1つも残っていないことを確かめる。副ファイルが残ったまま退避を戻すと、開いたときに新しい版の書き込みが退避の上に重ねて適用されるか、ファイルが壊れる。
5. §4.3 の手順 3 で退避した2つの SQLite を `shared/data/` へ写し、ジョブを起こす前に、`manifest.json` の sha256 と一致することを確かめる。一致したら、状態ファイルに `restored` を真として書く。`activity-authority.json` は戻さない（§6.2）。
6. `~/local/takt-dash-app` のリンクを戻し先へ付け替える。
7. §4.2 の「DB の本体の確かめ」を流し、backend、Web の順に、§4.3 の「ジョブの起こし直し」で起こす。段を `RollbackVerifying` にし、`current` を戻し先に書き換える。
8. 戻し先の SHA を基準に、§5.2 と同じ期限で prod-check を流す。合格したら段を `Idle` にし、戻したことを報告に書く。

戻し先のディレクトリは、新しい版が後の確認を通るまで消しません。版のディレクトリの片づけは、後の確認に合格したあとだけ行い、`current` と戻し先の2つと、`rejected` の直近1つを残します。

### 6.2 データ

戻すときは、DB を切り替えの前の退避から戻します。`docs/rollback.md` のとおり、前の版の backend は、新しい版が書いた出来事の種類を読めずに `GetActivity` と `GetProjects` が `Status::internal` を返すことがあります。どの種類の行を消せば戻せるかは版ごとに違うので、`docs/rollback.md` の手順（種類を名指しした `DELETE`）は自動にできません。

退避から戻すと、新しい版が動いていた間に書いた行は本番の DB から消えます。消える範囲は、確認の窓（§5.2）の間に書いた行だけです。再起動のあとの再開でもこの範囲を保つ決まりは、§7.1 に書きました。これらの行は §6.1 の手順 3 で移した DB に残るので、要るときは人が取り出せます。置き場ごとの中身と、戻しで起きることは次のとおりです。

| 置き場 | 中身（定義の場所） | 戻しで起きること |
| --- | --- | --- |
| `taktdash.sqlite` の `events` | 出来事。backend が takt の状態の変化を読んで書く（`backend/src/activity.rs`） | 窓の間に書いた出来事が消える。前の版が、戻ったあとの読み取りで同じ変化を出来事として書き直すかは確かめていない（§12） |
| `taktdash.sqlite` の `project_snapshots` | プロジェクトの状態のスナップショット。再起動の直後の表示に使う（`backend/src/snapshot_store.rs`、#181） | 窓の前のスナップショットに戻る。前の版は、起動のあとの最初の読み取りで今の状態を読み直す |
| `activity-views.sqlite` の `meta`・`records` | Web の既読の記録（`frontend/web/src/state/activity-views-store.ts`） | 窓の間につけた既読が消える |
| `activity-authority.json` | アクティビティの閲覧範囲の権威の記録。backend が起動のたびに、ファイルの `generation` に1を足して書き直す（`backend/src/authority.rs`） | 戻さない。退避から戻すと、前の版が新しい版と同じ `generation` を書き、`generation` を再利用しないという約束が崩れる。戻さなければ、前の版は新しい版の `generation` の次を書く。ただし、これは2つの版の記録の形式の版（`RECORD_VERSION`）が同じときだけ成り立つ。違えば前の版が起動できないので、§5.1 で形式の版が違う反映を断る |

確認の窓の間に画面から行った書き込み（回答・マージ・承認・却下）は、takt-mcp を通して takt に届きます。戻しは takt の側を変えないので、これらの書き込みは戻したあとも takt に残ります。上の4つの置き場には、書き込みそのものの記録はありません。そのため、退避から戻しても、届いた書き込みが取り消されることも、送り直しが要ることもありません。

設定（`shared/taktdash.config.json`）は版をまたいで共有し、戻しでは触りません。新しい版が設定の新しいキーを要る変更は、反映の前に設定を足しておく前提にします（§11）。

### 6.3 人へ渡すとき

戻したあとの確認にも合格しなければ、段を `Halted` にして止まります。`Halted` の間は、スクリプトは新しい反映を始めません。人が原因を調べて直したあと、`deploy.py resolve` で段を `Idle` に戻します。`Halted` で `run` を流すと、`run` は報告の最初の行に「段 Halted です」と `resolve` の手順を書き、終了コード 3 で終わります（`docs/design/issue-583.md` §5）。`resolve` は、いまの `current` で prod-check に合格することを確かめてから段を戻します。

止まったことは、スクリプトの終了コード（0 以外）と `state/reports/` の報告で知らせます。自動で動かすきっかけを入れるとき（§11）は、通知の先もそこで決めます。

---

## 7. 途中で落ちたときと排他

### 7.1 状態ファイルとやり直し

状態ファイル `state/deploy-state.json` には、段（`phase`）、`current`、`previous`、候補（`cand`）、`verified` の一覧、`rejected` の一覧、退避の場所、期限、戻しで DB を写し終えたか（`restored`）を書きます。書くときは一時ファイルに書いてから `os.replace` で置き換えます。

スクリプトは、起動のたびに状態ファイルの段から続きを行います。`run` は、始めるときの確かめ（§7.3）より前に、報告の最初の行へ段と「新しい反映か、前の反映の続きか」を書きます（`docs/design/issue-583.md` §5）。どの手順も、何度流しても同じ結果になるように作ります。

| 落ちた段 | 次の起動で行うこと |
| --- | --- |
| `Building` | 候補のディレクトリを消して、build からやり直す |
| `Built` | 版のディレクトリの確かめ（§4.2）と、反映の前の確認からやり直す |
| `Ready` | 止めて退避するところからやり直す（読み込まれていないジョブの `bootout` は飛ばし、退避は上書きする。`Ready` の間は退避がまだ終わっていないので、上書きしてよい） |
| `Stopped` | リンクの向き先で分ける。リンクが `previous` を指し、ジョブが動いていれば、段を `Ready` に戻し、止めて退避するところからやり直す（退避のあとに DB へ書いたのは前の版だけなので、退避をとり直すのが正しい）。リンクが `previous` を指し、ジョブが止まっていれば、リンクの付け替えと起動からやり直す。リンクが `cand` を指していれば、退避をとり直さない。ジョブが止まっていれば「ジョブの起こし直し」で起こし、動いていればそのまま、`current` を `cand` に書き換え、期限を書いて `Verifying` へ進む。候補が起動のときに DB を進め、書いた行は、確認の窓の行として扱う |
| `Verifying` | 期限が残っていれば確認を続け、過ぎていれば最後の結果で決める |
| `RollingBack` | 状態ファイルの `restored`（§6.1 の手順 5 の照合のあとに書く）が真で、リンクが戻し先を指していれば、§6.1 の手順 7 の起動からやり直す。それ以外は、止めるところから戻しをやり直す。このとき、DB を移す前に `restored` を偽にして書き、`shared/data/` に残っている DB の本体と副ファイルを新しい `failed` のディレクトリへ移してから、退避を写し直す（最初の `failed` のディレクトリは上書きしない）。`restored` を先に偽にするのは、`restored` が真でリンクがまだ `cand` を指す場合（§6.1 の手順 5 と 6 の間で落ちた場合）に、移したあとでもう一度落ちても、始めるときの確かめ（§7.3）が DB の本体の確かめを外せるようにするためです |
| `RollbackVerifying` | 戻したあとの確認を続ける |
| `Halted` | 何もせず、`resolve` を待つ。報告の最初の行に、段 `Halted` であることと `resolve` の手順を書く |

付け替えの前（`Ready`、リンクが `previous` を指す `Stopped`）でプロセスの中の例外が出たときは、前の版を起こし直して `Idle` に戻します（§4.3 の手順 4）。ジョブが止まったまま残るのは、付け替えの前にプロセスが死んだとき（kill・再起動・Ctrl-C などのシグナル）と、付け替えのあと（リンクが `cand` を指す `Stopped`、`RollingBack`）で落ちたときだけです。launchd の `KeepAlive` は `bootout` したジョブを起こさないので、次にスクリプトを流すまで本番は応答しません。手で流す間は、担当がすぐに流し直します。自動で動かすきっかけを入れるとき（§11）は、次の起動がこの続きを行います。

ただし、機械の再起動やログインのあとは、`RunAtLoad` が `~/Library/LaunchAgents` のジョブを、そのときリンクが指す版で起こします。そこで、再開のときは、段にかかわらず、まず `launchctl print` でジョブが動いているか（pid があるか）を確かめ、上の表の「ジョブが動いていれば」の行に従います。たとえば `Stopped`（付け替えの前）で再起動すると、前の版が退避のあとに DB へ書きます。退避をとり直さずに切り替えると、のちの戻しで、窓より前に前の版が書いた行も消えます。リンクが `previous` を指す `Stopped` で動いているジョブを見たら `Ready` からやり直すのは、このためです。

一方、リンクが `cand` を指す `Stopped` は、§4.3 の手順 5（候補を起こす）と手順 6（`Verifying` を書く）の間で落ちたことを表します。再起動が無くても起きます。このとき動いているのは候補で、候補は起動で DB のスキーマを進め、前の版の知らない種類の出来事を書いていることがあります。ここで退避をとり直すと、退避が候補の書いた DB に置き換わり、のちに戻したときに前の版がその DB を読めず（`docs/rollback.md` の `Status::internal`）、戻したあとの確認が落ちて `Halted` になります。そこで、`Stopped` を書いたあとは、退避の場所を上書きしません。退避を書き換えてよいのは、`Ready` の段の間だけです。§6.2 の「消えるのは窓の間に書いた行だけ」は、この2つの決まりで保ちます。

### 7.2 排他

`state/lock` を `mkdir` で作れたときだけ進みます（`mkdir` は原子的です）。中に pid を書き、終わるときに消します。ロックがあって、その pid が動いていなければ（`kill -0` が失敗する）、前の起動が落ちたものとして引き継ぎます。

移行（§10）のあとは、手での反映をやめ、配置先を変えるのはこのスクリプトだけにします。

### 7.3 手で直した本番を見つける

スクリプトは、始めるときに次を確かめ、合わなければ何もせずに止まります。

- `~/local/takt-dash-app` がリンクで、向き先が、状態ファイルの段から決まる版のディレクトリのどれかである（下の表）。
- そのディレクトリの HEAD がその版の SHA で、作業ツリーに変更が無い（`git status --porcelain` が空）。§4.2 の手順 5 のリンクは `info/exclude` に書いてあるので、ここには出ない。
- 受け入れた版のディレクトリが、§4.2 の「版のディレクトリの確かめ」を通る。
- §4.2 の「DB の本体の確かめ」を通る。ただし、`RollingBack` で `restored` が偽のときは、DB を移したあとで本体が無いのが正しいので、この確かめを外す。DB の本体は、戻しのジョブを起こす直前（§6.1 の手順 7）に確かめる。

| 段 | リンクの向き先として受け入れる版 |
| --- | --- |
| `Idle`・`Building`・`Built` | `current` |
| `Ready` | `previous`（`Ready` で書いた、切り替えの前の `current`） |
| `Stopped` | `previous` か `cand`（付け替えの前に落ちたか、後に落ちたか） |
| `Verifying` | `cand` |
| `RollingBack` | `cand` か `previous`（戻しの付け替えの前に落ちたか、後に落ちたか） |
| `RollbackVerifying`・`Halted` | `previous` |

付け替えの途中で落ちた起動を、手での修正と取り違えずに続けるためです。表に無い向き先や、変更のある作業ツリーは、手での修正（§3.3）が入ったものとみなします。そうした本番を、スクリプトが上書きしたり、戻し先にしたりしないためです。

---

## 8. Quint モデル

モデルは `specs/quint/deploy-rollback/` にあります。詳しい結果は同じ場所の `README.md` に書きました。

- `deployRollback.qnt` は、§3〜§6 の手順を段の遷移として写したモデルです。main への push と CI の終わりと環境の崩れは、手順と関係なくいつでも起きます。`current` は issue の前提の自動デプロイ、`fixed` はこの設計です。
- 不変条件 `safety` は9つの論理積です。§1 の4つの性質（`settledVerified`・`unverifiedOnlyInWindow`・`previousKept`・`rollbackReturnsPrevious`）に、`onlyGreenDeployed`・`currentKept`・`dbReadable`・`noRedeployRejected`・`noFalseReject` を足しました。
- `fixed` は、乱数の跡（14 手・20,000 本）でも、`quint verify` の有界のモデル検査（12 手まで）でも違反がありません。`current` は `onlyGreenDeployed` と `settledVerified` に違反します。
- 1 行だけ壊した版 9 つは、それぞれ狙った不変条件に違反します。I08 は、prod-check を今のまま使うと健全な版を戻すこと（§5.3）を示します。I04 は、DB を戻さない戻しが前の版を読めなくすること（§6.2）を示します。
- 到達条件 6 つと action 12 個は、どれも跡で起きます。何もしない版（W02）や戻さない版（W03）では、狙った到達条件が 0 本になります。

CI では、`specs/quint/ci-specs.json` の `quint` ジョブと、`specs/quint/quint-verify.json` の Quint Verify（PR で 10 手、全体で 12 手）で流します。

実装のあとは、モデルとスクリプトを MBT でつなぎます。スクリプトの各手順を、launchd・GitHub の API・prod-check・SQLite を差し替えられる関数にし、モデルの跡をハーネスが手順へ写して、各手順のあとの段・`current`・`previous`・DB の版を比べます。ハーネスは `make quint-mbt` に足します（既存のハーネスの形は `docs/design/quint-connect.md`）。

---

## 9. 完了条件と実測

### 9.1 この設計の段階で確かめたこと

- 一時ディレクトリで、`os.replace` がディレクトリへのリンクを原子的に置き換え、向き先の中へ移さないことを確かめました（`current -> r1` を `current -> r2` に置き換え、`readlink` が `r2` を返した）。
- 一時ディレクトリで、`git clone --bare` が `origin/main` を作らないことと、`git init --bare` に取得の refspec `+refs/heads/main:refs/remotes/origin/main` を足すと、bare のリポジトリからも、そこから作った worktree からも `origin/main` が読めることを確かめました（§4.2）。
- 一時ディレクトリの worktree で、`shared/` へのリンク `data` が `git status --porcelain` に `?? data` と出ることと、`info/exclude` の `/data/` では消えず、`/data` で消えることを確かめました（§4.2 の手順 5）。
- GitHub の check-runs が、失敗・取り消し・成功の SHA で §3.2 の判定に要る値を返すことを確かめました（§2.3）。
- モデルの結果は §8 のとおりです。

### 9.2 実装の完了条件と測り方

本番そのものでは、わざと後の確認に落として戻しを起こすことはしません。本番の利用者（LAN と VPN の画面）を止めるためです。戻しの経路は、次の 1〜3 で確かめ、本番では成功の経路だけを測ります。

1. **単体の試験**（`tools/deploy/deploy_test.py`、`make test` で流す）
   - 候補の選び方：§2.3 の実際の応答（`43b284b` の失敗、`c6fca7c` の取り消し、`608a1b8` の成功）を写した fixture で、赤と取り消しと CI 中と API の失敗を候補にしないことを確かめる。
   - 各段で落ちたときのやり直しが §7.1 の表のとおりに進むこと（launchd と prod-check を差し替えた一時ディレクトリで、段ごとにスクリプトを止めて流し直す）。
   - 戻しで、リンクが戻し先を指し、DB の sha256 が退避と一致することを確かめる。
   - §7.3 の、手で直した本番で止まることを確かめる。段ごとに、表の向き先なら続け、表に無い向き先なら止まることも確かめる。
   - `-wal` と `-shm` が残った `shared/data/` から戻すとき、副ファイルを移してから退避を写すことを確かめる。
   - Web と backend のジョブが読み込み済みのまま `Stopped` から流し直しても、`Verifying` まで進むことを確かめる。
   - `Stopped` と `RollingBack` で、再起動を写してジョブが動いている状態から流し直すと、§7.1 の表のとおり `Ready` や止めるところからやり直すことを確かめる。
   - リンクが `cand` を指し、候補が動いている `Stopped` から流し直すと、退避の sha256 が変わらないまま `Verifying` へ進むことを確かめる。
   - `RollingBack` で、DB を `failed` へ移したあと写し戻す前に止めた状態から流し直すと、始めるときの確かめで止まらず、戻しを終えることを確かめる。
   - 前の戻しで `restored` が真のまま残った状態から新しい戻しを始め、DB を移したあと写し戻す前に止めて流し直すと、始めるときの確かめで止まらず、戻しを終えることを確かめる。
   - `restored` が真でリンクが `cand` を指す `RollingBack`（§6.1 の手順 5 と 6 の間で落ちた状態）から流し直し、DB を移したあとでもう一度止めて流し直しても、戻しを終えることを確かめる。
   - 切り替えの直前の確かめに候補が落ちたとき、戻し先の版を起こし直して `Idle` に戻ることを確かめる。
   - `RECORD_VERSION` が違う候補を、build せずに断ることを確かめる。
   - いまの版と候補で `RECORD_VERSION` が違うとき、自動の反映を断り、候補を `rejected` にしないことを確かめる。
   - `data` か `taktdash.config.json` のリンクが無い版のディレクトリでは切り替えの前に、DB の本体が無いときはジョブを起こす前に止まることを確かめる。
   - 新しく作った版のディレクトリで、`git status --porcelain` が空であることを確かめる。
   - prod-check の `--expect-commit` の試験（`tools/prod-check/prod_check_test.py`）。
2. **MBT**（`make quint-mbt`）：§8 のハーネスで、モデルの跡とスクリプトの振る舞いが一致することを確かめる。
3. **予行**（本番と同じ機械で、本番と並べた別の一式）
   - 置き場を `~/local/takt-dash-staging/`、launchd のラベルを `com.ideoplus.taktdash-staging-backend` と `-web`、ポートを本番と違うもの（backend 50061、Web 3100）にする。設定と DB は本番の写しを使い、takt-mcp は本番のものを読み取りだけで使う。設定の `autoTerminateClosedGoals` は、写すときも `false` のまま保つ（省略すると既定の `true` になり、写しの一式が takt のゴールを自動で終わらせる）。
   - CI が緑の SHA を反映し、成功の経路を通す。止まっている時間（`bootout` から最初の合格まで）と、build の時間と、版のディレクトリの増えた大きさを測る。
   - 後の確認だけを差し替えて（prod-check のコマンドを引数で偽物にし、不合格を返す）落とし、実際の launchd とリンクと SQLite で戻しが起きることを確かめる。戻したあとの DB の sha256 が退避と一致することを確かめる。
   - 段ごとに `kill -9` で止め、流し直して収束することを確かめる。
   - launchd がリンクのパスの実行ファイルと `WorkingDirectory` を起こせることを確かめる。
   - 版のディレクトリから `data` のリンクを外した一式で、「版のディレクトリの確かめ」が止めることを確かめる。あわせて、リンクが無いまま起こしたとき、launchd がログのパス（`data/` の下）の親が無いジョブを起こすか、prod-check がそのまま合格してしまうかを確かめる（どちらもまだ確かめていない）。
   - ログインし直したあとの起動で Launch Constraint に止められないこと（#402）は、予行では確かめない。ログインし直すと、同じ機械の本番も止まるためです。移行（§10）のあとの、計画した再起動（保守の時間）で、本番ごと確かめる。
4. **本番**
   - 移行（§10）のあと、担当が見ている場でスクリプトを流し、CI が緑の最新の版を反映する。報告に、選んだ SHA と飛ばした SHA、前後の確認の結果、止まっていた時間を残す。
   - 戻しの経路は本番では起こさない。この制約を実装の PR に書く。

---

## 10. 移行（1回だけ）

いまの配置先（チェックアウト）から、§4.1 の形へ1回だけ移します。移行と新しい版の反映を同時に行うと、落ちたときに原因を分けられないので、移行は中身の変わらない版で行います。

1. いまの手での反映と同じ控え（`~/local/takt-dash-app-backup-<UTC>/`）を作る。
2. `~/local/takt-dash-releases/` を作り、`repo.git` を取得し、`0344442`（いまの版 `20f4474` の main 側の親。CI は緑）を `releases/0344442…/` に build する。`.takt` の固定が要るかは、§3.3 のとおり先に確かめる。
3. Web と backend を `bootout` する。
4. `data/` と `taktdash.config.json` を `shared/` へ移す。
5. いまの配置先のディレクトリを `~/local/takt-dash-app.pre-302` へ改名し、`~/local/takt-dash-app` を `releases/0344442…` へのリンクとして作る。
6. backend と Web を `bootstrap` し、`--expect-commit 0344442` で prod-check を流す。
7. 合格したら、状態ファイルを `current = 0344442…`（確認済み）で作る。落ちたら、リンクを消して `takt-dash-app.pre-302` を元の名前へ戻し、`data/` と設定を戻して起こす。

移行の手順は、スクリプトの `deploy.py migrate` として書き、§9.2 の予行で先に流します。

---

## 11. 範囲の外

- **#177（CI で互換性を壊す変更を止める関門）**：マージ済みです。この設計は、`takt-dash required CI` が緑のコミットだけを出すので、#177 の関門を通ったコミットだけが本番に出ます。関門の中身には触りません。
- **#176（起動時に backend と Web と takt-mcp の版の一致を確かめる関門）**：別の issue です。#176 が入ると、版の合わない起動は backend が拒み、後の確認が落ちて戻しになります。この設計は、その関門を手順にどう組み込むかを扱いません。
- **自動で動かすきっかけ**：launchd の定期実行や、CI からの呼び出しは入れません。手で流す運用で §9.2 の 4 を通したあとに、きっかけと通知の先を別に決めます。
- **takt-mcp の反映**：takt-mcp は別のリポジトリ（共有 TAKT）の成果物で、このスクリプトは触りません。
- **設定とスキーマの移行**：設定の新しいキーの追加と、前の版が読めない DB のスキーマの変更を前へ進める手順は扱いません。戻しは退避から戻すだけです（§6.2）。
- **main を通らない緊急の修正**：§3.3 のとおり、スクリプトの外の手での作業です。

---

## 12. 見えないものと、決めていないこと

- `.takt` を `e40feb4` に固定している理由（§3.3。固定は `887633d` までさかのぼる）。移行の前に確かめます。
- plist の環境変数のパス（`TAKTDASH_ACTIVITY_AUTHORITY_PATH`・`TAKTDASH_ACTIVITY_VIEWS_DB`）。設計者は値を読んでいません。独立レビューで、どれも `~/local/takt-dash-app/data/` の下を指し、設定の `sqlite` のパスは相対であることを確かめました。リンク（`data -> shared/data`）をたどって同じ場所に着くので、退避の対象は変わりません。移行のときは、値を表示せずにパスの形だけをもう一度確かめます。
- 戻したあとに、前の版が窓の間の状態の変化を出来事として書き直すか（§6.2）。予行で、窓の間に状態の変わったプロジェクトがある場面を作って確かめます。
- launchd がリンクのパスから起こしたジョブに、ログインのときの Launch Constraint がどう付くか。移行のあとの計画した再起動で確かめます（§9.2 の 3）。
- 起動から最初の合格までの時間。後の確認の期限は、予行と本番の実測をもとに `docs/design/issue-573.md` §4.3 で既定 15 分に決め直しました。
- 版のディレクトリの大きさ。APFS の複製で `target` の重なりがどれだけ共有されるかは、予行で測ります。
