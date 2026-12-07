# issue #583 設計：反映が本番を止める前の確かめと、段の扱いの3つの穴を直す

対象の issue：[j5ik2o/takt-dash#583](https://github.com/j5ik2o/takt-dash/issues/583)
照合基点：`3e5c290`（main。行番号はこのコミットのもの）
関連：[#573](https://github.com/j5ik2o/takt-dash/issues/573)（この反映で穴が見つかった）、[#302](https://github.com/j5ik2o/takt-dash/issues/302)（反映と戻しの設計。`docs/design/issue-302.md`）、[#576](https://github.com/j5ik2o/takt-dash/issues/576)

一次資料：
- 反映の手順：`tools/deploy/deploy.py`、`tools/deploy/deploy_engine.py`、`tools/deploy/deploy_host.py`、`tools/deploy/deploy_state.py`、`tools/deploy/deploy_migrate.py`
- 試験：`tools/deploy/deploy_test.py`、`tools/deploy/deploy_fakes.py`、`tools/deploy/deploy_mbt_test.py`
- backend の起こし直し：`scripts/deploy-backend.sh`
- prod-check：`tools/prod-check/prod_check.py`（`check_e2e`・`main`）
- モデル：`specs/quint/deploy-rollback/`（`deployRollback.qnt`・`README.md`）
- 2026-12-07 の反映の報告（読み取りだけ）：`~/local/takt-dash-releases/state/reports/20261207T130921Z.md`（run2）、`20261207T134443Z.md`（run3）、`20261207T143126Z.md`（`resolve`）、`20261207T144836Z.md`（その後の反映）
- `launchctl bootout` の実測：2026-12-08、この機械（macOS 27.2.1）で、使い捨てのラベル（`local.probe.issue583.*`）の LaunchAgent を一時ディレクトリの plist で起こして測った。本番のジョブには触っていない（§2.1.2）

この設計はコードと試験を変えません。直しは別の PR で行います。

---

## 1. 結論

| 穴 | 一次資料で分かった原因 | 推奨 |
| --- | --- | --- |
| 1. bootout の競合 | `launchctl bootout` は、ジョブが終わるのを待たずに戻る。止まりかけのジョブを「動いている」と見た `on_Stopped` が `Ready` へ戻し、止めと退避を 1 秒ほどの間に 18 回繰り返した。最後に、`print` と `bootout` の間にジョブが消えて `bootout` が 3（No such process）を返し、例外で止まった。止めた本番は起こされないまま残った | **bootout の成否を終了コードでなく、後の `launchctl print` で判定する**（ジョブが消えるまで待つ。消えていれば終了コードが 0 以外でも止まったとみなす。`restart_backend` もスクリプトの前にこの待つ `bootout` を流す）。**付け替えの前（`Ready`・`Stopped`）の失敗は、前の版を起こし直してから「やめた」で終える** |
| 2. e2e の依存の事前確認 | 反映の前の確認は軽い検査だけで、後の確認と戻したあとの確認は e2e まで求める。e2e の依存が無い環境では、前の確認が通り、後の確認が落ちて戻し、戻したあとの確認も落ちて `Halted` になった | **反映の前の確認を、後の確認と同じ判定（軽い検査に合格したら e2e も 1 回）にして、いまの版で流す** |
| 3. 前の段からの続き | `run` は段を言わずに続きから動く。`Halted` の `run` は、何も書かずに終了コード 3 で終わる（報告も残らない） | **`run` の始めに、段と「続きか、新しい反映か」を報告に書く。`Halted` では `resolve` の手順を案内して終わる**。`run` が自分で `resolve` することはしない |

issue に書かれた見立てと一次資料が合わない所が2つあります。直しの形が変わるので、先に書きます。

- 穴1の「`deploy-backend.sh` と同じく `launchctl print` で見てから `bootout`」は、`deploy_host.py:170-172` がすでにそうしています。それでも競合は起きました。`print` で見てからでは足りず、`bootout` のあとに消えるまで待つ必要があります（§2.1）。
- 穴3の「`Halted` で `run` を流し直すと前の段（`RollbackVerifying`）を再開する」は、コードとも報告とも合いません。`Halted` の `run` は何もせずに終わります（`deploy_engine.py:393-394`）。報告に残っているのは、run3 が run2 の残した `Ready` から、候補を選び直さずに続きを行ったことです（§2.3）。直しは「続きか新しい反映かを言う」と「`Halted` で案内する」の2つにします。

Quint の `.qnt` は変えません。3つの直しはどれも、モデルが1つの action に畳んでいる launchd の振る舞いか、モデルの外に置いた失敗と再開の経路か、すでにモデルが表している前の確認に実装を揃えることだからです。`specs/quint/deploy-rollback/README.md` の対応表と「見えないもの」を直します（§6）。

---

## 2. 今の仕組み

### 2.1 穴1：止め方（bootout）

#### 2.1.1 コード

- `RealHost.bootout`（`deploy_host.py:170-172`）は、`launchctl print` で読み込まれていれば `launchctl bootout` を `check=True` で流します。0 以外の終了コードは `CalledProcessError` になります。`bootout` のあとにジョブが消えたかどうかは見ません。
- `RealHost.job_running`（`deploy_host.py:167-168`）は、`launchctl print` の出力に `pid = <数>` の行があれば「動いている」とします。
- `Engine.on_Ready`（`deploy_engine.py:218-227`）は、Web、backend の順に `bootout` し（`JOBS_STOP_ORDER`、21 行）、すぐに DB を退避して段を `Stopped` にします。
- `Engine.on_Stopped`（`deploy_engine.py:273-292`）は、リンクがまだ `previous` を指していて、ジョブのどれかが動いていれば（`any_job_running`、253-254 行）、「前の版が動いている」として段を `Ready` に戻します（277-280 行）。これは、再起動のあとに `RunAtLoad` が前の版を起こした場合のための決まりです（`issue-302.md` §7.1 の表の `Stopped`）。待ちも回数の上限もありません。
- 付け替え（`swap_link`、284 行）より前の失敗のうち、手当てがあるのは「候補の版のディレクトリの確かめに落ちた」だけです（`fall_back_to_previous`、281-283 行と 294-306 行）。前の版を起こし直し、候補を捨てて `Idle` に戻し、`aborted` を返します。ほかの例外は `deploy.py:160-162` が受け、「予期しない失敗で止まりました。段はそのままです」と書いて終了コード 3 で終わります。止めたジョブは起こしません。
- `scripts/deploy-backend.sh:57-60` も、`print` で見てから `bootout` し、0 以外なら `die` します。57 行の注釈は「bootout は、ジョブが終わるまで待ってから戻る」と書いています。`issue-302.md` §4.3 の手順 2（193 行）も同じ前提です。
- `deploy_migrate.py:79` と `:116` も同じ `host.bootout` を使います。

#### 2.1.2 `bootout` は終わるのを待たない（実測）

使い捨ての LaunchAgent（SIGTERM を受けてから 3〜4 秒眠って終わるシェル）で、`bootout` の戻りと、そのあとの `print` と `bootout` を 0.5 秒ごとに見ました。

```
bootout rc=0 took 0.02s
t+0.5〜4.0s  print ok:  state = SIGTERMed; pid = 33381   ← bootout が戻ったあとも pid が見える
```

```
first rc=0
t=0.5〜3.5s  print=loaded  bootout rc=0                     ← 止まりかけの間の bootout は 0
t=4.0s〜     print=gone    bootout rc=3 Boot-out failed: 3: No such process
```

分かったことは3つです。

1. `bootout` は 0.02 秒で 0 を返し、そのあともジョブは `state = SIGTERMed` で pid を持ったまま `print` に出ます。`issue-302.md` §4.3 の手順 2 と `deploy-backend.sh:57` の前提は、この macOS では成り立ちません。
2. 止まりかけの間に `bootout` を流し直しても 0 が返ります。
3. ジョブが消えたあとの `bootout` は 3（No such process）を返します。`print` で読み込まれているのを見てから `bootout` するまでの間にジョブが消えると、この 3 になります。

#### 2.1.3 run2 で起きたこと（`20261207T130921Z.md`）

```
22:09:20 prod-check（期待 0bcc1cc、e2e なし）3 つの接続先とも 0       ← on_Built の前の確認に合格
22:09:20〜22:09:21 「Stopped で前の版が動いているので、止めて退避するところからやり直します」× 18 回
22:09:21 予期しない失敗で止まりました。段はそのままです:
         CalledProcessError(3, ['launchctl', 'bootout', 'gui/501/com.ideoplus.taktdash-backend'])
```

§2.1.2 の振る舞いで、この並びはすべて説明できます。

1. `on_Ready` の `bootout` は、すぐに 0 で戻る。退避して `Stopped` を書く。
2. `on_Stopped` の `job_running` は、止まりかけ（SIGTERMed）のジョブの pid を見て「動いている」と判定し、`Ready` へ戻す。
3. 1 と 2 を、ジョブが消えるまで繰り返す。1 回ごとに DB の退避も取り直す。backend がまだ終わる途中の DB を写していることになり、§4.3 の手順 3 の「止まったあとの DB を退避する」も守れていない。
4. ある回で、`print` が backend を見たあと、`bootout` の前に backend が消え、`bootout` が 3 を返す。`check=True` の例外が `deploy.py:160` まで上がり、段 `Ready` のまま終わる。Web も backend も止まったまま残り、本番の 3000 番が応答しなくなった。

run3 が 22:13:29 に同じ `Ready` から続きを行い、候補 `ea71cab` を起こしたことで、本番は応答を取り戻しました（§2.3）。

### 2.2 穴2：e2e の依存（前の確認と後の確認の差）

- `wait_until_pass`（`deploy_engine.py:69-76`）は、後の確認（`on_Verifying`）・戻したあとの確認（`on_RollbackVerifying`）・`resolve`（`deploy.py:131`）・`migrate`（`deploy_migrate.py:110`）のすべてで使われ、軽い検査に合格したら `with_e2e=True` でもう 1 回流し、両方が 0 のときだけ合格にします。
- 反映の前の確認 `on_Built`（`deploy_engine.py:205-216`）は、いまの版に `prod_check(current, with_e2e=False)` を 1 回流すだけです。e2e は流しません。
- `RealHost.prod_check`（`deploy_host.py:207-224`）は、`with_e2e` のときに最初の接続先だけへ `--with-e2e` を付けます。
- `prod_check.py` の `check_e2e`（300-317 行）は、`prod_check.py` 自身の場所から求めたリポジトリの根（`main` の 339 行）の `e2e/node_modules` が無ければ `UNKNOWN`（「e2e の依存が未導入です」）を返し、終了コードは 2（確認できず）になります（402-406 行）。`deploy.py` の `--prod-check`（47 行）で別のチェックアウトの `prod_check.py` を渡すと、その根の `e2e/` が使われます。
- `RealHost` の `with_e2e_deps`（`deploy_host.py:34`・`43`・`127-128`）は、`npm --prefix <版のディレクトリ>/e2e ci` を build に足す引数です。`make_host`（`deploy.py:63-67`）は渡さないので、いつも偽です。しかも入れる先は版のディレクトリで、prod-check が見る `e2e/` ではありません。使われておらず、使っても穴2を塞ぎません。
- `tools/deploy/README.md:20` は「先に `npm --prefix e2e ci` を流しておきます」と人の手順にしています。スクリプトは確かめません。
- `issue-302.md` §5.2（239 行）は「e2e の依存が無いときの確認できずも、不合格として扱う」と決めています。この決まりは変えません。

run3（`20261207T134443Z.md`）の並び：

```
22:17:04〜 軽い検査（期待 ea71cab）3 つとも 0、続く e2e あり が 2、を 30 秒おきに繰り返す
22:28:56   後の確認が期限までに合格しませんでした。前の版 0bcc1cc へ戻します
22:29〜    戻したあとの確認（期待 0bcc1cc）も、軽い検査に合格したあとの e2e あり が 2（15 回）
22:44:43   戻したあとの確認にも合格しませんでした。人へ渡します            ← Halted
```

報告の中に「e2e の依存が未導入です」が 29 回あります。e2e の依存が無いことは版によらない環境の崩れなのに、前の確認では見ていなかったので、健全な候補を戻し、健全な前の版でも戻したあとの確認に落ちて `Halted` まで進みました。23:31 の `resolve`（`20261207T143126Z.md`）では e2e が 0 になっていて、依存を入れたあとに通っています。

モデルとの関係：`deployRollback.qnt` の `preflight`（159-173 行）は `healthy.get(current) and envOk` で判定し、`verify` の `checkPasses`（72-73 行）は `healthy.get(v) and envOk` です。モデルでは、前の確認と後の確認は版を除いて同じ述語です。実装の前の確認は e2e を外したぶん弱く、モデルからずれていました。README 116 行は、W01（前の確認を外す変異）について「前の確認が防ぐのは、環境の崩れによる無駄な戻しと人への引き渡しです」と書いています。run3 の無駄な戻しと `Halted` は、まさにこの2つです。前の確認が e2e の環境の崩れを見ていなかったので、前の確認が無いのと同じことが e2e の分だけ起きました。

### 2.3 穴3：段の続きと `Halted`

- `deploy.py` の `run` は、状態ファイルを読んで（99 行）`Engine.run` を呼びます（138-140 行）。`Engine.run`（`deploy_engine.py:151-158`）は、始めるときの確かめ（`startup_problems`、130-143 行）のあと、状態ファイルの段の手順（`on_<段>`）から進めます。段が `Idle` でなければ、それは前の反映の続きです。続きであることも、どの段から始めるかも、報告に書きません。
- `on_Halted`（`deploy_engine.py:393-394`）は何もせずに `halted` を返し、終了コードは 3 です（`deploy.py:32`）。報告の行も書きません。`Report.write`（`deploy.py:80-82`）は行が無ければファイルを作らないので、`Halted` の `run` は標準出力にも `state/reports/` にも何も残しません。`build_world` の差し替えで段を `Halted` にして `command(run)` を流し、終了コード 3・報告の行 0・host の呼び出し 0 を確かめました。
- `Halted` から抜けるのは `resolve`（`deploy.py:127-137`）だけです。いまの版で `wait_until_pass` に合格したら段を `Idle` に戻します。`issue-302.md` §6.3（292-296 行）と §7.1 の表（`Halted`：何もせず、`resolve` を待つ）のとおりです。
- モデルの `step`（`deployRollback.qnt:269-277`）には、`Halted` から出る action がありません。`Halted` はモデルでは終わりの段です。

2026-12-07 の報告との照合：

- run2 は `Ready` で例外で終わりました（§2.1.3）。
- run3（`20261207T134443Z.md`、22:13:29〜22:44:43）には「候補:」の行がありません。`on_Idle` の候補選び（176 行）を通らず、run2 の残した `Ready` から、止める（読み込まれていないので飛ばす）・退避・付け替え・起動・後の確認・戻し・戻したあとの確認と進み、`Halted` で終わりました。操作した側からは新しい反映に見えても、実際は run2 の続きでした。
- 22:44 から 23:31 の `resolve` までの報告はありません。`Halted` のまま `run` を流したのなら、上のとおり何も残らないので、報告からは確かめられません。issue の「`RollbackVerifying` を再開した」は、run3 が run2 の続きとして `RollbackVerifying` を通ったことを指していると読めます。
- 23:31 に `resolve` で `Idle` に戻し、そのあとの `run`（`20261207T144836Z.md`）は候補 `8969c30` を選び、後の確認に合格しました。

---

## 3. 穴1：止め方の直し

### 3.1 選択肢

| 案 | 中身 | 評価 |
| --- | --- | --- |
| A. 終了コード 3 だけを許す | `bootout` が 3 を返したら止まったとみなす | run2 の最後の例外は消えるが、`bootout` がすぐ戻ることは変わらない。`Ready`⇄`Stopped` の空回りと、止まりきる前の退避は残る。3 と文言に頼るのは、launchctl の版で変わりうる |
| B. **消えるまで待つ（推奨）** | `bootout` のあと、`launchctl print` が失敗する（ジョブが消える）まで待つ。成否は消えたかどうかで決め、`bootout` の終了コードは報告に書くだけにする | 空回り・止まりきる前の退避・3 の競合の3つを、同じ1つの決まりで消す。`issue-302.md` §4.3 の手順 2 が置いた前提（止まってから戻る）を、実装が自分で満たす |
| C. `on_Stopped` に待ちと回数の上限を足す | 「前の版が動いている」を見たら数秒待って見直し、N 回で諦める | 原因（`bootout` の後の状態を見ていない）は残り、`job_running` を使うほかの場所（`all_jobs_running` など）にも同じ待ちが要る |

B を採ります。issue の「No such process を返したら止まっているとみなして先へ進む」は、B に含まれます（消えていれば終了コードによらず止まったとみなす）。

### 3.2 `RealHost.bootout` の形

```python
BOOTOUT_POLL_SEC = 0.5
BOOTOUT_POLLS = 120  # 60 秒。backend の ExitTimeOut（25 秒、issue-302.md §4.3）を過ぎれば launchd が SIGKILL する

class JobStopFailed(Exception):
    """bootout のあとも、ジョブが launchd から消えない。"""

def bootout(self, job):
    """ジョブを止め、launchd から消えるまで待つ。読み込まれていなければ何もしない。

    bootout はジョブが終わるのを待たずに戻る（docs/design/issue-583.md §2.1.2）。成否は終了コードでなく、
    後の launchctl print で決める。止まりかけのジョブへの bootout は 0、消えたあとは 3 を返す。
    """
    if self._print(job) is None:
        return
    r = subprocess.run(["launchctl", "bootout", self._service(job)], capture_output=True, text=True)
    for _ in range(BOOTOUT_POLLS):
        if self._print(job) is None:
            break
        time.sleep(BOOTOUT_POLL_SEC)
    # 消えていたら（終了コードによらず）止まったとみなす。最後の待機のあとに消えた場合も、この最後の 1 回で見る。
    if self._print(job) is None:
        if r.returncode != 0:
            self.log("%s の bootout は %d を返しましたが、ジョブは消えています（止まったとみなします）"
                     % (self.labels[job], r.returncode))
        return
    raise JobStopFailed("%s が %d 秒たっても launchd から消えません（bootout の終了コード %d）"
                        % (self.labels[job], BOOTOUT_POLLS * BOOTOUT_POLL_SEC, r.returncode))
```

- 待つ回数は数で数えます（`time.monotonic` の期限にしない）。試験で `time.sleep` を差し替えたときに、終わらない繰り返しにならないためです。
- `restart_web`（`deploy_host.py:190`）は同じ `bootout` を呼ぶので、`bootstrap` の前に消えるのを待つようになります。今の `bootstrap` の 10 回の繰り返し（192-197 行）は、止まりかけのジョブへの `bootstrap` の失敗を拾っていたと読めます。残しておいて害はないので、変えません。
- `restart_backend`（`deploy_host.py:174-179`）は、今は plist を揃えたあとすぐに `deploy-backend.sh` を流し、止めるのはスクリプトに任せています。これを、`restart_web` の 190 行と同じく、停止の前にスクリプトが行う確かめ（Label・Program・codesign）をこちらでも行い、通ったら頭で `self.bootout("backend")`（待つ版）を呼び、それからスクリプトを流す形にします。理由は §3.4 です。スクリプトの確かめを `bootout` の後に残すと、確かめに落ちたときに backend が止まったまま残ります（§3.3 で `Halted` になりうる）。`_align_plist` が揃えるのは `JOB_PLIST_KEYS` の `ProcessType` だけで `Program` は揃えないので、Program の一致と codesign はスクリプトに任せず、こちらで確かめます。

```python
def restart_backend(self):
    self._align_plist("backend")
    # スクリプトが停止の前に行う確かめ（Label・Program・codesign）を、待つ bootout の前にこちらでも行う（restart_web の 185-189 行と同じ）。
    # どれかに落ちたら、backend を止めずにやめる（止めたまま確かめに落ちると、本番が止まったまま残る）。
    r = subprocess.run(["plutil", "-extract", "Label", "raw", "-o", "-", self.plists["backend"]],
                       capture_output=True, text=True)
    if r.returncode != 0 or r.stdout.strip() != self.labels["backend"]:
        self.log("backend の plist %s の Label が %s ではないので、起こし直しません"
                 % (self.plists["backend"], self.labels["backend"]))
        return False
    binary = os.path.join(self.layout.app_link, "target", "debug", "takt-dash-backend")
    r = subprocess.run(["plutil", "-extract", "Program", "raw", "-o", "-", self.plists["backend"]],
                       capture_output=True, text=True)
    program = r.stdout.strip() if r.returncode == 0 else ""
    if not program:
        r = subprocess.run(["plutil", "-extract", "ProgramArguments.0", "raw", "-o", "-", self.plists["backend"]],
                           capture_output=True, text=True)
        program = r.stdout.strip() if r.returncode == 0 else ""
    if program != binary or not self.codesign_ok(self.layout.app_link):
        self.log("backend の plist の実行ファイル %s か署名が、このチェックアウトのバイナリ %s と合いません。起こし直しません"
                 % (program, binary))
        return False
    # スクリプトの bootout は待たない（直す前の版のスクリプトかもしれない）。先に待つ bootout で消しておく（§3.4）。
    self.bootout("backend")
    script = os.path.join(self.layout.app_link, "scripts", "deploy-backend.sh")
    ...
```

- `migrate` の止めと戻し（`deploy_migrate.py:79`・`:116`）も、この直しで同じく待つようになります。
- これで `on_Ready` の退避は、ジョブが消えたあとに流れます（§4.3 の手順 3 のとおりになる）。`on_Stopped` の「前の版が動いている」は、再起動のあとの `RunAtLoad` か、人が起こした場合だけに起きます。空回りの上限は足しません。

### 3.3 付け替えの前の失敗で、前の版を起こし直す

`Ready` と、リンクがまだ `previous` を指す `Stopped` の間は、付け替えの前です。ここで例外が出たら、`fall_back_to_previous`（`deploy_engine.py:294-306`）と同じ手当てをします。片方だけ止まった・止まりかけの状態は、起こし直しの `restart_backend`・`restart_web` が頭で待つ `bootout` を呼ぶので（§3.2）、ここで別に止める必要はありません。前の版の版のディレクトリと DB の本体を確かめ、前の版を起こし直し、候補を捨てて `Idle` に戻し、`aborted` を返します。前の版も起きなければ（起こし直しが例外を出さずに失敗したら）`Halted` にします。

```python
def run(self):
    problems = self.startup_problems()
    ...
    outcome = "continue"
    while outcome == "continue":
        try:
            outcome = self.step()
        except (NeedsHuman, JobStopFailed):
            raise
        except Exception as e:  # 付け替えの前なら、本番を止めたままにしない（docs/design/issue-583.md §3.3）
            if not self.before_swap():
                raise
            outcome = self.restore_previous_before_swap(e)
    return outcome

def before_swap(self):
    s = self.state
    return s.phase in ("Ready", "Stopped") and self.layout.link_target_sha() == s.previous != s.cand

def restore_previous_before_swap(self, error):
    self.log("付け替えの前に失敗しました（段 %s: %r）。前の版 %s を起こし直して、反映をやめます"
             % (self.state.phase, error, self.state.previous))
    # 起こし直しの restart_backend・restart_web は、どちらも頭で待つ bootout を呼ぶ（§3.2）。
    return self.fall_back_to_previous()
```

`fall_back_to_previous` は、今は「候補の版のディレクトリの確かめに落ちました」の行を自分で書いています（295 行）。この行を呼び出し元（`on_Stopped` の 281-283 行）へ移し、`fall_back_to_previous` は理由を書かずに戻し先の確かめと起こし直しだけを行う形にします。

- 受ける例外を `Exception` 全体にするのは、run2 の失敗がまさに「予期しない」例外だったからです。種類を並べると、次の予期しない例外でまた本番を止めたまま終わります。
- `NeedsHuman` は受けません。`NeedsHuman` は「段を変えずに人へ渡す」というわざと出す知らせで、起こし直しで覆ってはいけません。付け替えの前に出るのは2か所です。`on_Ready` の「退避する DB がありません」（219-221 行）はジョブを止める前に出ます。`fall_back_to_previous` の「戻し先の確かめにも落ちました」（297-299 行）はジョブを止めたあとに出ますが、これは起こし直しの手当てそのものが出すもので、ここで受け直すと同じ確かめを繰り返すだけです。
- 起こし直しの中の `bootout` が `JobStopFailed` を出したら（ジョブが 60 秒たっても消えない）、それは `run` の外へ上がり、`deploy.py:160` が 3 で終わります。launchd が止められないジョブを、スクリプトが起こし直すことはできないためです。`JobStopFailed` は `NeedsHuman` と同じく受けないので、`on_Stopped` が `fall_back_to_previous` を呼び、その中の起こし直しの `bootout` が `JobStopFailed` を出した場合も、付け替えの前の手当てを二度繰り返しません（60 秒待ちを二度しません）。
- 起こし直したあとの終了コードは今の `fall_back_to_previous` と同じ 2（`aborted`）です。`deploy.py:14-15` と `tools/deploy/README.md:18` の「2 = 反映をやめた。本番には触っていない」は、今でも `fall_back_to_previous` で外れています。「2 = 反映をやめた。本番の稼働状態は経路による（起こし直した経路なら前の版で動く、preflight の失敗ならジョブに触れていない）。稼働状態は報告と `status` で別途確かめる」に直します。preflight の失敗も 2（`aborted`）を返すので、2 を「前の版で動いている」とは書かないようにします。
- 起こし直しそのものが例外で落ちたら（`JobStopFailed` など）、今どおり `deploy.py:160` が受けて 3 で終わり、段はそのままです（`Halted` にはしません。上の「前の版も起きなければ `Halted`」は、例外ではなく `fall_back_to_previous` が前の版が起きないことを検出した場合です）。次の `run` が続きを行います（§5 で、それが続きであることを報告に書く）。
- 候補は `rejected` に入れません。落ちたのは候補のせいではないためで、`fall_back_to_previous` と同じです。

試験の差し替えの `Crash`（`deploy_fakes.py:14`）は今、2つの意味で使われています。ResumeTest（`deploy_test.py:310-428`）では「プロセスが死んだ」（再起動や kill。プロセスの中の手当ては走らない）、MigrateTest の `test_exception_midway_is_undone`（507 行）と `test_failed_bootout_is_undone`（532 行）では「コマンドが失敗した」（`migrate` の `except Exception` が受けて元へ戻す）です。上の `run` が `Exception` を受けると、ResumeTest の `("bootout", 1)`・`("bootout", 2)` が「死んだあとの再開」でなく「失敗したので起こし直して `Idle`」になり、試験の意味が変わります。そこで2つに分けます。

- `Crash(BaseException)`：プロセスが死んだことを写す。`crash_at` が投げる。`except Exception` で受けられないので、プロセスの中の手当ては走らない（本物の kill と同じ）。
- `HostFailure(Exception)`：外のコマンドが失敗したことを写す。新しい `fail_at` が投げる。

MigrateTest の 2 つは `fail_at` に移します。`migrate` が受けるのは本物でも「失敗」で、「死」ではないからです。

### 3.4 `scripts/deploy-backend.sh`

`deploy-backend.sh:58-60` も、3.2 と同じ形（`bootout` の終了コードを見ず、`print` が失敗するまで 0.5 秒おきに最大 60 秒待つ。消えなければ `die`）に直し、57 行の注釈を直します。同じ PR に入れます。

`restart_backend`（`deploy_host.py:174-179`）が流すのは、リンクの先の版のスクリプト（`app_link/scripts/deploy-backend.sh`）です。戻しと 3.3 の起こし直しでは、直す前の古い版のスクリプトが流れることがあります。古いスクリプトが読み込み済みの backend に出会うと、`print` と `bootout` の間に消えて 3 で `die` するか、SIGTERMed の間の `bootstrap` が 10 回で尽きて失敗し、戻しなら `Halted` になります。

今のエンジンでは、`restart_backend` の前に待つ `bootout` が入らない経路が2つあり、そこでは backend が読み込まれたままスクリプトに届きます。

- `on_Stopped` でリンクが `cand` を指すときの再開（`deploy_engine.py:285`）。`issue-302.md` §4.3 の手順 5 と 6 の間で落ちた場合で、`all_jobs_running` が偽（たとえば backend は起き、Web は起きていない）なら、backend が動いたまま `start_jobs` から `restart_backend` へ進みます。
- `on_RollingBack` で `restored` が真かつリンクが `previous` を指すときの再開。336 行の条件で 338-339 行の `bootout` を飛ばし、344 行の `start_jobs` へ進みます。ResumeTest の戻しの `("restart_web", 2)` がこの経路です（前の版の backend を起こしたあと、Web で落ちる）。

そこで、スクリプトに止めを任せず、`restart_backend` の頭で待つ `bootout` を呼びます（§3.2）。これで、どの経路から呼ばれても、スクリプトに届く前に backend は launchd から消えていて、スクリプトの `print` は失敗し、スクリプトの `bootout` は流れません。古い版のスクリプトでも同じです。スクリプトそのものの直しが効くのは、手で流すときです。あわせて、スクリプトが停止の前に確かめる Label・Program・codesign は、`restart_backend` が `bootout` の前に同じく確かめます（§3.2）。確かめを `bootout` の後に残すと、確かめに落ちたときに backend が止まったまま残るためです。

### 3.5 試験（先に落ちる試験を書いてから直す）

`RealHostTest`（`deploy_test.py:624-716`）の差し替えは `subprocess.run` を `CompletedProcess` を返す関数に替えるので、`check=True` でも例外になりません。「`bootout` が 3 を返す偽の launchctl」をそのまま書くと、今のコードでも通ってしまい、先に落ちる試験になりません。偽の `subprocess.run` は、`check=True` を受けて 0 以外なら `CalledProcessError` を投げるようにします。

先に書いて、今のコードで落ちることを確かめる試験：

1. `test_bootout_that_returns_no_such_process_after_the_job_is_gone`：`_print` は [読み込み済み, None]、`launchctl bootout` は 3（`check=True` なら例外）。`bootout("backend")` が例外を出さずに戻ること。今のコードでは `CalledProcessError` で落ちる。
2. `test_bootout_waits_until_the_job_is_gone`：`_print` は [読み込み済み, SIGTERMed の pid, SIGTERMed の pid, None]、`bootout` は 0。戻るまでに `_print` を 4 回呼ぶこと。今のコードでは 1 回で戻るので落ちる。
3. `test_bootout_that_never_goes_away_raises`：`_print` がずっと読み込み済み。`JobStopFailed` になり、`time.sleep` を `BOOTOUT_POLLS` 回呼ぶこと。
4. `DeployTest.test_failure_before_swap_restarts_the_previous_version`（`FakeHost`）：`fail_at["bootout"] = 2`（Web を止め、backend の止めで失敗）。`run` が `aborted` を返し、段は `Idle`、`cand` は空、Web と backend が前の版で動き、候補の版のディレクトリが無いこと。今のコードでは `HostFailure` が上がって落ちる。
5. 同じく、`on_Ready` の退避で失敗（`backup_dbs` を `OSError` に差し替え）、リンクが `previous` を指す `Stopped` での失敗、の2つ。
6. 前の版も起きない（`start_fail` に前の版を入れる）と `Halted` になること。
7. `RealHostTest.test_restart_backend_boots_out_a_loaded_backend_before_the_script`：`_print` は [読み込み済み, SIGTERMed の pid, None]。`subprocess.run` の呼び出しが `plutil`（Label の確かめ）→ `plutil`（Program の確かめ）→ `codesign` → `launchctl bootout` → `deploy-backend.sh` の順で、スクリプトの前に `_print` を 3 回呼ぶ（消えるまで待つ）こと。今のコードではスクリプトだけが呼ばれるので落ちる。
8. `RealHostTest.test_restart_backend_refuses_a_plist_with_another_label`：plist の Label が `self.labels["backend"]` と違うとき、`bootout` もスクリプトも呼ばずに `False` を返すこと（`test_restart_web_refuses_a_plist_with_another_label` の backend 版）。
9. `RealHostTest.test_restart_backend_refuses_a_plist_with_another_program_or_bad_signature`：plist の `Program` がバイナリと違うとき、または `codesign -v` が失敗するとき、`bootout` もスクリプトも呼ばずに `False` を返すこと。

直す既存の試験：

- `test_restart_web_boots_out_a_loaded_job_first`（690 行）：`_print` の並びが ["loaded", RUNNING, RUNNING] で、`bootout` のあとに消えるのを待つ分の `None` が無い。["loaded", None, RUNNING, RUNNING] にする。
- `test_restart_web_refuses_a_plist_with_another_label`：最初の `_print` は "loaded" だが、plist の Label が違うので `restart_web` は 187-189 行で `bootout` の前に戻る。変えなくてよい。
- `test_restart_web_retries_bootstrap`・`test_restart_web_rejects_a_changed_pid_or_an_exit`・`RestartAlignsPlistTest.test_restart_web_aligns_before_bootstrap`：最初の `_print` が `None`（読み込まれていない）なので `bootout` の待ちに入らず、変えなくてよい。
- `RestartAlignsPlistTest.test_restart_backend_aligns_before_the_script`・`test_restart_continues_when_the_plist_cannot_be_aligned`（933-947 行）：`_print` を差し替えていないので、`restart_backend` の頭の `bootout` が偽の `subprocess.run` で `launchctl print` を流し、終了コード 0 を「読み込み済み」と読んで待ちから抜けられなくなる（`JobStopFailed`）。`_print` を `None` に差し替え、スクリプトの呼び出しが 1 回であることは今どおり確かめる。
- ResumeTest の `CRASH_POINTS`（311-312 行）の `bootout` の 2 つは、`Crash` を `BaseException` にすることで今の意味（死んだあとの再開）のまま通る。
- MigrateTest の 2 つは `fail_at` に移す（3.3）。

---

## 4. 穴2：e2e の依存の直し

### 4.1 選択肢

| 案 | 中身 | 評価 |
| --- | --- | --- |
| A. **前の確認を後の確認と同じ判定にする（推奨）** | `on_Built` で、いまの版に「軽い検査、合格したら e2e も 1 回」を流す（`wait_until_pass` の 1 回分） | 本物の判定そのものを、止める前に流す。依存の有無だけでなく、Chrome が起きない・e2e の作り（`npm run test:prod`）が壊れた・接続先に届かない、も同じく止める前に見つかる。モデルの `preflight` と同じ述語になる。増えるのは e2e の 1 回（2026-12-07 23:48 の合格で約 12 秒） |
| B. `e2e/node_modules` の有無を見る | `RealHost` に `e2e_ready()` を足し、`on_Built`（か build の前）で見る | 速く、build の前にも置ける。しかし `e2e/` の場所は `prod_check.py` が自分の場所から決める（`--prod-check` で変えられる）ので、その知識を `deploy_host` に写すことになる。依存はあるが動かない場合は見つからない |
| C. 依存を自動で入れる | 前の確認の前に `npm --prefix e2e ci` を流す | `deploy.py` を流すチェックアウトを、断りなく書き換える。`npm ci` は `node_modules` を消してから入れ直すので重く、ネットワークにも頼る。`with_e2e_deps` と同じく、入れる先を取り違えやすい |
| D. e2e を反映の条件から外す・確認できずを合格にする | — | 課題の条件で採らない（`issue-302.md` §5.2 の決まりを守る） |

A を採ります。

- 前の確認が問うのは「後の確認が落ちたとき、それが候補のせいだと言えるか」です（`issue-302.md` §5.1、222-223 行）。後の確認が e2e まで求める以上、前の確認も e2e まで求めないと、この問いに答えられません。run3 はその抜けで起きました。
- 前の確認に落ちたときは、今どおり候補のディレクトリを捨て、ジョブには触らず、終了コード 2 で終わります（`on_Built`、209-214 行）。報告には prod-check の出力（`deploy_host.py:219-221`）が入るので、「e2e の依存が未導入です（npm --prefix e2e ci が必要）」がそのまま人に見えます。
- B は採りません。build（約 30 分）の前に見つけられる利点はありますが、依存の欠けは A の報告で一度直せば繰り返さず、そのたびに無駄になる build の時間より、判定を2か所に持つ害のほうが大きいためです。

### 4.2 実装の形

```python
def passes_once(host, sha):
    """軽い検査に合格したら e2e も1回流す（issue-302.md §5.2）。反映の前の確認と後の確認で同じ判定を使う。"""
    return host.prod_check(sha, with_e2e=False) == 0 and host.prod_check(sha, with_e2e=True) == 0

def wait_until_pass(host, sha, deadline, interval):
    while True:
        if passes_once(host, sha):
            return True
        ...
```

`on_Built` は `rc = host.prod_check(current, with_e2e=False)` と `rc != 0` の判定を、`if not passes_once(host, current):` に替えます（`passes_once` は bool を返すので、`rc = passes_once(...)` と書くと成功の `True` が `0` と等しくないため中止され、失敗の `False` が先へ進んでしまいます）。理由の文は「いまの版の prod-check（e2e を含む）に合格しませんでした」にします。どちらの呼び出しの終了コードかは、prod-check の出力が報告に残るので、文では分けません。

あわせて、使われていない `with_e2e_deps`（`deploy_host.py:34`・`43`・`127-128`）を消します。入れる先が違い、残すと「依存は build が入れる」と読み違えるもとになります。`tools/deploy/README.md:20` は「`npm --prefix e2e ci` を流していないと、反映の前の確認で止まります」と書き直します。

### 4.3 試験

- `FakeHost.prod_check`（`deploy_fakes.py:169-173`）は `with_e2e` を見ず、2 を返しません。`e2e_ok = True` の知らせを足し、偽のときは `with_e2e=True` の呼び出しだけが 2 を返すようにします。既定が真なので、MBT（`deploy_mbt_test.py`）と既存の試験は変わりません。
- 先に書いて、今のコードで落ちることを確かめる試験：`DeployTest.test_missing_e2e_deps_stops_before_touching_production`。`e2e_ok = False` で `run` を流し、`aborted` を返し、`bootout` を呼ばず、段は `Idle`、候補の版のディレクトリが無いこと。今のコードでは前の確認を通って止めてしまうので落ちる。
- `test_preflight_failure_does_not_touch_jobs`（208 行）は変えずに通る。
- ResumeTest の `CRASH_POINTS`（311-312 行）は `prod_check` の呼び出しを数で指します。今は 1 回目が前の確認、2 回目が後の確認の最初の軽い検査です。前の確認が軽い検査と e2e の 2 回になると、`("prod_check", 2)` は前の確認の e2e を指すようになり、試験は通ったまま「後の確認の途中で落ちる」を確かめなくなります。`("prod_check", 3)` を足して、後の確認の途中で落ちる場合を残します（`test_crash_anywhere_on_rollback_converges` も同じ一覧を使うので、両方に効く）。`deploy_test.py` で `prod_check` を数で指す所は、ほかにありません。

---

## 5. 穴3：段の続きと `Halted` の直し

### 5.1 選択肢

| 案 | 中身 | 評価 |
| --- | --- | --- |
| A. **段を言う・`Halted` で案内する（推奨）** | `run` の始めに、段と「続きか、新しい反映か」を報告に書く。`Halted` では、何が要るか（`resolve`）を書いて 3 で終わる | 段の扱いは変えず、見えなかったことを見えるようにするだけ。報告が必ず残る |
| B. `run` が `Halted` を自分で `resolve` する | `Halted` なら `resolve` と同じ確かめをして、通れば `Idle` から新しい反映へ進む | `Halted` は人が原因を調べるための止まりです（`issue-302.md` §6.3）。2026-12-07 の原因（e2e の依存）は人が直すまで続くもので、自動で抜けても次の反映でまた戻して `Halted` になる。モデルでも `Halted` は終わりの段で、出る action を足すと `.qnt`・MBT・`mutants.sh` の手直しが要る |
| C. `run --fresh` で途中の段を捨てる | 状態ファイルを `Idle` にして新しい反映を始める | `Stopped` や `RollingBack` の途中（本番が止まっている、DB を移した途中）を捨てると、本番を壊したまま進む。続きを行う今の決まり（`issue-302.md` §7.1）を崩す |

A を採ります。

### 5.2 実装の形

`Halted` 以外の段では、`Engine.run` の始めに 1 行書きます。`Halted` では、`run` の始め（`startup_problems` の確かめより前）に案内を書きます（返り値は今どおり `halted`、終了コードは 3）。

| 段 | 書く所 | 書く文 |
| --- | --- | --- |
| `Idle` | `run` の始め | 「段 Idle から新しい反映を始めます（いまの版 `<current>`）」 |
| ほかの段（`Halted` を除く） | `run` の始め | 「前の反映の続きを、段 `<段>` から行います（新しい反映ではありません。候補 `<cand>`）」 |
| `Halted` | `run` の始め（`startup_problems` の前） | 「段 Halted です（戻し先 `<previous>` で止まっています）。新しい反映は始めません。原因を直してから `deploy.py --base-url … resolve` で Idle に戻し、run を流し直してください」 |

- `run` の始めの行を `startup_problems` の確かめより前に書くと、「手で直した本番か、途中の状態が表と合いません」の `NeedsHuman`（`deploy_engine.py:152-154`）で止まったときにも、報告に段が残ります。全段で前に書きます。`Halted` ではこれが必須です（`on_Halted` は `startup_problems` の後でしか呼ばれないため、そこに案内を書くと、`Halted` で DB が欠けているなどの `NeedsHuman` に先に止められて案内に届きません）。
- 続きの行には `候補 <cand>` だけを書きます。`<previous>` を「戻し先」と書くと、`previous` は `Ready` に入るとき（`on_Built` の 215 行）に初めて動いている版で埋まるので、`Building`・`Built` では前の反映の値（または空）のままです。どの段でも正しいのは `cand`（この反映が扱う版）だけで、動いている版は `status` とリンクで確かめられます。
- これで `Report.write` に行が必ずあるので、どの `run` も `state/reports/` に報告を残します。
- `status`（`deploy.py:113-116`）は今のままで、段を見るのに使えます。
- 続きを行う段の扱い（`issue-302.md` §7.1 の表）は変えません。期限を過ぎた `Verifying`・`RollbackVerifying` の続きが 1 回の確認で決まることも今どおりです。

### 5.3 試験

- `CommandTest` に、段ごとの最初の報告の行を確かめる試験を足す（`Idle`・`Ready`・`Halted`）。`Halted` では終了コード 3、報告に `resolve` の案内があり、`bootout` を呼ばないこと。今のコードでは `Halted` で行が 1 つも無いので落ちる。

---

## 6. Quint（`specs/quint/deploy-rollback`）

`.qnt` は変えません。`mutants.sh`・`deployRollback_test.qnt`・`deploy_mbt_test.py` も変えません。README の説明だけを直します。

| 直し | モデルとの関係 | README で直すこと |
| --- | --- | --- |
| 穴1 `bootout` の待ち | `stopAndBackup`（`deployRollback.qnt:175-186`）は止めと退避を 1 手に畳み、`serving' = NONE` にしてから `backup' = db` を取る。実装の `bootout` が終わるのを待たなかったので、実装はこの action の後の状態（止まってから退避）を満たしていなかった。直したあとの実装は満たす | 対応表の「`stopAndBackup`・`switchOver`・`rollback` の起動と停止」の行（README 39 行、右の列は `launchctl bootout` と「ジョブの起こし直し」）に、`bootout` のあと `launchctl print` でジョブが消えるまで待つこと、`restart_backend` もスクリプトの前に同じく待つことを書く。「見えないもの」の launchd の行に、`bootout` がすぐ戻ること、実装はジョブが消えるまで待つことで `stopAndBackup`・`rollback` の畳み方を保つこと、を足す |
| 穴1 付け替えの前の失敗で起こし直す | 途中で落ちる・失敗する経路は、モデルの外に置いている（README「見えないもの」の「途中で落ちて再開する経路」）。今の `fall_back_to_previous` も外。直したあとに行き着く `Idle` は、`current` が確認済みの前の版を指し、その版が動いているので、`settledVerified` を満たす | 「見えないもの」に、付け替えの前の失敗は前の版を起こし直して `Idle` に戻ること、モデルの外で単体の試験が確かめること、を足す |
| 穴2 前の確認に e2e | モデルの `preflight`（159-173 行）と `checkPasses`（72-73 行）は、版を除けば同じ述語（`envOk`）。実装はこれに揃う。e2e の依存の有無は版によらない環境で、`envOk` に入る | 対応表の `healthy.get(v) and envOk` の行に、前の確認もいまの版に同じ判定（軽い検査と e2e）を流すことを書く |
| 穴3 段を言う・`Halted` で案内 | `Halted` から出る action は無い（`step`、269-277 行）。`run` の振る舞い（何もせず終わる）は変えず、報告の文を足すだけ。`resolve` はモデルの外のまま | 「見えないもの」に、`Halted` を抜ける `resolve` がモデルの外であることを書く |

モデルを変えない理由をまとめます。穴1で新しく決めるのは「launchd の1つの呼び出しの後の状態を確かめる」ことと「モデルの外の失敗の経路」で、モデルの粒度（手順を1つの action に畳む）の下にあります。付け替えの前の失敗を action として足すには、`stopAndBackup` を止めと退避に分け、落ちる手を入れることになり、README が意図して外した「途中で落ちる経路」をモデルへ入れる別の仕事になります。穴2は実装をモデルへ近づける直しで、穴3は段の遷移を変えません。

---

## 7. 直す文書

- `docs/design/issue-302.md` §4.3 の手順 2（193 行）：「`bootout` はジョブが終わるまで待つ」を、「`bootout` は終わるのを待たずに戻るので、`launchctl print` でジョブが消えるまで待つ（上限 60 秒）。消えていれば `bootout` の終了コードによらず止まったとみなす」に直す。§5.1 に「前の確認も、後の確認と同じく軽い検査と e2e を流す」を足す。§6.3・§7.1 の `Halted` の行に、`run` が案内を書くことを足す。§4.3 の手順 4 のあとに、付け替えの前の失敗で前の版を起こし直すことを足す。§4.3 の「ジョブの起こし直し」の backend の段落に、`restart_backend` がスクリプトの前に待つ `bootout` を流すことを足す。§7.1 の 319 行「`Ready` と `Stopped` と `RollingBack` で落ちると、ジョブが止まったままになります」を、「付け替えの前（`Ready`、リンクが `previous` を指す `Stopped`）でプロセスの中の例外が出たときは、前の版を起こし直して `Idle` に戻す（§3.3）。ジョブが止まったまま残るのは、付け替えの前にプロセスが死んだとき（kill・再起動・Ctrl-C などのシグナル）と、付け替えのあと（リンクが `cand` を指す `Stopped`、`RollingBack`）で落ちたときだけ」に直す。
- `scripts/deploy-backend.sh:57`：注釈を直す（§3.4）。
- `tools/deploy/deploy.py:14-15`・`tools/deploy/README.md:18`：終了コード 2 の説明（§3.3）。
- `tools/deploy/README.md:20`：e2e の依存の説明（§4.2）。
- `specs/quint/deploy-rollback/README.md`：§6 の表のとおり。

---

## 8. 確かめ方

1. §3.5・§4.3・§5.3 の新しい試験を先に書き、今のコードで落ちることを確かめてから直す。
2. `python3 tools/deploy/deploy_test.py`（照合基点で 78 件が通ることを確かめた）と、`QUINT_BIN=node_modules/.bin/quint python3 tools/deploy/deploy_mbt_test.py`（`heavy-queue run --` で包む）が通ること。
3. 本番に入れる前に、使い捨てのラベルの LaunchAgent（§2.1.2 と同じ作り）で、直した `RealHost.bootout` が SIGTERMed の間は待ち、消えたら戻ること、`deploy-backend.sh` も同じことを確かめる。
4. 本番での反映で、報告の最初の行に段が出ること、`bootout` から最初の合格までの止まった時間を報告から読む。

## 9. 残ること

- `on_Stopped` の「前の版が動いている」の空回りには、回数の上限を足していません。`bootout` が消えるまで待つので、空回りが起きるのは、止めてから付け替えるまでの間に外から前の版が起こされたときだけです。
- 付け替えのあと（`Stopped` でリンクが `cand`、`Verifying`、`RollingBack`）の例外は、今どおり段を残して 3 で終わります。ここで起こし直す版は段によって違い、`issue-302.md` §7.1 の表の続きに任せます。
- 付け替えの前に Ctrl-C（`KeyboardInterrupt`）や SIGTERM・SIGHUP で止めると、今どおり本番は止まったまま次の `run` を待ちます。`KeyboardInterrupt` は `BaseException` なので §3.3 の `except Exception` に入らず、SIGTERM・SIGHUP は Python の既定ではそもそも例外にならずにプロセスを終えます。これは残すと決めます。理由は2つです。人がわざと止めたのに、60 秒まで待つ `bootout` と起こし直しを続けるのは、止めた意図に反します。また、`KeyboardInterrupt` だけを受けても SIGTERM・SIGHUP は受けられず、扱いがシグナルごとにばらつきます。止めたあとの `run` は §5 のとおり「前の反映の続きを、段 `Ready`（か `Stopped`）から行います」と報告に書いて続きを行うので、止まったままであることは次の `run` で見えます。
- `Halted` に入るきっかけを報告や通知でどう知らせるかは、自動で動かすきっかけ（`issue-302.md` §11）と一緒に決めます。
- 前の確認の e2e は、build（約 30 分）のあとに 1 回だけ流します。e2e がたまたま落ちると、その build は捨てることになります（`on_Built` が候補のディレクトリを消す）。後の確認と違って流し直しを入れないのは、前の確認が「いま落ちている本番か」を問うもので（`issue-302.md` §5.1）、流し直して通るまで待つと、落ちかけの本番を止めることになるためです。たまたまの落ちが続くなら、e2e 自体を直します。
