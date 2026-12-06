# issue #355 の設計：TAKT の出口の中断の判定を、文言の一致から中断の種類に置き換える

対象の issue：[j5ik2o/takt-dash#355](https://github.com/j5ik2o/takt-dash/issues/355)

## 結論

**この issue は、TAKT のフォークが中断の種類を出口へ渡すまで閉じない。takt-dash の側では、いまは何も変えない。**

`.takt/scripts/notify_orca.py` の `ABORT_REASON`（文言の一致）は残す。issue に書いたとおり、フォークが種類を渡すまでは今の判定を使う。

## 調べたこと（2026-12-06）

対象は [j5ik2o/takt](https://github.com/j5ik2o/takt) の既定のブランチ `integration/takt-mcp` の 832e573 である。

- 出口の環境変数は `src/features/tasks/execute/taskFinishHook.ts` の `buildHookEnv` が作る。渡すのは `TAKT_FINISH_TASK_NAME`・`STATUS`・`PROJECT_DIR`・`INTERRUPTED`・`COMPLETED_AT`・`RUN_SLUG`・`RUN_DIR`・`BRANCH`・`WORKTREE_PATH`・`PR_URL`・`GOAL_ID`・`FAILURE_REASON` で、中断の種類（`abortKind` や `TAKT_FINISH_ABORT_KIND`）は無い。
- 種類は tasks.yaml にも保存されていない。`buildHookEnv` は保存したタスクの状態から値を作るが、`TaskFailureSchema`（`src/infra/task/taskRecordSchemas.ts`）の項目は `step`・`error`・`last_message`・`retryable` だけである。完了の記録の `workflowResult`（`completed`・`aborted`・`exceeded`・`error`）は粗すぎて、ゴールの中止と一時停止を区別できない。このため、フォークは種類を出口へ渡すだけでなく、先に保存する必要がある。
- `ABORT_REASON` が照らし合わせる3つの文言のうち、ワークフローの種類（`WorkflowAbortKind`）に当たるのは `Workflow aborted by step transition`（`step_transition`）だけである。`Goal <ID> was aborted` はゴールの中止で待ちのタスクを失敗にするとき（`taskLifecycleService.ts`）と、実行中のゴールの見張り（`goalAbortMonitor.ts`）が作る。`Goal <ID> was paused` は一時停止の見張りが作る。どちらも `WorkflowAbortKind` の外にある。
- 開いている PR（#383 だけ）、出口とその中断にかかわるブランチ4本（`j5ik2o/fix-129-manager-abort-finish-hook`、`j5ik2o/takt-331-finish-hook-version`、`j5ik2o/takt-fix-171-finish-hook-notice`、`j5ik2o/takt-fix-324-dynsel-abort`）、`abortKind`・`TAKT_FINISH`・`task_finish_hook` で探した開いている issue のどれにも、種類を出口へ渡す変更や要望は無い。

## 判断：準備だけを入れる案は採らない

変数を受ける準備と文言の一致への後戻りを今入れる案（a）は採らず、フォーク待ちで閉じない案（b）を採る。理由は3つある。

1. 受ける変数の名前も値の並びもまだ決まっていない。今読む処理を書いても推測で、フォークが別の名前や値で出せば書き直しになる。
2. `WorkflowAbortKind` をそのまま出すだけでは、ゴールの中止と一時停止が入らない。三つのうち二つで文言の一致が残るので、issue の完了の条件（中断を環境変数の種類で判定する）を満たせない。
3. issue に「それまでは今の判定のままにする」と書いてある。

## フォークに求める出口の約束

次の issue をフォークに立てるときは、この節をそのまま使う。

- 変数：`TAKT_FINISH_ABORT_KIND`。失敗の終わり方（`TAKT_FINISH_STATUS=failed`）で、中断の種類が分かるときだけ渡す。
- 値：判定の結果（中断か失敗か）ではなく、生の種類を渡す。フォークの `workflowTerminalStatus.ts` は `step_transition` を `failed` に分ける。一方 takt-dash は、ワークフローが ABORT へ進んだことを「中断」として Orca へ知らせる。種類を中断と失敗のどちらに読むかは、受ける側が決める。
- 値の並び：`WorkflowAbortKind` の11種（`interrupt`・`iteration_limit`・`loop_detected`・`blocked`・`step_error`・`rate_limited`・`user_input_required`・`user_input_cancelled`・`step_transition`・`runtime_error`・`rule_no_match`）に、ゴールの側の `goal_aborted` と `goal_paused` を足す。
- 保存：種類を tasks.yaml のタスクの失敗の記録（`failure`）に保存し、出口はそこから読む。今の `TAKT_FINISH_FAILURE_REASON` と同じ経路である。
- 版の戻し：`TaskFailureSchema` は知らないキーを拒むので、種類を保存した tasks.yaml は、それより古い TAKT（今の PATH の 0.77.0 など）では読めない。出口の設定（`task_finish_hook`）を外すだけでは戻らない。フォークは、古い版へ戻す前に tasks.yaml の `failure` から種類を外す変換（コマンドか手順）を用意し、`docs/shared-takt-switch.md` の「戻し方」に入れる。takt-dash は、そのとき `.takt/README.md` の「古い TAKT へ戻すとき」に、この変換の段を足す。

## フォークが渡すようになったら、takt-dash で変えること

- `notify_orca.py`：`ABORT_REASON` を消す。`finish_label` は、`TAKT_FINISH_INTERRUPTED=true` か `TAKT_FINISH_ABORT_KIND` が中断の種類（`step_transition`・`goal_aborted`・`goal_paused`・`interrupt`・`user_input_cancelled`）のときに「中断」とする。どれを中断とみなすかは、その時点で今の振る舞い（ABORT・ゴールの中止・一時停止・停止が中断）に合わせて決め直す。
- 本文の「結果」の行に種類を足す（例：「中断の種類: step_transition」）。
- `notify_orca_test.py`：中断の場合分けを、文言ではなく `TAKT_FINISH_ABORT_KIND` で作る。種類による判定と停止の記録による判定を分けて確かめるため、どのケースでも `TAKT_FINISH_INTERRUPTED` を明示する。`INTERRUPTED=false` では、同じ文言でも種類が無ければ「失敗」になることと、種類が中断に当たらないもの（`step_error` など）が「失敗」になることを確かめる。`INTERRUPTED=true` では、種類が無くても、中断に当たらない種類でも「中断」になることを確かめる。
- 冒頭の説明文の「終わり方」の表を、文言から種類に書き換える。

状態遷移にはかかわらず、出口の1回の呼び出しの入出力で決まるので、Quint のモデルは作らない。
