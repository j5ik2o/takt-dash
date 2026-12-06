# issue #336 の設計：TAKT の run 間の重なりと、Caccia の中の停滞を止める

対象の issue：[j5ik2o/takt-dash#336](https://github.com/j5ik2o/takt-dash/issues/336)（TAKT 側は [j5ik2o/takt#139](https://github.com/j5ik2o/takt/issues/139)）

## 結論

- **run 間の排他**：TAKT のフォークに「対象のロック」を足す。鍵は PR の head ブランチ（head のリポジトリと組にする）で、置き場所はチェックアウトの外の、利用者のアカウントのホームディレクトリの下にする（環境変数には依存しない）。持ち主は1回のタスクの実行（`execution_id`）か1回の `--pipeline` で、リモートのブランチに書きうる入口（キューの取り出し・`--pipeline`・`takt merge`・`takt list` の push・Web の central worker・ブランチが後で決まるタスクの push の前）で取り、その実行の終わりの書き込みがすべて済むまで持つ。取れないとき、キューのタスクは pending のまま待ち、ほかの入口は拒否して終わる。取り戻すのは、(a) 持ち主のプロセスと、記録した子がすべて死んだとき（子を起こしかけたまま親が死んだときは、人が確かめて手で返す）、(b) 持ち主が自分で書いた終わりの印（記録の `finished`）が残っているときだけである。タスクストアの状態では取り戻さない（`takt list` の force-fail はプロセスを止めずにタスクを failed にするため）。別のマシンの worker pool は防げないものに入れる。
- **一工程の中の反復**：Caccia に停滞の判定を足す。push のあとのレビューで、前の周に対応した指摘が指紋ごとの件数で1件も減っていなければ、その周で止める。一部でも減っていれば次の周へ進む。止まったときの `outcome` は `limit` のままにし、理由（`stopReason: stalled`）を足す。
- **takt-dash は今は何も変えない**。`.takt/config.yaml` の `concurrency: 1` と `caccia.max_iterations: 1`、README の運用の決まり（PR ブランチの作業はキュー経由、キューを処理するチェックアウトは1つ）を、フォークに上の2つが入るまで続ける。入ったあとに緩めるものは「フォークに入ったあと takt-dash で変えること」に書く。実装は共有の TAKT の再開後に行う。

状態遷移は Quint で2つのモデルにした（`specs/quint/run-target-exclusion/`・`specs/quint/caccia-stall/`）。どちらも修正前（`current`）と修正後（`fixed`）を持ち、修正前が不変条件に違反し、修正後が違反しないことを確かめた。Quint が通ったことだけを合格にしないため、「Quint のモデル」の節に、壊した版・action の到達・本番との対応・検査の大きさと見えないものを書く。

## 調べたこと（2026-12-06）

[j5ik2o/takt#139](https://github.com/j5ik2o/takt/issues/139) に紐づく PR と、`139`・`336` を名前に含むブランチは無い。フォークの側で同じ変更は進んでいない。

読んだのは TAKT のローカル実行ソース `46a13f26`（2026-11-20）である。行番号は `46a13f26` のもの。いま `~/local/takt-custom` に配っている `f7bb769` は `46a13f26` の子孫で、次のことを確かめた。

- 実行のロックの置き場所（`join(cwd, '.takt')`）と、`--pipeline` がロックもタスクストアも通らないこと、Caccia が前の周と照らし合わせないことは変わらない（ソースと fixture の両方）。
- 取り出しの関数が増えた。`claimNextTasks` に加えて、worker pool の `claimTask`（`builtinProjectRuntime.ts`）と、保存した PR merge の clone を持つタスク向けの `claimTasksForClaimedClones`（`claimTasks.ts`）がある。`claimNextTasks` と `claimTask` は同じ `claimPendingTasksForClaim` を通り、どの取り出しの関数も対象の照合（`findActiveTaskTargetConflict`）を呼ばない。fixture が流したのは `claimNextTasks` だけである。
- 取り出しを通らずに、タスクを running にするか、リモートのブランチに書く入口がほかに9つある（行番号は `f7bb769`）。
  - 直接の `takt merge <PR>`：`merge/index.ts` 256 行の `executePrWorkflow` が `startPrMergeTask`（`taskLifecycleService.ts` 180 行）で running の merge のタスクを直接作り、そのまま動かす。
  - `takt list` の push：`taskPullRequestActions.ts` 102–137 行の `publishExistingPrMergeTask` が、保存した merge のタスクのワークツリーから push する。
  - worker pool の remote claim：`remoteTaskLifecycle.ts` 270–300 行の `RemoteTaskLifecycle.claim`。`owner_pid` は null で、`task.branch`（無ければ `takt/remote-<execution_id>`）を使う。worker は別のマシンで動きうる。
  - Web の central worker：`centralStateRepository.ts` 1809 行の `adoptVerified` と `central-worker.ts` 195–240 行。`task.branch` を使う。
  - 取り出しのときブランチが決まっていないキューのタスク（issue のタスクなど）：ブランチはクローンを作るときに決まる（`clone.ts` 308 行、issue なら `takt/<issue>/<slug>`）。実行のあと `postExecution.ts` 190–235 行が既存の PR を探し、見つかればその PR に push して linked Caccia・linked merge を動かす。
  - `takt list` の PR 作成：`taskPullRequestActions.ts` 370 行の `createPullRequestForTask` が、`publishTaskBranch`（`git.ts` 173–184 行）でタスクのブランチを push する。
  - MCP の `takt_publish_pr_failed_goal_task`：`goalTaskPrRetryOperations.ts` 29 行 → `publishPrFailedTask` → `publishPrFailedPr`（`taskPullRequestActions.ts` 222 行で `publishTaskBranch`）が、PR の作成に失敗したタスクのブランチを push する。takt-dash はこの MCP を使う。
  - Web の central のタスクの操作：`web-ui/task-actions.ts` 511 行の `publishTaskBranch`。
  - MCP の `takt_complete_goal`：`goalIntegrationOperations.ts` 18 行 → `completeGoal`（`goals/integration.ts` 240・284 行）→ `prepareGoalPullRequest` が、goal の枝（goal の PR の head）へ push する（`goals/pull-request.ts` 112 行）。takt-dash はこの MCP を使う。
- `takt list` の force-fail（`taskForceFailActions.ts` 36–58 行 → `taskLifecycleService.ts` 1102 行の `forceFailRunningTask`）は、running のタスクを failed にするが、実行中のプロセスは止めない。確認の文言は「Process <PID> may still be running. Mark ... as failed anyway?」である。実行を止めるのは goal の監視（`goalAbortMonitor.ts` 66–71 行）だけで、それも running で stop_request があるときに限る。
- リモートへ書く git は、入口によって起こし方が違う。キューと `--pipeline` の push は同期の `execFileSync('git', ['push', …])`（`git.ts` 137 行。`46a13f26` では 140 行。呼び出しは `postExecution.ts` 138 行と `steps.ts` 436 行）で、同期の呼び出しは子が終わるまで戻らず、子の PID を返さない。Caccia の clone と PR の clone の git は、`clone-exec.ts` の `runGitCommandAbortable` が非同期の spawn（`detached: true`、自分のプロセスグループ）で起こし、PID を追う。goal の push は `runGoalGit` で起こす。どの起こし方でも、親の TAKT が SIGKILL などで死ねば、子は親を失ったまま動き続けうる（`detached` でない子も同じ）。親が死んでも、リモートへの書き込みの途中の子は残りうる。
- 終わりのフック（`taskFinishHook.ts` 507–512 行）は、実行が返したあと（終わりの遷移のあと）で動く。
- 保存した PR merge の clone を守る clone gate（#294、`src/features/merge/clone-swap-gate.ts`）が入った。鍵は clone の親ディレクトリと clone 名の組で、clone 名には乱数が付く（`merge-pr-<n>-<16 桁>`）。clone の差し替えを直列にするもので、同じ PR の別々のタスクや、merge でないタスクは直列にならない。取り出しでは取り出しの間だけ持ち、取り出しのあとで返す（`claimTasksUnderCloneGates` の `finally`）。設計 1 は、この gate の作り（持ち主の印の受け渡しと、取る順の決まり）を土台にする。

### run 間の排他

- 実行のロックは `src/infra/task/project-execution-lock.ts` で、場所は `join(cwd, '.takt', 'execution.lock')`（211・229 行）。所有者の種別は `run` と `watch`。持ち主が生きているかは PID と起動時刻で確かめ（201 行の `isRecordedProcessAlive`）、死んでいれば取り戻す。ロックを取るのは `withProjectExecution`（`src/features/tasks/execute/projectExecution.ts`）だけで、呼ぶのは `takt run`（`runAllTasks.ts`）と `takt watch`（`watch/index.ts`）である。
- タスクストアも `join(projectDir, '.takt', 'tasks.yaml')`（`src/infra/task/store.ts` 23・24 行）で、チェックアウトごとに別である。Web から積むタスクの中央の置き場（`centralStateRepository.ts`）も、プロジェクトの ID を正規化したディレクトリの sha256（`projectRegistry.ts` の `projectIdForCanonicalDirectory`）で作るので、チェックアウトごとに別になる。
- 同じ PR・issue・ブランチの検出は `src/infra/task/activeTaskTarget.ts` の `findActiveTaskTargetConflict`（47–59 行）で、pending と running のタスクを照らし合わせる。呼ぶのは次の3か所だけで、どれも**登録のとき**である。
  - `TaskLifecycleService.addTask`：`deduplicateActiveTargets === true` のときだけ（225 行）。true を渡すのはワークフローの system enqueue（`system-enqueue-effect.ts` 125・184・207 行）だけで、`takt add` と MCP の enqueue は渡さない（`enqueuedTaskFile.ts` 81 行は呼び出し元の値をそのまま渡し、呼び出し元は渡さない）。
  - `startPrMergeTask`／`enqueuePrMergeTask`：merge のタスク（120 行）。
  - `taskRetryService.ts` 69 行：やり直しの登録。
- **取り出し（`claimNextTasks`、241 行〜）は照合しない**。pending のタスクを上から `count` 件 running にする。
- 直接の `--pipeline`（`src/app/cli/routing.ts` → `src/features/pipeline/execute.ts` の `runPipeline`、79–169 行）は、実行のロックを取らない。ワークフローの実行（`steps.ts` の `runWorkflow` → `executeTaskWithResult`）・commit・push・PR 作成・linked Caccia は、タスクストアも通らない。呼び出し先まで読んで確かめた。そのあとの linked merge（`merge.autoStart` が有効なとき、`merge/index.ts` の `runLinkedMergeSafely` → `runMerge`）だけが、merge のタスクを `startPrMergeTask` でストアに登録し、そこで登録の照合（同じ PR・ブランチの pending・running のタスク）が効く。そのときには、ワークフローと push はもう終わっている。
- 結果として、同じ PR を2つの run が同時に操作できる経路は3つある：(1) キューの run と `--pipeline`、(2) 別のチェックアウトのキュー（Orca のワークツリーごとに `.takt/` が別なので、ワークツリーからキューを動かせば起こりうる）、(3) 同じチェックアウトのキューで `concurrency` が 2 以上のとき。もう1つ、Quint のモデルで見つけた経路がある：(4) `concurrency: 1` でも、TAKT の親のプロセスが死んだあと、リモートへ書く git の子が push を続けている間に、同じチェックアウトの次の run が始まる。今の実行のロックは親の PID と起動時刻だけで取り戻すからである（「(a) わざと壊した版で」の表）。

### 一工程の中の反復

- `loop_monitors` は `src/core/workflow/engine/cycle-detector.ts` の `CycleDetector` で、工程が終わって次へ移るとき（`WorkflowRunLoop.ts` 1196 行）に、その run の工程の並びの末尾が指定の周回と一致するかを数える。同じ工程の連続は `LoopDetector`（888 行）が数える。どちらも1つのワークフローエンジンの中の工程の並びだけを見る（`WorkflowEngine.ts` 264・265 行で engine ごとに作る）。
- Caccia はワークフローから見ると1つの工程（system effect の `caccia`）で、反復は `src/features/caccia/index.ts` の `runCacciaWithDependencies`（614 行〜）の中の for 文（656 行）で回る。周ごとの対応のワークフローは `runWorkflowExecution`（403 行）で新しい engine として動くので、検出器は周をまたいで状態を持たない。このため、Caccia の周はどちらの検出器にも見えない。
- Caccia が今止まるのは次の4つである。
  - 回数の上限：`maxIterations`（既定 3、`core/models/schemas.ts`。takt-dash は 1）。上限の周のレビューに指摘が残れば `outcome: limit`（741 行）。
  - 有効な指摘があるのに新しいコミットが無い：例外で止まる（680–686 行）。
  - レビューの待ちのタイムアウト（719 行）。待ちが終わらない現象は [TAKT #71](https://github.com/j5ik2o/takt/issues/71) に記録済み。
  - 指摘が0件になった（成功）。
- 前の周と同じ指摘かは照らし合わせない。CodeRabbit が push のたびに同じ指摘を新しいスレッド ID で出し直すと、どの周も「新しいコミットがある」ので2つ目の停止にかからず、上限まで回る。
- takt-dash の merge のワークフロー（`.takt/workflows/merge-review-fix-simple-thread-gate.yaml`）の外側の流れ（`push_ci_fix → caccia → … → push_ci_fix`）は、`refresh_ci` の `fixRounds < 2` と `loop_monitors` で止まる（[#336 のコメント](https://github.com/j5ik2o/takt-dash/issues/336)の訂正のとおり）。この設計が扱うのは、`caccia` の1工程の内側の反復である。
- いまグローバルの設定に `caccia:` が無く Caccia は無効なので、merge の `caccia` は `skipped` で素通りする。Caccia の停滞の優先度は、run 間の排他より低い（issue のコメントのとおり）。

### fixture で確かめたこと

`specs/takt-fixtures/issue-336/` に、TAKT のソースに写して流す vitest の fixture を2つ置いた。CodeRabbit・git・ワークフローはスタブで置き換え、PR やワークツリーは一時ディレクトリで作る。TAKT の作業ツリーには触れない（`git archive` で一時ディレクトリへ出して流す）。

```sh
specs/takt-fixtures/issue-336/run.sh 46a13f26e571b85850e9bacba79064084981c324
specs/takt-fixtures/issue-336/run.sh f7bb769239cec051f2eca20dc275e76f79c4082b
```

`f7bb769` の結果は、最初の版の `run.sh` で、配った TAKT の node_modules（`~/local/takt-custom/node_modules`）を借りて流した。そのとき vitest が、そこへキャッシュ（`.vite/vitest/…/results.json` と `.vite-temp`）を書いた。TAKT の実行には使わないファイルだが、配った物に書き込んだので、`run.sh` は node_modules を借りず、一時ディレクトリで `npm ci` を流す形に直した。直した `run.sh`（一時ディレクトリで `npm ci`）でも、`f7bb769` で 8 件すべて通った。書かれたファイルは消していない。

結果は `46a13f26` と `f7bb769` のどちらも 8 件すべて通った。通ることは、下の表の「今の振る舞い」がそのとおりであることを意味する。

```
TAKT 46a13f26e571b85850e9bacba79064084981c324
 Test Files  2 passed (2)
      Tests  8 passed (8)
```

| fixture | 確かめた今の振る舞い |
| --- | --- |
| `runOverlap` 1 | 同じチェックアウトで2つ目の run のロックは `ProjectExecutionAlreadyRunningError` で止まる |
| `runOverlap` 2 | 別々のチェックアウトの実行のロックは同時に取れる。ロックの鍵はチェックアウト（`cwd`）だけで、対象の PR を受け取らない。このため、PR が同じでも違っても、別のチェックアウトの run は止まらない |
| `runOverlap` 3 | 照合を頼まない登録（`takt add`・MCP の enqueue）は、同じ PR のタスクを2件積める |
| `runOverlap` 4 | 照合を頼む登録（system enqueue）だけが、同じ PR の2件目を `ActiveTaskTargetConflictError` で拒む |
| `runOverlap` 5 | `claimNextTasks(2)` は、同じ PR の pending 2件を同時に running にする |
| `runOverlap` 6 | `pipeline/execute.ts`・`steps.ts` は、実行のロック・タスクストア・対象の照合のどれも直接は参照しない（文字列の検査なので、呼び出し先の分は上の「調べたこと」で読んで確かめた） |
| `cacciaStall` 1 | 同じ path・同じ本文の指摘が push のたびに新しいスレッド ID で出直すと、上限 3 まで 3 周（3 コミット・3 push・3 スレッドの解決）して `limit` で終わる |
| `cacciaStall` 2 | `maxIterations: 1`（takt-dash の設定）では 1 周で `limit` になる |

## 設計 1：run 間の排他

### 粒度：PR の head ブランチごと

| 案 | 同じ PR の重なり | 別の PR の並行 | 判断 |
| --- | --- | --- | --- |
| チェックアウトごとの実行のロック（今） | 別のチェックアウトと `--pipeline` で重なる | 同じチェックアウトでは `concurrency` まで | 足りない |
| リポジトリ全体で1つのロック | 防げる | できない（すべての run が1本ずつになる） | 粗すぎる（Quint の W01 変異） |
| **対象（PR の head ブランチ）ごとのロック** | 防げる | できる | 採る |
| 登録のときの照合（`activeTaskTarget`）をすべての登録に広げる | 登録の後に走る経路（`--pipeline`・別のストア）を防げない | できる | 足りない。効率のための照合として残す |

### 鍵の材料と正規化

- 鍵は、push 先のリポジトリと、ブランチの名前の組である。PR のタスクなら PR の head のリポジトリと head ブランチ、PR の無いタスクなら push 先（`origin`）とそのブランチになる。PR 番号で指しても head ブランチで指しても、同じ鍵に畳む。
- head のリポジトリを保存しているのは merge のタスクだけ（`merge_head_repository_url`、`taskExecutionSchemas.ts` 62 行）である。`pr_review` のタスクには `pr_number` と `branch` しかない。このため、`pr_review` のタスクは取り出しの前に PR の head のリポジトリを GitHub から得る（`gh pr view <n> --json headRepository,headRepositoryOwner`）。得られないとき（ネットワーク・権限）は取り出さず、`waiting_reason` に理由を書いて待つ。これで取り出しの経路にネットワークの呼び出しが入るが、得られなければ待つだけなので、重なりを防ぐことには関わらない（遅れるだけである）。push 先の URL から作り直した鍵で代えない。フォークからの PR が、head のリポジトリから作った鍵と、push 先から作った鍵の2つに割れるからである。
- リポジトリは `ホスト[:ポート]/オーナー/名前` の形に正規化する。scp 形式（`git@github.com:o/r`）と URL 形式（`https://`・`ssh://`・`git://`）のどちらも同じ形にし、認証情報と末尾の `.git` と `/` を落とす。ポートは、その方式の既定のポート（ssh の 22、https の 443、http の 80、git の 9418）なら落とし、それ以外は残す。同じホストの別のポートで別のリポジトリのサービスが動く場合に、無関係な2つのリポジトリを同じ鍵にしないためである。scp 形式と既定のポートの ssh・https の形式は同じ鍵になる。GitHub のホスト・オーナー・リポジトリ名は大文字小文字を区別しないので、小文字にそろえる。ブランチの名前は大文字小文字を区別するので、そのまま使う。
- 鍵の文字列は `<正規化したリポジトリ>\u0000<ブランチ>` とし、その sha256 をディレクトリ名にする。

### issue のタスクと、ブランチが後で決まるタスク

- issue のタスクのブランチは `takt/<issue>/<slug>` で、名前が先に決まる（`clone.ts` 308 行）。同じ名前の枝がすでにあると接尾辞を付けるが、それは確かめた時点で枝があるときだけ（`clone-generated-branch.ts` 121 行〜）で、push までの間に別の実行が同じ名前を選びうる。さらに、実行のあと `publishTaskPullRequest` は既存の PR を探し、見つかればその PR に push して linked Caccia・linked merge を動かす（`postExecution.ts` 190–235 行）。つまり、同じ issue の2つの実行は同じブランチ・同じ PR に書きうる。
- このため、ブランチが取り出しのときに決まっていないタスクは、ブランチの名前が決まった直後（クローンを作ってブランチを切る前）に、そのブランチの鍵でロックを取る。取れなければ、そのタスクは失敗にせず pending へ戻す（取り出しをやめたのと同じ扱い）。
- 既存の PR に push する前に、その PR の head ブランチの鍵を確かめる。自分のブランチと同じ鍵なら、すでに持っている。違う鍵（既存の PR が別のブランチ）なら、その鍵を待たずに1回だけ試す。取れなければ push せず、PR の作成を失敗（`pr_failed`）にする。持っている自分のブランチの鍵は、試す前も試したあとも返さない（返すと、まだ動いている自分のブランチの守りが途切れる）。2つ目の鍵は待たないので、互いの鍵を待ち合って行き詰まることは無く、鍵を取る順を決める必要も無い。
- 登録のときの issue の照合（今の `activeTaskTarget`）は残す。

### 置き場所：チェックアウトの外の、利用者ごとの状態ディレクトリ

- 利用者のホームディレクトリの `.local/state/takt/target-locks/<鍵の sha256>/` に置く。ホームディレクトリは、環境変数（`HOME`・`XDG_STATE_HOME`・`TAKT_CONFIG_DIR`）ではなく、利用者のアカウントの記録（Node の `os.userInfo().homedir`）から決める。環境変数の違う2つの TAKT（設定のディレクトリを分けたもの、ワーカーの固定の環境で動くもの）が、別々のロックの場所を選ばないためである。
- これで、Orca のワークツリー、別のクローン、別の `TAKT_CONFIG_DIR` のあいだで、同じ利用者・同じマシンなら重なりを防げる。
- 防げないもの：別のマシン・別の利用者の run（worker pool の remote claim を含む）、人の手の push、GitHub 側のボット（CodeRabbit の自動修正など）。GitHub の側に貸し出しの印（PR のラベルなど）を置く案は、消し忘れたときに PR が止まり続けるので、今回は採らない。

### 持ち主：1回のタスクの実行か、1回の `--pipeline`

- 持ち主はプロセスではない。キューのタスクなら、取り出してから、その実行のリモートへの書き込みと終わりのフックがすべて済むまでの1回の実行（タスクの `execution_id` で指す）、`--pipeline` なら1回の呼び出しである。`takt watch` のように1つのプロセスが長く動き、`concurrency: 2` で同じ PR のタスク2件を取り出そうとしても、2件目は別の持ち主なので取れない（今の重なりの経路 (3) を防ぐ）。
- 取ったときに持ち主の印（乱数の `ownerId`）を作り、実行の中へ渡す。linked Caccia・linked merge・Caccia の対応のワークフローは、その印を受け取って同じロックを使う。印を持たない呼び出しは、同じプロセスの中でも取れない。f7bb769 の clone gate の `CloneGateLease`（鍵と `token` の組を渡し、同じ鍵と同じ `token` だけが入り直せる）と同じ作りにする。
- 返すのは、終わりの遷移（完了・失敗・中断・PR の失敗）のあと、終わりのフック（`taskFinishHook.ts` 507–512 行）が返したあとである。終わりのフックは終わりの遷移のあとで動くので、終わりの遷移で返すと、フックがブランチに触れる間にほかの実行が取りうる。前提として、終わりのフックと、返したあとの処理は、そのブランチに push しない（takt-dash のフックは通知だけである）。`--pipeline` は呼び出しの終わりに返す。プロセスの `exit` でも返す（今の実行のロックと同じ）。

### 持ち主の記録と、取り戻しの規則

- ディレクトリを一時名で作って持ち主の記録（`owner-<ownerId>.json`）を書き、`rename` で公開する。公開されたディレクトリには、いつも記録のファイルが入っている（空のディレクトリは公開されない）。記録の項目は、`ownerId`・実行の `execution_id`（`--pipeline` は呼び出しごとの乱数）・入口の種別・タスク名・`cwd`・TAKT のプロセスの PID と起動時刻・子の一覧（下）・状態である。`cwd` と入口とタスク名は、待たされた側に「どのチェックアウトの何が持っているか」を表示するために入れる。`project-execution-lock.ts` の取得・解放の作り（一時ファイルを書いて同じディレクトリで `rename`）を使う。
- 記録の状態は `starting`（キューの取り出しの途中。ロックは取ったが、タスクはストアでまだ pending）→ `running`（タスクを running にしたあと。`--pipeline` などは取ったときから running）→ `finished`（持ち主が返す直前に書く終わりの印）と進み、逆には戻らない。記録を書くのは持ち主だけで、`finished` を書いたあとは持ち主も記録に触れない。返すときは、`finished` を書いてから記録とディレクトリを消す。
- 子の一覧：リモートへ書く子は、起こし方を問わず、親の TAKT が死んでも残りうる（「調べたこと」）。持ち主は、リモートへ書きうる子すべて（git の push・fetch、エージェントの CLI）を次の手順で記録に足す（`caccia-git-processes.ts` が Caccia の clone の git を追っている作りを、すべての入口に広げる）。その前提として、**リモートへ書く git をすべて非同期の spawn に変える**。今のキューと `--pipeline` の push は同期の `execFileSync` で、子が終わるまで PID が分からないので、下の手順 3 ができない（同期のままなら「起こしかけ」が push の間ずっと残り、親が push の途中で死ぬたびに人の手が要る）。非同期の spawn（Node の `spawn` は呼んだ直後に `child.pid` を返す）に変えれば、手順 1 と 3 の間は、記録の書き込みと spawn の呼び出しの間だけになる。
  1. spawn の前に、子の一覧に「起こしかけ」（乱数の印つき）を足して記録を書き換える。
  2. spawn する。
  3. spawn の直後に、その印の項目を、子の PID と起動時刻に書き換える。
  子が終わったら、その項目を消す。プロセスグループ（PGID）では判定しない。ジョブ制御の無いシェルから起こした TAKT は、そのシェルと同じプロセスグループに入るので、TAKT と子がすべて終わってもシェルが生きている限りグループが残り、ロックを取り戻せなくなるからである。
- 取り戻すのは次の2つだけである。
  - (a) TAKT のプロセスが死んでいて（PID と起動時刻が合わない）、記録した子もすべて死んでいて（どの子も PID と起動時刻が合わない）、子の一覧に「起こしかけ」が残っていないとき。状態は問わない。親だけが死んで子の git が push を続けている間は取り戻さない。読む順は次のとおりで、子の一覧は必ず親の死を確かめたあとに読む。(1) 記録のディレクトリの識別子と、記録の `ownerId`・TAKT の PID と起動時刻を読む → (2) TAKT のプロセスが死んでいることを確かめる → (3) そのあとで記録をもう一度読み、`ownerId` が同じであることと、子の一覧（PID と起動時刻、「起こしかけ」）を得る → (4) (3) で得た子がすべて死んでいて、「起こしかけ」が無いことを確かめる → (5) 消す直前に記録をもう一度読み、ディレクトリの識別子と `ownerId` が同じで、子の一覧が (3) と同じであることを確かめ直す → (6) 消す。子の一覧を書くのは持ち主だけなので、親の死を確かめた (2) のあとに読んだ一覧には、もう子も「起こしかけ」も足されない。(2) より前に読んだ一覧で判定すると、読んだあと親が死ぬまでの間に起こした子を見落とすので、使わない。(5) で一覧が (3) と違えば、(3) からやり直す。消すのは、(b) と同じく、確かめた `ownerId` を名前に持つ記録のファイルだけで、ディレクトリは空のときだけ消す（下の「(b) の読む順と消し方」の (4)）。「起こしかけ」が残っているときは、1 と 3 の間で親が死に、記録に PID の無い子が動いているかもしれないので、自動では取り戻さない。このロックは、人が子の無いことを確かめてから、手で返すコマンド（持ち主の記録を表示して確かめを求める `takt lock release <鍵>`）で返す。リモートへ書く git を非同期の spawn に変えたあとは、1 と 3 の間は記録の書き込みと spawn の呼び出しの間だけなので、まれだが、起きたら人の手が要る。安全（二重の push を起こさない）を、自動で取り戻すことより先にした。
  - (b) 記録の状態が `finished` のとき（持ち主が終わりの印を書いたが、消す前に例外や中断で消し残した）。`finished` は持ち主だけが書く終わりの印なので、持ち主はもう書き込まない。
- (b) はタスクストアを読まない。「ストアでタスクがもう running でない」を条件にすると、`takt list` の force-fail（プロセスを止めずに failed にする）のあと、生きている持ち主からロックを奪い、2つの実行が同じブランチに書く（Quint の I08 変異）。取り出しの途中のタスクもストアでは pending なので、同じく奪ってしまう（I06 変異）。force-fail はロックに触れない。force-fail されたタスクのロックは、そのプロセスが終わって `finished` を書くか、死んで (a) に当たるまで残る。止めたいときは、プロセスを止める（今の stop_request か、プロセスへのシグナル）。
- (b) の読む順と消し方：(1) 記録のディレクトリの識別子（dev・inode）を読む → (2) 記録を読み、`ownerId` と状態 `finished` を覚える → (3) 消す直前に、ディレクトリの識別子が同じで、記録の `ownerId` が同じで、状態がまだ `finished` であることを確かめ直す → (4) 確かめた `ownerId` を名前に持つ記録のファイル（`owner-<ownerId>.json`）だけを unlink し、そのあとディレクトリを、空のときだけ `rmdir` で消す。`finished` は持ち主が二度と書かない終わりの状態なので、(2) と (3) の間に同じ記録が書き換わることは無い。(3) と (4) の間に、ほかの取り戻しが先に古いロックを消し、新しい持ち主が取った場合でも、新しい持ち主の記録のファイルは別の名前（`owner-<新しい ownerId>.json`）で、そのディレクトリは記録の入った状態で公開されるので、(4) の unlink は新しい記録に触れず、`rmdir` は空でないので失敗する。確かめたロックだけを消すことは、ファイルの名前と `rmdir` の「空のときだけ」で保たれる。今の `removeOwner` も、記録のファイルを名前で消してから空のディレクトリだけを消す作りで、これに `ownerId` と状態の確かめ直しを足す（Quint の I09 変異は、確かめ直しを外すと取り出しの途中の持ち主のロックを消すことを示す）。
- 時間切れでは取り戻さない（生きている長い実行から奪わない）。
- 持ち主のプロセスが生きたまま、`finished` を書く前に失敗した場合（長く動く `takt watch` の中の例外で、返す処理まで届かなかったなど）は、(a) にも (b) にも当たらず、ロックはそのプロセスが終わるまで残る。この場合も `takt lock release <鍵>` で手で返せる。人は、記録に出る実行（`execution_id`・タスク名・`cwd`）がもう動いていないことを確かめてから返す。
- 取り出しが `starting` のまま終わった（候補を running にしなかった）ときは、その場でロックを返す。返す前にプロセスが死んだときは (a) で取り戻す。
- 取る順は、f7bb769 の clone gate の決まり（実行のロック → clone gate → goal とタスクストアのロック）に、対象のロックを足して「実行のロック → 対象のロック → clone gate → goal とタスクストアのロック」とする。

### 取る場所と、取れないときの振る舞い

| 入口 | 決めたこと | 取るとき | 取れないとき |
| --- | --- | --- | --- |
| キューの取り出し（`46a13f26` では `claimNextTasks`、`f7bb769` では `claimNextTasks`・`claimTask`・`claimTasksForClaimedClones`） | 取る | ストアのロックの前に、pending の候補ごとに待たずに試す。取れた候補だけを、ストアのロックの中で running にする（f7bb769 の `claimTasksUnderCloneGates` が clone gate で行う手順と同じ）。running にしなかった候補のロックはすぐ返す | そのタスクは pending のまま残し、`waiting_reason` に持ち主を書く。取り出しは次のタスクへ進む |
| 取り出しのときブランチが決まっていないキューのタスク（issue のタスクなど） | 取る（ブランチが決まったとき） | ブランチの名前が決まった直後と、既存の PR に push する前（上の「issue のタスクと、ブランチが後で決まるタスク」） | ブランチが決まったときに取れなければ pending へ戻す。既存の PR の鍵が取れなければ push せず `pr_failed` |
| 直接の `--pipeline` | 取る | `resolveExecutionContext` でブランチが決まった直後、git を触る前 | 新しい終了コードで拒否して終わる（ワークフローも push も動かない） |
| 直接の `takt merge <PR>`（`executePrWorkflow` → `startPrMergeTask`） | 取る | `startPrMergeTask` で running のタスクを作る前 | タスクを作らずに拒否して終わる |
| `takt list` の push（`publishExistingPrMergeTask`） | 取る | push の前 | push せずに、持ち主を表示して終わる |
| Web の central worker（`adoptVerified`） | 取る | `adoptVerified` でタスクを引き受ける前（`task.branch` の鍵。ブランチが無ければ上の「後で決まる」と同じ） | 引き受けずに pending のまま残す |
| 単独の `takt caccia <PR>` | 取る | 始まりに試す | 拒否して終わる |
| `takt list` の PR 作成（`createPullRequestForTask` → `publishTaskBranch`） | 取る | `publishTaskBranch` の前（タスクのブランチの鍵） | push せずに、持ち主を表示して終わる |
| MCP の `takt_publish_pr_failed_goal_task`（`publishPrFailedTask` → `publishPrFailedPr` → `publishTaskBranch`） | 取る | `publishTaskBranch` の前（タスクのブランチの鍵） | push せずに、ロックが取れないことをエラーとして MCP に返す（タスクは `pr_failed` のまま） |
| Web の central のタスクの操作（`task-actions.ts` の `publishTaskBranch`） | 取る | `publishTaskBranch` の前（タスクのブランチの鍵） | push せずに、持ち主を画面に返す |
| MCP の `takt_complete_goal`（`completeGoal` → `prepareGoalPullRequest`） | 取る | goal の枝への push の前（goal の枝の鍵） | push せずに、ロックが取れないことをエラーとして MCP に返す（goal は完了にしない） |
| 実行の中の linked Caccia・linked merge | 持ち主の印で同じロックを使う | — | — |
| worker pool の remote claim（`RemoteTaskLifecycle.claim`） | 防げないものに入れる | — | — |

- worker pool の remote claim は、worker が別のマシンで動きうる。ホームディレクトリのロックも、PID と起動時刻の規則も、別のマシンには当てはまらない。このため、この設計では防げないものに入れる。同じマシンの worker でも、取り出しの側（`owner_pid` は null）が実行のプロセスを知らないので、ロックの持ち主を決められない。remote claim で同じ PR を扱う場合は、今の takt-dash の運用（PR ブランチの作業はキュー経由、キューを処理するチェックアウトは1つ）に頼る。
- ロックは実行の終わり（成功・失敗・中断のどれでも）まで持つ。工程ごとに取り直さない。push の衝突は実行のどこでも起こりうるし、工程の合間に別の実行が割り込むと、同じブランチに別々の前提の commit が混ざるためである。
- キューは待ち、ほかの入口は拒否する、と分けるのは、キューのタスクは後で動けば足りるが、ほかの入口は呼び出し元がその場で結果を受けるからである。
- 登録のときの照合は今のまま残す。対象のロックで重なりは防げるので、`takt add` と MCP の enqueue に照合を広げるのは効率の問題で、この issue の外とする。

## 設計 2：一工程の中の反復（Caccia の停滞）

### 指紋

- 指摘の指紋は、`sha256(path + "\n" + 正規化した本文)` とする。正規化は、HTML のコメント（`<!-- … -->`）を落とし、空白の並びを1つの空白に畳み、前後の空白を落とす。
- **これは仮定である**。CodeRabbit が出し直した指摘の本文が commit をまたいで同じであることと、本文に HTML のコメントで内部の印が埋まることは、実物のスレッドで確かめていない（fixture はスタブで同じ本文を返しただけ）。実装の前に、出し直された実物のスレッドを過去の PR から集め、同じ指摘の指紋が一致すること、別の指摘の指紋が一致しないことを確かめる。一致しないときは正規化を足すか、指紋を path と本文の1行目に絞る。
- 行番号は入れない。commit のたびにずれるからである。
- 対応のワークフローの判断の理由（`caccia-decisions.json` の `reason`）は入れない。毎回の生成で文言が変わり、同じ状況でも一致しないからである。「同じ証拠のまま」は、同じ指摘が同じ path に残っていることで代える。
- CodeRabbit が本文の言い回しを変えて出し直したときは、指紋が一致せず、上限で止まる（見えないものに書く）。

### 止める条件

- P は、前の周に渡したすべての指摘である。対応のワークフローが有効と判断した指摘も、無効と判断した指摘も含む。今の TAKT は、push のあと、その周のすべてのスレッドを有効・無効を問わず解決する（`index.ts` 688–705 行）。無効と判断して解決した指摘が出し直された場合も「減っていない」に数える。
- 同じ path に同じ本文の指摘が2件あると、行番号を入れない指紋は一致する。このため、指紋は集合ではなく件数で数える。前の周の指摘の、指紋 f の件数を P(f)、push のあとのレビューの件数を N(f) とする。**P が空でなく、P の指紋のすべてで N(f) ≥ P(f)（前の周の指摘が1件も減っていない）なら止める**。
- P が空のときは判定しない。P が空なら「すべてで N(f) ≥ P(f)」は何も確かめずに真になるからである。今の TAKT では、指摘が0件のレビューで成功として終わるので、指摘の無い周の次の周は無く、P は空にならない。それでも、判定の関数は P が空なら「止めない」を返す。
- どれかの指紋で件数が減った（一部が消えた）ときは止めずに次の周へ進む。進んだ周で、残りの指摘が次も減らなければ止まる。
- Quint のモデルは、1つの指紋が1件までの場合（集合）だけを写している（「(d) 検査の大きさと、見えないもの」）。
- 前の指摘がすべて残り、新しい指摘が足されたときも止める。何も直っていないからである。
- N が空なら成功、どれかの指紋で件数が減っていて周が上限に届いたら今のとおり `limit`、という順は変えない。停滞の判定は上限の判定より先に行う（上限の周でも、停滞なら停滞と分かるようにする）。
- 新しいコミットが無いとき（すべて無効の判断・有効なのにコミットが無い）は今の扱いのままで、停滞の判定はしない。

### 止まったときの結果

- `outcome` は `limit` のままにし、`stopReason: 'stalled'` と、残った指紋に当たるスレッドの数を足す。新しい `outcome` を作らないのは、`outcome == "limit"` で分かれる今のワークフロー（takt-dash の merge のワークフローの 162 行と、TAKT の builtin）が、知らない値で `rule_no_match` の中断にならないようにするためである。
- 止まった周のスレッドは解決しない（今の `limit` と同じ）。人が PR で判断する。
- ログと通知の文言は「同じ指摘が push のあとも残ったため止めた」と分かるものにする。

## Quint のモデル

2つのモデルを `specs/quint/` に足した。手順と数は各 README にあり、`mutants.sh` で (a)・(b) と検査の大きさをまとめて確かめる。CI の `quint` ジョブは `ci-specs.json` に入れた run（修正後の `safety` と、修正前の違反）と筋書きテストを流し、Quint Verify ジョブは `quint-verify.json` に入れた有界のモデル検査を流す。

### (a) わざと壊した版で、不変条件が違反を返す（恒真でない）

どちらのモデルも、修正前（`current`）が不変条件に違反する。さらに、修正後（`fixed`）の1行だけを壊した版（I 変異）が、狙った不変条件に違反する。安全の条件は何も動かさない版でも満たせるので、`safety` は通るのに到達条件が 0 本になる版（W 変異）も確かめた。数と再現の seed は各 README にある。

| モデル | 修正前の違反 | I 変異（狙った不変条件に違反） | W 変異（`safety` は通り、到達条件が 0 本） |
| --- | --- | --- | --- |
| run-target-exclusion | `current`（`concurrency: 1`）が `noOverlapViaPipeline`・`noOverlapAcrossCheckouts`・`noOverlapInOneCheckout` に、`currentConcurrent`（`concurrency: 2`）が `noOverlapInOneCheckout` に違反する。`current` の同じチェックアウトの違反は、親が死んでリモートへ書く git の子が push を続ける間に、親の PID だけで実行のロックが取り戻される経路である。親が生きている run どうし（`noLiveOverlapInOneCheckout`）では違反しない | 10/10（`--pipeline` がロックを見ない・キューがロックを見ない・(a) が生きている持ち主から取り戻す・(b) が running の持ち主から取り戻す・`--pipeline` がロックを取らない・(b) が starting の持ち主から取り戻す・取り出しをやめても返さない・(b) がストアを読み force-fail の持ち主から取り戻す・(b) が消す前に確かめ直さない・(a) が子の残るうちに取り戻す） | 3/3（ロックを PR ごとでなく1つにする→別々の PR が並行しない、死んだ持ち主から取り戻さない→取り直しが起きない、消し残しを取り戻さない→(b) が起きない） |
| caccia-stall | `current` が `noRoundOnRepeatedFindings` に違反する（同じ指摘のまま次の周を始める） | 6/6（停滞の判定を外す・1つでも残れば止める・上限の比較のずれ・指摘が残るのに成功・上限の1周前で止める・上限の周では停滞を判定しない） | 2/2（push しない→停滞に届かない、前の周の指紋を持ち越さない→一部が直った周で進まない） |

設計の判断ごとに、それを外した変異がある。(b) を finished に限る判断は I04・I06、ストアを読まない判断（force-fail）は I08、読む順と確かめ直しは I09、(a) を親だけでなく記録した子まで見る判断は I10、停滞を上限より先に判定する判断は caccia の I06 である。

レビューで指摘されたことのうち、次の2つは最初のモデルでは見えなかった。

- 取り出しの途中のタスクは pending なので、ストアを読む取り戻しはロックを奪える。最初のモデルは、ロックを取ることとタスクを running にすることを1手にしていた。取り出しを `claim`（記録は starting）と `markRunning`（記録は running）の2手に分けた。
- `takt list` の force-fail は、プロセスを止めずにストアのタスクを failed にする。最初の設計の (b)「ストアでタスクがもう running でない」は、生きている持ち主から奪う。run にストアの見え方（`storeFailed`）を持たせ、`forceFail` を足した。(b) を持ち主の書く終わりの印（finished）に限る今の設計では違反しないが、ストアを読む版（I08）は違反する。

caccia の不変条件は判定の関数を呼ばずに書いたが、式はモデル自身の `prev` の上で同じ条件を言い直しているだけである。`prev` の持ち越しの誤りは不変条件では捕まらず、筋書きテストと W02 で捕まえる。最初の版では、停滞を上限より後に判定する変異が `safety` も筋書きテストもすり抜けた。`stallBeforeLimit` と筋書きテスト `stallAtLimitRoundTest` を足して、I06 として捕まえるようにした。

到達条件は飾りではなかった。最初の版では、観測用の変数の更新を `x' = a or b` と書いていた。Quint はこれを `(x' = a) or b` と読むので、`reacquiredAfterCrash` と `partialProgressContinues` が 0 本になり、`mutants.sh` が NG を出した。括弧で直したあと、どちらも届くようになった。

### (b) 各 action が実行で1回は起きる

`fixed` の跡 1,000 本を `--mbt --out-itf` で書き出し、`mbt::actionTaken` を数えた。筋書きテストも、各 action を少なくとも1回通る。

| モデル | action と回数 |
| --- | --- |
| run-target-exclusion（20 手） | `start` 1,032・`claim` 2,305・`markRunning` 745・`abandonClaim` 783・`refusePipeline` 442・`finish` 600・`finishLeaked` 609・`forceFail` 199・`crash` 1,332・`reapOrphans` 1,329・`crashLeaked` 356・`recover` 1,548・`readStale` 902・`commitStale` 370 |
| caccia-stall（12 手） | `review` 1,356・`fixAndPush` 356・`dismissAll` 350・`validButNoCommit` 338 |

到達条件の数（20,000 本中）：run-target-exclusion は `twoTargetsConcurrently` 4,170・`twoTargetsInOneCheckout` 226・`reacquiredAfterCrash` 8,586・`pipelineRefused` 8,067・`queueWaitsForTarget` 11,706・`staleLockRecovered` 6,629・`claimAbandonedReleased` 8,489・`claimInProgressBlocksOthers` 11,012・`leakedThenCrashedRecovered` 6,033・`forceFailedHolderKept` 3,484・`orphansBlockRecovery` 16,832・`staleReadOutdated` 2,342。caccia-stall は `stalledStop` 2,482・`limitStop` 83・`successStop` 2,164・`failedStop` 7,002・`partialProgressContinues` 1,915・`limitWithChangingFindings` 83・`stalledAtLimitRound` 63。

### (c) 状態・action と本番のコードの対応

`current` は TAKT `46a13f26` の今のコードに、`fixed` は**まだ無い**修正の案に対応する。

**run-target-exclusion**

| モデル | 本番（`current`） | 修正の案（`fixed`、未実装） |
| --- | --- | --- |
| `runs`（入口・チェックアウト・対象・状態・`storeFailed`） | タスクストアの `TaskRecord`（`status`・`pr_number`・`branch`）と、`--pipeline` のプロセス | 同じ |
| `projectAllows` | `project-execution-lock.ts` の実行のロック（チェックアウトごと）と、`claimNextTasks` の `count`（`concurrency`） | 同じ |
| `start(s)`（`Queue`、修正前だけ） | `TaskLifecycleService.claimNextTasks`（照合なし） | — |
| `start(s)`（`Pipeline`） | `pipeline/execute.ts` の `runPipeline`（ロックなし） | ブランチが決まった直後に対象のロックを取り、記録を running にする。`takt merge`（`startPrMergeTask` の前）・`takt list` の push（push の前）・central worker（`adoptVerified` の前）も同じ形（取れなければ拒否）として畳む |
| `claim(s)` | なし | ストアのロックの前に、pending の候補の対象のロックを待たずに試す（記録は starting、タスクは pending のまま） |
| `markRunning(s)` | なし | ストアのロックの中でタスクを running にし、記録を running に書き換える |
| `abandonClaim(s)` | なし | running にしなかった候補のロックをすぐ返す |
| `refusePipeline(s)` | なし | 対象のロックが取れない入口の終了 |
| `finish(s)` | タスクの終わりの遷移（`completeTask`・`failTask` など）か `--pipeline` の終わり | 終わりのフックのあとで、記録を finished に書いてからロックを消す |
| `finishLeaked(s)` | なし | finished を書いたあと、消す前の例外や中断で消し残す（キューも `--pipeline` も） |
| `forceFail(s)` | `takt list` の force-fail（`taskForceFailActions.ts` → `forceFailRunningTask`。プロセスは止めない） | 同じ。ロックには触れない |
| `crash(s)` | 実行の親のプロセスの異常終了（取り出しの途中でも起きる） | 同じ |
| `reapOrphans(s)` | 親を失ったリモートへ書く子（同期の `execFileSync` の git push も、`runGitCommandAbortable` の detached の git も）が終わる | 同じ。子の PID と起動時刻を記録に残し、それで終わりを確かめる（「起こしかけ」が残るときは人が確かめる） |
| `crashLeaked(s)` | なし | 消し残したあとのプロセスの死 |
| `recover(t)` | `recoverOwner`（実行のロック。親の PID と起動時刻だけ） | (a) 親と記録した子がすべて死に、「起こしかけ」の残っていないロックの取り戻し（残っていれば人が確かめて手で返す） |
| `readStale(t)`・`commitStale(t)` | なし | (b) 記録を読み、ディレクトリの識別子・`ownerId`・状態 finished を消す直前に確かめ直してから消す |
| `targetLock`・`lockState`・`staleSeen` | なし | ホームディレクトリの `.local/state/takt/target-locks/<鍵>/`、持ち主の記録の状態（starting・running・finished）、(b) が読んだ持ち主 |
| `TARGETS` の1つ | PR 番号と head ブランチ | 正規化した push 先のリポジトリとブランチの組 |
| （入れていない） | ブランチが後で決まるキューのタスク（`clone.ts`・`postExecution.ts`）、worker pool の remote claim（`RemoteTaskLifecycle.claim`） | ブランチが決まったときと既存の PR に push する前に取る／防げないものに入れる |

**caccia-stall**

| モデル | 本番（`current`） | 修正の案（`fixed`、未実装） |
| --- | --- | --- |
| `review(n)` | `waitForCodeRabbitReview` と `fetchCodeRabbitReviewThreads`（`index.ts` 714–745 行）、最初のレビュー（620–654 行） | 同じ所に指紋の件数の比較を足す |
| `afterReview` | 指摘0件で `success`、上限の周で `limit`（741 行） | その間に停滞の判定（`stalled`）を、上限の判定より先に入れる |
| `fixAndPush` | `executeWorkflow` → `commitAndPush` → 有効・無効を問わずその周のすべてのスレッドの解決（660–712 行、解決は 688–705 行） | 同じ。その周のすべての指摘の指紋を次の周へ持ち越す |
| `dismissAll` | すべて無効の判断でコミットせずにスレッドを解決し、同じ head の取得で0件になる経路 | 同じ |
| `validButNoCommit` | 有効な指摘があるのにコミットが無い例外（680–686 行） | 同じ |
| `threads`／`prev` | `threads`（`CacciaReviewThread[]`）／なし | 指紋ごとの件数／前の周のすべての指摘の指紋ごとの件数（モデルは件数が 1 までの集合） |
| `Stalled` | なし | `outcome: limit` と `stopReason: stalled` |
| `MAX_ROUNDS` | `caccia.max_iterations` | 同じ |

### (d) 検査の大きさと、見えないもの

| モデル | 乱数の跡（`quint run`） | 跡で見た状態・遷移の数 | 有界のモデル検査（`quint verify`、Apalache 0.62.4） |
| --- | --- | --- | --- |
| run-target-exclusion | 20 手・20,000 本 | 1,000 本で 11,521 状態・11,416 遷移、5,000 本で 49,150 状態・51,405 遷移（本数とともに伸び続けるので下限） | 初めの 512 通り（入口 2 × チェックアウト 2 × PR 2 = 8 通りの run が 3 つ）すべてから 4 手まで違反なし（手元で 92 秒）。5 手は 300 秒で終わらない。CI は PR で 3 手、週1回で 4 手 |
| caccia-stall | 12 手・20,000 本 | 1,000 本で 176・230、5,000 本で 270・365、20,000 本で 326・447、50,000 本で 350・472 | 7 手で違反なし（手元で 5 秒）。どの経路も 7 手以内に終わるので、到達しうるすべての状態を調べた。CI は PR・週1回とも 7 手 |

状態の数は、跡の各状態から `mbt::` の欄と ITF の meta を除いた変数の値で比べた（`specs/quint/count_itf_states.py`）。run-target-exclusion は、乱数の跡でも有界のモデル検査でも、到達しうる状態をすべて調べてはいない。4 手より長い経路で初めて起きる場面（force-fail のあとの取り戻し、(b) の読みと消すの間の持ち主の入れ替わり、子が残る間の取り戻し）は、乱数の跡と筋書きテストでだけ見ている。

- 修正の案はまだ実装が無いので、モデルと実装を照合する MBT（`quint-mbt`）は無い。実装の段で、fixture の期待を逆にした回帰テスト（別のチェックアウトの2つ目は待つ・拒む、停滞で 1 周で止まる）を TAKT に足す。
- モデルに入れていないもの：
  - 入口はキューと `--pipeline` の2つだけである。`takt merge`・`takt list` の push・central worker は `--pipeline` と同じ形（取れなければ拒否）に畳んだ。ブランチが後で決まるタスク（ブランチが決まったときと、既存の PR に push する前の2つの鍵を順に取る）と、worker pool の remote claim（別のマシン）は入れていない。
  - 別のマシン・別の利用者・人の手の push・GitHub 側のボット（ロックの外）。
  - ストアの外からの終わりの書き込みは force-fail だけを入れた。goal の中止（stop_request）でプロセスが止まる経路は、`crash` か `finish` に畳んでいる。
  - (b) の読む順は、読む手（`readStale`）と、確かめ直して消す手（`commitStale`）の2手で写した。本番の比べる順（ディレクトリの識別子 → 記録 → 消す直前の確かめ直し）と、`rename` の失敗と再試行は入れていない。後者は今の実行のロックの作りを使い、そのテスト（`project-execution-lock.test.ts`・`it-project-execution-lock.test.ts`）に任せる。
  - `finish` は、記録に finished を書くことと消すことを1手にしている。その間で死んだ場合は、`finishLeaked` と `crashLeaked` の組で写す。
  - 子のプロセスは「残っているか、すべて終わったか」の2つに畳んだ。「起こしかけ」のまま親が死んだ場合は、モデルでは `Orphaned` から人が確かめて `reapOrphans` する経路と同じに畳んでいる（自動では取り戻さない）。記録した子がさらに spawn し、子より長く生きる孫（git が起こす ssh など）は (a) の確かめの外である。孫は子が待つので、子が生きている間は子の確かめで守られるが、子が先に死んで孫だけが残る場合は守れない。
  - キューのタスクが待つ間の公平さ（いつか動くこと）。持ち主の run が終わるか死ねば空くので、モデルでは「空いたら取れる」（筋書きテスト `secondCheckoutWaitsTest`・`crashRecoveryTest`）までを見る。
  - Caccia のモデルは、指紋を集合で持つ（1つの指紋は1件まで）。同じ指紋の指摘が複数あり、その件数だけが減る場合（設計の件数の比較が要る場合）は写していない。
  - モデルの1つの run は1回の実行で、異常終了も実行ごとに起きる。本番の異常終了はプロセスごとで、`takt watch` の1つのプロセスが持つ複数の実行のロックが同時に残る。取り戻しはロックごとに行うので結果は変わらないが、同時に残ることはモデルに無い。
  - CodeRabbit が言い回しを変えて同じ指摘を出し直すこと（指紋が一致しない）。このときは今のとおり上限で止まる。指紋の正規化が実物で効くかは、「指紋」の節の仮定のとおり、まだ確かめていない。
  - Caccia のレビューの待ちのタイムアウトとレート制限（[TAKT #71](https://github.com/j5ik2o/takt/issues/71) と今の `skipped`）。

## フォークに求めること

[j5ik2o/takt#139](https://github.com/j5ik2o/takt/issues/139) には、この節を載せる。

1. 対象のロック（上の「設計 1」）。受け入れ：fixture の `runOverlap` 2・5・6 の期待が逆になる（別のチェックアウトの2つ目は取れない、同じプロセスの `concurrency: 2` でも同じ PR の2件目は取り出さない、`--pipeline` はロックを取る）。`claimNextTasks`・`claimTask`・`claimTasksForClaimedClones`・`takt merge`・`takt list` の push と PR 作成・MCP の `takt_publish_pr_failed_goal_task` と `takt_complete_goal`・central worker と central のタスクの操作・ブランチが後で決まるタスクのどの入口でも同じになる。リモートへ書く git は、すべて非同期の spawn で起こし、spawn の前に「起こしかけ」、直後に PID と起動時刻を記録に書く。持ち主と記録した子がすべて死んだロックと、`finished` のまま消し残したロックを取り戻せる。`takt list` の force-fail のあと、生きている持ち主のロックは取り戻せない。親が死んで子の git が残る間も取り戻せない。別の PR は並行して動く。
2. Caccia の停滞の判定（上の「設計 2」）。受け入れ：fixture の `cacciaStall` 1 が 1 周で `outcome: limit`・`stopReason: stalled` になる。一部の指摘が消えた周は次の周へ進む。優先度は 1 より低い。
3. 2 つとも、上流（nrslib/takt）へ出すかは別に決める。

## フォークに入ったあと takt-dash で変えること

緩める前に、次の条件をすべて満たす。

- このリポジトリで動く TAKT のプロセスを、すべてフォークの版で起こし直している。`takt watch`・worker pool の worker・takt-dash の backend から起こす TAKT（MCP・manager）・Web の central worker のどれか1つでも古い版のまま動いていると、そのプロセスは対象のロックを取らないので、新しい版の実行と重なる。`make takt-check` は、シェルの `PATH` と配った版が決まったコミットを含むかを見るだけで、動いているプロセスの版は見ない。このため、次の手順で確かめる。
  1. 配った版が対象のロックの入ったコミットを含むことを確かめる：`git -C <フォークのクローン> merge-base --is-ancestor <対象のロックのコミット> "$(cat ~/local/takt-custom/DEPLOYED_FROM_COMMIT)"`。
  2. 配った時刻を記録する（`~/local/takt-custom/DEPLOYED_FROM_COMMIT` の更新時刻）。
  3. 動いている TAKT のプロセスを止める：`takt watch`・worker pool の worker・central worker を止め、takt-dash の backend を止める（backend が起こした MCP・manager の TAKT も止まる）。
  4. 止まったことを確かめる：`pgrep -f takt-custom` が PID を1つも返さない（PID だけを出し、コマンドの行は出さない）。
  5. 起こし直したあと、`pgrep -f takt-custom` の各 PID について `ps -o lstart= -p <PID>` の起動時刻が 2 の時刻より後であることを確かめる。
- 古い版の TAKT へ戻す手順（フォーク〔`~/local/takt-custom`〕の `docs/shared-takt-switch.md` の「戻し方」と、`.takt/README.md` の「古い TAKT へ戻すとき」）に、緩めた設定を元に戻す段を足している。

条件を満たしたら、次を変える。

- `.takt/config.yaml`：`concurrency` を 2 へ上げる（Quint の `fixed` は 2 で確かめた）。1–5 行のコメントの「TAKT 側で照合が入るまで 1 にする」を、対象のロックで防ぐことに書き換える。
- `.takt/config.yaml` の 28–36 行の Caccia のコメント：「TAKT は前の周と同じ指摘かを判定しない」を、停滞の判定（`stopReason: stalled`）が入ったことに書き換える。Caccia を有効にするときは、`caccia.max_iterations` を既定の 3 に戻してよい。
- `README.md` の「TAKT でこのリポジトリを扱うときの運用」：`--pipeline` を打たない決まり（228–229 行）と、キューを処理するチェックアウトを1つにする決まり（230 行）を、次の2つの決まりに置き換える。
  - 「PR ブランチを操作する TAKT は、このマシンのこの利用者のものに限る」。対象のロックは同じマシン・同じ利用者のホームディレクトリにしか無いので、別のマシンや別の利用者のキュー・`--pipeline` が同じ PR を操作すると、ロックを共有せず重なるからである。
  - 「worker pool の remote claim では、PR ブランチを扱うタスクを動かさない」。remote claim の worker は、同じマシン・同じ利用者でも対象のロックを取らない（取り出しの側が実行のプロセスを知らず、持ち主を決められない。上の「取る場所と、取れないときの振る舞い」）ので、通常のキューがロックを持っていても同じ PR を並行して操作できるからである。この禁止は、通常のキューと `--pipeline` の緩和とは別に残す。`concurrency` を 1 にしている理由の決まり（233–234 行）を、2 にした理由に書き換える。merge のタスクを `takt_merge_goal_pr` で登録する決まり（231–232 行）は、登録の照合のために残す。
- `merge-review-fix-simple-thread-gate.yaml` の `caccia_limit` の文言に、止まった理由（`stopReason`）を足す。
- この設計書の fixture は、フォークの版で流すと期待が逆になる。そのときは fixture を新しい振る舞いの確認へ書き換える。

## この PR で変えないもの

- `.takt/` の設定とワークフロー、README の運用の決まり。
- LAN・VPN からの利用にかかわる設定。
