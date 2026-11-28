# 切断中の判断待ちの操作（issue #307、#308）

切断中は判断待ちの回答の操作を止め、再接続すると戻すこと（#307）と、作業の依頼の2択も確認ダイアログで確定したときだけ送ること（#308）を、Quint の仕様で確かめた記録です。

仕様とコードは機械的にはつながっていません。コードの挙動は `frontend/web/test/components/decision-actions.test.ts`（全組み合わせの性質のテストを含む）、`frontend/web/test/components/issue-308-operation-confirm.test.ts`（任意の操作の列の性質のテストを含む）、`e2e/tests/issue-307-disconnected-decisions.spec.ts`、`e2e/tests/issue-308-operation-confirm.spec.ts` が確かめます。

仕様の `confirm` は、送ることと `busy` にすることを、`confirmEnabled`（ダイアログが開いていて、送信中でない）を見て1手で行います。この1手のうち、`busy` の分はコードでは `DecisionActions` の `run` の頭の ref の守り（描き直しを待たずに送信中を見て立てる）に、`dialog` の分は `ConfirmDialog` の `released` の守り（やめた後の確定を送らない）に当たります（[j5ik2o/takt-dash#415](https://github.com/j5ik2o/takt-dash/issues/415)、`docs/design/issue-415.md`）。

## ファイル

| ファイル | 内容 |
| --- | --- |
| `offlineActions.qnt` | 判断待ち 1 件の操作と、SSE の切断・再接続の状態機械、不変条件 |
| `offlineActions_test.qnt` | issue の筋書きを修正前と修正後でたどるテスト |
| `mutants.sh` | 変異と、各 action が起きた回数を流し直す道具（下の「4 つの確かめ」）。CI には載せず、仕様を直したときに手元で流す |

| モジュール | `GUARD` | `FOCUS_GUARD` | `CONFIRM_REPORT` | 表すもの |
| --- | --- | --- | --- | --- |
| `current` | false | false | false | #307 の修正前。ボタンは送信中だけ無効になる |
| `withoutReportConfirm` | true | true | false | main 54b10a6。#307 の修正は入り、作業の依頼の2択は押すとすぐに送る（#308 の修正前） |
| `fixed` | true | true | true | 修正後。切断中はトリガーと確定ボタンも無効にし、操作の入口でも止める。「やめる」と Escape は送信中だけ取り消せない。フォーカスの復帰は、フォーカスが body にあるときだけ行う。作業の依頼の2択も確認を開き、確定したときだけ送る |
| `fixedWithoutFocusGuard` | true | false | true | 修正後で、フォーカスの復帰を無条件に行うと仮定したもの |

## モデルの範囲

- 判断待ち 1 件を表します。種類（`kind`）は、マージの承認（`merge`）か作業の依頼の2択（`report`）で、初めに決まります。承認・却下はマージと同じ形です。`report` は、押した方の2択のボタンを1つのトリガーとして表します。`CONFIRM_REPORT = false` では、`report` のトリガーは確認を開かずにすぐ送ります（`pressReport`）。選択肢と自由記述はダイアログが無いだけで、無効にする条件は同じです（コードは全組み合わせの性質のテストで確かめます）。
- フォーカスは、トリガー、ダイアログの見出し・確定・やめる・リンク、項目の外の要素（`elsewhere`）、body の 7 つです。リンク（プルリクエストを開く）はマージの確認にだけあり、作業の依頼の確認には無いので、ダイアログの中の移動（`focusInDialogTo`）でリンクへ移れるのはマージのときだけです。ダイアログの中にあったフォーカスは、閉じると body へ落ちます。ダイアログの外で無効になったトリガーのフォーカスは、コードが外して body にそろえます（落とすブラウザも残すブラウザも同じになる）。
- 項目の外へのフォーカス移動（`focusElsewhere`）は、ダイアログが閉じているときだけ起きます。開いている間はダイアログが閉じ込めます。
- 送信中に切れた書き込みは、結果が返るまで待ちます（`settle`）。送った分を取り消す話は含めていません（#308 は、送る前に確定を挟む形で扱います）。
- 再接続の遅延（1 秒から倍々、上限 30 秒）は含めていません。`reconnect` はいつでも起きうる遷移です。
- 時間は含めていません。開いてから 500ms の間の確定を受け付けないこと（#308 の設計の「開いた直後の確定」）は、`issue-308-operation-confirm.test.ts` と `issue-308-operation-confirm.spec.ts` が確かめます。

## 条件

- `noSendWhileDisconnected`：切断中の画面からは書き込みを送らない。issue の受け入れ条件です。
- `focusNotOnDisabled`：無効なボタンにフォーカスが残らない。無いリンク（作業の依頼の確認）にもフォーカスは無い。
- `focusInsideOpenDialog`：ダイアログが開いている間、フォーカスはダイアログの中（見出し・確定・やめる・リンク）にある。
- `restoreWaitsOnlyWhileLocked`：閉じたダイアログのフォーカスの復帰を待つのは、トリガーが押せない間だけ。
- `noFocusOverwrite`：復帰は、利用者が項目の外に置いたフォーカスを上書きしない（履歴の変数 `stolen` で見る）。
- `sendOnlyOnConfirm`：書き込みは確定を押したときだけ出る（送った数と、履歴の変数 `confirms` が等しい）。確定を押さずに送る道（`pressReport`）を捕まえます。#308 の受け入れ条件です。`confirm` は1手で確定の数と送った数を1つずつ増やすので、確定を何回押しても成り立ちます。1 回の開きでの二重の送信は、この条件では捕まりません（#450）。
- `oneSendPerOpen`：1 回開いた確認ダイアログからは、書き込みを高々 1 回しか送らない。送った書き込みに、確定したダイアログが何回目に開いたものか（履歴の変数 `opens` の値）を持たせ、確定から送った書き込みのどの 2 つも別の開きから出ていることを見ます。開かずに送った書き込み（`pressReport`、番号 0）は数えません（それは `sendOnlyOnConfirm` が捕まえる）。#308 の受け入れ条件と、#415 の「確定 1 回につき送信は 1 回」を、確定を何回押しても破れる形にしたものです（[j5ik2o/takt-dash#450](https://github.com/j5ik2o/takt-dash/issues/450)）。`sent.length() <= opens` の形にしないのは、やめて開き直した 2 回目の開きで 2 回送っても通ってしまうからです（`cancelThenReopenSendsOnceTest`）。
- `safety`：上の 7 つ。

到達条件（`--witnesses` で数えます）

- `witnessSentFromTwoOpens`：開き直して 2 回目を送った（`oneSendPerOpen` が 2 つの送信を比べる状態）。

## 検査

```sh
quint test offlineActions_test.qnt --main offlineActions_test
quint run offlineActions.qnt --main fixed --invariant safety --max-steps 30 --max-samples 20000
quint run offlineActions.qnt --main fixed --invariant safety --max-steps 30 --max-samples 20000 --witnesses witnessSentFromTwoOpens
quint run offlineActions.qnt --main current --invariant noSendWhileDisconnected --max-steps 30 --max-samples 20000
quint run offlineActions.qnt --main fixedWithoutFocusGuard --invariant noFocusOverwrite --max-steps 30 --max-samples 20000
quint run offlineActions.qnt --main withoutReportConfirm --invariant sendOnlyOnConfirm --max-steps 30 --max-samples 20000
quint verify offlineActions.qnt --main fixed --invariant safety --max-steps 12
```

結果（quint 0.32.0）：

- テスト 19 件成功（修正前に切断中の送信が起きる筋書き、切断中に閉じて再接続でトリガーへ戻る筋書き、よそのフォーカスを奪わない筋書き、無条件の復帰なら奪う筋書き、送信中は取り消せない筋書き、#308 の前は作業の依頼が確定なしで送られる筋書き、#308 の後は作業の依頼も確認を開き、やめれば送らず、確定は 1 回だけ送る筋書き、マージの確認のリンクのフォーカスは切断で動かず、作業の依頼の確認にはリンクが無い筋書き、結果が返った後に開き直せばもう一度送れ、やめて開き直した開きでは 1 回だけ送る筋書き、など）。
- `fixed` は `safety` を破らない（`run` 30 手 2 万件、`verify` 12 手。どちらも #450 で `oneSendPerOpen` を足した後に流し直した）。到達条件 `witnessSentFromTwoOpens` は、2 万件のうち約 34% の跡で起きる。
- `current` は `noSendWhileDisconnected` を破る（切断 → 開く → 確定）。
- `fixedWithoutFocusGuard` は `noFocusOverwrite` を破る（開く → 切断 → やめる → よそへ → 再接続）。
- `withoutReportConfirm` は `sendOnlyOnConfirm` を破る（作業の依頼で始まる → 2択を押す）。#308 の前の main（54b10a6）のコードに当たり、#308 の red です。

- `current`・`withoutReportConfirm`・`fixedWithoutFocusGuard` は、`oneSendPerOpen` を破らない（30 手 2 万件）。どれも確定に送信中のガードがあるので、1 回の開きで 2 回は送れない。

`quint verify` の出力先 `_apalache-out/` は `.gitignore` に入れています。

## 4 つの確かめ（元帥の決まり）

Quint が通ったことだけを合格にしません。(a)〜(d) の詳しい表は `docs/design/issue-450.md` にあります。

- (a) 不変条件が恒真でない：`mutants.sh` が、行を 1 つ置き換えた変異を `fixed` で流し、7 つの不変条件のどれにも、それを破る変異が少なくとも 1 つあることを確かめます。issue の M02（確定の有効の条件から送信中を外す）と M03（確定が送信中を立てない）は、開く → 確定 → 確定 で `oneSendPerOpen` を破ります（送った数 2、確定の数 2、開いた数 1。`sendOnlyOnConfirm` は成り立ったまま）。対照として、M02 と M03 は #450 の前の 6 つの条件のどれも破りません。結果が返ってもダイアログを閉じない変異（#451 の M21）も `oneSendPerOpen` を破ります。結果の返り（`settle`）の送信中のガードを外した変異（#451 の M22）はどの条件も破りません。送信中でない `settle` は、閉じていれば何も変えず、開いていれば同じ状態の `cancel` と同じ遷移になる（等価な変異）ので、不変条件では捕まえられません。捕まえるなら、送信中でない `settle` が起きないことを `.fail()` の筋書きで書きます（#451 で扱う）。
- (b) 各 action に届く：`mutants.sh` が `--mbt` で跡を書き出し、各 action が起きた回数を数えます。`fixed` では `pressReport` を除く 9 つが、1,000 本・30 手でどれも 1,000 回以上起きます（いちばん少ないのは `settle` 1,064 回、`confirm` 1,180 回）。`pressReport` は `CONFIRM_REPORT = true` の `fixed` では起きないので、`withoutReportConfirm` で 1,673 回起きることを見ます。
- (c) 状態・action と本番のコードの対応：設計の対応表。
- (d) 検査の大きさと、それで見られないもの：設計の一覧。特に、送信の途中で例外が `submitDecisionAction` の外へ抜けた道（#422）では、コードはダイアログを閉じずに送信中の守りを解き、同じ開きからもう一度確定して送れます（同じ冪等の鍵）。通信のエラーと失敗の応答は失敗の結果になって閉じるので、モデルの `settle` に当たります。モデルの `settle` はいつも閉じるので、例外の道は範囲の外で、そこでの「書き込みは 1 回」は `oneSendPerOpen` ではなく冪等の鍵が受け持ちます。
  - 注記（[j5ik2o/takt-dash#447](https://github.com/j5ik2o/takt-dash/issues/447)）：#447 で、例外も失敗の結果（「操作の結果を確かめられませんでした。…」）に変え、ダイアログを閉じることに決めました（`docs/design/issue-447.md`）。直した後は、例外の道もモデルの `settle` に当たり、範囲の外ではなくなります。`settle` と同じ遷移になるので、例外の道の action は足しません。直すまでのコードの例外の道は、M21（結果が返ってもダイアログを閉じない）と同じ形で、`oneSendPerOpen` を破ります。

```sh
specs/quint/decision-offline-actions/mutants.sh   # リポジトリの根から。約 30 秒
```

既定は `--max-steps=30 --max-samples=20000 --seed=0x450`、跡の数は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

## 仕様を直すとき

判断待ちの確認ダイアログの開閉、確定と送信中の守り、切断中の無効、フォーカスの復帰のどれかを変えるときは、先にこの仕様を直して `quint test`・`quint run`・`mutants.sh` を流し、そのあとでコードを変えます。
