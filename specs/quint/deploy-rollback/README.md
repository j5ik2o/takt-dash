# 本番の反映と前の版への戻し（#302）

本番の反映の手順と、後の確認に落ちたときに前の版へ戻す手順を Quint で写したモデルです。設計は `docs/design/issue-302.md` です。反映のスクリプトは `tools/deploy/` にあり、`tools/deploy/deploy_mbt_test.py`（`make quint-mbt`）が `fixed` の跡 200 本（14 手、seed `0x302`）をスクリプトの手順へ写し、各手順のあとの段・リンクの向き先・`current`・`previous`・候補・動いている版・DB と退避の版・確認済みと戻した版・版のディレクトリをモデルと比べます（設計書 §8）。

- `deployRollback.qnt`：モデル。`current` は issue の前提の自動デプロイ（CI を見ずに main の先端を、動いているディレクトリでそのまま build し、後の確認に落ちても報告だけ）、`fixed` は設計の案です。違いは定数 `FIXED` だけで、不変条件は同じです。
- `deployRollback_test.qnt`：筋書きを固定したテストである。
- `mutants.sh`：不変条件と到達条件が恒真でないこと（I 変異 9 つ・W 変異 3 つ）、12 個の action に届くこと、跡で見た状態と遷移の数を確かめるスクリプトである。

## モデルの範囲

版は 0〜3 の4つです。0 は最初から本番で動いていて確認済みの版、1〜3 は main に後から入るコミットです。main への push（`pushMain`）と CI の終わり（`ciFinish`）は、反映の手順と関係なくいつでも起きます。版ごとに、本番で prod-check に合格するか（`healthy`）を push のときに決めます。版によらない環境（takt-mcp やネットワーク）の崩れと回復（`envChange`）は、跡が環境の揺れで埋まらないよう 2 回までにしています。

反映の手順は、段（`phase`）を1つずつ進めます。

| 段 | action | 本番の手順（設計書） |
| --- | --- | --- |
| `Idle` → `Building` | `pickCandidate` | CI が緑で、いまより新しく、戻したことのない版のうち、最も新しいものを選ぶ（§3） |
| `Building` → `Built` / `Idle` | `buildOk` / `buildFail` | 版ごとのディレクトリで build する。落ちたらディレクトリを捨てる（§4） |
| `Built` → `Ready` / `Idle` | `preflight` | 反映の前の確認。いまの版で prod-check を流し、落ちたら候補を捨ててやめる（§5.1） |
| `Ready` → `Stopped` | `stopAndBackup` | backend と Web のジョブを止め、DB を退避する（§4.3） |
| `Stopped` → `Verifying` | `switchOver` | `current` を付け替えて起こす。新しい版は DB を自分の版まで進める（§4.3） |
| `Verifying` → `Idle` / `RollingBack` | `verify` | 後の確認。期限までに合格しなければ戻しへ進む（§5.2） |
| `RollingBack` → `RollbackVerifying` | `rollback` | `current` を戻し先へ付け替え、DB を退避から戻して起こす（§6） |
| `RollbackVerifying` → `Idle` / `Halted` | `rollbackCheck` | 戻したあとの確認。落ちたら止まって人へ渡す（§6.3） |

モデルの状態と action は、設計の本番の手順と次のように対応します。右の列は、設計で決めた置き場と、`tools/deploy/` のコードです。MBT のハーネスは、launchd・git・build・GitHub・prod-check を `tools/deploy/deploy_fakes.py` で差し替え、リンク・状態ファイル・SQLite は一時ディレクトリの本物を使います。

| モデル | 本番（設計と今のコード） |
| --- | --- |
| `current` | `~/local/takt-dash-app` のシンボリックリンクの向き先（設計書 §4.1） |
| `serving` | `launchctl print gui/<uid>/<ラベル>` の pid と、その版の `GET /` の frontend と backend のコミット（`NONE` は pid が無い） |
| `db` | `shared/data/` の SQLite（`taktdash.sqlite`・`activity-views.sqlite`）のスキーマと、`events` に書いた出来事の種類（`docs/rollback.md`） |
| `backup` | `state/backups/<UTC>-<SHA>/` と、その `manifest.json` の sha256（設計書 §4.3） |
| `phase`・`cand`・`previous`・`verified`・`rejected` | 状態ファイル `state/deploy-state.json`（設計書 §7.1） |
| `releases` | `~/local/takt-dash-releases/releases/<SHA>/` の worktree |
| `ci` | `ci.yml` の push の run の最新の試行の job `takt-dash required CI`（設計書 §3.2） |
| `healthy.get(v) and envOk` | `tools/prod-check/prod_check.py --expect-commit <SHA>` の終了コードが 0 であること（設計書 §5.3）。軽い検査に合格したら `--with-e2e` も1回流し、両方の 0 を求める（`deploy_engine.py` の `passes_once`）。反映の前の確認（`preflight`）も、いまの版に同じ判定を流す（`docs/design/issue-583.md` §4）。e2e の依存の有無は版によらない環境なので、`envOk` に入る。読み取りサイクルの検査は、起動後の最初の成功より前の失敗を数えない（`docs/design/issue-573.md`）。最初の成功の後の失敗は直近の窓（40 サイクルか 60 分、`docs/design/issue-579.md`）に残る。後の確認の間は窓が切らないので、実装は `checkPasses` より厳しい側にずれる |
| `checkPasses` の `FIXED` でない分（`v == tip`） | 今の `tools/prod-check/prod_check.py:115` の `check_main_deployed`（展開先が `origin/main` を含む） |
| `stopAndBackup`・`switchOver`・`rollback` の起動と停止 | `launchctl bootout` と、設計書 §4.3 の「ジョブの起こし直し」（backend は `scripts/deploy-backend.sh --skip-build`）。`bootout` のあと、`launchctl print` でジョブが消えるまで待つ（上限 60 秒、`deploy_host.py` の `RealHost.bootout`）。`restart_backend` も、スクリプトの前に同じく待つ `bootout` を流す（`docs/design/issue-583.md` §3.2・§3.4） |
| `envChange` | takt-mcp の停止やネットワークの崩れなど、版によらない prod-check の不合格 |

各 action は、状態ファイルに書いた段から再開できる手順の1つに当たります。手順の途中でスクリプトが落ちても、次の起動は同じ段の action をやり直します。どの action も持続する変数だけを読むので、落ちた位置ごとの action は足していません。2つのスクリプトが同時に動くことは、ロック（設計書 §7.2）で防ぐので、モデルには入れていません。

## 条件

不変条件 `safety` は次の9つの論理積です。

- `onlyGreenDeployed`：`current` が指すのは、最初の版か、CI が緑の版だけ（確認の窓の間も含む）である。
- `settledVerified`：落ち着いた段（`Idle`）では、`current` は確認済みの版を指し、その版が動いている。
- `unverifiedOnlyInWindow`：確認していない版が動くのは、切り替えてから戻しを終えるまで（`Verifying` と `RollingBack`）だけである。
- `previousKept`：切り替えから戻しの確認までは、戻し先のディレクトリが残っていて、戻し先は確認済みの版である。
- `currentKept`：`current` の向き先のディレクトリは常にある。
- `dbReadable`：動いている版は DB を読める（DB を書いた版が、動いている版より新しくない）。`docs/rollback.md` の、出来事の種類が増えたあとの戻しを写したものです。
- `rollbackReturnsPrevious`：戻したあと（`RollbackVerifying` と `Halted`）は、`current` は戻し先を指す。
- `noRedeployRejected`：戻した版は、もう一度選ばない。
- `noFalseReject`：版も環境も健全なのに、後の確認で落とさない。

設計の問いの「本番が常に確認済みの版を指す」は、後の確認を切り替えのあとに流す限り成り立ちません。確認の窓の間は、確認していない版が動きます。そこで `settledVerified` と `unverifiedOnlyInWindow` の2つに分けて、窓の外では確認済みの版だけが動くことを確かめます。窓の長さの上限は、後の確認の期限で決めます（設計書 §5.2）。

到達条件（witness）は、`deployedNew`（新しい版へ反映して確認を通った）・`rolledBack`（戻して確認を通った）・`halted`（戻したあとの確認にも落ちて人へ渡した）・`abortedByPreflight`（反映の前の確認で止めた）・`skippedRed`（赤い版を飛ばして新しい緑の版を確認の窓に入れた）・`passedBehindTip`（先端がまだ CI 中のまま、古い緑の版を確かめて通した）の6つです。

## 結果（quint 0.32.0）

修正後は反例なしです。

```
quint run deployRollback.qnt --main fixed --invariant safety --max-steps 14 --max-samples 20000
```

修正前は、CI がまだ流れている先端を `current` が指す反例が出ます。

```
quint run deployRollback.qnt --main current --invariant onlyGreenDeployed --max-steps 14 --max-samples 20000 --seed 0x302
```

テストは次のとおりです。

```
quint test deployRollback_test.qnt --main currentTest   # 2 passing
quint test deployRollback_test.qnt --main fixedTest     # 8 passing
```

## 壊した版・action 到達・検査の大きさ（`mutants.sh`）

```sh
specs/quint/deploy-rollback/mutants.sh   # リポジトリの根から
```

既定は `--max-steps=14 --max-samples=20000 --seed=0x302`、action 到達確認の跡は 1,000 本、状態の数え上げは 1,000 本と 5,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES`・`COUNT_TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず、6 つの到達条件のすべてに届きます（20,000 本中、`deployedNew` 4,366・`rolledBack` 292・`halted` 2・`abortedByPreflight` 388・`skippedRed` 4,171・`passedBehindTip` 1,387）。筋書きテスト（2・8 件）はすべて通ります。修正前の `current` は `onlyGreenDeployed` と `settledVerified` に違反します。
- **I 変異**：1 行だけ壊した版を `fixed` で流し、狙った不変条件が `[violation]` を返すことを確かめます。

| ID | 壊した箇所 | 狙う不変条件 |
| --- | --- | --- |
| I01 | CI を見ずに候補を選ぶ | `onlyGreenDeployed` |
| I02 | 後の確認に落ちても戻さない（報告だけ） | `settledVerified` |
| I03 | 動いているディレクトリで build する（前の版を残さない） | `previousKept` |
| I04 | 戻すときに DB を退避から戻さない | `dbReadable` |
| I05 | 戻しで `current` を付け替えない | `rollbackReturnsPrevious` |
| I06 | 戻しでジョブを起こし直さない（落ちた版が動き続ける） | `unverifiedOnlyInWindow` |
| I07 | 合格のあとの片づけで `current` のディレクトリを消す | `currentKept` |
| I08 | prod-check が今のまま「展開先が origin/main を含む」を求める | `noFalseReject` |
| I09 | 戻した版を選び直す | `noRedeployRejected` |

I08 は、今の `tools/prod-check/prod_check.py` の「main の展開」の検査をそのまま後の確認に使うと、先端がまだ CI 中のときに健全な版を落として戻すことを示します（設計書 §5.3）。

- **W 変異**：`safety` は通るのに、狙った到達条件が 0 本になる版です。

| ID | 壊した箇所 | 0 本になる到達条件 |
| --- | --- | --- |
| W01 | 反映の前の確認を外す | `abortedByPreflight` |
| W02 | 切り替えない（何もしない版） | `deployedNew` |
| W03 | 戻さない（戻し待ちのまま） | `rolledBack` |

W01 は、反映の前の確認が無くても安全の性質は壊れないことを示します。前の確認が防ぐのは、環境の崩れによる無駄な戻しと人への引き渡しです（設計書 §5.1）。

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 14 手）で、12 個の action すべてが起きます（`pushMain` 3,000・`ciFinish` 2,574・`envChange` 1,995・`pickCandidate` 1,612・`buildOk` 805・`buildFail` 759・`preflight` 748・`stopAndBackup` 684・`switchOver` 547・`verify` 438・`rollback` 110・`rollbackCheck` 20）。
- **検査の大きさ**：跡で見た異なる状態と遷移の数（`count_itf_states.py`）は、1,000 本で 2,157 状態・3,203 遷移、5,000 本で 3,376 状態・6,231 遷移です（いずれも 14 手、seed `0x302`）。乱数の跡では見落としが残るので、下の有界のモデル検査で確かめます。

## 有界のモデル検査（`quint verify`）

戻しまでの経路は 10 手（push → CI → 選ぶ → build → 前の確認 → 止める → 切り替え → 後の確認 → 戻し → 戻しの確認）、人への引き渡しまでは環境の崩れを足して 11 手です。`specs/quint/quint-verify.json` に入れ、CI の Quint Verify では PR で 10 手、全体で 12 手を流します。手元（Apalache 0.62.4）では、6 手が 8 秒、10 手が 14 秒、12 手が 32 秒で、いずれも違反なしです。I04（DB を戻さない）の変異は、10 手で反例が出ます。

```sh
quint verify specs/quint/deploy-rollback/deployRollback.qnt --main=fixed --invariant=safety --max-steps=12
```

## 見えないもの

- `checkPasses` は記憶の無い述語で、確認の時点の版と環境の健全さだけで合否を決めます。実装の読み取りサイクルの検査は、起動後の最初の成功より前の失敗を忘れ、その後の失敗は直近の窓（40 サイクルか 60 分）に残します（`docs/design/issue-573.md` §4.5、`docs/design/issue-579.md`）。後の確認の間は窓が切らないので、後の確認でのずれは #573 の後と同じです。反映の前の確認（`preflight`）での過ぎた失敗のずれは、窓の中の失敗に縮みます。確認の窓の中で最初の成功のあとに環境が崩れて直ると、モデルは合格にし、実装は不合格を出しえます。このずれは厳しい側へのずれで、`noFalseReject` を除く安全性の不変条件は崩さず、不要な戻しを増やすだけです。`noFalseReject`（健全な版を環境が健全なときに落とさない）は、この場合に実装では保証されません。緩い側のずれもあり、窓が 40 件以上あり、窓の中の失敗が 8 件以下なら窓の成功率は 80% 未満にならないので、確認の時点で環境が崩れていてもこの検査だけでは通しえます。そのうち最後の読みに失敗したプロジェクトが残る場合は、データの鮮度の検査が `DELAYED`・`UNRESPONSIVE` で落とします（`docs/design/issue-579.md` §7.3）。MBT の prod-check の差し替え（`tools/deploy/deploy_fakes.py` の `prod_check`）も記憶が無く、本物の `check_cycles` はモデルと突き合わせていません。
- 版 4 つ・環境の揺れ 2 回までの有限のモデルです。12 手より長い経路（2 回目の反映のあとの戻しなど）は、乱数の跡（14 手）でしか見ていません。
- launchd・`git worktree`・SQLite の `.backup` の振る舞いは、action 1 つずつに畳んでいます。どれも手順の中で落ちうるので、実装では各手順を何度流しても同じ結果になるように作ります（設計書 §7.1）。
- 起こし直しの前に plist の `JOB_PLIST_KEYS` の鍵（`ProcessType`）を揃えること（#576。`docs/design/issue-576.md` §2.4、`tools/deploy/deploy_host.py` の `align_plist_keys`）は、launchd を畳んだ action（`switchOver`・`rollback`）の中にあり、モデルの外です。揃える値は `deploy.py` を流すチェックアウトの定数で決まり、版に結びつかないので、`rollback` で版を戻しても plist は戻しません。揃える処理は何度流しても同じ結果になり、揃えられなくても起こし直しは続けるので、action の結果（`serving`）は変わりません。
- 後の確認の「確認できず」（prod-check の終了コード 2）の再試行は、何も変えない手順として畳み、期限の結果だけを `verify` で表します。
- 途中で落ちて再開する経路（設計書 §7.1 の表）と、リンクの向き先として受け入れる版の表（設計書 §7.3）は、モデルに入っていません。モデルの action は、落ちずに最後まで進んだ手順だけを表します。
- `rollback` は、止める・DB を移す・退避を戻す・リンクを付け替える・起こす、を1手に畳んでいます。`stopAndBackup` と `switchOver` も同じく複数の手順を畳んでいます。「どの action も持続する変数だけを読む」という説明は、こうした合成した手順の途中の状態（たとえば DB を移したがまだ戻していない状態）を覆いません。途中の状態は、設計書 §7.1 の表と、実装の単体の試験で確かめます。
- `launchctl bootout` は、ジョブが終わるのを待たずに戻ります（`docs/design/issue-583.md` §2.1.2）。実装はジョブが launchd から消えるまで待つことで、`stopAndBackup` の畳み方（止まってから退避する）と `rollback` の畳み方（止めてから DB を移す）を保ちます。待ちそのものはモデルの外です。
- 付け替えの前（段 `Ready` と、リンクが戻し先を指す `Stopped`）でプロセスの中の例外が出たときに、前の版を起こし直して `Idle` に戻す手当て（`docs/design/issue-583.md` §3.3）は、上の「途中で落ちて再開する経路」と同じくモデルの外にあり、単体の試験（`tools/deploy/deploy_test.py` の `DeployTest`）で確かめます。行き着く `Idle` は、`current` が確認済みの前の版を指し、その版が動いているので、`settledVerified` を満たします。
- 反映の前の確認に e2e を含めることは、モデルの `preflight` がすでに `checkPasses` と同じ述語（`envOk`）で表しています。直す前の実装は e2e を外していて、そのぶんモデルより弱く、e2e の環境の崩れについては W01（前の確認を外す）と同じこと（無駄な戻しと人への引き渡し）が起きていました（`docs/design/issue-583.md` §2.2）。
- `Halted` を抜ける `resolve` はモデルの外です（モデルの `Halted` は終わりの段で、出る action はありません）。`Halted` で `run` を流すと、実装は報告に `resolve` の手順を書いて何もせずに終わります（`docs/design/issue-583.md` §5）。
- 機械の再起動やログインで、`RunAtLoad` がジョブを起こすことはモデルに入っていません（`serving` は手順の中でしか変わらない）。設計書 §7.1 の「再開のときジョブが動いていれば」の決まりは、モデルでは確かめていません。
- `activity-authority.json` はモデルの外です。戻しではこのファイルを戻さず、記録の形式の版（`RECORD_VERSION`）がいまの版と候補で違う反映は、反映の前の確認で断ります（設計書 §5.1・§6.2）。形式の版が違うまま戻すと前の版の backend が起動できないことは、モデルでは表していません。
- `noFalseReject` は、`fixed` では `checkPasses` の定義（版が健全で環境も健全なら合格）からほぼ恒真です。この不変条件は、今の prod-check の「main の展開」を写した I08 の変異に対する対照としてだけ意味があります。
- 版のディレクトリの `data` のリンクが欠けて空の DB で起きる場面（設計書 §4.2 の「版のディレクトリの確かめ」と「DB の本体の確かめ」）は、モデルに入っていません。
- 新しい版が DB を進めるのは、モデルでは起動のときの1回です。実際には、新しい版が動いている間に書いた行も退避から戻すときに失われます（設計書 §6.2）。モデルはこの失われる行を数えません。
