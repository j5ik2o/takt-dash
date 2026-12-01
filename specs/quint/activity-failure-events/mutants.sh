#!/usr/bin/env bash
# activityFailureEvents.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #151）。
# (a) 原本の `fixed` が `safety`（3 つの不変条件の論理積）に違反せず、3 つの到達条件
#     （recordedAfterRecovery・restartedWithoutRecount・detectedThenRetried）がどれも 1 本以上の跡で起きること、
#     activityFailureEvents_test.qnt の筋書きテスト（currentTest 1 件・fixedTest 5 件）がすべて通ること、
#     また修正前の `current` が `startAccounted`・`baseAdvancesOnlyWhenRecorded` に違反することを確かめる。
# (b) `activityFailureEvents.qnt` の 1 行だけを置き換えた最小変異を `fixed` で流し、
#     3 つの不変条件すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (c) `fixed` の跡を `--mbt --out-itf` で書き出し、6 個の action（init と step の 5 つ）すべてが
#     1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/activity-failure-events/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README / ci-specs.json の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/activityFailureEvents.qnt"
test_spec="$dir/activityFailureEvents_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-10000}
seed=${SEED:-151}
traces=${TRACES:-1000}
T=$(mktemp -d) || exit 1
trap 'rm -rf "${T:?}"' EXIT

witnesses=(
  recordedAfterRecovery
  restartedWithoutRecount
  detectedThenRetried
)

actions=(
  init
  failTask
  retryTask
  setDb
  restart
  cycle
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "M01 cycle で detected の基準確認（base == BaseNotFailed）を外し失敗を再計上する|    val detected = RECORD_FAILURES_AND_STARTS and base == BaseNotFailed and task == Failed|    val detected = RECORD_FAILURES_AND_STARTS and task == Failed|noOverRecord"
  "M02 cycle で検出・記録成否を見ずに毎周期 recordedFailures を増やす|      recordedFailures' = if (detected and recordOk) recordedFailures + 1 else recordedFailures,|      recordedFailures' = recordedFailures + 1,|noOverRecord"
  "M03 cycle で recordOk を待たずに基準の失敗吸収（absorbedFailures）を進める|        if (recordOk and base == BaseNotFailed and task == Failed) absorbedFailures + 1 else absorbedFailures,|        if (base == BaseNotFailed and task == Failed) absorbedFailures + 1 else absorbedFailures,|baseAdvancesOnlyWhenRecorded"
  "M04 cycle で detected を常に false にして失敗を記録せずに基準だけ進める|    val detected = RECORD_FAILURES_AND_STARTS and base == BaseNotFailed and task == Failed|    val detected = false|baseAdvancesOnlyWhenRecorded"
  "M05 cycle で記録先が落ちていても startPending を持ち越さず false にする|      startPending' = (startPending and not(dbUp)),|      startPending' = false,|startAccounted"
  "M06 cycle で起動を記録できても startRecorded を true にしない|      startRecorded' = (startRecorded or startOk),|      startRecorded' = startRecorded,|startAccounted"
  "M07 cycle で startOk を見ずに毎周期 recordedStarts を増やす|      recordedStarts' = if (startOk) recordedStarts + 1 else recordedStarts,|      recordedStarts' = recordedStarts + 1,|startAccounted"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# (a) 対照（原本の fixed）：safety に違反せず、3 つの到達条件すべてが起きる。
if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$T/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
  for w in "${witnesses[@]}"; do
    line=$(grep -E "^$w was witnessed in" "$T/log" || true)
    n=$(sed -nE 's/^[A-Za-z0-9_]+ was witnessed in ([0-9]+) trace.*/\1/p' <<<"$line")
    if [ -z "$n" ] || [ "$n" = 0 ]; then
      echo "NG（fixed の到達条件 $w が起きない）: ${line:-出力なし}"
      failed=1
    else
      echo "OK（fixed 到達条件）: $line"
    fi
  done
else
  echo "NG（原本 fixed で違反か失敗）"
  tail -5 "$T/log"
  failed=1
fi

# 対照（原本の筋書きテスト）：currentTest・fixedTest すべて通る。
for mod_spec in "currentTest:1" "fixedTest:5"; do
  mod=${mod_spec%%:*}
  expected=${mod_spec#*:}
  if "$quint" test "$test_spec" --main="$mod" >"$T/testlog" 2>&1; then
    passing=$(sed -nE 's/^ *([0-9]+) passing.*/\1/p' "$T/testlog" | tail -1)
    if [ "$passing" = "$expected" ]; then
      echo "OK（原本の筋書きテスト $mod は $expected 件がどれも通る）"
    else
      echo "NG（原本の筋書きテスト $mod の通過数が ${passing:-0}、期待は $expected 件）"
      failed=1
    fi
  else
    echo "NG（原本の筋書きテスト $mod が失敗した）"
    tail -5 "$T/testlog"
    failed=1
  fi
done

# 対照（修正前 current）：startAccounted と baseAdvancesOnlyWhenRecorded に違反する。
for inv in startAccounted baseAdvancesOnlyWhenRecorded; do
  if "$quint" run "$spec" --main=current --invariant="$inv" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$T/log" 2>&1; then
    echo "NG（current で $inv の違反が出ない）"
    failed=1
  elif grep -q '\[violation\]' "$T/log"; then
    echo "OK（current は $inv に違反する。$(seed_of "$T/log")）"
  else
    echo "NG（current の実行で quint が失敗した: $inv）"
    tail -5 "$T/log"
    failed=1
  fi
done

# (b) ミュータント：すべて狙った不変条件で [violation]（exit 非 0）を返す。
for m in "${mutants[@]}"; do
  IFS='|' read -r name before after inv <<<"$m"
  out="$T/mutant.qnt"
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    echo "NG（置き換える行が $count 行）: $name"
    failed=1
    continue
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
  if "$quint" run "$out" --main=fixed --invariant="$inv" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$T/log" 2>&1; then
    echo "NG（$inv に違反が出ない）: $name"
    failed=1
  elif grep -q '\[violation\]' "$T/log"; then
    echo "OK（$inv に違反が出る。$(seed_of "$T/log")）: $name"
  else
    echo "NG（quint が失敗した）: $name"
    tail -5 "$T/log"
    failed=1
  fi
done

# (c) 各 action の到達確認（--mbt --out-itf）。
mkdir -p "$T/itf"
if ! "$quint" run "$spec" --main=fixed --max-steps="$steps" --max-samples="$traces" --n-traces="$traces" \
  --mbt --out-itf="$T/itf/t_{seq}.itf.json" --seed="$seed" >"$T/log" 2>&1; then
  echo "NG（--mbt の跡を書き出せない）: fixed"
  tail -5 "$T/log"
  failed=1
else
  jq -r '.states[]."mbt::actionTaken"' "$T/itf"/*.itf.json | sort | uniq -c >"$T/counts"
  line="fixed（$traces 本・$steps 手）:"
  for a in "${actions[@]}"; do
    n=$(awk -v a="$a" '$2 == a { print $1 }' "$T/counts")
    n=${n:-0}
    line="$line $a=$n"
    if [ "$n" = 0 ]; then
      echo "NG（$a が 1 回も起きない）: fixed"
      failed=1
    fi
  done
  echo "OK（各 action の到達）: $line"
fi

exit "$failed"
