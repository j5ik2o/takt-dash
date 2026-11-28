# 切断中の判断待ちの操作（issue #307、#308）

切断中は判断待ちの回答の操作を止め、再接続すると戻すこと（#307）と、作業の依頼の2択も確認ダイアログで確定したときだけ送ること（#308）を、Quint の仕様で確かめた記録です。

仕様とコードは機械的にはつながっていません。コードの挙動は `frontend/web/test/components/decision-actions.test.ts`（全組み合わせの性質のテストを含む）、`frontend/web/test/components/issue-308-operation-confirm.test.ts`（任意の操作の列の性質のテストを含む）、`e2e/tests/issue-307-disconnected-decisions.spec.ts`、`e2e/tests/issue-308-operation-confirm.spec.ts` が確かめます。

仕様の `confirm` は、送ることと `busy` にすることを、`confirmEnabled`（ダイアログが開いていて、送信中でない）を見て1手で行います。この1手のうち、`busy` の分はコードでは `DecisionActions` の `run` の頭の ref の守り（描き直しを待たずに送信中を見て立てる）に、`dialog` の分は `ConfirmDialog` の `released` の守り（やめた後の確定を送らない）に当たります（[j5ik2o/takt-dash#415](https://github.com/j5ik2o/takt-dash/issues/415)、`docs/design/issue-415.md`）。

## ファイル

| ファイル | 内容 |
| --- | --- |
| `offlineActions.qnt` | 判断待ち 1 件の操作と、SSE の切断・再接続の状態機械、不変条件 |
| `offlineActions_test.qnt` | issue の筋書きを修正前と修正後でたどるテスト |
| `mutants.sh` | 変異と、各 action と到達条件が起きた回数を流し直す道具（下の「4 つの確かめ」）。CI には載せず、仕様を直したときに手元で流す |

| モジュール | `GUARD` | `FOCUS_GUARD` | `CONFIRM_REPORT` | 表すもの |
| --- | --- | --- | --- | --- |
| `current` | false | false | false | #307 の修正前。ボタンは送信中だけ無効になる |
| `withoutReportConfirm` | true | true | false | main 54b10a6。#307 の修正は入り、作業の依頼の2択は押すとすぐに送る（#308 の修正前） |
| `fixed` | true | true | true | 修正後。切断中はトリガーと確定ボタンも無効にし、操作の入口でも止める。「やめる」と Escape は送信中だけ取り消せない。フォーカスの復帰は、フォーカスが body にあるときだけ行う。作業の依頼の2択も確認を開き、確定したときだけ送る |
| `fixedWithoutFocusGuard` | true | false | true | 修正後で、フォーカスの復帰を無条件に行うと仮定したもの |

## モデルの範囲

- 判断待ち 1 件を表します。種類（`kind`、型 `Kind`）は、マージの承認（`Merge`）、ゴール登録の承認・却下（`Registration`）、作業の依頼の2択（`Report`）で、初めに決まります。`Merge` と `Registration` はいつも確認を開きます。確認の中のリンク（プルリクエストを開く、`hasLink`）はマージの確認にだけあり、ゴール登録の確認（`buildConfirmDialogs` の `details` はプロジェクトと登録案の行で、`href` が無い。`registrationDetails`、`frontend/web/src/components/confirm-dialog.tsx:298`）と作業の依頼の確認（プロジェクト名だけ）には無いので、リンクの点ではゴール登録は `Report` と同じ形です（[j5ik2o/takt-dash#451](https://github.com/j5ik2o/takt-dash/issues/451) の 1。前は「承認・却下はマージと同じ形」と書いていたが、リンクの点で誤りだった）。`Registration` と `Report` は、押した方のボタンを1つのトリガーとして表します。`CONFIRM_REPORT = false` では、`Report` のトリガーは確認を開かずにすぐ送ります（`pressReport`）。選択肢と自由記述はダイアログが無いだけで、無効にする条件は同じです（コードは全組み合わせの性質のテストで確かめます）。
- フォーカス（型 `Focus`）は、トリガー、ダイアログの見出し・確定・やめる・リンク、項目の外の要素（`Elsewhere`）、body の 7 つです。ダイアログの中の移動（`focusInDialogTo`）でリンクへ移れるのはマージのときだけです。ダイアログの中にあったフォーカスは、閉じると body へ落ちます。ダイアログの外で無効になったトリガーのフォーカスは、コードが外して body にそろえます（落とすブラウザも残すブラウザも同じになる）。
- 項目の外へのフォーカス移動（`focusElsewhere`）は、ダイアログが閉じているときだけ起きます。開いている間はダイアログが閉じ込めます。
- 送信中に切れた書き込みは、結果が返るまで待ちます（`settle`）。送った分を取り消す話は含めていません（#308 は、送る前に確定を挟む形で扱います）。
- 実装にだけある道（#451 の 3）は、次のように扱います。
  - 開いた後に対象が変わった確定（stale、`resolveDecisionIntent` の `staleTarget`、`frontend/web/src/state/decision-actions.ts:121`）は、送らず、送信中にもせず、ダイアログを閉じて失敗の文を結果に出します（`decideDecisionTransition` の `stale`、`frontend/web/src/components/decision-actions-view.tsx:116-121`）。フォーカスは閉じたときの復帰の効果でトリガーへ戻ります。押せる条件は確定のボタンと同じ `confirmEnabled`（開いていて、接続中で、送信中でない）で、これは `cancelEnabled` を含むので、遷移は同じ状態の `cancel` と同じです（`restoreAfterClose(connected, busy)` で `busy` は偽）。届く状態が変わらないので、action を足していません。結果の一覧の文はモデルに無い変数です。
  - `action` が `undefined` の確定（`buildMergeAction` などが送れる形を作れないとき、`frontend/web/src/state/decision-action-builders.ts`）は、`run` の頭で何もせずに戻ります（`frontend/web/src/components/decision-actions.tsx:46-48`）。状態は1つも変わらない（足踏み）ので、どの不変条件も変えません。`step` には足踏みの遷移が無いので、検査で確かめたのではなく、この議論で範囲の外とします。
  - 送信の途中の例外（#422）は、#447 の直しの後は `run` が失敗の結果に変えて、`settle` と同じ遷移になります（`docs/design/issue-447.md`）。action は足しません。直すまでのコードの例外の道は、M21（結果が返ってもダイアログを閉じない）と同じ形で、`oneSendPerOpen` を破ります。
- 再接続の遅延（1 秒から倍々、上限 30 秒）は含めていません。`reconnect` はいつでも起きうる遷移です。
- 時間は含めていません。開いてから 500ms の間の確定を受け付けないこと（#308 の設計の「開いた直後の確定」）は、`issue-308-operation-confirm.test.ts` と `issue-308-operation-confirm.spec.ts` が確かめます。

## 条件

- `noSendWhileDisconnected`：切断中の画面からは書き込みを送らない。issue の受け入れ条件です。
- `noOpenWhileDisconnected`：切断中の画面からは確認ダイアログを開かない（#307、#451）。開いたときに切断中だったことを履歴の変数 `openedWhileDisconnected` に残し、それが偽であることを見ます。トリガーの無効（`triggerEnabled`）と、操作の入口の守り（`open` の条件、コードの `acceptsDecisionIntent`）のどちらが欠けても破れます。`not(connected) implies not(triggerEnabled)` の形にしないのは、`locked` の定義から導けるだけで、`open` の条件を弱めた版を捕まえないからです。
- `focusNotOnDisabled`：無効なボタンにフォーカスが残らない。無いリンク（ゴール登録と作業の依頼の確認）にもフォーカスは無い。
- `focusInsideOpenDialog`：ダイアログが開いている間、フォーカスはダイアログの中（見出し・確定・やめる・リンク）にある。
- `restoreWaitsOnlyWhileLocked`：閉じたダイアログのフォーカスの復帰を待つのは、トリガーが押せない間だけ。押せるようになった手で待ちが解けることも、この条件が受け持ちます（再接続で復帰を見ない版は破れる）。
- `noFocusOverwrite`：復帰は、利用者が項目の外に置いたフォーカスを上書きしない（履歴の変数 `stolen` で見る）。
- `sendOnlyOnConfirm`：書き込みは確定を押したときだけ出る（送った数と、履歴の変数 `confirms` が等しい）。確定を押さずに送る道（`pressReport`）を捕まえます。#308 の受け入れ条件です。`confirm` は1手で確定の数と送った数を1つずつ増やすので、確定を何回押しても成り立ちます。1 回の開きでの二重の送信は、この条件では捕まりません（#450）。
- `oneSendPerOpen`：1 回開いた確認ダイアログからは、書き込みを高々 1 回しか送らない。送った書き込みに、確定したダイアログが何回目に開いたものか（履歴の変数 `opens` の値）を持たせ、確定から送った書き込みのどの 2 つも別の開きから出ていることを見ます。開かずに送った書き込み（`pressReport`、番号 0）は数えません（それは `sendOnlyOnConfirm` が捕まえる）。#308 の受け入れ条件と、#415 の「確定 1 回につき送信は 1 回」を、確定を何回押しても破れる形にしたものです（[j5ik2o/takt-dash#450](https://github.com/j5ik2o/takt-dash/issues/450)）。`sent.length() <= opens` の形にしないのは、やめて開き直した 2 回目の開きで 2 回送っても通ってしまうからです（`cancelThenReopenSendsOnceTest`）。
- `safety`：上の 8 つ。

不変条件にしないで筋書きテストが受け持つもの（理由は `docs/design/issue-451.md` の (d)）

- 送信中でないときに結果は返らない（`settleNeedsBusyWhenClosedTest`、`settleNeedsBusyWhenOpenTest`）。`settle` の送信中のガードを外した版（M22）は、閉じていれば何も変えず、開いていれば同じ状態の `cancel` と同じ遷移になる等価な変異で、届く状態が変わらないので、状態の不変条件では捕まえられません。
- 待ちが解けた手で、フォーカスがトリガーへ戻ること（`confirmLockedAfterOpenTest`、`settleWhileDisconnectedTest`）。戻さない版の状態（閉じていて、押せて、待っておらず、フォーカスが body）は、初めの状態と同じで、状態の述語では分けられません。1 手の前後を比べる性質なので、筋書きが見ます。
- ゴール登録の確認にリンクが無いこと（`registrationDialogHasNoLinkTest`）。`hasLink` は、移れる先と `focusNotOnDisabled` の両方で使うので、変えても両方が一緒に変わります。

到達条件（`--witnesses` で数えます。不変条件の前提が跡の中で起きることを見ます）

- `witnessSentFromTwoOpens`：開き直して 2 回目を送った（`oneSendPerOpen` が 2 つの送信を比べる状態）。
- `witnessDialogOpenWhileDisconnected`：確認を開いたまま切れた（`confirmEnabled` が切断で偽になる）。
- `witnessBusyWhileDisconnected`：送信中に切れた。
- `witnessRestoreWaiting`：閉じた後、トリガーが押せるまで復帰を待っている（`restoreWaitsOnlyWhileLocked` の前提）。
- `witnessElsewhereWhileWaiting`：復帰を待つ間に、利用者が項目の外へフォーカスを移した（`noFocusOverwrite` が守る場面）。
- `witnessLinkFocusedWhileDisconnected`：マージの確認のリンクにフォーカスがあるまま切れた。
- `witnessRegistrationSent`：ゴール登録の確認から送った。

## 検査

```sh
quint test offlineActions_test.qnt --main offlineActions_test
quint run offlineActions.qnt --main fixed --invariant safety --max-steps 30 --max-samples 20000
quint run offlineActions.qnt --main fixed --invariant safety --max-steps 30 --max-samples 20000 --witnesses witnessSentFromTwoOpens witnessDialogOpenWhileDisconnected witnessBusyWhileDisconnected witnessRestoreWaiting witnessElsewhereWhileWaiting witnessLinkFocusedWhileDisconnected witnessRegistrationSent
quint run offlineActions.qnt --main current --invariant noSendWhileDisconnected --max-steps 30 --max-samples 20000 --seed 0x451
quint run offlineActions.qnt --main current --invariant noOpenWhileDisconnected --max-steps 30 --max-samples 20000 --seed 0x451
quint run offlineActions.qnt --main fixedWithoutFocusGuard --invariant noFocusOverwrite --max-steps 30 --max-samples 20000 --seed 0x451
quint run offlineActions.qnt --main withoutReportConfirm --invariant sendOnlyOnConfirm --max-steps 30 --max-samples 20000 --seed 0x451
quint verify offlineActions.qnt --main fixed --invariant safety --max-steps 12
```

結果（quint 0.32.0、#451 の後に流し直した）：

- テスト 23 件成功（修正前に切断中に開いて送る筋書き、切断中に閉じて再接続でトリガーへ戻る筋書き、よそのフォーカスを奪わない筋書き、無条件の復帰なら奪う筋書き、送信中は取り消せない筋書き、#308 の前は作業の依頼が確定なしで送られ、ゴール登録とマージは確認を開く筋書き、#308 の後は作業の依頼も確認を開き、やめれば送らず、確定は 1 回だけ送る筋書き、マージの確認のリンクのフォーカスは切断で動かず、ゴール登録と作業の依頼の確認にはリンクが無い筋書き、結果が返った後に開き直せばもう一度送れ、やめて開き直した開きでは 1 回だけ送る筋書き、送信中でないときに結果は返らない筋書き 2 件、など）。
- `fixed` は `safety` を破らない（`run` 30 手 2 万件、`verify` 12 手 約 7 秒）。到達条件はどれも起きる（2 万件のうち、少ないのは `witnessLinkFocusedWhileDisconnected` 約 13%、`witnessRegistrationSent` 約 26%）。
- `current` は `noSendWhileDisconnected` を破る（切断 → 開く → 確定）。`noOpenWhileDisconnected` も破る（切断 → 開く）。
- `fixedWithoutFocusGuard` は `noFocusOverwrite` を破る（開く → 切断 → やめる → よそへ → 再接続）。
- `withoutReportConfirm` は `sendOnlyOnConfirm` を破る（作業の依頼で始まる → 2択を押す）。#308 の前の main（54b10a6）のコードに当たり、#308 の red です。
- 上の赤の run 4 つは、`--seed` を 0x451・0x1・0x2・0xdead・0xbeef と、付けない場合の 6 通りで、どれも違反になる（反例は 2〜28 状態）。`quint verify`（12 手）でも、4 つとも反例が出る（どれも約 5 秒）。
- `current`・`withoutReportConfirm`・`fixedWithoutFocusGuard` は、`oneSendPerOpen` を破らない（30 手 2 万件）。どれも確定に送信中のガードがあるので、1 回の開きで 2 回は送れない。

`quint verify` の出力先 `_apalache-out/` は `.gitignore` に入れています。

## CI で流すもの

`specs/quint/ci-specs.json` に、`quint test`、`fixed` の `safety` の run、上の赤の run 4 つを入れています（#451 の 5）。赤の run は `"expect": "violation"` と `"seed": "0x451"` を持ち、違反が出たら成功、出なければ失敗です（欄の意味と道具の振る舞いは `docs/design/quint-ci.md`）。違反は浅い（どの seed でも出て、起動を含めて1つ0.5秒ほど）ので、seed を固定しても Linux と macOS で結果は変わりません。固定するのは、CI のログの反例を手元で同じにたどれるようにするためです。

`quint verify` は CI に入れていません。CI の `quint` ジョブには JVM と Apalache が無く、`docs/design/quint-ci.md` で範囲の外としているからです。`verify` は、仕様を直したときに手元で流します。

## 4 つの確かめ（元帥の決まり）

Quint が通ったことだけを合格にしません。(a)〜(d) の詳しい表は `docs/design/issue-451.md` にあります（#450 までの分は `docs/design/issue-450.md`）。

- (a) 不変条件が恒真でない：`mutants.sh` が、行を 1 つ置き換えた変異を `fixed` で流し、8 つの不変条件のどれにも、それを破る変異が少なくとも 1 つあることを確かめます。不変条件で捕まえられない変異（M22、待ちが解けてもトリガーへ戻さない版、ゴール登録にリンクがあるとする版）は、筋書きテストを変異の上で流し、決めた筋書きだけが落ちて、ほかは通ることを確かめます。M21（結果が返ってもダイアログを閉じない）は、#450 で足した `oneSendPerOpen` で捕まります。
- (b) 各 action と到達条件に届く：`mutants.sh` が `--mbt` で跡を書き出し、各 action が起きた回数を数えます（`fixed` では `pressReport` を除く 9 つ、`withoutReportConfirm` では `pressReport`）。到達条件の 7 つが、`fixed` でどれも 1 本以上の跡で起きることも確かめます。
- (c) 状態・action と本番のコードの対応：設計の対応表。
- (d) 検査の大きさと、それで見られないもの：設計の一覧。

```sh
specs/quint/decision-offline-actions/mutants.sh   # リポジトリの根から。約 80 秒
```

既定は `--max-steps=30 --max-samples=20000 --seed=0x450`、跡の数は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

## 仕様を直すとき

判断待ちの確認ダイアログの開閉、確定と送信中の守り、切断中の無効、フォーカスの復帰のどれかを変えるときは、先にこの仕様を直して `quint test`・`quint run`・`mutants.sh` を流し、そのあとでコードを変えます。
