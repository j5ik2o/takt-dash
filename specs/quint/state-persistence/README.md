# state-persistence（issue #181）

backend の状態永続化・再起動直後の復元表示・読み取り失敗継続時の非破壊・初回読み取り成功での即時解除・終了依頼の非復活・所属分離・破損フォールバックを検証する Quint モデル（設計：`docs/design/issue-181.md`）。

## 検証コマンド

```sh
quint test --main=statePersistence_test specs/quint/state-persistence/statePersistence_test.qnt
quint run --main=fixed --invariant=safety --max-steps=30 --max-samples=20000 specs/quint/state-persistence/statePersistence.qnt
```

ミューテーション検査：

```sh
specs/quint/state-persistence/mutants.sh
```
