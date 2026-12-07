# deploy

taktDash の本番へ、CI が緑の main の版だけを反映し、反映の後の確認に落ちたら前の版へ戻すスクリプトです。設計は `docs/design/issue-302.md` です。

## 使い方

```sh
python3 tools/deploy/deploy.py --base-url http://127.0.0.1:3000 --base-url http://<LAN の IP>:3000 \
  --base-url http://<VPN の IP>:3000 --wrap '/Users/j5ik2o/.local/bin/heavy-queue run --' run
python3 tools/deploy/deploy.py status
python3 tools/deploy/deploy.py --base-url ... resolve     # Halted の本番を確かめてから Idle に戻す
python3 tools/deploy/deploy.py unreject <SHA>              # 戻した版をもう一度候補にする
python3 tools/deploy/deploy.py --base-url ... migrate --sha <SHA>   # §10 の移行（1回だけ）
```

- 置き場は `~/local/takt-dash-releases/`（`--root`）、付け替えるリンクは `~/local/takt-dash-app`（`--app-link`）です。
- `--base-url` には、127.0.0.1・LAN の IP・VPN の IP の3つを渡します（§5.1）。
- 終了コードは、0 が反映した（または反映する版が無い）、1 が後の確認に落ちて前の版へ戻した、2 が反映をやめた（本番の稼働状態は経路による。付け替えの前の失敗で起こし直した経路なら前の版で動き、前の確認の失敗ならジョブに触れていない。どの経路かは報告に残る。いまジョブが動いているかは、`launchctl print gui/$(id -u)/<ラベル>` に `pid =` の行があるかで別途確かめる。`status` は段と版だけを出し、ジョブは見ない）、3 が人が要る（`Halted`、手で直した本番、途中で止まった、別の反映が動いている）です。
- 反映ごとの報告は `state/reports/` に書きます。prod-check の出力（失敗のときはログの抜粋）も報告に入ります。
- prod-check は、`deploy.py` を流すチェックアウトの `tools/prod-check/prod_check.py` を使います。戻し先の古い版の prod-check は `--expect-commit` を知らないことがあるためです。反映の前の確認と後の確認の e2e（`--with-e2e`）も同じチェックアウトの `e2e/` で流します。`npm --prefix e2e ci` を流していないと、反映の前の確認で止まります（本番には触りません）。

## launchd の plist の鍵を揃える（#576）

ジョブを起こし直す前に、plist の鍵のうち `deploy_host.py` の `JOB_PLIST_KEYS` にあるものだけを、その値に揃えます（設計は `docs/design/issue-576.md` §2、`docs/design/issue-302.md` §4.3 の手順 0）。いまは backend と Web の `ProcessType` を `Standard` にします。plist の全体はリポジトリに持たず、ほかの鍵（`ProgramArguments`・`WorkingDirectory`・ログのパス・環境変数）には触りません。

- plist の `Label` がジョブのラベルと違えば、書きません。すでに揃っていれば、何もしません。
- 揃えるときは、揃える前の plist を `state/backups/launchd/<UTC>-<ラベル>.plist` に退避してから、鍵だけを書き換えます（XML かバイナリかの形と権限は元のまま）。
- 報告には、ラベル・鍵の名前・前と後の値だけを書きます。環境変数の値は出しません。
- 揃えられなくても（plist が読めない・書けない）、報告に警告を書いて起こし直しは続けます。plist は触る前のままです。
- 版を戻しても plist は戻りません。揃える値は、`deploy.py` を流すチェックアウトの `JOB_PLIST_KEYS` で決まります。この変更を効かせるには、`deploy.py` を流すチェックアウトを main に進めてから反映します。
- 手で流す `scripts/deploy-backend.sh` は plist を揃えません。

### 戻し方

急いで戻すとき（担当が行う）：

1. `~/local/takt-dash-releases/state/backups/launchd/` にある、いちばん新しい `<UTC>-com.ideoplus.taktdash-backend.plist` と `<UTC>-com.ideoplus.taktdash-web.plist` を、それぞれ日時を除いた名前の `~/Library/LaunchAgents/com.ideoplus.taktdash-backend.plist` と `~/Library/LaunchAgents/com.ideoplus.taktdash-web.plist` へ写して置き換える（退避の名前のまま写すと、`bootstrap` が読む plist は `Standard` のまま残る）。退避が見つからないときは、`plutil -replace ProcessType -string Background <plist>` で鍵だけを戻す。
2. web、backend の順に止めて読み直す。
   - backend：`~/local/takt-dash-app/scripts/deploy-backend.sh --label com.ideoplus.taktdash-backend --skip-build`（`bootout` と `bootstrap` と 3 秒の確かめを行う）。
   - web：`launchctl bootout gui/$(id -u)/com.ideoplus.taktdash-web` のあと `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.ideoplus.taktdash-web.plist`。`kickstart -k` は使わない（`kickstart` は plist を読み直さない）。
3. pid を `launchctl list | awk '$3=="<ラベル>"{print $1}'` で取り、`ps -o pri= -p <pid>` が 4 に戻ったこと、`/` が 127.0.0.1・LAN・VPN のすべてで応答することを確かめる。

1〜3 だけでは、次の反映で `deploy.py` がまた `Standard` に揃えます。続けて、`JOB_PLIST_KEYS` の値を `Background` にする PR（または #576 の要因1 の PR の revert）を main に入れてから、次の反映を流します。値を `Background` にする PR なら、反映の手順が plist を `Background` に揃えるので、1〜3 を手で行わずに戻すこともできます。

## ファイル

| ファイル | 中身 |
| --- | --- |
| `deploy.py` | 入口（サブコマンド・終了コード・ロック・報告） |
| `deploy_engine.py` | 段の遷移、版のディレクトリの確かめ、DB の本体の確かめ、退避と戻し、始めるときの確かめ（§4.2〜§7.3） |
| `deploy_ci.py` | 候補の選び方と CI の判定（§3）、権威の記録の形式の比べ（§5.1） |
| `deploy_state.py` | 置き場、状態ファイル、ロック（§4.1・§7.1・§7.2） |
| `deploy_host.py` | 本物の launchd・git・build・GitHub・prod-check、plist の鍵を揃える `align_plist_keys`（#576） |
| `deploy_migrate.py` | 移行（§10） |
| `deploy_fakes.py` | 試験と MBT のための差し替え |
| `deploy_test.py` | 単体の試験（§9.2 の 1、`make test`） |
| `deploy_mbt_test.py` | Quint モデル `specs/quint/deploy-rollback/` の跡を手順へ写す MBT（§8、`make quint-mbt`） |

## 試験

```sh
python3 tools/deploy/deploy_test.py
QUINT_BIN=node_modules/.bin/quint python3 tools/deploy/deploy_mbt_test.py
```

試験は一時ディレクトリと差し替えだけで流れ、本番のリンクや launchd のジョブ、`~/Library/LaunchAgents` の plist には触りません。予行（§9.2 の 3）と本番での反映（§9.2 の 4）は、この試験の外です。
