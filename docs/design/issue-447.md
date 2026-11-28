# issue #447 の設計：操作の確認で例外が起きた後の画面

対象の issue：[j5ik2o/takt-dash#447](https://github.com/j5ik2o/takt-dash/issues/447)
関連：[j5ik2o/takt-dash#422](https://github.com/j5ik2o/takt-dash/issues/422)（例外の後に送信中の守りを解くテスト）、[j5ik2o/takt-dash#450](https://github.com/j5ik2o/takt-dash/issues/450)、[j5ik2o/takt-dash#451](https://github.com/j5ik2o/takt-dash/issues/451)、`docs/design/issue-415.md`、`docs/design/issue-450.md`、`specs/quint/decision-offline-actions/`

- 公開 API：触れない。HTTP の `/api/decisions/*`、gRPC、CLI は変わらない。`submitDecisionAction` の形も変わらない。`state/decision-actions.ts` から、文言の定数を1つ公開に足す。
- 保存データ：触れない。
- 秘密：触れない。
- 守りの仕組み：送信中の守り（`submitting` の ref と `busy`）と冪等の鍵（`unsettledAttempt`）に触れる。守りを解く `finally` はそのまま残す。鍵の扱いは変えない。例外を失敗の結果に変える `catch` を、その手前に足すだけ。
- 大きさ：この設計の PR は 2。後に続くテストと本番の直しは、合わせて 2（本番は `run` の10行ほど、テストは例外の1件の書き直しと、失敗の一覧への1行）。基準は PR #361 が 1、PR #362 が 5。

この PR は設計の文書と `.qnt` のコメントだけを変える。本番のコードとテストのコードは変えない。下で「今のコード」と書くのは main 822164b のコードで、「直した後」は、この設計に沿ってテストと本番を直した後のこと。

## 今の振る舞い

確定から送信までは `DecisionActions` の `run`（`frontend/web/src/components/decision-actions.tsx:45-70`）が受け持つ。

1. `submitting.current` を立てて `setBusy(true)` する（`:52-53`）。
2. `try` の中で、鍵を決め（`decisionAttempt`、`:55-56`）、`submitDecisionAction` を待つ（`:57`）。
3. 結果が返ったら、ダイアログを閉じ（`setDialogState(INITIAL_DECISION_DIALOG_STATE)`、`:61`）、結果を親へ渡す（`onResult`、`:62`）。
4. `finally` で守りを解く（`:66-69`）。`catch` は無い。

`run` は `handleAction` から `void run(...)` で呼ばれる（`:89`）。`run` の拒否は誰も受け取らない。

`submitDecisionAction`（`frontend/web/src/state/decision-actions.ts:250-277`）は、次の失敗を結果に変える。

- `fetch` の拒否（通信の失敗）：`:256-264` の `catch` で `{ ok: false, message: "操作を送信できませんでした。通信を確認してください。" }`。
- 本文を読めない応答：`response.json()` の拒否は `:266` の `.catch(() => undefined)` で受け、`"操作に失敗しました。"`。
- 失敗の応答（not-ok）：`:273-276` で、backend の文か `"操作に失敗しました。"`。

結果にならずに `run` の外へ抜ける例外は、次の3か所から出る。

| 投げる所 | いつ | 書き込み | 今の画面 |
| --- | --- | --- | --- |
| `decisionAttempt`（`decision-actions.tsx:55`） | 送る前（`crypto.getRandomValues` が投げるなど） | 出ていない | ダイアログは開いたまま、結果は出ない |
| `submitDecisionAction` の、`fetch` の後（`decision-actions.ts:266`） | 応答を受けた後。応答に `json` が無いと、`response.json()` が `.catch` の前に同期で `TypeError` を投げる。`response` が `null` でも同じ | backend では済んでいることがある | ダイアログは開いたまま、結果は出ない |
| `onResult`（`decision-actions.tsx:62`） | `setDialogState` の後 | 結果は返っている | ダイアログは閉じる。結果は出ない |

上の2つでは、`setDialogState` を通らずに `finally` だけを通るので、ダイアログは開いたまま、送信中の守りだけが解ける。確定のボタンは押せるようになり（`confirm-dialog.tsx:261` の `disabled={busy || disconnected}`）、フォーカスは送信中に移った見出しに残る（`confirm-dialog.tsx:139-148`）。結果の一覧（`decisions-content.tsx:82` の `results`）には何も足されない。利用者には「送信中の表示が消えた」ことしか見えず、送れたのか、失敗したのかが分からない。

この振る舞いを、`frontend/web/test/components/issue-308-operation-confirm.test.ts:839` のテスト（#422 で足した）が固定している。例外は `no-json` の応答（`json` を持たない応答、`:329-332`）で作り、ダイアログが開いたままで、同じ開きからもう一度確定すると同じ鍵で2回目を送ることを確かめている。

ふつうの失敗（通信の失敗、失敗の応答）では、成功と同じくダイアログを閉じて結果を出し、フォーカスを押したトリガーへ戻す（`:749` のテスト）。例外の道だけがこの形から外れている。

## 決めた振る舞い

例外も失敗の結果として扱い、ふつうの失敗と同じ道を通す。

1. `run` は、`decisionAttempt` と `submitDecisionAction` を囲む `try … catch` を持つ。例外を受けたら、結果を `{ ok: false, message: UNCONFIRMED_FAILURE_MESSAGE }` として、そのあとはふつうの結果と同じに進む（ダイアログを閉じ、`onResult` で結果を出す）。`finally` で守りを解くのは今のまま。
   - 形の例（実装の担当が決めてよい）：
     ```ts
     let outcome: DecisionOutcome;
     try {
       const attempt = decisionAttempt(action, unsettledAttempt.current);
       unsettledAttempt.current = attempt;
       outcome = await submitDecisionAction(action, fetch, attempt.idempotencyKey);
     } catch (error) {
       console.error(error);
       outcome = { ok: false, message: UNCONFIRMED_FAILURE_MESSAGE };
     }
     ```
   - `onResult` の例外は囲まない。そのときダイアログはもう閉じていて、結果が出ないのは親の不具合だからだ。`finally` が守りを解くことは今のまま。
   - `submitDecisionAction` の中で受ける形（どの道も結果を返す関数にする）は採らない。`decisionAttempt` の例外が残り、受ける所が2つになる。
2. 例外は `console.error` に出す。今は未処理の拒否として開発者のコンソールに出ている。黙って捨てると、応答の形が崩れたことに気づく手がかりが無くなる。`run` の外へは投げない（未処理の拒否を残さない）。
3. ダイアログは閉じる。フォーカスは、閉じたときの既存の復帰（`decision-actions-view.tsx:165-192` の効果と `decideDialogRestore`、`:59`）で、押したトリガーへ戻る。ふつうの失敗と同じ道で、別の処理は足さない。
4. 結果の一覧に、失敗の文を出す。成功していないので、自由記述の本文は消さない（`:63-65` の `setText("")` は成功の回答だけ）。
5. 冪等の鍵：結果は ok ではないので、`unsettledAttempt` を残す（`:58-60` は成功のときだけ消す）。利用者がトリガーから開き直して確定すると、`IDEMPOTENCY_KEY_REUSE_MS`（2分）の間は同じ鍵で送る。backend の台帳（`backend/src/grpc/write_ledger.rs`、1時間覚える）は、同じ鍵の2回目を、1回目の記録で分けて扱う。どの場合も書き込みは重ならない。
   - 1回目が成功で記録されている（応答は返ったが画面で読めなかった）：takt へ送り直さず、1回目の成功を返す（`Begin::Replay`、`:162`）。結果の一覧には成功の文が出る。
   - 1回目が失敗で記録された：失敗は記録から消す（`:94-95`）ので、新しい操作として takt へ送る。
   - 1回目の結果が不明で記録されている：送り直さず、「この操作は前回の結果が不明のため再送していません。…」を返す（`:156-161`、`docs/design/issue-395.md`）。結果の一覧にはその文が出る。
   - 1回目がまだ進んでいる：その結果を待って返す（`Begin::InFlight`）。
   - 1回目が台帳に届いていない（送る前の例外）：新しい操作として送る。`decisionAttempt` が投げた場合は鍵が決まっていないので、`unsettledAttempt` は前のまま。

### ふつうの失敗との違い

閉じること、フォーカスを戻すこと、鍵を残すことは同じにする。違うのは文面だけ。

| 道 | 文面 |
| --- | --- |
| 通信の失敗（`fetch` の拒否） | 操作を送信できませんでした。通信を確認してください。（今のまま） |
| 本文を読めない応答、文の無い失敗の応答 | 操作に失敗しました。（今のまま） |
| 文のある失敗の応答 | backend の文（今のまま） |
| 例外（新しく足す） | 操作の結果を確かめられませんでした。状態を確かめてから、必要ならやり直してください。 |

例外の文面を分けるのは、例外の多くが応答を受けた後に起きるからだ。そのとき backend では書き込みが済んでいることがあるので、「失敗しました」とは言えない。「通信を確認してください」は、通信が通った後なので当たらない。文の後半は、backend が結果不明の応答に使う文（`docs/design/issue-395.md` の「状態を確かめてから、必要ならやり直してください。」）とそろえる。定数は `UNCONFIRMED_FAILURE_MESSAGE` として `state/decision-actions.ts` の `DEFAULT_FAILURE_MESSAGE` の隣に置き、`run` とテストから読む。

### 採らないもの

ダイアログを開いたまま、中に失敗の文を出し、同じ開きからやり直せるようにする案は採らない。

- 結果が返ったらいつも閉じる、という今の形（成功でも失敗でも閉じる）から、例外だけが外れたままになる。
- 仕様の `settle` はいつも閉じる。開いたままにすると、同じ開きから2回送れる（`oneSendPerOpen` を破る M21 と同じ形）。仕様を合わせるなら、条件を「1回の開きから出る書き込みはどれも同じ鍵」と「backend で効くのは鍵ごとに1回」に分ける必要がある（`docs/design/issue-450.md` の (d)）。閉じれば分けなくて済む。
- 開き直すと、500ms の守り（`useConfirmAcceptance`）がもう一度かかる。同じ開きからのやり直しは、この守りを通らない。

## 切断との関係（#307）

ここでの切断は、画面の SSE が切れたこと（`docs/design/issue-307.md`）。LAN や VPN が送信中に切れたときは、`fetch` が拒否されるので、例外の道ではなく今の通信の失敗の道（「操作を送信できませんでした。通信を確認してください。」）になる。この設計の文面が、回線の切断で出ることは無い。

切断中は、トリガーも確定も押せない（`disabled={busy || disconnected}`、`confirm-dialog.tsx:261`、`:419`）。送信中に切れても、送った書き込みは結果を待つ（仕様の `settle` は切断中にも起きる）。

例外が切断中に返った場合も、ふつうの失敗と同じになる。

- ダイアログは閉じ、結果の一覧に例外の文が出る。
- トリガーは切断で押せないので、`decideDialogRestore` は `wait` を返し、フォーカスは body に落ちる。再接続してトリガーが押せるようになったら、トリガーへ戻す。その間に利用者が項目の外へフォーカスを移していたら、上書きしない（`drop`）。仕様の `restoreAfterClose(connected = false, …)` と `resumeRestore` に当たる。
- やり直しは、再接続してから開き直して行う。鍵の2分の期限は、切断の間も進む。期限を過ぎたら新しい鍵になり、backend は新しい操作として扱う（今の失敗の後と同じ）。

今のコードでは、切断中に例外が返ると、ダイアログは開いたまま、確定は切断で押せず、「再接続するまで操作できません。」の注記だけが出る。再接続すると、同じ開きから確定できる。直した後は、この道は無くなる。

## 守る不変条件

1. 結果が返ったら（成功、失敗、例外のどれでも）、ダイアログは閉じ、結果の一覧に1件出る。
2. 1回開いた確認からは、書き込みを高々1回しか送らない（`oneSendPerOpen`）。例外の道にも、例外なしで成り立つ。
3. 例外の後のやり直しは、開き直した確認から送る。開いた直後の確定は送らず、500ms 過ぎた確定を1回だけ送る。2分の間は同じ冪等の鍵を使う。
4. 例外は `run` の外へ抜けない（未処理の拒否を残さない）。送信中の守りは解ける。

`docs/design/issue-415.md` の「守る不変条件」の4に、この節を参照する注記を足した。

## Quint の扱い

仕様（`specs/quint/decision-offline-actions/offlineActions.qnt`）には、例外の道の action を足さない。直した後の例外の道は、仕様の `settle`（送信中を戻し、ダイアログを閉じてフォーカスを戻す）と同じ遷移だからだ。仕様は成功と失敗を分けず、冪等の鍵も持たないので、例外の道に別の action を書いても `settle` と同じ式になる（M22 と同じく、届く状態が変わらない）。足したのは `settle` のコメント1行だけで、`mutants.sh` が置き換える行には触れていない。

元帥の決まりの (a)〜(d)：

- (a) 不変条件が恒真でない：変異は変えない。M21（結果が返ってもダイアログを閉じない）は、今のコードの例外の道をモデルに入れたものと同じ形で、`oneSendPerOpen` を破る（開く → 確定 → 結果 → 確定）。今のコードの例外の道が `oneSendPerOpen` に合わないことと、直した後は合うことの根拠になる。
- (b) 各 action に届く：action を足さないので、回数は #450 の表のまま。
- (c) 本番のコードとの対応：`docs/design/issue-450.md` の表の `settle` の行は、直した後、`run` の `catch` で例外を失敗の結果に変えた道も含む。直すまでは、例外の道は `settle` に当たらない（ダイアログを閉じない）。
- (d) 範囲：README の (d) と `docs/design/issue-450.md` の (d) の、例外の道の段落に注記を足した。直した後は、例外の道は範囲の外ではなくなり、「送る試み」と「効き目」の2つに条件を分ける話（#451 の 3 に送っていたもの）は要らなくなる。#451 の 3 に残るのは、stale の確定と、`action` が `undefined` の確定（どちらも送らない道）。

流した検査（quint 0.32.0、リポジトリの根から）：

- `quint test specs/quint/decision-offline-actions/offlineActions_test.qnt --main offlineActions_test`：19 件成功。
- `quint run specs/quint/decision-offline-actions/offlineActions.qnt --main fixed --invariant safety --max-steps 30 --max-samples 20000`：違反なし。
- `specs/quint/decision-offline-actions/mutants.sh`：全部 OK。

## テストで変わるもの（テストは別の担当が直す）

`frontend/web/test/components/issue-308-operation-confirm.test.ts`：

1. `:290-292` の `WriteResponse` の説明。「no-json は submitDecisionAction が失敗の結果へ変換できず、例外を投げる」を、「`submitDecisionAction` は例外を投げ、`run` がそれを結果を確かめられない失敗に変える」に直す。
2. `:732` の説明（「送信の失敗の2つの形」）を3つに直し、`:733-744` の `FAILURES` に、`{ name: "応答を読めない例外", response: { kind: "no-json" }, message: "操作の結果を確かめられませんでした。状態を確かめてから、必要ならやり直してください。" }` を足す。`:749` のテストが、例外でも閉じること、文面、押した2択へのフォーカスの復帰、開き直した確認の500msの守り、同じ鍵を確かめるようになる。テストの名前（「送信が失敗すると」）はそのままでよい。
   - この1件は、テストの間だけ `console.error` を差し替えて、例外の `TypeError` が1回出たことを確かめる。node:test の出力を汚さないためでもある。
3. `:812-837` の説明と `:839` のテスト。名前と中身が、決めた振る舞いと逆になる。
   - 名前：「送信の途中に例外が出ても、送信中の守りは解け、ダイアログを閉じずにもう一度確定できる」を、「送信の途中に例外が出ても、未処理の拒否を残さず、閉じて結果を確かめられない文言を出し、送信中の守りは解ける」などにする。
   - 中身：`rejections.length` は 0 になる（今は 1 を断言）。「結果が返っていないのでダイアログは開いたまま」と、同じ開きからの確定で2回目を送る断言（`:858-868`）は消す。閉じること、文面が結果に出ること、トリガーが押せることを断言する。開き直してからのやり直しは 2 が見るので、ここでは重ねなくてよい。
   - `withCapturedRejections`（`:817`）は、拒否が0件であることを確かめるために残す。説明（`:814-816`）を「拒否が出ないことを確かめる」に直す。
4. `:1002` の性質のテストの名前。「書き込みは確定の回数を超えず」を「1つのダイアログからの書き込みは1回まで」にする（#450 の設計の食い違いの3）。中身（`:1129` の `page.sent.length <= confirmedDialogs.size`）は変えない。
   - 任意：`mountOperationPage` の応答を種から選び、`not-ok`・`throw`・`no-json` も混ぜる。どの応答でも結果で閉じるので、ダイアログごとに高々1回の性質はそのまま成り立つ。混ぜる場合、`no-json` の回の `console.error` は差し替える。

ほかのテスト：

- `frontend/web/test/state/decision-actions.test.ts`：変わらない。`submitDecisionAction` の形は変えないので、`:625-648` の失敗の文面のテストはそのまま通る。新しい定数の文面は、上の 2 で画面から確かめる。
- `frontend/web/test/components/decision-actions.test.ts`：変わらない。例外の道を流すテストは無い。
- e2e（`e2e/tests/issue-307-disconnected-decisions.spec.ts`、`e2e/tests/issue-308-operation-confirm.spec.ts`）：変わらない。本物の `fetch` は `json` を持つ `Response` を返すので、`page.route` で応答を作っても例外の道には入らない（本文を読めない応答は `.catch` で「操作に失敗しました。」になる）。

テストの担当は、直す前のコード（main 822164b）で、2 と 3 の新しい断言が落ちることを確かめる。今はダイアログが開いたままなので、「閉じる」と「文面が出る」で落ちる。
