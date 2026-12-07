# issue #576 設計：高負荷のときに Web の応答を延ばす旧来の3要因を直す

対象の issue：[j5ik2o/takt-dash#576](https://github.com/j5ik2o/takt-dash/issues/576)
照合基点：`50af650`
関連：[#574](https://github.com/j5ik2o/takt-dash/issues/574)（切り分け）、[#302](https://github.com/j5ik2o/takt-dash/issues/302)（反映の手順。設計は `docs/design/issue-302.md`）、[#181](https://github.com/j5ik2o/takt-dash/issues/181)（snapshot の永続化。設計は `docs/design/issue-181.md`）、[#40](https://github.com/j5ik2o/takt-dash/issues/40)（読みを減らす PR。設計は `docs/design/issue-40.md`）、[#309](https://github.com/j5ik2o/takt-dash/issues/309)（Web が前に読めた詳細を残す）

3つの要因は、どれも旧版（`25bab17`）でも同じ挙動です。回帰の修正ではなく、新しい bug の修正として扱います。

一次資料（行番号は `50af650` のもの）：

- 要因1：`tools/deploy/deploy_host.py`（`DEFAULT_LABELS`・`default_plists`・`restart_backend`・`restart_web`）、`tools/deploy/deploy_engine.py:259-270`（`start_jobs`）、`tools/deploy/deploy_migrate.py:108・129`、`scripts/deploy-backend.sh`、`docs/design/issue-302.md` §4.1・§4.3・§6.1・§7.1・§10、本番の plist（2026-12-07 に `plutil -extract` で鍵を1つずつ読んだだけ。環境変数の値は読んでいない）
- 要因2：`backend/src/mcp/http.rs`（`establish_wait`・`establish`・`exchange`・`send`・`ensure_session`・`tools_call`・`call_once`・`call_tool`）、`backend/src/grpc/mod.rs:94-100・503-516`、`backend/src/grpc/run_detail.rs:47-62・204-229・284-302`、`backend/src/grpc/resolve.rs:118-122・181-206`、`backend/src/grpc/lanes.rs:66`、`backend/src/poller.rs:44・658`、`backend/src/mcp/tools/mod.rs:551-575`、`frontend/web/src/components/run-detail-loader.tsx`
- 要因3：`backend/src/snapshot_store.rs`、`backend/src/model.rs:440-456`（`TerminalReads`）、`backend/src/mcp/tools/previous.rs:54-69`（`is_unchanged_terminal_goal`）、`backend/src/mcp/tools/notifications.rs:22-118`、`backend/src/mcp/tools/scoped.rs:232-258・534-600`、`backend/src/mcp/tools/mod.rs:230-237`、`backend/src/poller_cycle.rs:154-181・392-435`、`backend/src/poller.rs:730-742`（`forget_answered_terminal_questions`）、`backend/src/grpc/writes.rs:117-121・198-201`、`backend/src/store.rs:226-234・277-300・398-407`、`backend/src/poller_gh.rs:179・198`
- Quint：`specs/quint/poller-tiers/`、`specs/quint/state-persistence/`、`specs/quint/run-detail-deadline/`、`specs/quint/mcp-http-session/`、`specs/quint/backend-shutdown-deadline/`、`specs/quint/deploy-rollback/`

---

## 1. 結論

| 要因 | 方針 |
| --- | --- |
| 1. launchd の Background の優先度 | plist の全体はリポジトリに入れず、**揃えたい鍵（`ProcessType = Standard`）だけをリポジトリに持ち、#302 の反映の手順の「ジョブの起こし直し」で plist をその値に揃えてから `bootstrap` する**。揃える処理は何度流しても同じ結果になる。版の戻しでは plist を戻さない。plist の戻し方は §2.7 に書き、PR の本文へ写す |
| 2. run 詳細の二重の期限 | **1 回の道具の呼び出し（`tools_call`）の全体に、1 つの絶対期限をかける**。期限は呼び出しの始めに `now + request_timeout` で決め、セッションの確立の待ち・送信・応答の先頭・本文・送り直し・作り直しのすべてがこの時刻で打ち切られる。1 回の呼び出しは 15 秒で終わる（今は 1 往復だけで 30 秒近く）。run 詳細は、期限を過ぎたら今ある分類つきのエラーをすぐ返し、Web は #309 の仕組みで前に読めた内容を出す。backend に新しい写しは作らない |
| 3. `terminal_reads` が永続化されない | **案A を採る**。`terminal_reads` のうち `questions` と `notification_counts` を snapshot の同じ行に残し、起動時に戻す。`notifications`（終わったゴールで通知を読めた集合）は残さない。再起動の後の最初の周期は、終わったゴールの通知を件数の比べで確かめ、件数が同じなら呼び出し無しで引き継ぎ、違えば読み直す（§4.3）。`tasks_key`・`goals_key` は今までどおり残さない。snapshot の版（`SNAPSHOT_SCHEMA_VERSION`）は上げず、`terminations` と同じく `#[serde(default)]` の欄として足す。復元のとき、未回答の質問を持つゴールは `questions` に戻さない（§4.5） |

Quint は、どの `.qnt` も直しません。要因3 の再起動の遷移を poller-tiers に足すことも考えましたが、守りたい性質（件数の記録と通知が同じ snapshot から来る）は、1 つの行を 1 回で書くという作りで決まり、遷移の順では決まりません。poller-tiers は MBT（`backend/src/poller_tiers_mbt_tests.rs`）につながっていて、遷移を足すとドライバにも再起動を作る必要があります。それに見合う検出力が無いので、README の「含めていないもの」と前提に書き足し、Rust の試験で確かめます。要因2 で直す `http.rs` は MBT のドライバ `backend/src/mcp/registry_mbt_tests.rs` が実物を通すので、B の PR ではこのドライバを流し直します（§5）。

PR は 3 つに分けます（§6）。要因1 の PR は単独でマージして単独で反映し、前後の測り（元帥の条件(2)）が優先度の変化だけを見るようにします。

---

## 2. 要因1：launchd の Background の優先度

### 2.1 今の状態

- 本番の plist は `~/Library/LaunchAgents/com.ideoplus.taktdash-backend.plist` と `com.ideoplus.taktdash-web.plist` で、**リポジトリの中に元はありません**。`git grep ProcessType` は 0 件です。リポジトリにあるのはラベルとパスの組み立て（`tools/deploy/deploy_host.py:16-21` の `DEFAULT_LABELS`・`default_plists`）と、`README.md` の takt-mcp の plist の例だけです。
- #302 の設計は「plist を書き換えない」ことを前提にしています（`docs/design/issue-302.md` §4.1 の「plist を書き換えないので、移行（§10）のときに plist の差分が出ない」）。今回、この前提を変えます（§2.8）。
- 2026-12-07 に、鍵を1つずつ読んで確かめた値です。

  | ジョブ | `ProcessType` | `Nice` | pid | `ps -o pri=` |
  | --- | --- | --- | --- | --- |
  | `com.ideoplus.taktdash-backend` | `Background` | なし | 97087 | 4 |
  | `com.ideoplus.taktdash-web` | `Background` | なし | 98937 | 4 |
  | `com.ideoplus.taktdash-mcp-http-single`（takt-mcp の HTTP） | なし | なし | 2309 | 20 |

- plist には環境変数（`TAKTDASH_ACTIVITY_AUTHORITY_PATH` など）が入っています。全体をリポジトリへ写すと値まで入るので、写しません。

### 2.2 方針：揃えたい鍵だけをリポジトリに持つ

`tools/deploy/deploy_host.py` に、ジョブごとの揃えたい鍵を定数で持ちます。

```python
# launchd の plist で、反映のたびに揃える鍵（#576）。ほかの鍵には触らない。
JOB_PLIST_KEYS = {
    "backend": {"ProcessType": "Standard"},
    "web": {"ProcessType": "Standard"},
}
```

PR の本文には、「plist の全体ではなく、揃える鍵（`JOB_PLIST_KEYS`）だけをリポジトリに持つ」と明記します。元帥の条件(2)「plist の変更は PR でリポジトリに入れ」をこの形で満たします。**この読み方は元帥が承認済みです（2026-12-07）。** 環境変数の値をリポジトリに入れない判断も、あわせて承認されました。承認には、次の追加条件が 3 つ付いています。どれも、すでにこの設計にある手順で満たします。

| 追加条件 | 設計の中の対応 |
| --- | --- |
| (1) 揃える前の plist を日時つきで控えに取り、戻し方（控えを戻して `bootstrap` し直す）を PR の本文に書く | 下の手順 4 の退避（`backup_dir/<UTC>-<ラベル>.plist`）と、§2.7 の戻し方。§2.7 は PR の本文へ写す |
| (2) `plistlib` で揃えるのは `JOB_PLIST_KEYS` の鍵だけで、ほかの鍵と値を変えていないことを、揃える前後の差分で試験に示す | §2.5 の 1 つ目の試験。揃える前と後の plist を辞書として比べ、差分が `JOB_PLIST_KEYS` の鍵だけであることを確かめる |
| (3) 反映の後、`ProcessType` が `Standard` になったことと、前後の応答時間を #576 に残す | §2.6 の `plutil -extract ProcessType` と応答時間の測り。確かめは、environment を出す `launchctl print` ではなく、`plutil -extract ProcessType` と `launchctl list` の pid 列で行う |

揃える処理は、モジュールの関数 `align_plist_keys(plist_path, label, keys, backup_dir, log)` にします。

1. Python の `plistlib` で plist を読む。`plistlib.load` は形を見分けて読むが、どちらの形だったかは返さない。そこで、ファイルの先頭が `bplist00` なら `plistlib.FMT_BINARY`、そうでなければ `plistlib.FMT_XML` として、書くときの形を決めておく。
2. 読んだ plist の `Label` が `label`（期待のラベル）と同じことを確かめる。違えば、書かずに偽を返す。今の `restart_web` は Label が違えば起こし直さずにやめ（`deploy_host.py:169-174`）、`deploy-backend.sh` も Label が違えば止まる（:35-36）。照合より前に書くと、取り違えた別のジョブの plist を書き換えてから照合に落ちるので、書く前にここで確かめる。
3. 鍵の値がすべて `keys` と同じなら、何もせずに「変更なし」を返す。
4. 違う鍵があれば、元の plist を `backup_dir/<UTC>-<ラベル>.plist` へ退避する。退避も一時ファイルに書いてから `os.replace` で置き換え、`shutil.copystat` で権限と時刻を元に合わせる（`shutil.copy2` と同じ結果）。途中で失敗しても、不完全な退避が最終の名前で残らないようにするため（PR #578 のレビュー）。
5. 鍵を書き換え、同じディレクトリの一時ファイルへ 1 で決めた形・`sort_keys=False` で書き（一時ファイルは書く前から 0600 で作る。plist には環境変数が入るため）、`shutil.copymode` で権限を合わせて、`os.replace` で置き換える。一時ファイルは `~/Library/LaunchAgents` に作ることになるので、名前を `.plist` で終わらせない（例：`.<元の名前>.tmp-<pid>`）。途中で落ちて残っても、ログインのときに launchd が読み込まないようにするため。
6. 報告とログには、ジョブ名・鍵の名前・前と後の値だけを書く。ほかの鍵の値（環境変数を含む）は出さない。
7. 読めない・書けないなどで失敗したら、警告をログと報告に書き、plist は触る前のまま（一時ファイルは消す）で偽を返す。

`plutil` ではなく `plistlib` を使うのは、Linux の CI でも同じ関数を試験できるからです。

`backup_dir` は `state/backups/launchd/`（#302 の置き場 `~/local/takt-dash-releases/state/backups/` の下）にします。DB の退避（`state/backups/<UTC>-<SHA>/`）とは分けます。plist の退避は版ではなくジョブに結びつくためです。

### 2.3 `Standard` にする根拠

- 元帥の裁定は `Standard` です（[issue のコメント](https://github.com/j5ik2o/takt-dash/issues/576#issuecomment-7474901340)）。
- `man launchd.plist` の `ProcessType` の説明では、`Standard` は「equivalent to no ProcessType being set」、つまり書かないのと同じ扱いです。また、書かないときについて「If left unspecified, the system will apply light resource limits to the job, throttling its CPU usage and I/O bandwidth」とあります。`Standard`（＝指定なし）でも CPU と I/O に軽い絞りがかかり、`Background` はそれより強く絞ります。本番の pri 4 はこの `Background` の結果です。
- 条件(1)（確認済み）：youtube-build の TAKT の daemon は launchd のジョブではなく（plist を持たない）、`ProcessType` の絞りを受けません。`Standard` にした takt-dash は軽い絞りを受けるので、youtube-build の daemon より上にはなりません。軽い絞りの分、むしろ下になります。
- 反映の後の pri の値は約束しません。`ProcessType` を持たない takt-mcp の HTTP のジョブは、2026-12-07 の観測で pri 20 でした。上の man の記述どおり、指定なし（＝`Standard`）のジョブにも軽い絞りがかかるので、シェルの 31 と同じ値になるとは限りません。元帥の裁定のコメントの「Standard（pri 31）」も、man の上では保証されません。反映の後に `ps -o pri=` で測り、値をそのまま issue に残します（§2.6）。どちらの値でも、条件(1)の「youtube-build より上にならない」は変わりません。
- takt-mcp の HTTP のジョブはすでに `ProcessType` を持たないので、今回は触りません。

### 2.4 反映の手順への入れ方

揃える処理は、#302 の「ジョブの起こし直し」（`docs/design/issue-302.md` §4.3 の末尾）の最初の手順として、`RealHost.restart_backend`（`deploy_host.py:161-165`）と `RealHost.restart_web`（`deploy_host.py:167-188`）の頭で呼びます。Label の照合は `align_plist_keys` の中で書く前に行うので（§2.2 の手順 2）、頭で呼んでも別のジョブの plist は書き換えません。

- 起こし直しの手順は、「0. plist の鍵を揃える → 1. 読み込まれていれば `bootout` → 2. `bootstrap`（plist を読み直す）→ 3. 3 秒の確かめ」になります。backend の 1〜3 は今までどおり `scripts/deploy-backend.sh --skip-build` が行います。`bootstrap` が plist を読み直すことは `README.md`（「backend を反映する」の最後の項目）にあり、揃えた値はこの `bootstrap` で効きます。
- 揃えるのに失敗しても、起こし直しは続けます。plist は触る前のまま（`Background`）なので、ジョブは今までどおり動きます。優先度の調整のために本番を止めたり戻したりしないためです。報告に失敗を書き、担当が次の反映の前に直します。
- 起こし直しは、切り替え（§4.3 の手順 5、`deploy_engine.py:259-270` の `start_jobs`）、戻し（§6.1）、移行（§10、`deploy_migrate.py:108・129`）のすべてで同じ関数を通ります。起こし直しを通る経路では揃います。ただし、再開のときにジョブがすでに動いていれば、`on_Stopped` は起こし直しません（`deploy_engine.py:285` の `if not self.all_jobs_running() and not self.start_jobs()`、issue-302 §7.1 の「動いていればそのまま」）。この場合は揃わず、次の反映で揃います。plist は `Background` のままで `bootstrap` もしていないので、動いているジョブと plist は食い違いません。この取りこぼしは、§2.6 の後の測りの `plutil -extract ProcessType` が見つけます。
- 何度流しても結果が同じなので、§7.1 の「途中で落ちて再開する」表は変わりません。揃えたあとに落ちても、再開した起こし直しは「変更なし」で通ります。
- 版の戻しでは plist を戻しません。揃える鍵は、`deploy.py` を流すチェックアウトの定数で決まり、反映する版のコードとは関係しないためです。前の版へ戻しても `Standard` のままです。
- `deploy.py` を流すチェックアウトに、この PR が入っている必要があります。PR をマージしたあと、担当が `deploy.py` を流すチェックアウトを main に進めてから反映します。
- 手で流す `scripts/deploy-backend.sh`（README の「backend を反映する」）は plist を揃えません。揃えるのは `deploy.py` の経路だけです。

### 2.5 試験

`tools/deploy/deploy_test.py` に、一時ディレクトリの plist を使う試験を足します。本物の `~/Library/LaunchAgents` と launchd には触りません。

- `Background` の XML の plist を `Standard` に揃え、揃える前と後の plist を `plistlib` で辞書として読んで比べると、値が変わった鍵が `JOB_PLIST_KEYS` の鍵（`ProcessType`）だけで、ほかの鍵と値（ダミーの `EnvironmentVariables` を含む）は足されも消されも変わりもしないこと（元帥の追加条件(2)）。あわせて、退避が1つでき、退避の中身が揃える前の plist と同じで、権限が同じであること。
- バイナリの plist でも、揃えたあとがバイナリのままであること。
- すでに `Standard` なら、ファイルの更新時刻が変わらず、退避ができないこと。
- 2 回流すと、2 回目は「変更なし」になること。
- 壊れた plist（読めない）では偽を返し、元のファイルが残り、一時ファイルが残らないこと。
- plist の `Label` が期待のラベルと違えば、書かずに偽を返し、ファイルも退避も変わらないこと。
- 一時ファイルの名前が `.plist` で終わらないこと（書き込みの途中で失敗させて確かめる）。
- ログと報告に、ダミーの環境変数の値が出ないこと。

`deploy_fakes.FakeHost` の `restart_backend`・`restart_web` は鍵を扱わないので、変えません。`deploy_mbt_test.py` と Quint のモデルも変えません（§5）。

### 2.6 反映の前後の測り（元帥の条件(2)）

**測るのは中将です。** 実装の PR がマージされたあと、本番で次の順に行い、結果を [#576](https://github.com/j5ik2o/takt-dash/issues/576) のコメントに残します。

1. 前の測り（`Background` のまま、要因1 の PR を反映する前）。本番が A の直前の main（今なら `50af650`。`0bcc1cc` との差は deploy と prod-check だけで、backend と Web の実行時の差は無い）で動いていて、進行中の反映が片づいている状態でとる。
2. 要因1 の PR だけを含む main を、#302 の手順（`tools/deploy/deploy.py run`）で反映する。要因2・3 の PR はまだ反映しない（§6）。反映そのものは負荷の低い窓（heavy-queue の独占の札を取り、queue の外の重い処理も止めた窓）で流し、負荷は測りのときだけかける。高い負荷の下で反映すると、後の確認（`check_cycles`）に落ちて自動で戻りうるうえ、反映の build が負荷を足して、前と後で負荷がそろわなくなるため。
3. 後の測り（`Standard`）。再起動の後の最初の周期は避ける。要因3 が入るまでは、その周期が約 285 回の呼び出しで takt-mcp に負荷をかけ、優先度と関係ない遅れが混じるため。

A をマージしてから後の測りまでの間は、main にほかの実行時の変更（backend・Web のコード）を入れません（§6 で止めている B・C だけでなく、ほかの PR も）。仕組みで止める手段は無いので、中将が運用で止めます。

測るもの（前と後で同じ条件にする）：

- 負荷：同じ build（heavy-queue を通した `cargo build` など）を流している最中に測り、そのときの `sysctl -n vm.loadavg` を一緒に残す。heavy-queue の外の重い処理は止めておく（issue の「運用面」）。
- `/` の応答時間：`curl -s -o /dev/null -w '%{time_total}\n' http://127.0.0.1:3000/` を 10 回。LAN と VPN の接続先にも 1 回ずつ流し、どちらも応答することを確かめる（`curl` に `-v`・`-i`・`--trace` は付けない）。
- build 中の Web の止まり：build の間、1 秒ごとに `/` を取り、最大の応答時間と、5 秒を超えた回数を残す。
- 優先度：pid を `launchctl list | awk '$3=="<ラベル>"{print $1}'` で取り、`ps -o pri= -p <pid>` を backend と web で取る。`launchctl print` はジョブの environment も出すので、手で流す測りでは使わない。
- plist の値：`plutil -extract ProcessType raw -o - <plist>` で、2 つのジョブが `Standard` になったこと（§2.4 の再開の取りこぼしもここで見つかる）。これと応答時間の前後の値を #576 に残すことが、元帥の追加条件(3)に当たる。ジョブの確かめは `launchctl print` を使わず、この `plutil -extract` と `launchctl list` の pid 列で行う。

合否の目安：同じ負荷のときの `/` の 10 回の中央値と、build 中の最大の応答時間を、前と後で比べます。#574 の比べで、同じ負荷でシェルから起こした写しは 0.14 秒以下でした。後の測りがそれに近づかず、build 中の止まりも十分に縮まらなければ（たとえば pri が 20 前後のままで、heavy-queue から起こした build の 31 より下にいる場合）、`Interactive` や `Nice` へ進めることを元帥へ上げ直します。`Standard` の外へ進めるのは新しい裁定が要るので、設計の中では決めません。

### 2.7 戻し方（元帥の条件(3)。PR の本文へ写す）

急いで戻すとき（担当が行う。オーナーには叩かせない）：

1. `~/local/takt-dash-releases/state/backups/launchd/` にある、いちばん新しい `<UTC>-com.ideoplus.taktdash-backend.plist` と `<UTC>-com.ideoplus.taktdash-web.plist` を、それぞれ日時を除いた名前の `~/Library/LaunchAgents/com.ideoplus.taktdash-backend.plist` と `~/Library/LaunchAgents/com.ideoplus.taktdash-web.plist` へ写して置き換える（退避の名前のまま写すと、`bootstrap` が読む plist は `Standard` のまま残る）。退避が見つからないときは、`plutil -replace ProcessType -string Background <plist>` で鍵だけを戻す。
2. web、backend の順に止めて読み直す。
   - backend：`~/local/takt-dash-app/scripts/deploy-backend.sh --label com.ideoplus.taktdash-backend --skip-build`（`bootout` と `bootstrap` と 3 秒の確かめを行う）。
   - web：`launchctl bootout gui/$(id -u)/com.ideoplus.taktdash-web` のあと `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.ideoplus.taktdash-web.plist`。`kickstart -k` は使わない（#402。`kickstart` は plist を読み直さない）。
3. pid を `launchctl list | awk '$3=="<ラベル>"{print $1}'` で取り、`ps -o pri= -p <pid>` が 4 に戻ったこと、`/` が 127.0.0.1・LAN・VPN のすべてで応答することを確かめる。

1〜3 だけでは、次の反映で `deploy.py` がまた `Standard` に揃えます。続けて、`JOB_PLIST_KEYS` の値を `Background` にする PR（または要因1 の PR の revert）を main に入れてから、次の反映を流します。値を `Background` にする PR なら、反映の手順が plist を `Background` に揃えるので、1〜3 を手で行わずに戻すこともできます。

### 2.8 直す文書

- `docs/design/issue-302.md` §4.1：「plist を書き換えない」を、「plist は `JOB_PLIST_KEYS` の鍵だけを起こし直しの前に揃える。ほかの鍵（`ProgramArguments`・`WorkingDirectory`・ログのパス・環境変数）は書き換えない」に直す。§4.3 の「ジョブの起こし直し」に手順 0 を足す。
- `tools/deploy/README.md`：揃える鍵、退避の場所、§2.7 の戻し方。
- `specs/quint/deploy-rollback/README.md` の「見えないもの」：起こし直しの前に plist の鍵を揃えること、戻しでは plist を戻さないことは、モデルの外（launchd を畳んだ action の中）である。

---

## 3. 要因2：run 詳細の二重の期限

### 3.1 期限が二重にかかっている所

`backend/src/mcp/http.rs` の `SessionInner::send`（309-367 行）が、1 回の往復に 2 つの期限を別々にかけています。

| 行 | 期限 | 内容 |
| --- | --- | --- |
| 318-320 | `timeout(request_timeout, self.client.request(request))` | 応答の先頭（状態と `Mcp-Session-Id`）を受け取るまで |
| 347-349 | `timeout(request_timeout, read_body(response.into_body()))` | 先頭を受け取ったあと、本文を読み切るまで |

2 つ目の期限は、1 つ目が終わった時点から新しく数え始めます。そのため、1 回の往復は最大で `2 × request_timeout` かかります。run 詳細の HTTP の読みは `request_timeout = READ_TIMEOUT = 15 秒`（`grpc/mod.rs:94`、`grpc/resolve.rs:122`）なので、1 往復で 30 秒近くまで延びます。

この往復を、次の所が何回か重ねます。

| 所 | 行 | 往復の数（最大） |
| --- | --- | --- |
| `establish`（セッションの確立） | 175-218 | `initialize`（192 行）と `notifications/initialized`（210 行）の 2 往復。失敗したときは `close_unsaved` の DELETE（`CLOSE_TIMEOUT` = 5 秒）が続く |
| `establish_wait`（確立の鍵を待つ上限） | 170-172 | `request_timeout × 4 + CLOSE_TIMEOUT`。説明（167-169 行）にあるとおり、「1 往復は `request_timeout` を 2 回まで使う」ことを前提にした値 |
| `ensure_session` | 485-499 | 確立を別のタスクで走らせ、その終わりを期限なしで待つ |
| `tools_call` | 516-569 | `ensure_session` → `call_once`（1 往復）。接続の失敗（`Io`・`NotSent`。`connection_failed`、838-840 行）なら読みだけ同じセッションで 1 回送り直す（530-539 行）。セッションの失効（-32001・-32002、または読みの素の 404）なら、セッションを捨てて `ensure_session` からやり直し、もう 1 回送る（559-567 行）。時間切れ（`Timeout`）は送り直さない |

### 3.2 37 秒に届く経路

run 詳細（`GetRunDetail`）の遠回りの経路（保存場所から読めない run）は、`fill_from_takt_get_run`（`grpc/run_detail.rs:284-302`）から `ReadSource::read_remote_run_detail`（`grpc/resolve.rs:181-206`）を通り、`takt_get_run` を順に呼びます。本体（stepLogs のページが続けばページごとに 1 回、`mcp/tools/mod.rs:551-575`）、view instructions、本体にタスク本文が無ければ view task です。全体は `RUN_DETAIL_BUDGET`（45 秒、`grpc/mod.rs:99`）と、申告された期限の短い方で打ち切られます（`grpc/mod.rs:503-516` と `run_detail.rs:213-229`）。

コードから、24〜37 秒になりうる経路は次のとおりです（T = 15 秒）。

1. **遅い往復が 1 つ**：応答の先頭が T の手前で届き、本文がさらに T の手前まで続く。1 回の呼び出しで 2T 近く（30 秒近く）。残りの呼び出しが数秒かかれば 37 秒になる。
2. **確立と遅い往復**：セッションが無い（期限切れや takt-mcp の再起動の後）と、`ensure_session` の確立（最大 4T）のあとに呼び出しの往復（最大 2T）が続く。確立に 7 秒、往復に 30 秒近くで 37 秒になる。
3. **接続の失敗の送り直し**：往復が `Io` で落ちるまでの時間に、送り直しの往復（最大 2T）が足される。
4. **失効からの作り直し**：404 を受けるまでの往復、確立の 2 往復、再試行の往復が続く。

どの経路でも、全体は 45 秒の総上限で止まります。#574 の観測（23.70・12.97・26.15・31.81・36.89・23.96 秒）は、どれも 45 秒の内側で、1 回の呼び出しが 15 秒を超えたものと合います。ログには呼び出しごとの段の時間が無いので、どの経路だったかは決められません。

### 3.3 方針：呼び出しごとに 1 つの絶対期限

1. `tools_call` の始めに `let deadline = tokio::time::Instant::now() + self.request_timeout;` を決める。`call_tool`（787-817 行）の許可（poller の `Semaphore`）を取ったあとなので、許可の待ちは期限に入らない。今も許可の待ちは期限の外です。
2. `exchange` と `send` は、`request_timeout: Duration` に加えて `deadline: Instant` を受け取り（`send` は 504 の扱い（340-345 行）と時間切れの文面で秒数も使うため、秒数は残す）、応答の先頭（318 行）と本文（347 行）の両方を `tokio::time::timeout_at(deadline, …)` で包む。**2 つの段を別々に包み、同じ時刻を当てます。** 往復の全体を 1 つの `timeout` で包むと、本文の段で時間切れになったときに `Reply.session_id` を失い、`establish` の `close_unsaved` が使い捨てのセッションを閉じられなくなります。
3. `ensure_session` は、確立のタスクの `JoinHandle` を `timeout_at(deadline, …)` で待つ。期限が来たら `TransportError::NotSentTimeout` を返す（道具はまだ送っていないことと、期限切れの両方を保つ。今の 494-495 行と同じ分類）。確立のタスクは止めずに最後まで走らせ、作り終えたセッションを保存する（今の 482-484 行の説明のとおり）。
4. 確立のタスクの中は、往復ごとに `Instant::now() + request_timeout` を期限にする。確立は呼び出し元と切り離されているので、呼び出し元の期限は当てない。確立の全体は `2 × request_timeout + CLOSE_TIMEOUT` が上限になるので、`establish_wait` を `request_timeout * 2 + CLOSE_TIMEOUT` に直し、167-169 行の説明も直す。
5. 送り直し（530-539 行）と作り直し（559-567 行）も同じ `deadline` を使う。送り直す前にすでに期限を過ぎていれば、送らずに最初の失敗をそのまま返す（`Io` なら結果不明のまま）。作り直しの確立が期限に達したら `NotSentTimeout`。
6. 時間切れの文面（`TransportError::Timeout(secs)`）の秒数は、今までどおり `request_timeout.as_secs()` にする。504 の扱い（335-345 行）も同じ。
7. 書き込みの前の接続の確かめ `connect`（479-481 行）も、呼び出しと同じく `now + request_timeout` を期限にして `ensure_session` を待つ。

`timeout_at` は内側の future を先に poll するので、期限ちょうどに届いた応答は受け取れます（`run_detail.rs` の `within_budget` と同じ）。

### 3.4 直したあとの上限

T = `request_timeout`（run 詳細と書き込みは `READ_TIMEOUT` = 15 秒、poller は `READ_TIMEOUT_SECONDS` = 15 秒）。

| 層 | 今 | 直したあと |
| --- | --- | --- |
| 1 往復（`send`） | 2T（30 秒） | T（15 秒）。呼び出しの期限の残りまで |
| 1 回の呼び出し（`tools_call`。確立の待ち・送り直し・作り直しを含む）※1 | 決まった上限なし（確立の待ち 4T + 5 秒、往復 2T、送り直し 2T、作り直し 4T + 2T が重なりうる） | T（15 秒） |
| 確立の鍵を持つ間（呼び出しから切り離されたタスクの中）※2 | 4T + 5 秒（65 秒） | 2T + 5 秒（35 秒） |
| `GetRunDetail` の遠回りの経路 | min(申告の期限, 45 秒)。1 回の呼び出しで 30 秒近く使いうる | min(申告の期限, 45 秒) は変えない。呼び出しは 1 回 15 秒まで |

※1 `tools_call` 1 回の値です。画面からの書き込みは、`connect`（`grpc/lanes.rs:86`）のあとに呼び出しを送り、`connect` と `tools_call` がそれぞれ `now + T` の期限を持つので、書き込みの操作の全体は最大で 2T になります。実際には `connect` が確立を済ませるので、`tools_call` の中の確立の待ちはすぐ終わります。

※2 鍵を持つ間の上限です。鍵を待つ側のタスクは、鍵を `establish_wait`（2T + 5 秒）まで待ってから自分で確立することがあるので（176-178 行）、タスクの寿命は最大で 4T + 10 秒になりえます。呼び出し元は T で離れるので、画面の応答には響きません。

頁の応答は次のとおりになります。

- 呼び出しのどれかが 15 秒で終わらなければ、その呼び出しが 15 秒で時間切れになり、`remote_failure_status`（`run_detail.rs:91-99`）が DEADLINE_EXCEEDED（分類 `upstream-slow`）をすぐ返します。最初の呼び出しが詰まった場合は、約 15 秒で応答します（今は 30 秒近く）。
- 1 回の呼び出しが T を超えなくなります。呼び出しの数は、stepLogs のページが続けばページごとに増えうる（`mcp/tools/mod.rs:551-570`）ので 3 回とは限らず、全体は今までどおり 45 秒の総上限（`within_budget`）で止まります。45 秒まで延びるのは、どの呼び出しも 15 秒の手前で成功し続けた場合で、このときは、45 秒の内に終われば内容を返し、終わらなければ総上限に達した時点で DEADLINE_EXCEEDED を返します。`RUN_DETAIL_BUDGET`（45 秒）と Web の `RUN_DETAIL_DEADLINE_MS`（50 秒）は変えません。`3 × READ_TIMEOUT <= RUN_DETAIL_BUDGET` の検査（`grpc/mod.rs:100`）は、ページの無い 3 回の呼び出しについて、直したあとは実際の値として成り立ちます。今は 1 回の呼び出しが 2T を使えるので、名目の上でしか成り立っていません。

### 3.5 期限を過ぎた run 詳細の応答

- backend は、今と同じ分類つきのエラー（DEADLINE_EXCEEDED、`upstream-slow` または総上限の固定文）を返します。直したあとは、それが 1 回の呼び出しの期限（15 秒）で返ります。
- 「直近の写し」は Web がすでに持っています。`frontend/web/src/components/run-detail-loader.tsx` は、前に読めた run の詳細を覚え（`createLastLoaded`、26-27 行）、`BackendUnavailableError`（DEADLINE_EXCEEDED は `no-response`、`frontend/web/src/grpc/unary.ts:44`）のときは、同じ所属世代なら前の内容を出し、その上に通知を重ねます（#309）。
- backend に run 詳細の写しを新しく作ることはしません。状態ストアにあるのは run の要約（`RunEntry`）だけで、それで詳細を組むと、ステップの記録やログの末尾が無いのに揃ったものに見えます（`RunReadFailure::Missing` の経路は `logs_removed = true` で「残っていない」と表しますが、遠回りの時間切れは「残っていない」ではありません）。

### 3.6 ほかの呼び出し元への影響

`send` と `tools_call` は、run 詳細のほかに poller の定期の読み（`poller.rs:658`）と、画面からの書き込み（`grpc/lanes.rs:66`）も通ります。

- 書き込み：失敗の分類は変えません。確立の期限切れは `NotSentTimeout`（送っていない）、送ったあとの期限切れは `Timeout`（結果不明）のままです。書き込みは `Io` で送り直さない（`retry_on_io_error = false`）ことも変えません。冪等キーの台帳（`specs/quint/decision-write-retry/`）が見る分類は変わりません。
- poller：今は 15〜30 秒かかって成功していた呼び出しが、15 秒で時間切れになります。補助の読みは前回の値へ縮退し（`degrades_to_previous`）、主の読みの時間切れは周期を詰まりとして扱い、待ちを空けます（`poller-tiers` の `backoffRespected`）。どちらも設計どおりの扱いですが、高い負荷の下では時間切れの数が増えます。時間切れが目立って増えたら、二重の期限には戻さず、poller の `READ_TIMEOUT_SECONDS` の値を上げることを別に検討します。
- 確立が T を超える負荷のとき：今は、呼び出し元が確立の終わりを期限なしで待ちます（491 行）。たとえば確立に 20 秒、往復に 10 秒かかる run 詳細は、今は 30 秒ほどで中身を返しますが、直したあとは、確立を待つ最初の呼び出しが必ず 15 秒で `NotSentTimeout` になり、DEADLINE_EXCEEDED を返します。確立はタスクの中で最後まで進むので、次の呼び出し（Web の再読み込みや次の周期）はそのセッションを使えます。takt-mcp の再起動の後や、backend の反映の直後の最初の周期で目立ちます。反映の直後のこの失敗は、#573 の「起動後の最初の成功より前の失敗は数えない」（`check_cycles`）が吸収します。
- 反映の後の確認：prod-check の `check_cycles`（`tools/prod-check/prod_check.py:183-210`）は、最初の成功のあとの直近の窓（40 サイクルか 60 分。`docs/design/issue-579.md`）のサイクルのうち `projects_failed == 0` の割合が 80% 未満なら不合格にします（`tool_timeouts` は数えて報告するだけ）。主の読みの時間切れはプロジェクトの失敗になるので、高い負荷の下で B を反映すると、後の確認に落ちて #302 の手順が前の版へ自動で戻すことがありえます。B の反映は負荷の低いとき（heavy-queue の独占の札を取り、queue の外の重い処理も止めた窓）に流し、反映の前後の `tool_timeouts` と `GetRunDetail` の時間を比べます（§6）。

### 3.7 試験

`backend/src/mcp/http.rs` のテスト（またはその隣のテストのファイル）に、先頭と本文の時間を操れる偽の HTTP サーバーで、次を足します。時計は `tokio::time::pause` で進めます。

- 先頭を T − 1 秒で返し、本文を止めると、呼び出しは T で `Timeout` を返す（今は 2T − 1 秒まで待つ）。
- `initialize` の応答を止めると、呼び出しは T で `NotSentTimeout` を返す。そのあと応答を流すと、確立のタスクがセッションを保存し、次の呼び出しは確立し直さずに送る。
- 1 回目が `Io` で落ちたあと、送り直しの往復が期限の残りで打ち切られる。期限を過ぎてから落ちたときは送り直さない。
- 404（-32001）のあと、作り直しと再試行が同じ期限の中に収まる。
- 書き込みの前の `connect` も、`request_timeout` で `NotSentTimeout` を返す。
- 本文の段で時間切れになった `initialize` の応答に `Mcp-Session-Id` があれば、`close_unsaved` が DELETE を送る（往復の全体を 1 つの `timeout` で包む誤りを捕まえる）。
- `establish_wait` が `2 × request_timeout + CLOSE_TIMEOUT` であること（確立の待ちが、先行する確立の成功より先に時間切れにならない）。
- 書き込み（`connect` のあとに `tools_call`）の全体が 2T を超えないこと。

---

## 4. 要因3：`terminal_reads` の永続化

### 4.1 今の仕組み

- 終わったゴール（`Completed`、または `execution_status == Aborted`。`previous.rs:44-46` の `is_terminal`）で、前回と状態が同じで、前回その状態で読めた項目は、読みを省きます（`previous.rs:54-69` の `is_unchanged_terminal_goal`）。判定は、前回の snapshot の `terminal_reads.questions`・`terminal_reads.notifications` を見ます。
  - 通知：`list_notifications`（`notifications.rs:22-52`）と `list_notifications_scoped`（`notifications.rs:59-118`）。終わっていないゴールでも、一覧の件数が `terminal_reads.notification_counts` と同じなら `takt_get_goal` を省きます（#40 の設計 2）。
  - 質問：`questions_phase`（`scoped.rs:232-258`）。
  - 省いたゴールは、前回の snapshot の通知と質問をそのまま引き継ぎます（`inherit_previous_notifications`、`prev_inquiries`）。
- 再起動の直後は `Poller.previous` が空で、読みの基準は復元した状態ストアの snapshot です（`poller_cycle.rs:174-181` の `read_baseline`）。その snapshot は `terminal_reads` を持ちません。`snapshot_store.rs` が `terminal_reads` を保存せず（5 行目の説明、`PersistedProjectSnapshotV1` は 285-294 行）、復元で `TerminalReads::default()` を入れる（631 行）ためです。
- そのため、再起動の直後の周期は、終わったゴールすべての通知と質問を読み直します（#574 の観測で、普段 56 回に対して初回 285 回。`takt_get_goal` 124 回、`takt_list_goal_questions` 125 回）。
- #181 は、`terminal_reads` を意図して保存していません。`docs/design/issue-181.md` の保存の表（108 行）は「`terminal_reads`（`tasks_key` / `goals_key` 等）… プロセス固有の一時ハンドル・導出キャッシュ」とし、§4.2（146 行）は、`read_baseline` が古い `tasks_key`・`goals_key` を使わないことを、空で復元する理由にしています。

### 4.2 案の比べ

| | 案A：残して戻す | 案B：初回の読み直しを数サイクルに分ける |
| --- | --- | --- |
| 初回の呼び出し | 普段の周期と同じ（終わったゴールは省く） | 1 周期あたりの上限まで。読み直しの総数は同じで、数周期に散らばる |
| 読み直さないゴールの見せ方 | 復元した snapshot の通知と質問（今の周期の間の引き継ぎと同じ） | 読み直すまでは、復元した snapshot の通知と質問。結局、復元した値をしばらく信じる |
| 新しく持つ状態 | 保存の欄が 1 つ（`questions` と `notification_counts`） | 「まだ読み直していないゴール」の集合、1 周期の上限、順番の決め方 |
| 再起動の特別扱い | 無くなる。再起動の後の周期が普段の周期と同じ規則で動く | 再起動の後だけの規則が増える |
| 版の変わり目（deploy） | 読みの形が変わったときに読み直させる手段が要る（§4.6） | 毎回読み直すので要らない |

**案A を採ります。** 案B も、読み直すまでは復元した値を出すので、信じる範囲は案A と変わりません。そのうえで、新しい状態と再起動の後だけの規則が増え、読み直しの総数も減りません。案A は、再起動の特別扱いを消し、再起動の後の周期を普段の周期と同じ規則で動かします。版の変わり目の読み直しは、§4.6 の版の数で残します。

### 4.3 保存する欄

`TerminalReads` の 5 つの欄のうち、2 つを保存します。

| 欄 | 保存 | 理由 |
| --- | --- | --- |
| `questions` | する | 読んだ質問（`inquiries`）と同じ snapshot から作られ、同じ行に入る。質問には件数が無いので、終わって状態が同じゴールの質問は、戻した記録で省く（下の前提） |
| `notification_counts` | する | 読んだ通知（`notifications`）と同じ snapshot から作られ、同じ行に入る。一覧の件数（`takt_list_goals` の `notificationCount`、`mcp/tools/mod.rs:302-313`）は毎周期読み直すので、止まっていた間に増えた通知は件数の違いで分かる |
| `notifications` | しない | 戻すと、終わったゴールの通知を件数も見ずに省く。`list_notifications_scoped` は `is_unchanged_terminal_goal` の枝（`notifications.rs:77-84`）を件数の比べ（86-97 行）より先に見るためです。戻さなければ、再起動の後の最初の周期は件数の比べに入り、件数が記録と同じなら呼び出し無しで前回の通知を引き継いで集合に戻し（`is_terminal` のとき）、違えば読み直す |
| `tasks_key` | しない | #181 の判断のまま。tasks.yaml の stat の鍵は速い段で `takt_list_tasks` を省くためのもので、再起動の後の初回は全部読み（`prev.is_none()`）なので使わない |
| `goals_key` | しない | 同上。`poller_gh.rs:100-101` の `key_changed` も、今と同じく再起動の後は鍵なしで動く |

**前提：終わって状態が同じゴールには、通知も質問も増えない。** この前提は今も、1 つのプロセスが動いている間ずっと置かれています。終わったゴールの通知と質問は、状態が変わらない限りプロセスの寿命の間は読み直しません（通知も、終わったゴールは件数を見ずに省く）。今は再起動の読み直しが、この前提の破れをたまたま直していました。記録を残すと、その直しが無くなるので、扱いを次のように決めます。

- 通知：`notifications` を残さないので、再起動の後の最初の周期で件数を確かめ、増えていれば読み直します。今より呼び出しは少なく、前提の破れのうち件数に出る分は今までどおり拾います。takt-mcp が一覧に `notificationCount` を返さないゴールは、件数で確かめられないので今までどおり読み直します。
- 質問：件数が無いので、前提のまま残します。止まっていた間に、終わったゴールへ新しい質問が付いても、状態が変わるまで読みません。これは、プロセスが動いている間に付いた質問と同じ扱いです。画面からの回答による変化は、§4.5 の 4 で拾います。

`PersistedProjectSnapshotV1`（`snapshot_store.rs:285-294`）に、`terminations` と同じく `#[serde(default)]` の欄を足します。ただし、**欄の型は `PersistedTerminalReadsV1` ではなく `Option<serde_json::Value>`（形を決めない JSON の値）にします。** `decode_row`（`snapshot_store.rs:272-278`）は行の JSON を `serde_json::from_str::<PersistedProjectSnapshotV1>` で 1 回で解析し、失敗すれば行ごと捨てて `Unread` にします（:203-210）。`#[serde(default)]` が受け止めるのは欄が無いときだけで、欄があって型が違う（`questions` が数、`notification_counts` の値が負数や文字列、`reads_version` が無い、など）と DTO 全体の解析が失敗します。欄を型つきで持つと、記録が壊れただけで行ごと捨てられ、§4.6 の版の数による互換（版を上げて欄の形を変えた版が書いた行を、前の版が読む場合）も、`reads_version` を見る前に解析が落ちて守れません。`Value` で持てば、DTO の解析は欄の中身に関係なく通り、記録の解釈は §4.5 の手順 3 で別に行えます。

```rust
#[derive(Debug, Serialize, Deserialize)]
struct PersistedProjectSnapshotV1 {
  goals:          Vec<PersistedGoalV1>,
  tasks:          Vec<PersistedTaskV1>,
  inquiries:      Vec<PersistedInquiryV1>,
  runs:           Vec<PersistedRunV1>,
  notifications:  Vec<PersistedNotificationV1>,
  #[serde(default)]
  terminations:   BTreeMap<String, PersistedGoalTerminationV1>,
  /// 終わったゴールの読みを省くための記録（#576）。中身は PersistedTerminalReadsV1 だが、
  /// 壊れた記録や形の違う版の記録で行ごと捨てないよう、形を決めずに受け取る。
  /// 無い行（#576 より前の版が書いた行）は None。
  #[serde(default)]
  terminal_reads: Option<serde_json::Value>,
}

/// terminal_reads の中身。復元では reads_version が今の版と同じときだけ、この形へ解析する。
#[derive(Debug, Serialize, Deserialize)]
struct PersistedTerminalReadsV1 {
  /// 読みの形の版（TERMINAL_READS_VERSION）。今の版と違えば戻さない。
  reads_version:       u32,
  questions:           Vec<String>,
  notification_counts: BTreeMap<String, u64>,
}
```

`from_domain` は、いつも `PersistedTerminalReadsV1`（`reads_version` は今の `TERMINAL_READS_VERSION`）を `serde_json::to_value` で値にして `Some(...)` に入れます。保存する snapshot は、今までどおり採用した `Poller.previous`（`poller_cycle.rs:433-435`）と、`poller_gh.rs:198` の snapshot です。どちらも採用した snapshot（`Poller.previous` の写し。`poller_gh.rs:179` で取る）で、通知・質問と `terminal_reads` が同じ周期の読みから来ていて、1 つの JSON として 1 回の UPSERT で書かれます。件数の記録と通知が別々の時点のものになることはありません。

### 4.4 後方互換

- **`SNAPSHOT_SCHEMA_VERSION` は 1 のまま上げません。** 上げると、#576 を入れた版の最初の起動で、旧版が書いたすべての行を「未対応のスキーマ版」として読み飛ばし（`snapshot_store.rs:176-184`）、deploy の直後の画面が空になります。#302 の戻しで旧版へ戻したときも、旧版は新しい行を読めません。
- 旧版が書いた行（`terminal_reads` が無い）は、`#[serde(default)]` で `None` になり、今と同じ `TerminalReads::default()` で戻ります。
- 新しい行を旧版が読むと、知らない欄 `terminal_reads` は読み飛ばされます。`PersistedProjectSnapshotV1` は `deny_unknown_fields` を付けていないためです。#302 の戻しは DB を退避から戻しますが（`docs/design/issue-302.md` §6.2）、退避より後に書いた行を旧版が読む場合も壊れません。
- `terminal_reads` の欄だけが壊れている（型が違う、ゴールの ID として読めない値など）ときは、**行の全体を捨てず、`terminal_reads` だけを空にします**。欄を `Option<serde_json::Value>` で持つので（§4.3）、DTO の解析はこの欄の中身で落ちません。省くための記録でしかないので、空にしても読み直しが増えるだけで、見せる内容は変わりません。行のほかの欄が壊れているときの扱い（行ごと捨てて `Unread`）は変えません。

### 4.5 復元の順序と、復元のときに外すもの

復元は次の順に進みます。

1. `restore_into_state_store`（`snapshot_store.rs:141-220`）が行を読み、所属・版を確かめる（今と同じ）。
2. `decode_row` → `try_into_domain`（512-636 行）が、goals・tasks・inquiries・runs・notifications・terminations を戻す（今と同じ）。
3. **そのあとで** `terminal_reads` の値から `questions` と `notification_counts` を戻す。まず値の `reads_version` を数として読み、今の `TERMINAL_READS_VERSION` と同じときだけ `serde_json::from_value::<PersistedTerminalReadsV1>` で解析する。値が `None`、`reads_version` が無いか今の版と違う、解析に失敗する、ID として読めない、のどれかなら `TerminalReads::default()` にし、行のほかの欄はそのまま戻す。`notifications` はいつも空。
4. 戻した `questions` から、**未回答の質問（`answered == false` の `InquiryEntry`）を持つゴールを外す**。
5. `notifications` は空、`tasks_key`・`goals_key` は `None` のまま。
6. `StateStore::restore_project_snapshot`（`store.rs:277-300`）がスロットに載せる（今と同じ）。`Poller.previous` は空のまま（#181 §4.2 の決まり）。
7. 最初の周期で、`read_baseline` が `store.snapshot_of` から復元した snapshot を取り（`poller_cycle.rs:181`）、それを `prev` として `read_snapshot_scoped` に渡す（poller は HTTP・stdio とも段つきの読みだけを使う。`poller_cycle.rs:248・277`）。段つきでない `read_snapshot`（`mcp/tools/mod.rs:202-237`。ラッパーと試験からしか呼ばれない）が使う `list_notifications` には件数の比べが無いので、そちらでは終わったゴールの通知を読み直す。質問は `is_unchanged_terminal_goal` が戻した `questions` を見て省き、通知は件数の比べが戻した `notification_counts` を見て省く。周期の種類は今までどおり全部読み（`prev.is_none()`）。この周期を採用すると、`terminal_reads.notifications` も今までどおり埋まり、次の周期からは再起動の前と同じに動く。

4 の理由：画面から質問に回答すると、`grpc/writes.rs:117-121`（取り下げは 198-201）が状態ストアのメモリに「このゴールの質問を読み直す」印を付け（`store.rs:398-407`）、次の周期の `forget_answered_terminal_questions`（`poller.rs:730-742`）が `Poller.previous` の `questions` からそのゴールを外します。回答してから次の周期が採用されるまでの間に backend が再起動すると、印はメモリと一緒に消え、保存された行（回答の前の snapshot）の `questions` にはそのゴールが残っています。そのまま戻すと、終わったゴールの質問を読まず、回答済みの質問が「未回答」のまま残ります。回答できるのは未回答の質問だけなので、未回答の質問を持つゴールを `questions` から外せば、この穴は閉じます。外したゴールは最初の周期で読み直され、読めれば次の周期からはまた省かれます。

手順 4 が塞ぐ穴は、もう 1 つあります。再起動のあと、最初の周期が採用されるまでの間に画面から回答する筋です。この間は `Poller.previous` が空なので、`forget_answered_terminal_questions`（`poller.rs:735-742`）は印を `take_invalidated_goal_questions` で取り出して捨てるだけで、基準（`store.snapshot_of`）の `questions` には何も効きません。それでも穴にならないのは、回答できるゴール（未回答の質問を持つゴール）が、復元のときにすでに `questions` から外れているからです。

手順 4 には、もう 1 つ働きがあります。takt の CLI など、画面の外から回答された質問も、未回答の質問を持つゴールとして再起動のときに読み直されます。今の再起動の読み直しが持っていた効き目のうち、この分は残ります。

通知には、書き込みで読み直す印がありません。件数の比べは毎周期の一覧の件数で行うので、`notification_counts` から外すものはありません。

### 4.6 読みの形の版（`TERMINAL_READS_VERSION`）

今は、新しい版の backend が起動すると、終わったゴールの通知と質問をかならず読み直します（§4.3 の前提の破れを直していたのと同じ働き）。そのため、通知や質問の読み方（`parse_notification`、質問の解析、`resolve_inquiry`、公開する文の作り方）や、終端の判定と省く条件（`is_terminal`・`is_unchanged_terminal_goal`、`previous.rs:44-69`）を変えると、次の起動から全部が新しい読み方になります。記録を残すと、終わったゴールは状態（質問）や件数（通知）が変わらない限り読み直されず、古い読み方のままの通知と質問が残ります。

そこで、`snapshot_store.rs` に `pub const TERMINAL_READS_VERSION: u32 = 1;` を置き、保存する記録に書きます。復元で版が違えば記録を戻さず、その起動の最初の周期で全部読み直します。通知と質問の読み方、終端の判定、省く条件を変える PR では、この数を 1 つ上げます。数の説明（doc コメント）には、上げるきっかけになる関数の名前（`parse_notification`・質問の解析・`resolve_inquiry`・`is_terminal`・`is_unchanged_terminal_goal`）を書き、それらの側の doc コメントにも「変えたら `TERMINAL_READS_VERSION` を上げる」と書きます。版を上げて記録の形を変えた版が書いた行を、前の版（#302 の戻しで戻った版など）が読んでも、§4.3 のとおり欄を `Value` で持つので、`reads_version` が違うとして記録だけを空にし、行は捨てません。

build の SHA を版にする案は採りません。deploy のたびに全部読み直すことになり、この issue が直したい「deploy の直後の読み直し」が残るためです。

### 4.7 効き始め

要因3 の PR を反映する deploy では、まだ効きません。その時点で DB にあるのは旧版が書いた行で、`terminal_reads` を持たないためです。新しい版が 1 回周期を採用して行を書き直したあと、次の再起動（次の deploy など）から効きます。効き目は、その再起動の後の最初のサイクルの行（`poller_cycle.rs` の「定期読み取りの1サイクルを終えました。」の `tool_calls`）で、普段の周期と同じくらい（#574 の観測で約 56 回）になることで確かめます。

### 4.8 試験

- `backend/src/snapshot_store_tests.rs`：今の round-trip の試験（63-64 行で `questions` を入れ、218 行で空で戻ることを確かめている）を、`questions`・`notification_counts` が戻り、`notifications`・`tasks_key`・`goals_key` が空で戻ることに直す。
- 同じファイルに足す：
  - `terminal_reads` の無い JSON（旧版の行）が、`TerminalReads::default()` で戻る。
  - `reads_version` が違う行は、記録を戻さず、ほかの欄は戻る。
  - `terminal_reads` の ID が読めない行は、記録だけ空になり、行は捨てられない（`Unread` にならない）。
  - 型の違う `terminal_reads`（例：`"questions": 1`、`notification_counts` の値が負数）の行が、`Unread` にならず、ほかの欄（goals・inquiries・notifications など）が戻る。
  - `reads_version` が無い行、`reads_version` が違い形も違う行（例：`{"reads_version": 2, "questions": {"x": 1}}`）が、同じく記録だけ空で戻る。
  - 未回答の質問を持つゴールは `questions` に戻らず、すべて回答済みのゴールは戻る。
- `backend/tests/state_persistence_test.rs`（または poller の試験）：保存 → 再起動 → 最初の周期で、状態の変わらない終わったゴールに `takt_list_goal_questions` を呼ばないこと。件数が記録と同じ終わったゴールに `takt_get_goal`（`path: notifications`）を呼ばず、採用した snapshot の `terminal_reads.notifications` にそのゴールが戻ること。止まっていた間に件数が増えた終わったゴールは読み直すこと。一覧に `notificationCount` が無いゴールは読み直すこと。回答のあとに保存より先に再起動した筋書きと、再起動のあと最初の周期が採用されるより前に回答した筋書きの両方で、そのゴールの質問を読み直すこと。
- `docs/design/issue-181.md` の保存の表（108 行）と §4.2（146 行）を、「`terminal_reads` のうち `questions`・`notification_counts` は保存する。`notifications`・`tasks_key`・`goals_key` は保存しない」に直す。`snapshot_store.rs` の 1〜7 行目の説明も同じく直す。

---

## 5. Quint

| 仕様 | 関係 | 方針 |
| --- | --- | --- |
| `poller-tiers` | 通知の件数の記録（`readCount`）と `notificationsCurrent` を持つ。再起動の遷移は無い。終わったゴールの状態で省く読みと質問は持たない | `.qnt` は直さない。README の「モデルの範囲と前提」の「含めていないもの」に、次を足す：再起動。再起動は、見せている snapshot と件数の記録を同じ行から戻し、鍵（`recTasks`・`recGoals`）と期限の起点（`lastFullStart`）を空にする。最初の周期は全部読みで、通知を省く条件（記録した件数 = 一覧の件数）は普段の全部読みと同じなので、`notificationsCurrent` が守られるかは、件数の記録と見せている通知が同じ snapshot から来ることだけで決まる。それは 1 つの行を 1 回で書く作り（設計 #576 §4.3）で守り、`backend/src/snapshot_store_tests.rs` で確かめる。終わったゴールの省き（状態で省く質問と通知）も、モデルの外のまま。README の「仕様を直すとき」には当たらない。通知の差分読みの規則（件数が同じなら省く）は変えず、再起動の後にも同じ規則が使えるよう記録を残すだけだから。その旨を同じ節に 1 文足す |
| `state-persistence` | 再起動（`restart`）と復元を持つ。snapshot を版の数（`memVer`・`persistedVer`）に畳んでいる | `.qnt` は直さない。今の README（1-16 行）は見出しと「検証コマンド」だけで、前提を書く節が無いので、新しい節「モデルの範囲と前提」を作って次を書く：版の数が表す snapshot には `terminal_reads` の `questions`・`notification_counts` も含まれ、同じ行から一緒に戻る。`terminal_reads` の欄だけが壊れた行は、その欄だけを空にして戻すので、行を捨てる経路（`corruptFallback`）には入らない。この最後の文は、欄を `Option<serde_json::Value>` で持ち、版を見てから解析する作り（§4.3・§4.5 の手順 3）があって初めて正しい。6 つの不変条件はどれも `terminal_reads` を読まないので変わらない |
| `run-detail-deadline` | `CALL_TIMEOUT = 15` を 1 回の呼び出しの上限としている。HTTP の接続先はモデルの外 | `.qnt` は直さない。README の「更新するタイミング」の「読み取りの 1 回の期限」には当たらない。値（15 秒）は変えず、HTTP の実装がモデルの前提（呼び出しは 15 秒で終わる）に合うようになるだけだから。README の対応表の `CALL_TIMEOUT` の行に、「HTTP は #576 から `READ_TIMEOUT` が呼び出しの全体（確立の待ち・往復・送り直し）の上限。#576 より前は 1 往復で 2 倍まで延びた」と書き足す |
| `mcp-http-session` | 確立・失効・送り直しの遷移を持つ。期限と「確立の鍵を待つ時間の上限」は含めていない | `.qnt` は直さない。遷移と分類（届いた・届いていない・結果不明）は変わらない。README の「含めていないもの」に、呼び出しごとの期限（#576）も含めていないことを足す |
| `backend-shutdown-deadline` | `cycleLength`/`CYCLE_BOUND`（周期の長さ。README 34 行は「上限は 1 回ごと（`READ_TIMEOUT_SECONDS`）なので、周期の全体の長さに上限は無い」）、`CLOSE_BOUND`（HTTP の項目を閉じる上限）。`OP_BOUND` は stdio の子プロセスの鍵を待つ長さで（`shutdownDeadline.qnt:15-16`、使うのは :118 の stdio の項目の `busy` だけ）、HTTP の呼び出しとは関係しない | `.qnt` は直さない。モデルの値も前提も変わらない。`SESSION_CLOSE_BOUND`（`CLOSE_WAIT_FOR_ESTABLISH` 5 秒 + `CLOSE_TIMEOUT` 5 秒、`http.rs:53-58`）も変わらない（`close` が鍵を待つ上限は `CLOSE_WAIT_FOR_ESTABLISH` で、`establish_wait` とは別）。README の「`Draining` と `cycleLength`」の行（34 行。`CYCLE_BOUND` もこの行にある）に、「HTTP の 1 回は #576 から `READ_TIMEOUT_SECONDS` が上限。#576 より前は 1 往復で 2 倍まで延びた」と書き足す。`OP_BOUND` の行には触らない |
| `deploy-rollback` | launchd の操作を action に畳んでいる | `.qnt` は直さない。§2.8 のとおり「見えないもの」に 1 項を足す |
| `activity-failure-events` | 再起動を「差分の基準（`Poller::previous`）が消え、記録先（SQLite）が残る遷移」として持つ | 変えない。出来事の検出は `Poller::previous` だけを見て、`Poller::previous` は再起動の後も空のまま（§4.5 の 6）。`terminal_reads` は出来事の検出に使わない |

`.qnt` を直さないので、`specs/quint/ci-specs.json` と各 `mutants.sh` の表は変わりません。MBT のドライバ（`git grep -ln quint_run -- backend/src` の 9 本）のコードも変えませんが、B が直す `http.rs` の実物を通るドライバが 1 本あります。`backend/src/mcp/registry_mbt_tests.rs`（`specs/quint/mcp-http-session-endpoint/` の `fixed` の跡を、偽のサーバーへの `HttpReadHandle::with_session(…, 5 秒)` と `HttpSession` の DELETE でたどる）です。期待が変わらない理由は、確立を即座に返す偽のサーバーを使うからです（期限は 5 秒で、往復はすぐ返るので、二重の期限が 1 つになっても跡は変わらない）。ただし、B は `establish_wait` を 4T+5（T = 5 秒で 25 秒）から 2T+5（15 秒）に縮めるので、確立の鍵を待つ時間の上限が変わります。B の PR では、このドライバを `heavy-queue run --` で流し直して通ることを確かめ、落ちたときはまずこの値を疑います。C が触る `snapshot_store.rs` と `terminal_reads` を通るドライバ（`poller_tiers_mbt_tests.rs` は `terminal_reads` の `notification_counts`・`tasks_key`・`goals_key` を観測する）も、記録の作り方を変えないので期待は変わりません。C の PR でも流し直します。README を直す PR では、念のため、触った README の仕様の `quint test` と `quint run`（`ci-specs.json` の設定）を `heavy-queue run --` で流し、今と同じく通ることを確かめます。

---

## 6. PR の分け方と反映の順

PR は 3 つに分けます。

| PR | 中身 | 直す文書 |
| --- | --- | --- |
| A（要因1） | `tools/deploy/deploy_host.py` の `JOB_PLIST_KEYS`・`align_plist_keys` と、`restart_backend`・`restart_web` からの呼び出し。`tools/deploy/deploy_test.py` の試験 | `docs/design/issue-302.md`、`tools/deploy/README.md`、`specs/quint/deploy-rollback/README.md`。PR の本文に、plist の全体ではなく揃える鍵だけをリポジトリに持つこと（§2.2。元帥が承認済み（2026-12-07）。追加条件 3 つ）、元帥の追加条件 3 つとその対応（§2.2 の表：控えと戻し方、前後の差分の試験、反映後の `ProcessType` と応答時間の記録）、§2.6 の測り、§2.7 の戻し方 |
| B（要因2） | `backend/src/mcp/http.rs` の期限と `establish_wait`、試験 | `specs/quint/run-detail-deadline/README.md`、`specs/quint/mcp-http-session/README.md`、`specs/quint/backend-shutdown-deadline/README.md`（「`Draining` と `cycleLength`」の行。`OP_BOUND` の行ではない） |
| C（要因3） | `backend/src/snapshot_store.rs` の保存と復元、`TERMINAL_READS_VERSION`、試験 | `docs/design/issue-181.md`、`specs/quint/poller-tiers/README.md`、`specs/quint/state-persistence/README.md` |

分ける理由：

- 元帥の条件(2)(3)は要因1 にだけ結びつきます。A の本文に測りと戻し方を書き、B・C と混ぜません。
- 条件(2)の前後の測りは、優先度の変化だけの効き目を見るものです。**PR だけでなく反映も分けます。** A をマージしたら、B・C を main に入れる前に、A だけを含む main を反映して前後を測ります。B・C が先に main に入ると、#302 の反映は main の先端を出すので、A だけを反映できなくなります。
- B と C は backend の別々の所を直し、効き目の確かめ方も別です（B は `GetRunDetail` の時間と `tool_timeouts`、C は再起動の後の最初のサイクルの `tool_calls`）。互いに依存しないので、どちらを先にマージしてもかまいません。同じ反映で出してもかまいません。

順番：

1. A をマージする。
2. 中将が前の測りをとり、A を反映し、後の測りをとって #576 に残す（§2.6）。A の反映も負荷の低い窓で流し、負荷は測りのときだけかける（§2.6 の手順 2）。A のマージから後の測りまで、main にほかの実行時の変更を入れない（中将が運用で止める）。
3. B と C をマージし、反映する。B・C の反映は、中将（または中将が指名した担当）が、heavy-queue の独占の札を取り、queue の外の重い処理が止まっていることを `sysctl -n vm.loadavg` で確かめてから流す。高い負荷の下では、主の読みの時間切れが増えて後の確認（`check_cycles` の 80%）に落ち、自動で前の版へ戻りうるため（§3.6）。戻した先の前の版も同じ負荷で確認に落ちると `Halted`（人が要る）になる（`deploy_engine.py:383-391`）ので、低い負荷の窓は人へ渡す状態を避けるためでもある。B は反映の前後の `tool_timeouts` と `GetRunDetail` の時間を比べ、同じ人が #576 に残す。B の版が自動で戻された場合、`on_Verifying` はその版を `rejected` に入れる（`deploy_engine.py:320`）。同じ SHA をもう一度反映するには `python3 tools/deploy/deploy.py unreject <SHA>` が要る（新しいコミットが main に入れば、それが候補になる）。
4. C は、その次の再起動で効き目を確かめる（§4.7）。

---

## 7. 残ること

- 反映の後の pri の値は、反映して測るまで分かりません（§2.3）。`Standard` で足りなければ、`Interactive` や `Nice` を元帥へ上げ直します（§2.6 の合否の目安）。
- B の反映の後に poller の時間切れが目立って増えたときの扱い（`READ_TIMEOUT_SECONDS` を上げるか）は、測ってから決めます（§3.6）。
- heavy-queue の外の重い処理で load が 100 を超えたこと（issue の「運用面」）は、コードの外です。§2.6 の測りの条件にだけ入れました。
- 要因3 は、「終わって状態が同じゴールには質問が増えない」という前提を、プロセスの寿命から停止の間にも広げます（§4.3）。通知は件数で確かめるので広げません。
