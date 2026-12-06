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
- 終了コードは、0 が反映した（または反映する版が無い）、1 が後の確認に落ちて前の版へ戻した、2 が反映をやめた（本番には触っていない）、3 が人が要る（`Halted`、手で直した本番、途中で止まった、別の反映が動いている）です。
- 反映ごとの報告は `state/reports/` に書きます。prod-check の出力（失敗のときはログの抜粋）も報告に入ります。
- prod-check は、`deploy.py` を流すチェックアウトの `tools/prod-check/prod_check.py` を使います。戻し先の古い版の prod-check は `--expect-commit` を知らないことがあるためです。後の確認の e2e（`--with-e2e`）も同じチェックアウトの `e2e/` で流すので、先に `npm --prefix e2e ci` を流しておきます。

## ファイル

| ファイル | 中身 |
| --- | --- |
| `deploy.py` | 入口（サブコマンド・終了コード・ロック・報告） |
| `deploy_engine.py` | 段の遷移、版のディレクトリの確かめ、DB の本体の確かめ、退避と戻し、始めるときの確かめ（§4.2〜§7.3） |
| `deploy_ci.py` | 候補の選び方と CI の判定（§3）、権威の記録の形式の比べ（§5.1） |
| `deploy_state.py` | 置き場、状態ファイル、ロック（§4.1・§7.1・§7.2） |
| `deploy_host.py` | 本物の launchd・git・build・GitHub・prod-check |
| `deploy_migrate.py` | 移行（§10） |
| `deploy_fakes.py` | 試験と MBT のための差し替え |
| `deploy_test.py` | 単体の試験（§9.2 の 1、`make test`） |
| `deploy_mbt_test.py` | Quint モデル `specs/quint/deploy-rollback/` の跡を手順へ写す MBT（§8、`make quint-mbt`） |

## 試験

```sh
python3 tools/deploy/deploy_test.py
QUINT_BIN=node_modules/.bin/quint python3 tools/deploy/deploy_mbt_test.py
```

試験は一時ディレクトリと差し替えだけで流れ、本番のリンクや launchd のジョブには触りません。予行（§9.2 の 3）と本番での反映（§9.2 の 4）は、この試験の外です。
