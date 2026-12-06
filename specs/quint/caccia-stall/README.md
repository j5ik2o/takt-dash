# Caccia の停滞（#336）

TAKT の Caccia（CodeRabbit の指摘への対応）の反復を Quint で写したモデルです。1つの PR について、レビュー → 対応のワークフロー → commit と push → 次のレビュー、を上限まで繰り返します。指摘はスレッド ID ではなく指紋（path と正規化した本文）で表します。設計は `docs/design/issue-336.md` です。仕様と TAKT のコードは機械的にはつながっていません。今の振る舞いは `specs/takt-fixtures/issue-336/` の fixture で確かめています。

- `cacciaStall.qnt`：モデル。`current` は TAKT `46a13f26` の `src/features/caccia/index.ts` の振る舞い、`fixed` は設計の案（停滞の判定）です。違いは定数 `FIXED` だけで、不変条件は同じです。上限は既定の 3 です。
- `cacciaStall_test.qnt`：筋書きを固定したテスト。
- `mutants.sh`：不変条件と到達条件が恒真でないこと（I 変異 5 つ・W 変異 2 つ）と、4 個の action に届くことを確かめるスクリプト。

## モデルの範囲

段は、レビュー待ち（`Reviewing`）・対応（`Fixing`）・終わり（`Stopped`）の3つです。対応の段では、有効な指摘に対応して新しいコミットを push する（`fixAndPush`）、すべて無効と判断してコミットせずに終わる（`dismissAll`）、有効な指摘があるのにコミットが無く失敗する（`validButNoCommit`）のどれかが起きます。レビュー（`review`）は、指紋の候補 3 つの任意の部分集合を返します。CodeRabbit が同じ指摘を新しいスレッド ID で出し直すことは、同じ指紋が返ることで表します。

修正後は、push のあとのレビューで、前の周に対応した指紋の集合 `prev` が新しい集合に含まれる（1つも消えていない）なら `Stalled` で止めます。本番では `outcome: limit` と `stopReason: stalled` に当たります。

## 条件

不変条件 `safety` は次の5つの論理積です。どれも判定の規則（`stalled`）を使わずに書いてあり、規則を壊した版でも不変条件は壊れません。

- `noRoundOnRepeatedFindings`：前の周の指摘が1つも消えていないのに、次の周の対応を始めない。
- `stallOnlyOnRepeat`：停滞で止めるのは、前の周の指摘がすべて残っているときだけ。
- `boundedRounds`：周の数は上限を超えない。
- `successMeansClear`：成功は、未解決の指摘が無いときだけ。
- `limitOnlyAtMax`：上限で止まるのは、上限の周まで回ったときだけ。

到達条件（witness）は、`stalledStop`・`limitStop`・`successStop`・`failedStop`・`partialProgressContinues`（一部の指摘が消えた周は止めずに次へ進む）・`limitWithChangingFindings`（指摘が変わり続けたまま上限に届く）の6つです。

## 結果（quint 0.32.0）

修正後は反例なしです。

```
quint run cacciaStall.qnt --main fixed --invariant safety --max-steps 12 --max-samples 20000
```

修正前は、同じ指摘のまま次の周を始める反例が出ます。

```
quint run cacciaStall.qnt --main current --invariant noRoundOnRepeatedFindings --max-steps 12 --max-samples 20000 --seed 0x336
```

テストは次のとおりです。

```
quint test cacciaStall_test.qnt --main currentTest   # 1 passing（同じ指摘のまま上限まで回る。fixture と同じ筋書き）
quint test cacciaStall_test.qnt --main fixedTest     # 7 passing
```

## 壊した版と action 到達（`mutants.sh`）

```sh
specs/quint/caccia-stall/mutants.sh   # リポジトリの根から
```

既定は `--max-steps=12 --max-samples=20000 --seed=0x336`、action 到達確認の跡は 1,000 本です（`STEPS`・`SAMPLES`・`SEED`・`TRACES` で変えられます）。

- **原本の対照**：`fixed` は `safety` に違反せず、6 つの到達条件のすべてに届きます（`stalledStop` 2,482・`limitStop` 83・`successStop` 2,164・`failedStop` 7,002・`partialProgressContinues` 1,915・`limitWithChangingFindings` 83、どれも 20,000 本中）。筋書きテスト（1・7 件）はすべて通ります。修正前の `current` は `noRoundOnRepeatedFindings` に違反します。
- **I 変異**：1 行だけ壊した版を `fixed` で流し、狙った不変条件が `[violation]` を返すことを確かめます。

| ID | 壊した箇所 | 狙う不変条件 | 再現 seed |
| --- | --- | --- | --- |
| I01 | 停滞の判定を外す | `noRoundOnRepeatedFindings` | `0x3b7` |
| I02 | 指摘が1つでも残れば停滞とする | `stallOnlyOnRepeat` | `0x664` |
| I03 | 上限の比較を1つずらす | `boundedRounds` | `0xb02b` |
| I04 | 指摘が1件なら成功とする | `successMeansClear` | `0x361` |
| I05 | 上限の1周前で止める | `limitOnlyAtMax` | `0x50f` |

- **W 変異**：`safety` は通るのに、狙った到達条件が 0 本になる版です。

| ID | 壊した箇所 | 0 本になる到達条件 |
| --- | --- | --- |
| W01 | push しない（何もしない版） | `stalledStop` |
| W02 | 前の周の指紋を次の周へ持ち越さない（毎回止まる） | `partialProgressContinues` |

- **action 到達確認（`--mbt --out-itf`）**：`fixed` の跡 1,000 本（各 12 手）で、4 個の action すべてが起きます。

| action | 回数 |
| --- | --- |
| `review` | 1,356 |
| `fixAndPush` | 356 |
| `dismissAll` | 350 |
| `validButNoCommit` | 338 |

## 本番対応表

`current` は TAKT `46a13f26` の `src/features/caccia/index.ts`、`fixed` はまだ無い修正の案です。

| モデルの要素 | 本番（今） | 修正の案（未実装） |
| --- | --- | --- |
| `review` と `afterReview` | `waitForCodeRabbitReview`・`fetchCodeRabbitReviewThreads` と、指摘0件の `success`・上限の `limit`（`runCacciaWithDependencies`） | その間に指紋の集合の比較を足す |
| `fixAndPush` | `executeWorkflow` → `commitAndPush` → スレッドの解決 | 同じ。対応した指紋の集合を次の周へ持ち越す |
| `dismissAll` | すべて無効の判断で、コミットせずにスレッドを解決する経路 | 同じ |
| `validButNoCommit` | 有効な指摘があるのにコミットが無いときの例外 | 同じ |
| `Stalled` | なし | `outcome: limit` と `stopReason: stalled` |
| `MAX_ROUNDS` | `caccia.max_iterations`（既定 3） | 同じ |

## 検査の大きさと限界

- 指紋 3 つ・上限 3 周の有限のモデルを、乱数の跡（12 手、20,000 本）で調べています。すべての状態を調べたわけではありません。
- 修正後の実装はまだ無いので、MBT はありません。
- 指紋は集合で持ちます（1つの指紋は1件まで）。設計は指紋ごとの件数で比べます（同じ path に同じ本文の指摘が2件あるとき、1件だけ減ったら進む）が、モデルは件数が 1 までの場合だけを写しています。
- 指紋の作り方（本文の正規化）は、モデルでは整数に畳んでいます。CodeRabbit が言い回しを変えて同じ指摘を出し直すと指紋は一致せず、今のとおり上限で止まります。
- レビューの待ちのタイムアウトとレート制限（TAKT #71 と `skipped`）は入れていません。
