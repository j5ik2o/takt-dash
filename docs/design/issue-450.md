# issue #450 の設計：1回の開きでの二重送信を捕まえる不変条件（decision-offline-actions）

対象の issue：[j5ik2o/takt-dash#450](https://github.com/j5ik2o/takt-dash/issues/450)
関連：[j5ik2o/takt-dash#451](https://github.com/j5ik2o/takt-dash/issues/451)（同じ仕様の細かい穴。別の担当）、`docs/design/issue-415.md`、`docs/design/issue-308.md`、`specs/quint/decision-offline-actions/`

本番のコードとテストのコードは変えない。変えるのは `.qnt`、`mutants.sh`、README と設計の文書だけ。

## 何がまずかったか

`sendOnlyOnConfirm`（`sent.length() == confirms`）は、README と `issue-415.md` では「1回の確定で1回だけ出る」「確定1回につき送信は1回」を守るものとされていた。しかし `confirm` は1手で `confirms` と `sent` を1つずつ増やすので、確定を押すたびに送る版でもこの式は成り立つ。確定の有効の条件から送信中を外した版（M02）と、確定が送信中を立てない版（M03）は、1回の開きで2回送るのに、どの不変条件も違反を返さなかった。捕まえていたのは `reportConfirmSendsOnceTest` の1件だけだった。

## 何をどう変えたか

1. 履歴の変数 `opens`（確認ダイアログを開いた回数）を足す。`open` が1つ増やし、ほかの action は変えない。
2. 送った書き込み `Sent` に `open: int` を足す。`confirm` は、そのときの `opens`（確定したダイアログが何回目に開いたものか）を入れる。ダイアログを開かずに送る `pressReport` は 0 を入れる。
3. 不変条件 `oneSendPerOpen` を足し、`safety` に入れる。確定から送った書き込み（`open > 0`）は、どの2つも別の開きから出ている。
   - `sent.length() <= opens` の形にしない。やめて開き直した2回目の開きで2回送っても、`opens` が 2 なので通ってしまう。開きごとの番号で比べれば、どの開きでも高々1回になる。
   - 開かずに送った書き込み（番号 0）は数えない。それは `sendOnlyOnConfirm` が捕まえる。2つの条件が別々の壊れ方を受け持つ。
4. `sendOnlyOnConfirm` は残し、説明を直す。捕まえるのは「確定を押さずに送る」ことだけで、「1回の確定で1回」は `confirm` の形から成り立つ。
5. 筋書きテストを2件足す。`reopenAfterSettleSendsAgainTest`（結果が返った後に開き直せば2回目を送れる。条件が強すぎないことを見る）と `cancelThenReopenSendsOnceTest`（やめて開き直した開きで、確定を2回は押せない）。既存の4件は `Sent` の形に合わせて `open` を書き足しただけ。
6. 到達条件 `witnessSentFromTwoOpens`（`oneSendPerOpen` が2つの送信を比べる状態）を足す。
7. `mutants.sh` を足す（下の (a) と (b)）。`specs/quint/review-thread-ack/mutants.sh` と同じく、1行を置き換えた変異を流す形。

`ci-specs.json` は変えない。CI の `fixed` の `safety` の run に、`oneSendPerOpen` が入る。

## 4つの確かめ

### (a) 壊した版で各不変条件が違反を返す

`specs/quint/decision-offline-actions/mutants.sh`（リポジトリの根から、約30秒）。`fixed` に対し、30手・2万件・`--seed=0x450`。

| 変異 | 置き換え | 見る不変条件 | 結果 |
| --- | --- | --- | --- |
| 原本 | なし | `safety` | 違反なし |
| M02 確定の有効の条件から送信中を外す | `confirmEnabled` の `locked(connected, busy)` を `locked(connected, false)` に | `oneSendPerOpen` | 違反 |
| M03 確定が送信中を立てない | `confirm` の `busy' = true` を `busy' = busy` に | `oneSendPerOpen` | 違反 |
| M21 結果が返ってもダイアログを閉じない | `settle` の `if (dialog) restoreAfterClose(…)` を、開いたままにする形に | `oneSendPerOpen` | 違反 |
| M02（対照） | M02 と同じ | #450 の前の6つ（`oneSendPerOpen` を除いた `safety`） | 違反なし |
| M03（対照） | M03 と同じ | #450 の前の6つ | 違反なし |
| 確定の有効の条件から切断を外す | `confirmEnabled` を `dialog and not(busy)` に | `noSendWhileDisconnected` | 違反 |
| 作業の依頼も確認を開かずに送る | `opensDialog` から `CONFIRM_REPORT` を外す | `sendOnlyOnConfirm` | 違反 |
| 切断で無効になった確定のフォーカスを動かさない | `disconnect` の見出しへ移す分岐を `false` に | `focusNotOnDisabled` | 違反 |
| 開いてもフォーカスをダイアログへ移さない | `open` の `focus' = "heading"` を `focus' = focus` に | `focusInsideOpenDialog` | 違反 |
| 押せるようになっても復帰の待ちを解かない | `resumeRestore` の `pendingRestore'` を変えない | `restoreWaitsOnlyWhileLocked` | 違反 |
| 復帰が項目の外のフォーカスも上書きする | `resumeRestore` の `keep` を `false` に | `noFocusOverwrite` | 違反 |
| M22 結果の返りの送信中のガードを外す | `settle` の `busy,` を `true,` に | `safety` | 違反なし（等価な変異） |

M02 と M03 の最短の道は、開く → 確定 → 確定。そのとき送った数 2、確定の数 2、開いた数 1 で、`sendOnlyOnConfirm` は成り立ったまま、`oneSendPerOpen` が破れる（変異の上で筋書きを流して確かめた）。対照の2行が、issue の「どの不変条件も違反を返さない」を再現する。

#451 の 2 との関係：

> 注記（[j5ik2o/takt-dash#451](https://github.com/j5ik2o/takt-dash/issues/451)）：M22 は、#451 で `.fail()` の筋書き2件（`settleNeedsBusyWhenClosedTest`、`settleNeedsBusyWhenOpenTest`）で捕まえ、`mutants.sh` が変異の上でその2件だけが落ちることを確かめるようにした。不変条件 `noOpenWhileDisconnected` と型 `Focus`・`Kind` も足した。今の (a)〜(d) は `docs/design/issue-451.md`。

- M21（settle がダイアログを閉じない）は、#450 の直しで不変条件でも捕まるようになった。閉じないと、送信中が解けた同じ開きから、もう一度確定して送れるからだ。
- M22（settle の送信中のガードを外す）は捕まらない。送信中でない `settle` は、ダイアログが閉じていれば何も変えず、開いていれば同じ状態での `cancel`（`cancelEnabled` は開いていて送信中でないこと）と同じ遷移になる。届く状態が変わらない等価な変異なので、どの状態の不変条件でも捕まえられない。捕まえるなら、送信中でない `settle` が起きないことを `.fail()` の筋書きで書く（#451 の担当）。`mutants.sh` は「違反なし」を決めた結果として流し、もし違反が出るようになったら失敗する。

### (b) 各 action に届く

`mutants.sh` が `quint run --mbt --n-traces 1000 --out-itf …` で跡を書き出し、`mbt::actionTaken` を数える（30手・1,000本・`--seed=0x450`）。

| action | `fixed` | `withoutReportConfirm` |
| --- | ---: | ---: |
| `disconnect` | 5,088 | 5,213 |
| `reconnect` | 4,739 | 4,874 |
| `focusTrigger` | 3,165 | 3,267 |
| `focusElsewhere` | 6,945 | 8,710 |
| `open` | 3,161 | 1,529 |
| `pressReport` | 0 | 1,673 |
| `focusInDialog` | 2,889 | 1,312 |
| `confirm` | 1,180 | 537 |
| `cancel` | 1,769 | 881 |
| `settle` | 1,064 | 2,004 |

`fixed` は `CONFIRM_REPORT = true` なので、`pressReport` は起きない（`opensDialog` がいつも真）。それを `withoutReportConfirm` で見る。`mutants.sh` は、`fixed` で9つが1回以上かつ `pressReport` が0回、`withoutReportConfirm` で `pressReport` が1回以上であることを確かめる。到達条件 `witnessSentFromTwoOpens` は、`fixed` の2万件のうち約34%の跡で起きる。

### (c) 本番のコードとの対応

コードは `frontend/web/src/components/decision-actions.tsx`、`decision-actions-view.tsx`、`confirm-dialog.tsx`、`frontend/web/src/state/decision-actions.ts`。

| 仕様 | コード |
| --- | --- |
| `connected` | `DecisionActions` の `disconnected` と、入口で読む `disconnectedRef`（`decision-actions.tsx:40-43`） |
| `busy` | `busy` の state（描画用、`decision-actions.tsx:33`）と、描き直しを待たずに読む `submitting` の ref（`:36`）。モデルでは1つの変数 |
| `dialog` | `dialogState.kind === "open"`（`decision-actions.tsx:32`）。閉じる途中は `ConfirmDialog` の `released`（`confirm-dialog.tsx:108`） |
| `opens`、`Sent.open` | 開くたびに作り直される `ConfirmDialog` の1つのインスタンス（`DialogActionSection` が種別を `key` にする、`confirm-dialog.tsx:432`）。コードに番号は無い。テストは、ダイアログの要素ごとに送った数を数える（`issue-308-operation-confirm.test.ts` の性質のテストの `confirmedDialogs`） |
| `confirms` | 確定のボタンを押した回数。コードに変数は無い |
| `sent` | `submitDecisionAction` が呼ぶ `fetch`（`decision-actions.tsx:57`） |
| `kind`、`opensDialog`、`hasLink` | 判断待ちの種類と `DialogKind`、`buildConfirmDialogs`（`confirm-dialog.tsx:312`）。マージの確認にだけ PR へのリンクがある |
| `locked`、`triggerEnabled`、`confirmEnabled` | `disabled={busy \|\| disconnected}`（トリガー `confirm-dialog.tsx:419`、確定 `:261`）。入口の `acceptsDecisionIntent`（`decision-actions-view.tsx:86`）と `submitting`（`decision-actions.tsx:49`、`:76`） |
| `cancelEnabled` | 「やめる」の `disabled={busy}`（`confirm-dialog.tsx:258`）と、Escape の `decideDialogKey`（`:50`、送信中は取り消さない） |
| `open` | トリガーの `onAction({ type: "open", dialog })` → `handleAction` → `decideDecisionTransition` の `open`（`decision-actions-view.tsx:98`）。見出しへのフォーカスは `confirm-dialog.tsx:133` |
| `confirm` | `ConfirmDialog` の `confirm`（`released` と500msの守り、`confirm-dialog.tsx:121`）→ `handleAction` → `run`。`run` の頭で `submitting` を見て立て、`setBusy(true)` する（`decision-actions.tsx:45-53`）。送信中のフォーカスは見出しへ（`confirm-dialog.tsx:145`） |
| `cancel` | `ConfirmDialog` の `cancel`（`confirm-dialog.tsx:114`）→ `handleAction` → 閉じる |
| `settle` | `run` の `await` の後の `setDialogState(INITIAL_DECISION_DIALOG_STATE)` と `onResult`、`finally` の `submitting.current = false` と `setBusy(false)`（`decision-actions.tsx:61-68`） |
| `disconnect`、`reconnect` | `disconnected` の変化。ダイアログの外の無効なボタンのフォーカスを外す `blur`（`decision-actions-view.tsx:162`）と、切断で無効になった確定のフォーカスを見出しへ移す効果（`confirm-dialog.tsx:145`） |
| `restoreAfterClose`、`resumeRestore`、`pendingRestore`、`FOCUS_GUARD` | `decideDialogRestore`（`decision-actions-view.tsx:59`）と、それを `[dialog, busy, disconnected]` で呼ぶ効果、`pendingRestore` の ref（`:156`、`:181-189`） |
| `focusElsewhere` | 利用者が項目の外へフォーカスを移すこと（`decideDialogRestore` の `focusElsewhere`） |
| `focusInDialog` | Tab と Shift+Tab の封じ込め（`decideDialogKey` と `handleKeyDown`） |
| `pressReport`（`CONFIRM_REPORT = false`） | main 54b10a6 までのコード。#415 で `answer-report` の意図も消え、今のコードには無い |

`oneSendPerOpen` に当たるコードのテストは、`issue-308-operation-confirm.test.ts` の「1つの act の中で確定を2回押しても、書き込みは1回だけ出る」（M02・M03 の形の壊れを、ref の守りで止めることを見る）と、性質のテストの最後の `page.sent.length <= confirmedDialogs.size`（ダイアログの要素ごとに高々1回）。

### (d) 範囲と、見られないもの

- 検査の大きさは `run` 30手・2万件（`--seed` は CI では固定しない）と、`verify` 12手（#450 の後に流し直した。約7秒）。「反例が見つからなかった」のはこの大きさの中だけで、「成り立つ」とは言えない。
- 送信の途中で例外が出た道（#422）は、モデルに無い。通信のエラーと失敗の応答は `submitDecisionAction` が失敗の結果に変えるので、成功と同じくダイアログを閉じる（モデルの `settle`）。閉じないのは、例外が `submitDecisionAction` の外へ抜けたとき（応答に `json` が無いなど）だけで、そのときコードは `setDialogState` を通らずに `finally` だけを通り、ダイアログを開いたまま送信中の守りを解く。同じ開きから、もう一度確定して送れる（`issue-308-operation-confirm.test.ts` の「送信の途中に例外が出ても、送信中の守りは解け、ダイアログを閉じずにもう一度確定できる」が、同じ冪等の鍵で2回目を送ることを確かめている）。モデルの `settle` はいつも閉じるので、`oneSendPerOpen` が言えるのは「結果が返って閉じる道」だけだ。例外の道での「書き込みは1回」は、この条件ではなく冪等の鍵（`unsettledAttempt`、`decisionAttempt`）が受け持つ。M21 の変異は、この例外の道をモデルに入れたものと同じ形で `oneSendPerOpen` を破る。例外の道を入れるなら、同じ開きから同じ鍵で送り直した書き込みは、送る試みとしては2件になる。そこで条件を2つに分ける。(1) 送る試み：1回の開きから出た書き込みは、どれも同じ冪等の鍵を持つ（送り直しは許すが、別の鍵で2回目は送らない）。(2) 効き目：backend で効く書き込みは、鍵ごとに高々1回（冪等の鍵の扱いで、`decision-write-retry` の仕様の範囲）。`oneSendPerOpen` は、結果が返って閉じる道だけの条件として残す（#451 の 3 で扱う）。
  - 注記（[j5ik2o/takt-dash#447](https://github.com/j5ik2o/takt-dash/issues/447)）：#447 で、例外も `run` が失敗の結果に変え、ダイアログを閉じると決めた（`docs/design/issue-447.md`）。直した後は、例外の道も `settle` に当たり、上の「送る試み」と「効き目」の2つに条件を分ける話は要らない。#451 の 3 に残るのは、stale の確定と、`action` が `undefined` の確定。上の (c) の表の `settle` の行も、直した後は `run` の `catch` を通る道を含む。
- 開いたままトリガーを押すことは、モデルに無い。モデルの `triggerEnabled` は `not(dialog)` を求めるが、コードのトリガーの `disabled={busy || disconnected}` はダイアログの有無を見ない。実際の画面では、全面を覆う `.dialog-backdrop`（`frontend/web/app/globals.css:1237`、`position: fixed; inset: 0; z-index: 10`）がポインタを、封じ込めがキーボードを止めるので、トリガーは押せない。jsdom の性質のテストは要素の `click()` で「開いたまま2択を押し直す」を流し、その後の確定は送っても送らなくてもよい（送ったら1回）としている。押し直すと `resolveDecisionIntent` は `open` を返し、開いたダイアログを置き換える。
- stale の確定（開いた後に一覧が変わった確認）と、`action` が `undefined` の確定は、モデルに無い。どちらも送らない道（#451 の 3）。
  - 注記（#451）：stale の確定は `cancel` と同じ遷移、`action` が `undefined` の確定は足踏みとして、README の「モデルの範囲」と `docs/design/issue-451.md` の (d) に書いた。
- 開いてから500msの間の確定を受け付けないこと、時間、再接続の遅延は含めない（README の「モデルの範囲」）。
- 判断待ちは1件だけ。項目どうしの干渉は見ない。

## テストと設計との食い違い（直さない。直すなら一覧のとおり）

1. `docs/design/issue-415.md` の「Quint の仕様との対応」は「仕様は変えない。仕様はもともと `sendOnlyOnConfirm`（送った数と確定の数が等しい）と `focusInsideOpenDialog` を不変条件に持ち」と書き、「守る不変条件」の1は「確定1回につき送信は1回」と書く。`sendOnlyOnConfirm` はこれを捕まえていなかった。#450 で `oneSendPerOpen` を足したので、`issue-415.md` には注記を足した（過去の設計なので本文は書き換えない）。
2. `docs/design/issue-415.md` の「何をどう変えるか」の1は、例外が出ても `finally` で守りを解く（解かないと「やめる」まで閉じられない）と書き、例外の後もダイアログが開いたままになることは見込んでいる。一方、「守る不変条件」の4は「送信が失敗しても、例外が出ても、送信中の守りは解ける。次に開いた確認で、確定は 500ms 後に1回だけ送れる」と書き、同じ確認からもう一度送れることには触れていない。`issue-308-operation-confirm.test.ts:839` のテスト（#422 で足した）は、例外の後に閉じず、同じ開きから同じ鍵で2回目を送ることを確かめている。設計がこの道を扱っていないだけで、コードとテストは食い違っていない。直すなら、`issue-415.md` に、例外の道は閉じずに同じ確認から同じ鍵でやり直せると書き足し、仕様の範囲（上の (d)）に入れる（#451 の 3 と同じ話）。
   - 注記（[j5ik2o/takt-dash#447](https://github.com/j5ik2o/takt-dash/issues/447)）：#447 では、この「閉じずに同じ確認からやり直す」を書き足す形は採らず、例外も失敗の結果に変えて閉じると決めた（`docs/design/issue-447.md`）。`issue-415.md` の4には、その形で注記を足した。
3. 性質のテスト（`issue-308-operation-confirm.test.ts:1002`）の名前は「書き込みは確定の回数を超えず」だが、最後に確かめているのは `page.sent.length <= confirmedDialogs.size`（ダイアログごとに高々1回）で、#450 の `oneSendPerOpen` に当たる。名前は `sendOnlyOnConfirm` の言い方のままなので、直すなら「1つのダイアログからの書き込みは1回まで」とする（本文の性質の一覧には、すでに「1つのダイアログからは、何回確定を押しても書き込みは1回まで」とある）。
4. 次のテストには、#450 の条件と食い違う所は無かった。`frontend/web/test/components/decision-actions.test.ts` はテストの名前を全部読み、送信中と切断中の無効（`:895` の性質のテスト）は `locked` に、切断中の入口（`:986`）は `acceptsDecisionIntent` に当たる。`issue-308-operation-confirm.test.ts` は、二重の確定・やめるの後の確定・例外・性質のテストを読んだ（上の 2 と 3）。`frontend/web/test/state/decision-actions.test.ts` と、`e2e/tests/issue-307-disconnected-decisions.spec.ts`・`e2e/tests/issue-308-operation-confirm.spec.ts` は、2回目の送信・再送の場面（`もう一度`・`2回`・`二重`・`sent.length`）を探した。当たったのは e2e の二重押しの2件（`:78`、`:121`）で、どちらも確定の前の二重押しが届かないことを見るもの。1回の開きで2回送ることを許すテストは、上の 2 の例外の道だけだった。
