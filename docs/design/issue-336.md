# issue #336 の設計：TAKT の run 間の重なりと、Caccia の中の停滞を止める

対象の issue：[j5ik2o/takt-dash#336](https://github.com/j5ik2o/takt-dash/issues/336)（TAKT 側は [j5ik2o/takt#139](https://github.com/j5ik2o/takt/issues/139)）

## 結論

- **run 間の排他**：TAKT のフォークに「対象のロック」を足す。鍵は PR の head ブランチ（head のリポジトリと組にする）で、置き場所はチェックアウトの外の、利用者のアカウントのホームディレクトリの下にする（環境変数には依存しない）。持ち主は1回のタスクの実行か1回の `--pipeline` で、キューの取り出しと `--pipeline` の始まりに取り、その実行の終わりまで持つ。取れないとき、キューのタスクは pending のまま待ち、`--pipeline` は拒否して終わる。持ち主のプロセスが死んだロック（PID と起動時刻で確かめる）と、記録が running の持ち主のタスクがもう running でないロック（返し忘れ）を取り戻す。キューの取り出しの途中（記録が starting）の持ち主からは、後者の条件では取り戻さない。
- **一工程の中の反復**：Caccia に停滞の判定を足す。push のあとのレビューで、前の周に対応した指摘が指紋ごとの件数で1件も減っていなければ、その周で止める。一部でも減っていれば次の周へ進む。止まったときの `outcome` は `limit` のままにし、理由（`stopReason: stalled`）を足す。
- **takt-dash は今は何も変えない**。`.takt/config.yaml` の `concurrency: 1` と `caccia.max_iterations: 1`、README の運用の決まり（PR ブランチの作業はキュー経由、キューを処理するチェックアウトは1つ）を、フォークに上の2つが入るまで続ける。入ったあとに緩めるものは「フォークに入ったあと takt-dash で変えること」に書く。実装は共有の TAKT の再開後に行う。

状態遷移は Quint で2つのモデルにした（`specs/quint/run-target-exclusion/`・`specs/quint/caccia-stall/`）。どちらも修正前（`current`）と修正後（`fixed`）を持ち、修正前が不変条件に違反し、修正後が違反しないことを確かめた。Quint が通ったことだけを合格にしないため、「Quint のモデル」の節に、壊した版・action の到達・本番との対応・検査の大きさと見えないものを書く。

## 調べたこと（2026-12-06）

[j5ik2o/takt#139](https://github.com/j5ik2o/takt/issues/139) に紐づく PR と、`139`・`336` を名前に含むブランチは無い。フォークの側で同じ変更は進んでいない。

読んだのは TAKT のローカル実行ソース `46a13f26`（2026-11-20）である。行番号は `46a13f26` のもの。いま `~/local/takt-custom` に配っている `f7bb769` は `46a13f26` の子孫で、次のことを確かめた。

- 実行のロックの置き場所（`join(cwd, '.takt')`）と、`--pipeline` がロックもタスクストアも通らないこと、Caccia が前の周と照らし合わせないことは変わらない（ソースと fixture の両方）。
- 取り出しの関数が増えた。`claimNextTasks` に加えて、worker pool の `claimTask`（`builtinProjectRuntime.ts`）と、保存した PR merge の clone を持つタスク向けの `claimTasksForClaimedClones`（`claimTasks.ts`）がある。`claimNextTasks` と `claimTask` は同じ `claimPendingTasksForClaim` を通り、どの取り出しの関数も対象の照合（`findActiveTaskTargetConflict`）を呼ばない。fixture が流したのは `claimNextTasks` だけである。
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
- 結果として、同じ PR を2つの run が同時に操作できる経路は3つある：(1) キューの run と `--pipeline`、(2) 別のチェックアウトのキュー（Orca のワークツリーごとに `.takt/` が別なので、ワークツリーからキューを動かせば起こりうる）、(3) 同じチェックアウトのキューで `concurrency` が 2 以上のとき。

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

- 鍵は、PR の head のリポジトリと head ブランチの組である。PR 番号と head ブランチは、どちらで指しても同じ鍵に畳む（`pr_review` のタスクは `branch` に head ブランチを持ち、`--pipeline --pr` も `prBranch` を解決してから動く）。フォークからの PR は head のリポジトリが違うので、`merge_head_repository_url` と同じく head のリポジトリを鍵に入れる。リポジトリの URL は、スキーム・認証情報・末尾の `.git` を落として正規化する。
- issue のタスクは新しいブランチを作るので、同じ issue の run が2つあっても同じブランチには書かない。issue は鍵に入れず、登録のときの照合（今の `activeTaskTarget`）に任せる。
- ブランチだけのタスク（PR が無い）は、そのブランチを鍵にする。

### 置き場所：チェックアウトの外の、利用者ごとの状態ディレクトリ

- 利用者のホームディレクトリの `.local/state/takt/target-locks/<鍵の sha256>/` に置く。ホームディレクトリは、環境変数（`HOME`・`XDG_STATE_HOME`・`TAKT_CONFIG_DIR`）ではなく、利用者のアカウントの記録（Node の `os.userInfo().homedir`）から決める。環境変数の違う2つの TAKT（設定のディレクトリを分けたもの、ワーカーの固定の環境で動くもの）が、別々のロックの場所を選ばないためである。
- これで、Orca のワークツリー、別のクローン、別の `TAKT_CONFIG_DIR` のあいだで、同じ利用者・同じマシンなら重なりを防げる。
- 防げないもの：別のマシン・別の利用者の run、人の手の push、GitHub 側のボット（CodeRabbit の自動修正など）。GitHub の側に貸し出しの印（PR のラベルなど）を置く案は、消し忘れたときに PR が止まり続けるので、今回は採らない。

### 持ち主：1回のタスクの実行か、1回の `--pipeline`

- 持ち主はプロセスではない。キューのタスクなら、取り出してから終わりの遷移（完了・失敗・中断・PR の失敗）までの1回の実行、`--pipeline` なら1回の呼び出しである。`takt watch` のように1つのプロセスが長く動き、`concurrency: 2` で同じ PR のタスク2件を取り出そうとしても、2件目は別の持ち主なので取れない（今の重なりの経路 (3) を防ぐ）。
- 取ったときに持ち主の印（乱数の `token`）を作り、実行の中へ渡す。linked Caccia・linked merge・Caccia の対応のワークフローは、その印を受け取って同じロックを使う。印を持たない呼び出しは、同じプロセスの中でも取れない。f7bb769 の clone gate の `CloneGateLease`（鍵と `token` の組を渡し、同じ鍵と同じ `token` だけが入り直せる）と同じ作りにする。
- 返すのは、そのタスクの終わりの遷移と `--pipeline` の終わりである。プロセスの `exit` でも返す（今の実行のロックと同じ）。

### 仕組み：実行のロックと clone gate の作りを使う

- ディレクトリを一時名で作って持ち主の記録（`token`・PID・起動時刻・`cwd`・入口の種別・タスク名・タスクストアの場所）を書き、`rename` で公開する。`project-execution-lock.ts` の取得・取り戻し・解放を使い、置き場所と記録の項目を変える。`cwd` と入口とタスク名を入れるのは、待たされた側が「どのチェックアウトの何が持っているか」を表示するためである。
- 持ち主の記録は状態を持つ。取り出しの途中（ロックを取ったが、タスクはまだ pending）は `starting`、タスクを running にしたあとで `running` に書き換える（今の実行のロックの `starting`・`running`・`stopping` と同じ）。
- 取り戻すのは次のどちらかのときである。(a) 持ち主のプロセスが死んでいる（PID と起動時刻が合わない）。状態は問わない。(b) 記録の状態が `running` の持ち主がキューのタスクで、記録したタスクストアでそのタスクがもう running でない（プロセスは生きているのに、返し忘れたまま終わった）。`starting` の持ち主は (b) で取り戻さない。取り出しの途中のタスクは pending なので、(b) を当てると取り出しの途中のロックを奪い、2つの実行が同じ PR で動いてしまうからである。時間切れでも取り戻さない（生きている長い実行から奪わない）。`--pipeline` の持ち主は (b) の外である。タスクストアを持たず、1回の呼び出しが1つのプロセスなので、終われば `exit` で返し、返す前に死ねば (a) で取り戻す。返し忘れたキューの持ち主のプロセスがそのあと死んだときも、記録は running のままだが (a) で取り戻せる。
- 取り出しが `starting` のまま終わった（候補を running にしなかった）ときは、その場でロックを返す。返す前にプロセスが死んだときは (a) で取り戻せる。
- 取る順は、f7bb769 の clone gate の決まり（実行のロック → clone gate → goal とタスクストアのロック）に、対象のロックを足して「実行のロック → 対象のロック → clone gate → goal とタスクストアのロック」とする。

### 取る場所と、取れないときの振る舞い

| 入口 | 取るとき | 取れないとき |
| --- | --- | --- |
| キューの取り出し（`46a13f26` では `claimNextTasks`、`f7bb769` では `claimNextTasks`・`claimTask`・`claimTasksForClaimedClones`） | ストアのロックの前に、pending の候補ごとに待たずに試す。取れた候補だけを、ストアのロックの中で running にする（f7bb769 の `claimTasksUnderCloneGates` が clone gate で行う手順と同じ）。running にしなかった候補のロックはすぐ返す | そのタスクは pending のまま残し、`waiting_reason` に持ち主を書く。取り出しは次のタスクへ進む |
| 直接の `--pipeline` | `resolveExecutionContext` でブランチが決まった直後、git を触る前 | 新しい終了コードで拒否して終わる（ワークフローも push も動かない） |
| 単独の `takt caccia <PR>` | 始まりに試す | 拒否して終わる |
| 実行の中の linked Caccia・linked merge | 持ち主の印を受け取り、同じロックを使う | — |

- ロックは実行の終わり（成功・失敗・中断のどれでも）まで持つ。工程ごとに取り直さない。push の衝突は実行のどこでも起こりうるし、工程の合間に別の実行が割り込むと、同じブランチに別々の前提の commit が混ざるためである。
- キューは待ち、`--pipeline` は拒否する、と分けるのは、キューのタスクは後で動けば足りるが、`--pipeline` は呼び出し元がその場で結果を受けるからである。
- 登録のときの照合は今のまま残す。対象のロックで重なりは防げるので、`takt add` と MCP の enqueue に照合を広げるのは効率の問題で、この issue の外とする。

## 設計 2：一工程の中の反復（Caccia の停滞）

### 指紋

- 指摘の指紋は、`sha256(path + "\n" + 正規化した本文)` とする。正規化は、HTML のコメント（`<!-- … -->`）を落とし、空白の並びを1つの空白に畳み、前後の空白を落とす。
- **これは仮定である**。CodeRabbit が出し直した指摘の本文が commit をまたいで同じであることと、本文に HTML のコメントで内部の印が埋まることは、実物のスレッドで確かめていない（fixture はスタブで同じ本文を返しただけ）。実装の前に、出し直された実物のスレッドを過去の PR から集め、同じ指摘の指紋が一致すること、別の指摘の指紋が一致しないことを確かめる。一致しないときは正規化を足すか、指紋を path と本文の1行目に絞る。
- 行番号は入れない。commit のたびにずれるからである。
- 対応のワークフローの判断の理由（`caccia-decisions.json` の `reason`）は入れない。毎回の生成で文言が変わり、同じ状況でも一致しないからである。「同じ証拠のまま」は、同じ指摘が同じ path に残っていることで代える。
- CodeRabbit が本文の言い回しを変えて出し直したときは、指紋が一致せず、上限で止まる（見えないものに書く）。

### 止める条件

- 同じ path に同じ本文の指摘が2件あると、行番号を入れない指紋は一致する。このため、指紋は集合ではなく件数で数える。前の周に対応した指摘の、指紋 f の件数を P(f)、push のあとのレビューの件数を N(f) とする。**P の指紋のすべてで N(f) ≥ P(f)（前の周の指摘が1件も減っていない）なら止める**。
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

2つのモデルを `specs/quint/` に足した。手順と数は各 README にあり、`mutants.sh` で次の (a)〜(c) をまとめて確かめる。CI（`quint` ジョブ）は `ci-specs.json` に入れた run（修正後の `safety` と、修正前の違反）と筋書きテストを流す。

### (a) わざと壊した版で、不変条件が違反を返す（恒真でない）

どちらのモデルも、修正前（`current`）が不変条件に違反する。さらに、修正後（`fixed`）の1行だけを壊した版（I 変異）が、狙った不変条件に違反する。安全の条件は何も動かさない版でも満たせるので、`safety` は通るのに到達条件が 0 本になる版（W 変異）も確かめた。数と再現の seed は各 README にある。

| モデル | 修正前の違反 | I 変異（狙った不変条件に違反） | W 変異（`safety` は通り、到達条件が 0 本） |
| --- | --- | --- | --- |
| run-target-exclusion | `current`（`concurrency: 1`）が `noOverlapViaPipeline`・`noOverlapAcrossCheckouts` に、`currentConcurrent`（`concurrency: 2`）が `noOverlapInOneCheckout` に違反する。`current` は `noOverlapInOneCheckout` には違反しない（今の `concurrency: 1` が効いている） | 8/8（`--pipeline` がロックを見ない・キューがロックを見ない・(a) が生きている持ち主から取り戻す・(b) が動いている持ち主から取り戻す・ロックを取らない・(b) が取り出しの途中の持ち主から取り戻す・取り出しをやめてもロックを返さない・`--pipeline` も返し忘れる） | 3/3（ロックを PR ごとでなく1つにする→別々の PR が並行しない、死んだ持ち主から取り戻さない→取り直しが起きない、返し忘れを取り戻さない→(b) が起きない） |
| caccia-stall | `current` が `noRoundOnRepeatedFindings` に違反する（同じ指摘のまま次の周を始める） | 5/5（停滞の判定を外す・1つでも残れば止める・上限の比較のずれ・指摘が残るのに成功・上限の1周前で止める） | 2/2（push しない→停滞に届かない、前の周の指紋を持ち越さない→一部が直った周で進まない） |

PR のレビューで指摘された競合（キューの取り出しの途中のタスクは pending なので、返し忘れの取り戻し (b) を当てるとロックを奪える）は、最初のモデルでは見えなかった。最初のモデルは、ロックを取ることとタスクを running にすることを1手にしていたからである。取り出しを `claim`（記録は starting）と `markRunning`（記録は running）の2手に分け、キューのタスクの返し忘れ（`finishLeaked`）、返し忘れたあとのプロセスの死（`crashLeaked`）、(b) の取り戻し（`recoverStale`、キューの持ち主だけ）を足した。(b) を running の記録に限る条件を外した変異（I06）は `noTargetOverlap` に違反する。

到達条件は飾りではなかった。最初の版では、観測用の変数の更新を `x' = a or b` と書いていた。Quint はこれを `(x' = a) or b` と読むので、`reacquiredAfterCrash` と `partialProgressContinues` が 0 本になり、`mutants.sh` が NG を出した。括弧で直したあと、どちらも届くようになった。

### (b) 各 action が実行で1回は起きる

`fixed` の跡 1,000 本を `--mbt --out-itf` で書き出し、`mbt::actionTaken` を数えた。

| モデル | action と回数 |
| --- | --- |
| run-target-exclusion（20 手） | `start` 1,079・`claim` 2,261・`markRunning` 739・`abandonClaim` 754・`refusePipeline` 411・`finish` 786・`finishLeaked` 251・`crash` 1,545・`crashLeaked` 62・`recover` 1,606・`recoverStale` 189 |
| caccia-stall（12 手） | `review` 1,356・`fixAndPush` 356・`dismissAll` 350・`validButNoCommit` 338 |

到達条件の数（20,000 本中）：run-target-exclusion は `twoTargetsConcurrently` 4,329・`twoTargetsInOneCheckout` 207・`reacquiredAfterCrash` 9,681・`pipelineRefused` 7,158・`queueWaitsForTarget` 11,657・`staleLockRecovered` 3,457・`claimAbandonedReleased` 8,470・`claimInProgressBlocksOthers` 10,953・`leakedThenCrashedRecovered` 1,389。caccia-stall は `stalledStop` 2,482・`limitStop` 83・`successStop` 2,164・`failedStop` 7,002・`partialProgressContinues` 1,915・`limitWithChangingFindings` 83。

CI（`quint` ジョブ）には、修正後の `safety` と、修正前の違反（`expect: violation`、seed `0x336`）を `ci-specs.json` に入れた。I 変異・W 変異・action の到達は `mutants.sh` で手元から流す（他のモデルと同じ）。

### (c) 状態・action と本番のコードの対応

`current` は TAKT `46a13f26` の今のコードに、`fixed` は**まだ無い**修正の案に対応する。

**run-target-exclusion**

| モデル | 本番（`current`） | 修正の案（`fixed`、未実装） |
| --- | --- | --- |
| `runs`（入口・チェックアウト・対象・状態） | タスクストアの `TaskRecord`（`status`・`pr_number`・`branch`）と、`--pipeline` のプロセス | 同じ |
| `projectAllows` | `project-execution-lock.ts` の実行のロック（チェックアウトごと）と、`claimNextTasks` の `count`（`concurrency`） | 同じ |
| `start(s)`（`Queue`、修正前だけ） | `TaskLifecycleService.claimNextTasks`（照合なし） | — |
| `start(s)`（`Pipeline`） | `pipeline/execute.ts` の `runPipeline`（ロックなし） | ブランチが決まった直後に対象のロックを取り、記録を running にする |
| `claim(s)` | なし | ストアのロックの前に、pending の候補の対象のロックを待たずに試す（記録は starting、タスクは pending のまま） |
| `markRunning(s)` | なし | ストアのロックの中でタスクを running にし、記録を running に書き換える |
| `abandonClaim(s)` | なし | running にしなかった候補のロックをすぐ返す |
| `refusePipeline(s)` | なし | 対象のロックが取れない `--pipeline` の終了 |
| `finish(s)` | タスクの終わりの遷移（`completeTask`・`failTask` など）か `--pipeline` の終わり | 同じ所で、その実行の対象のロックを返す |
| `finishLeaked(s)` | なし | キューのタスクの終わりの遷移でロックを返し忘れる（実装の誤りか、返す前の例外）。`--pipeline` は1つのプロセスなので返し忘れず、終われば返すか、返す前に死ぬ |
| `crashLeaked(s)` | なし | 返し忘れたロックを持つプロセスが、そのあと死ぬ（(a) で取り戻す） |
| `crash(s)` | 実行のプロセスの異常終了（ロックの記録が残る。取り出しの途中でも起きる） | 同じ |
| `recover(t)` | `recoverOwner`（実行のロック） | (a) 持ち主のプロセスが死んだロックの取り戻し（PID と起動時刻、記録の状態は問わない） |
| `recoverStale(t)` | なし | (b) 持ち主がキューのタスクで、記録が running なのに、そのタスクがストアでもう running でないロックの取り戻し |
| `targetLock`・`lockState` | なし | ホームディレクトリの `.local/state/takt/target-locks/<鍵>/` と、持ち主の記録の状態（starting・running） |
| `TARGETS` の1つ | PR 番号と head ブランチ | 正規化した head のリポジトリと head ブランチの組 |

**caccia-stall**

| モデル | 本番（`current`） | 修正の案（`fixed`、未実装） |
| --- | --- | --- |
| `review(n)` | `waitForCodeRabbitReview` と `fetchCodeRabbitReviewThreads`（`index.ts` 714–745 行）、最初のレビュー（620–654 行） | 同じ所に指紋の集合の比較を足す |
| `afterReview` | 指摘0件で `success`、上限の周で `limit`（741 行） | その間に停滞の判定（`stalled`）を入れる |
| `fixAndPush` | `executeWorkflow` → `commitAndPush` → スレッドの解決（660–712 行） | 同じ。対応した指紋の集合を次の周へ持ち越す |
| `dismissAll` | すべて無効の判断でコミットせずにスレッドを解決し、同じ head の取得で0件になる経路 | 同じ |
| `validButNoCommit` | 有効な指摘があるのにコミットが無い例外（680–686 行） | 同じ |
| `threads`／`prev` | `threads`（`CacciaReviewThread[]`）／なし | 指紋ごとの件数／前の周の指紋ごとの件数（モデルは件数が 1 までの集合） |
| `Stalled` | なし | `outcome: limit` と `stopReason: stalled` |
| `MAX_ROUNDS` | `caccia.max_iterations` | 同じ |

### (d) 検査の大きさと、見えないもの

- `quint run` は乱数で選んだ跡を調べるだけで、すべての状態を調べてはいない（`quint verify` は流していない）。run-target-exclusion は run 3 つ・チェックアウト 2 つ・PR 2 つ・20 手、caccia-stall は指紋 3 つ・上限 3 周・12 手で、それぞれ 20,000 本の跡を調べた。
- 修正の案はまだ実装が無いので、モデルと実装を照合する MBT（`quint-mbt`）は無い。実装の段で、fixture の期待を逆にした回帰テスト（別のチェックアウトの2つ目は待つ・拒む、停滞で 1 周で止まる）を TAKT に足す。
- モデルに入れていないもの：
  - 別のマシン・別の利用者・人の手の push・GitHub 側のボット（ロックの外）。
  - ロックの取得と公開の細かい競合（`rename` の失敗と再試行）。今の実行のロックの作りを使い、そのテスト（`project-execution-lock.test.ts`・`it-project-execution-lock.test.ts`）に任せる。
  - キューのタスクが待つ間の公平さ（いつか動くこと）。持ち主の run が終わるか死ねば空くので、モデルでは「空いたら取れる」（筋書きテスト `secondCheckoutWaitsTest`・`crashRecoveryTest`）までを見る。
  - Caccia のモデルは、指紋を集合で持つ（1つの指紋は1件まで）。同じ指紋の指摘が複数あり、その件数だけが減る場合（設計の件数の比較が要る場合）は写していない。
  - (b) の「タスクがもう running でない」は、モデルでは持ち主の run の状態で見ている。本番では持ち主の記録にあるタスクストアを読む。ストアが読めない・消えた場合は入れていない。
  - モデルの1つの run は1回の実行で、異常終了も実行ごとに起きる。本番の異常終了はプロセスごとで、`takt watch` の1つのプロセスが持つ複数の実行のロックが同時に残る。取り戻しはロックごとに行うので結果は変わらないが、同時に残ることはモデルに無い。
  - CodeRabbit が言い回しを変えて同じ指摘を出し直すこと（指紋が一致しない）。このときは今のとおり上限で止まる。指紋の正規化が実物で効くかは、「指紋」の節の仮定のとおり、まだ確かめていない。
  - Caccia のレビューの待ちのタイムアウトとレート制限（[TAKT #71](https://github.com/j5ik2o/takt/issues/71) と今の `skipped`）。

## フォークに求めること

[j5ik2o/takt#139](https://github.com/j5ik2o/takt/issues/139) には、この節を載せる。

1. 対象のロック（上の「設計 1」）。受け入れ：fixture の `runOverlap` 2・5・6 の期待が逆になる（別のチェックアウトの2つ目は取れない、同じプロセスの `concurrency: 2` でも同じ PR の2件目は取り出さない、`--pipeline` はロックを取る）。持ち主のプロセスが死んだロックと、返し忘れたロック（持ち主のタスクがもう running でない）を取り戻せる。別の PR は並行して動く。`claimNextTasks`・`claimTask`・`claimTasksForClaimedClones` のどの取り出しでも同じになる。
2. Caccia の停滞の判定（上の「設計 2」）。受け入れ：fixture の `cacciaStall` 1 が 1 周で `outcome: limit`・`stopReason: stalled` になる。一部の指摘が消えた周は次の周へ進む。優先度は 1 より低い。
3. 2 つとも、上流（nrslib/takt）へ出すかは別に決める。

## フォークに入ったあと takt-dash で変えること

- `.takt/config.yaml`：`concurrency` を 2 へ上げる（Quint の `fixed` は 2 で確かめた）。コメントの「TAKT 側で照合が入るまで 1 にする」を消す。
- `README.md` の「TAKT でこのリポジトリを扱うときの運用」：`--pipeline` を打たない決まりと、キューを処理するチェックアウトを1つにする決まりを消す。merge のタスクを `takt_merge_goal_pr` で登録する決まりは、登録の照合のために残す。
- Caccia を有効にするときは、`caccia.max_iterations` を既定の 3 に戻してよい。`merge-review-fix-simple-thread-gate.yaml` の `caccia_limit` の文言に、止まった理由（`stopReason`）を足す。
- この設計書の fixture は、フォークの版で流すと期待が逆になる。そのときは fixture を新しい振る舞いの確認へ書き換える。

## この PR で変えないもの

- `.takt/` の設定とワークフロー、README の運用の決まり。
- LAN・VPN からの利用にかかわる設定。
