#!/usr/bin/env bash
# pollerEventRecording.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #26）。
# (a) 原本の `fixed` が `safety`（3 つの不変条件の論理積）に違反せず、到達条件
#     （recoveredAndRecorded・held）がどちらも 1 本以上の跡で起きること、
#     pollerEventRecording_test.qnt の筋書きテスト（currentTest 1 件・fixedTest 3 件）がすべて通ること、
#     また修正前の `current` が `noLoss` に違反することを確かめる。
# (b) `pollerEventRecording.qnt` の 1 行だけを置き換えた最小変異を `fixed` で流し、
#     3 つの不変条件（noLoss・atMostOnce・restoredIsPaired）すべてについて、
#     狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (c) `fixed` の跡を `--mbt --out-itf` で書き出し、6 個の action すべてが 1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/poller-event-recording/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README / ci-specs.json の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/pollerEventRecording.qnt"
test_spec="$dir/pollerEventRecording_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-10000}
seed=${SEED:-26}
traces=${TRACES:-1000}
T=$(mktemp -d) || exit 1
trap 'rm -rf "${T:?}"' EXIT

witnesses=(
  recoveredAndRecorded
  held
)

actions=(
  init
  setMcp
  setDb
  failedCycle
  succeededCycle
  rebuild
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "P01 failedCycle で記録失敗時に未記録の接続断を保持しない|      held' = if (recordOk) false else (HOLD_UNRECORDED_LOST and hasLost),|      held' = false,|noLoss"
  "P02 succeededCycle で保持中の接続断の再試行（retried）を外す|    val retried = HOLD_UNRECORDED_LOST and held|    val retried = false|noLoss"
  "P03 succeededCycle で記録失敗時に保持（held）を消してしまう|      held' = if (recordOk) false else held,|      held' = false,|noLoss"
  "P04 failedCycle で hasLost を見ずに記録成功のたび recordedLost を増やす|      recordedLost' = if (hasLost and recordOk) recordedLost + 1 else recordedLost,|      recordedLost' = if (recordOk) recordedLost + 1 else recordedLost,|atMostOnce"
  "P05 succeededCycle で retried を見ずに記録成功のたび recordedLost を増やす|      recordedLost' = if (retried and recordOk) recordedLost + 1 else recordedLost,|      recordedLost' = if (recordOk) recordedLost + 1 else recordedLost,|atMostOnce"
  "P06 succeededCycle で再試行の接続断を記録せず復帰だけ記録する|      recordedLost' = if (retried and recordOk) recordedLost + 1 else recordedLost,|      recordedLost' = recordedLost,|restoredIsPaired"
  "P07 succeededCycle で restored を見ずに記録成功のたび recordedRestored を増やす|      recordedRestored' = if (restored and recordOk) recordedRestored + 1 else recordedRestored,|      recordedRestored' = if (recordOk) recordedRestored + 1 else recordedRestored,|restoredIsPaired"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# (a) 対照（原本の fixed）：safety に違反せず、到達条件すべてが起きる。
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
for mod_spec in "currentTest:1" "fixedTest:3"; do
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

# 対照（修正前 current）：noLoss に違反する。
if "$quint" run "$spec" --main=current --invariant=noLoss \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$T/log" 2>&1; then
  echo "NG（current で noLoss の違反が出ない）"
  failed=1
elif grep -q '\[violation\]' "$T/log"; then
  echo "OK（current は noLoss に違反する。$(seed_of "$T/log")）"
else
  echo "NG（current の実行で quint が失敗した: noLoss）"
  tail -5 "$T/log"
  failed=1
fi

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
rm -rf "${T:?}/itf"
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
