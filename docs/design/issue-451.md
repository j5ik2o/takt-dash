# issue #451 の設計：decision-offline-actions の Quint の細かい穴

対象の issue：[j5ik2o/takt-dash#451](https://github.com/j5ik2o/takt-dash/issues/451)
関連：[j5ik2o/takt-dash#450](https://github.com/j5ik2o/takt-dash/issues/450)（[#463](https://github.com/j5ik2o/takt-dash/pull/463) で `oneSendPerOpen` と `mutants.sh`）、[j5ik2o/takt-dash#447](https://github.com/j5ik2o/takt-dash/issues/447)（[#468](https://github.com/j5ik2o/takt-dash/pull/468) で例外の後の扱い）、`docs/design/issue-450.md`、`docs/design/issue-447.md`、`docs/design/quint-ci.md`、`specs/quint/decision-offline-actions/`

本番のコードとテストのコードは変えない。変えるのは `.qnt`、`mutants.sh`、`specs/quint/ci-specs.json`、README と設計の文書だけ。CI の道具（`scripts/quint-check-specs.sh`・`scripts/quint-check-manifest.py`）は別の担当が同じ枝で直す（下の「CI の道具の直し」）。

## issue の 1〜6 の扱い

| # | 指摘 | 扱い |
| --- | --- | --- |
| 1 | 「承認・却下はマージと同じ形」の誤り | 種類に `Registration`（ゴール登録の承認・却下）を足した。いつも確認を開く点ではマージと、リンクが無い点（`hasLink`）では作業の依頼と同じ形。README と仕様の頭のコメントを直し、筋書きを2件足した（`registrationDialogHasNoLinkTest`、`registrationStillConfirmsBeforeFixTest`） |
| 2 | M22・M05・M06・M10 が不変条件で守られていない | M22 は `.fail()` の筋書き2件で捕まえた。M05・M06 は不変条件 `noOpenWhileDisconnected` を足して捕まえた。M10 は3つに分け、待ちが解けることは `restoreWaitsOnlyWhileLocked` が捕まえ、フォーカスがトリガーへ戻ることは筋書き、再接続が最後には起きることは liveness として (d) に書いた。M21 は #463 の `oneSendPerOpen` で捕まることを `mutants.sh` で確かめた |
| 3 | 実装にだけある道 | stale の確定は `cancel` と同じ遷移、`action` が `undefined` の確定は足踏みとして、README の「モデルの範囲」に書いた。例外の道は #468 のとおり `settle` と同じ遷移になる（確かめた） |
| 4 | Focus と kind が生の文字列、witness が無い | `Focus` と `Kind` を和の型にした。到達条件を6つ足した（合わせて7つ）。`mutants.sh` が、どれも跡の中で起きることを確かめる |
| 5 | 赤のモジュールが CI に無い | 赤の run 4つを `ci-specs.json` に `"expect": "violation"`・`"seed": "0x451"` で入れた。`verify` は入れない（下の「CI で流すもの」） |
| 6 | 設計とテストの食い違い | 下の「食い違い」 |

M05・M06・M10 の番号は issue の本文に定義が無い。issue の「切断中にトリガーが無効なこと（M05・M06）」「復帰が最後には起きること（M10）」から、下の (a) の表の変異をそれに当たるものと読んだ。

## 何をどう変えたか

1. 型 `Focus = Trigger | Heading | Confirm | Cancel | Link | Elsewhere | Body` と `Kind = Merge | Registration | Report` を足し、文字列をやめた。筋書きテストは `after::Merge` のように、取り込んだ名前で書く。
2. `opensDialog` は `kind != Report or CONFIRM_REPORT`、`hasLink` は `kind == Merge`。
3. 履歴の変数 `openedWhileDisconnected` を足した。`open` が、開いたときに切断中だったら立てる。不変条件 `noOpenWhileDisconnected`（`not(openedWhileDisconnected)`）を `safety` に入れた（8つ）。
   - `not(connected) implies not(triggerEnabled)` の形にしない。`locked` の定義から導けるだけで、`open` の条件を弱めた版（M06）を捕まえない。送った書き込みの `connected` と同じく、起きたことを残して見る。
   - `open` の条件を `opensDialog and triggerEnabled` の1行にした。`triggerEnabled,` の行は3つの action にあり、変異で置き換える行が1つに決まらないため。
4. 筋書きを4件足した（19件 → 23件）。`settleNeedsBusyWhenClosedTest`・`settleNeedsBusyWhenOpenTest`（送信中でないときに結果は返らない。閉じた場面と開いた場面）と、上の1の2件。`sendWhileDisconnectedBeforeFixTest` に、開いた時点で `noOpenWhileDisconnected` が破れることの確かめを足した。
5. 到達条件を足した（下の (b)）。
6. `mutants.sh` を広げた。変異の上で筋書きテストを流し、決めた筋書きだけが落ちて、ほかは通ることを確かめる形を足した（`見るもの` の欄が `test`）。原本で筋書きがどれも通ることも確かめる。到達条件がどれも起きることも確かめる。
7. `ci-specs.json` に赤の run を4つ足した。

## 4つの確かめ

### (a) 壊した版で各不変条件が違反を返す

`specs/quint/decision-offline-actions/mutants.sh`（リポジトリの根から、約80秒）。`fixed` に対し、30手・2万件・`--seed=0x450`。筋書きの行は、変異の上で `quint test` を流した結果。

| 変異 | 置き換え | 見るもの | 結果 |
| --- | --- | --- | --- |
| 原本 | なし | `safety` / 筋書き23件 | 違反なし / 23件とも通る |
| M02 確定の有効の条件から送信中を外す | `confirmEnabled` の `locked(connected, busy)` を `locked(connected, false)` に | `oneSendPerOpen` | 違反 |
| M03 確定が送信中を立てない | `confirm` の `busy' = true` を `busy' = busy` に | `oneSendPerOpen` | 違反 |
| M21 結果が返ってもダイアログを閉じない | `settle` の `if (dialog) restoreAfterClose(…)` を開いたままにする形に | `oneSendPerOpen` | 違反 |
| M02・M03（対照） | 同上 | #450 の前の6つ | 違反なし |
| 確定の有効の条件から切断を外す | `confirmEnabled` を `dialog and not(busy)` に | `noSendWhileDisconnected` | 違反 |
| M05 トリガーの有効の条件から切断を外す | `triggerEnabled` を `not(dialog) and not(busy)` に | `noOpenWhileDisconnected` | 違反 |
| M06 開く入口の守りから切断を外す | `open` の条件を `opensDialog and not(dialog) and not(busy)` に | `noOpenWhileDisconnected` | 違反 |
| M05・M06（対照） | 同上 | #451 の前の7つ（`noOpenWhileDisconnected` を除いた `safety`） | 違反なし |
| 作業の依頼も確認を開かずに送る | `opensDialog` から `CONFIRM_REPORT` を外す | `sendOnlyOnConfirm` | 違反 |
| 切断で無効になった確定のフォーカスを動かさない | `disconnect` の見出しへ移す分岐を `false` に | `focusNotOnDisabled` | 違反 |
| 開いてもフォーカスをダイアログへ移さない | `open` の `focus' = Heading` を `focus' = focus` に | `focusInsideOpenDialog` | 違反 |
| 押せるようになっても復帰の待ちを解かない | `resumeRestore` の `pendingRestore'` を変えない | `restoreWaitsOnlyWhileLocked` | 違反 |
| M10 再接続で復帰を見ない | `reconnect` の `resumeRestore(true, busy)` を、フォーカスと待ちを変えない形に | `restoreWaitsOnlyWhileLocked` | 違反 |
| 復帰が項目の外のフォーカスも上書きする | `resumeRestore` の `keep` を `false` に | `noFocusOverwrite` | 違反 |
| M10 待ちが解けてもトリガーへ戻さない | `resumeRestore` の `focus'` を `focus` のままに | `safety` / 筋書き | 違反なし / `confirmLockedAfterOpenTest`・`settleWhileDisconnectedTest`・`unguardedRestoreOverwritesElsewhereTest` の3件だけ落ちる |
| M22 結果の返りの送信中のガードを外す | `settle` の `busy,` を `true,` に | `safety` / 筋書き | 違反なし（等価な変異） / `settleNeedsBusyWhenClosedTest`・`settleNeedsBusyWhenOpenTest` の2件だけ落ちる |
| ゴール登録の確認にもリンクがあるとする | `hasLink` を `kind != Report` に | `safety` / 筋書き | 違反なし / `registrationDialogHasNoLinkTest` の1件だけ落ちる |

8つの不変条件のどれにも、それを破る変異がある。`noOpenWhileDisconnected` は M05 と M06 の2つ（定義の側と action の条件の側）に破られ、対照の2行が、#451 の前の7つの条件ではどちらも捕まらなかったことを再現する。

筋書きの行は、「`.fail()` の筋書きが原本で通る」ことだけでは足りないので、変異の上で落ちることを見ている。筋書きが前の手で失敗しても `.fail()` は通るので、原本で通ることは証拠にならない。`mutants.sh` は、落ちた筋書きの名前の集まりが決めたものと同じで、通った数が残りの数と同じであることを求める。型の誤りや取り込みの誤りで筋書きが1つも流れないときは、落ちたと数えずに失敗する。

M22 が不変条件で捕まらない理由：送信中でない `settle` は、閉じていれば何も変えず、開いていれば同じ状態の `cancel`（`cancelEnabled` は開いていて送信中でないこと）と同じ遷移になる。届く状態が変わらないので、どの状態の述語でも分けられない。

M10「待ちが解けてもトリガーへ戻さない」が不変条件で捕まらない理由：戻さない版で待ちが解けた後の状態（閉じていて、押せて、待っておらず、フォーカスが body）は、初めの状態と同じで、状態の述語では分けられない。「待ちが解けた手でフォーカスがトリガーへ移る」は1手の前後を比べる性質で、`quint run --invariant` は状態の述語しか見ない。履歴の変数で書くと、`resumeRestore` の式をもう一度書き写すだけになるので、筋書きに任せた。

### (b) 各 action と到達条件に届く

`mutants.sh` が `quint run --mbt --n-traces 1000 --out-itf …` で跡を書き出し、`mbt::actionTaken` を数える（30手・1,000本・`--seed=0x450`）。

| action | `fixed` | `withoutReportConfirm` |
| --- | ---: | ---: |
| `disconnect` | 5,088 | 5,189 |
| `reconnect` | 4,739 | 4,808 |
| `focusTrigger` | 3,165 | 3,187 |
| `focusElsewhere` | 6,945 | 8,119 |
| `open` | 3,161 | 2,049 |
| `pressReport` | 0 | 1,153 |
| `focusInDialog` | 2,889 | 1,866 |
| `confirm` | 1,180 | 740 |
| `cancel` | 1,769 | 1,175 |
| `settle` | 1,064 | 1,714 |

`fixed` の回数は #450 の表と同じになった。同じ seed では、選ばれる action の列が種類の選び方によらず同じで（跡を比べて確かめた）、`fixed` ではどの種類でも同じ action が起きるからだ。初めの種類は1,000本のうち `Merge` 336、`Registration` 322、`Report` 342。`withoutReportConfirm` は、`Registration` が `pressReport` を使わないので変わった。

到達条件（`fixed`、30手・2万件・`--seed=0x450`）。`mutants.sh` は、`witness` で始まる val がどれも1本以上の跡で起きることを確かめる。

| 到達条件 | 見ること | 起きた跡 |
| --- | --- | ---: |
| `witnessSentFromTwoOpens` | `oneSendPerOpen` が2つの送信を比べる | 33.97% |
| `witnessDialogOpenWhileDisconnected` | 開いたまま切れ、`confirmEnabled` が偽になる | 87.28% |
| `witnessBusyWhileDisconnected` | 送信中に切れる（結果が切断中に返りうる） | 47.11% |
| `witnessRestoreWaiting` | `restoreWaitsOnlyWhileLocked` の前提（待っている） | 66.75% |
| `witnessElsewhereWhileWaiting` | 待つ間に項目の外へ移る（`noFocusOverwrite` が守る場面） | 37.89% |
| `witnessLinkFocusedWhileDisconnected` | リンクのフォーカスが切断で動かない | 13.38% |
| `witnessRegistrationSent` | ゴール登録の確認から送る | 25.75% |

### (c) 本番のコードとの対応

`docs/design/issue-450.md` の (c) の表に、次を足す。ほかの行は変わらない。

| 仕様 | コード |
| --- | --- |
| `Kind` の `Merge`・`Registration`・`Report` | 判断待ちの種類と `DialogGroup` の `merge`・ゴール登録・`operation`（`buildConfirmDialogs`、`frontend/web/src/components/confirm-dialog.tsx:312`） |
| `hasLink` | マージの `details` の `href`（`confirm-dialog.tsx:325`）。ゴール登録の `registrationDetails`（`:298`）と作業の依頼の `details` には `href` が無い |
| `opensDialog` | マージとゴール登録はいつも確認を開く。作業の依頼は #415 の後のコードではいつも開く（`CONFIRM_REPORT = true`） |
| `openedWhileDisconnected` | コードに変数は無い。切断中に開けないことは、トリガーの `disabled={busy \|\| disconnected}`（`confirm-dialog.tsx:419`）と入口の `acceptsDecisionIntent`（`decision-actions-view.tsx:86`）が守る |
| `open` の条件 `opensDialog and triggerEnabled` | 上の2つ。M05 はトリガーの `disabled` を、M06 は入口の守りを外した形に当たる |
| `cancel`（stale の確定も含む） | 「やめる」と Escape に加え、開いた後に対象が変わった確定（`resolveDecisionIntent` の `staleTarget`、`frontend/web/src/state/decision-actions.ts:121`、`decideDecisionTransition` の `stale`、`decision-actions-view.tsx:116-121`）。どちらも送らずに閉じ、閉じたときの復帰の効果でフォーカスを戻す |
| （足踏み） | `action` が `undefined` の確定（`run` の頭、`frontend/web/src/components/decision-actions.tsx:46-48`） |
| `settle` | #447 の直しの後は、`run` の `catch` で例外を失敗の結果に変えた道も含む（`docs/design/issue-447.md`）。main の今のコードにはまだ `catch` が無い |

### (d) 範囲と、見られないもの

- 検査の大きさは、`run` 30手・2万件（CI の `fixed` の run は seed を固定しない）と、`verify` 12手（#451 の後に流し直した。約7秒）。「反例が見つからなかった」のはこの大きさの中だけ。
- 再接続が最後には起きること、その後に復帰が最後には起きること（M10 の残り）は、「いつかは」の性質（liveness）で、状態の述語では書けない。`quint run` は有限の跡で状態の述語を見るだけで、`quint verify --temporal` で見るには、`reconnect` に公平性（いつまでも起きうるなら、いつかは起きる）を仮定する必要がある。モデルは公平性を持たず、`reconnect` の遅延（1秒から倍々、上限30秒）も含めていないので、範囲の外にする。安全性の側（押せるようになった手で待ちが解けること）は `restoreWaitsOnlyWhileLocked` が、戻る先がトリガーであることは筋書きが受け持つ（上の (a)）。
- stale の確定は `cancel` と同じ遷移なので action を足していない。結果の一覧に出る失敗の文は、モデルに無い。
- `action` が `undefined` の確定は足踏みで、状態を変えない。`step` に足踏みの遷移が無いので、検査ではなく「状態を変えない遷移はどの状態の述語も変えない」という議論で範囲の外とする。そのときダイアログは開いたまま残り、利用者は「やめる」で閉じられる（`cancelEnabled`）。
- 送信の途中の例外は、#447 の直しの後は `settle` と同じ遷移になる（`docs/design/issue-447.md`）。直すまでのコードの例外の道は M21 と同じ形で、`oneSendPerOpen` を破る。
- 開いたままトリガーを押すこと、500msの守り、時間、判断待ちが複数あることは、#450 の (d) のとおり含めない。

## CI で流すもの

`specs/quint/ci-specs.json` の `decision-offline-actions` に、赤の run を4つ足した。どれも30手・2万件・`"seed": "0x451"`・`"expect": "violation"`。

| `main` | `invariant` | 反例（`--seed 0x451`） |
| --- | --- | --- |
| `current` | `noSendWhileDisconnected` | 9状態 |
| `current` | `noOpenWhileDisconnected` | 13状態 |
| `fixedWithoutFocusGuard` | `noFocusOverwrite` | 9状態 |
| `withoutReportConfirm` | `sendOnlyOnConfirm` | 2状態 |

- seed を 0x451・0x1・0x2・0xdead・0xbeef と、付けない場合の6通りで流し、4つともどれも違反になった（反例は2〜28状態）。違反は浅いので、seed が結果を支えているのではない。固定するのは、CI のログの反例を手元で同じにたどれるようにするため。
- `current` の `noOpenWhileDisconnected` は README に無かった run で、#451 で足した条件が修正前に破れることを CI でも見る。
- 時間：違反が出ると `quint run` はその場で止まる。手元（macOS）では、赤の run は起動を含めて1つ0.4〜0.5秒。筋書きは19件から23件になって 2.5秒 → 3.2秒、`fixed` の run は種類が3つになって 0.9秒 → 1.1秒。この仕様で増えるのは合わせて3秒ほど。`bash scripts/quint-check-specs.sh` の全体は手元で124秒。CI の `quint` ジョブは、直近の4回（取り消しを除く）で4分48秒〜8分46秒（上限は10分）。CI の時間は PR の CI で測り、PR の本文に書く。
- `quint verify` は入れない。CI の `quint` ジョブには JVM と Apalache が無く、`docs/design/quint-ci.md` で範囲の外としている。手元では、`fixed` の `safety` は12手で違反なし、赤の4つは12手で反例が出る（どれも約5秒）。

欄の意味と、道具が満たすべき振る舞いは `docs/design/quint-ci.md` の「違反を期待する run」に書いた。

### CI の道具の直し（別の担当が同じ枝に積む）

道具を直すまで、`quint` ジョブは赤の run 4つで落ちる（違反が出ると今の道具は失敗にする）。直す場所：

| ファイル | 関数・箇所 | 直すこと |
| --- | --- | --- |
| `scripts/quint-check-specs.sh` | `check_spec` の `runs` の繰り返し（`run_main` などを読む所から `Trace length statistics` を見る所まで） | `expect` と `seed` を読む。`seed` があれば `--seed` を渡す。`expect` が `violation` なら、`quint run` が失敗して出力に `[violation]` があり、反例が1手以上（`[State 1]` がある）なら成功、違反なしで終われば失敗、`[violation]` の無い失敗（型の誤りなど）も失敗。`Trace length statistics` は違反のときは出ないので見ない。`expect` が無い run は今のまま |
| `scripts/quint-check-manifest.py` | `_validate_runs` | `expect`（`"violation"` だけを許す）と `seed`（`0x` で始まる16進の文字列）を検める。知らない欄を拒むかは道具の担当が決める |
| `scripts/quint-check-manifest.py` | `_parse_quint_run` と `_validate_readme` | README の `quint run` の行の `--seed` を読み、`seed` のある run は、README に同じ `--seed` の行があることを求める（今は `--seed` を知らない旗として読み飛ばす） |

## 食い違い

1. `docs/design/issue-415.md` の「守る不変条件」の4：#468 で注記が入っている（`issue-415.md:39`。例外の後は閉じて「次に開いた確認」からやり直すと決めたこと）。足すものは無い。
2. `frontend/web/test/components/issue-308-operation-confirm.test.ts:1002` の性質のテストの名前（「書き込みは確定の回数を超えず」で、中身は `oneSendPerOpen` に当たる）：#447 のテスト（[#469](https://github.com/j5ik2o/takt-dash/pull/469)）で直る予定なので、ここでは触らない。
3. `docs/design/issue-450.md` の (a) の M22 の行と (d) の「stale の確定と `action` が `undefined` の確定は、モデルに無い」：この設計で扱った。過去の設計なので本文は書き換えず、注記を足した。

## 流した検査

quint 0.32.0、リポジトリの根から。

- `quint typecheck`：`offlineActions.qnt` と `offlineActions_test.qnt`。
- `quint test specs/quint/decision-offline-actions/offlineActions_test.qnt --main offlineActions_test`：23件成功。
- `quint run … --main fixed --invariant safety --max-steps 30 --max-samples 20000`：違反なし。到達条件の7つはどれも起きる。
- 赤の run 4つ（README の行）：どれも違反。
- `quint verify … --main fixed --invariant safety --max-steps 12`：違反なし（約7秒）。
- `specs/quint/decision-offline-actions/mutants.sh`：全部 OK。
- `bash scripts/quint-check-specs.sh`：下の PR の本文に結果を書く。道具を直すまでは、赤の run 4つだけで落ちる。
