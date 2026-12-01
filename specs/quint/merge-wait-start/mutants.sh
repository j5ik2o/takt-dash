#!/usr/bin/env bash
# mergeWaitStart.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #90）。
# (a) 原本の `fixed` が `safety`（5 つの不変条件の論理積）に違反せず、2 つの到達条件
#     （waitedAfterFinishTask・evidenceLost）がどちらも 1 本以上の跡で起きること、
#     mergeWaitStart_test.qnt の筋書きテスト（currentTest 1 件・fixedTest 6 件）がすべて通ること、
#     また修正前の `current` が `notBeforeWait`・`noStartWhileFinishing` に違反することを確かめる。
# (b) `mergeWaitStart.qnt` の 1 行だけを置き換えた最小変異を `fixed` で流し、
#     5 つの不変条件すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (c) `fixed` の跡を `--mbt --out-itf` で書き出し、9 個の有効 action すべてが 1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/merge-wait-start/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/mergeWaitStart.qnt"
test_spec="$dir/mergeWaitStart_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-50000}
seed=${SEED:-90}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses=(
  waitedAfterFinishTask
  evidenceLost
)

actions=(
  tick
  enterAwaitingMerge
  enqueueMergeTask
  startMergeTask
  finishMergeTask
  cleanupTasks
  reopen
  restart
  read
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "M01 completedAt を起点の候補に入れない|      val upstream = later(later(notif, completedAt(task)), prevStart)|      val upstream = later(notif, prevStart)|notBeforeWait"
  "M02 DoneNoTime かつ prevStart なしのときに観測時刻を候補に入れない|      val withObserved = if (task == DoneNoTime and prevStart == NoStart) later(upstream, At(clock)) else upstream|      val withObserved = upstream|notBeforeWait"
  "M03 仕上げタスク実行中（pending/running）に NoStart ではなく notif を返す|    else if (isActive(task)) NoStart|    else if (isActive(task)) notif|noStartWhileFinishing"
  "M04 読み取りのたびに起点を現在時刻で上書きする|      if (withObserved == NoStart) At(clock) else withObserved|      At(clock)|noReset"
  "M05 DoneNoTime のとき prevStart を見ずに毎回観測時刻を候補に入れる|      val withObserved = if (task == DoneNoTime and prevStart == NoStart) later(upstream, At(clock)) else upstream|      val withObserved = if (task == DoneNoTime) later(upstream, At(clock)) else upstream|noReset"
  "M06 前回の起点（prevStart）を候補に入れない|      val upstream = later(later(notif, completedAt(task)), prevStart)|      val upstream = later(notif, completedAt(task))|neverMovesBack"
  "M07 DoneNoTime かつ prevStart なしのときに未来時刻（clock + 1）を候補に入れる|      val withObserved = if (task == DoneNoTime and prevStart == NoStart) later(upstream, At(clock)) else upstream|      val withObserved = if (task == DoneNoTime and prevStart == NoStart) later(upstream, At(clock + 1)) else upstream|notInFuture"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# (a) 対照（原本の fixed）：safety に違反せず、2 つの到達条件すべてが起きる。
if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
  for w in "${witnesses[@]}"; do
    line=$(grep -E "^$w was witnessed in" "$work/log" || true)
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
  tail -5 "$work/log"
  failed=1
fi

# 対照（原本の筋書きテスト）：currentTest・fixedTest すべて通る。
for mod_spec in "currentTest:1" "fixedTest:6"; do
  mod=${mod_spec%%:*}
  expected=${mod_spec#*:}
  if "$quint" test "$test_spec" --main="$mod" >"$work/testlog" 2>&1; then
    passing=$(sed -nE 's/^ *([0-9]+) passing.*/\1/p' "$work/testlog" | tail -1)
    if [ "$passing" = "$expected" ]; then
      echo "OK（原本の筋書きテスト $mod は $expected 件がどれも通る）"
    else
      echo "NG（原本の筋書きテスト $mod の通過数が ${passing:-0}、期待は $expected 件）"
      failed=1
    fi
  else
    echo "NG（原本の筋書きテスト $mod が失敗した）"
    tail -5 "$work/testlog"
    failed=1
  fi
done

# 対照（修正前 current）：notBeforeWait と noStartWhileFinishing に違反する。
for inv in notBeforeWait noStartWhileFinishing; do
  if "$quint" run "$spec" --main=current --invariant="$inv" \
    --max-steps="$steps" --max-samples=20000 --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（current で $inv の違反が出ない）"
    failed=1
  elif grep -q '\[violation\]' "$work/log"; then
    echo "OK（current は $inv に違反する。$(seed_of "$work/log")）"
  else
    echo "NG（current の実行で quint が失敗した: $inv）"
    tail -5 "$work/log"
    failed=1
  fi
done

# (b) ミュータント：すべて狙った不変条件で [violation]（exit 非 0）を返す。
for m in "${mutants[@]}"; do
  IFS='|' read -r name before after inv <<<"$m"
  out="$work/mutant.qnt"
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    echo "NG（置き換える行が $count 行）: $name"
    failed=1
    continue
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
  if "$quint" run "$out" --main=fixed --invariant="$inv" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（$inv に違反が出ない）: $name"
    failed=1
  elif grep -q '\[violation\]' "$work/log"; then
    echo "OK（$inv に違反が出る。$(seed_of "$work/log")）: $name"
  else
    echo "NG（quint が失敗した）: $name"
    tail -5 "$work/log"
    failed=1
  fi
done

# (c) 各 action の到達確認（--mbt）。
rm -rf "$work/itf"
mkdir -p "$work/itf"
if ! "$quint" run "$spec" --main=fixed --max-steps="$steps" --max-samples="$traces" --n-traces="$traces" \
  --mbt --out-itf="$work/itf/t_{seq}.itf.json" --seed="$seed" >"$work/log" 2>&1; then
  echo "NG（--mbt の跡を書き出せない）: fixed"
  tail -5 "$work/log"
  failed=1
else
  jq -r '.states[]."mbt::actionTaken"' "$work/itf"/*.itf.json | sort | uniq -c >"$work/counts"
  line="fixed（$traces 本・$steps 手）:"
  for a in "${actions[@]}"; do
    n=$(awk -v a="$a" '$2 == a { print $1 }' "$work/counts")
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
