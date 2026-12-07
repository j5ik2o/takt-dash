# state-persistence（issue #181）

backend の状態永続化・再起動直後の復元表示・読み取り失敗継続時の非破壊・初回読み取り成功での即時解除・終了依頼の非復活・所属分離・破損フォールバックを検証する Quint モデル（設計：`docs/design/issue-181.md`）。

## モデルの範囲と前提

- 版の数（`memVer`・`persistedVer`）が表す snapshot には、`terminal_reads` のうち `questions`・`notification_counts` も含まれ、同じ行から一緒に戻ります（#576。設計：`docs/design/issue-576.md` §4）。
- `terminal_reads` の欄だけが壊れた行は、その欄だけを空にして戻すので、行を捨てる経路（`corruptFallback`）には入りません。この文は、欄を `Option<serde_json::Value>` で持ち、版を見てから解析する作り（設計 #576 §4.3・§4.5 の手順 3）があって初めて正しくなります。
- 6 つの不変条件は、どれも `terminal_reads` を読まないので変わりません。

## 検証コマンド

```sh
quint test --main=statePersistence_test specs/quint/state-persistence/statePersistence_test.qnt
quint run --main=fixed --invariant=safety --max-steps=30 --max-samples=20000 specs/quint/state-persistence/statePersistence.qnt
```

ミューテーション検査：

```sh
specs/quint/state-persistence/mutants.sh
```
