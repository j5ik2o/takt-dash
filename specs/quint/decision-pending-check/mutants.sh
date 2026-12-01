#!/usr/bin/env bash
# pendingCheck.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #319）。
# (a) 原本の typecheck・筋書きテスト・fixed の run を通したうえで、行を 1 つ置き換えた変異を `fixed` で流し、
#     4 つの不変条件（sentRevisionIsListed・sentAnswerGoesToListedGoal・writesMatchPendingList・
#     appliedRevisionIsCurrent）のどれにも違反（[violation]・終了コード非 0）が出ることを確かめる。
#     対照として、TAKT_GUARD を外した変異が writesMatchPendingList を破らないことも確かめる。
# (b) `fixed` で到達条件（freshRegistrationApplied・correctAnswerSent・staleWriteRejected）が
#     どれも 1 本以上の跡で起きることと、`--mbt` で書き出した跡で 5 つの action
#     （taktRevise・poll・render・decideRegistration・answer）がすべて 1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/decision-pending-check/mutants.sh
# 手数・サンプル数・seed・跡の数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/pendingCheck.qnt"
test_spec="$dir/pendingCheck_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-20}
samples=${SAMPLES:-50000}
seed=${SEED:-0x319}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# 名前|置き換える前の行|置き換えた後の行|見る不変条件|期待（violation または none）
mutants=(
  "decideRegistration の一覧照合を外す|    val accepted = if (CHECK) screenRevision == storeRevision else true|    val accepted = true|sentRevisionIsListed|violation"
  "decideRegistration の一覧照合を <= に緩める|    val accepted = if (CHECK) screenRevision == storeRevision else true|    val accepted = if (CHECK) screenRevision <= storeRevision else true|sentRevisionIsListed|violation"
  "decideRegistration で一覧が空（0）のときも通す|    val accepted = if (CHECK) screenRevision == storeRevision else true|    val accepted = if (CHECK) (screenRevision == storeRevision or storeRevision == 0) else true|writesMatchPendingList|violation"
  "answer で goal_id 未指定を一覧のゴールへ補わず送る|    val target = if (CHECK or requested == NO_GOAL) OWNER else requested|    val target = requested|sentAnswerGoesToListedGoal|violation"
  "fixed の backend 照合（CHECK）を無効にする（回答）|  import pendingCheck(CHECK = true, TAKT_GUARD = true).*|  import pendingCheck(CHECK = false, TAKT_GUARD = true).*|sentAnswerGoesToListedGoal|violation"
  "fixed の backend 照合（CHECK）を無効にする（受け入れ条件全体）|  import pendingCheck(CHECK = true, TAKT_GUARD = true).*|  import pendingCheck(CHECK = false, TAKT_GUARD = true).*|writesMatchPendingList|violation"
  "decideRegistration の takt-mcp 照合ガードを外す|    val applies = accepted and taktPending and (if (TAKT_GUARD) screenRevision == taktRevision else true)|    val applies = accepted and taktPending|appliedRevisionIsCurrent|violation"
  "decideRegistration の takt-mcp 照合を <= に緩める|    val applies = accepted and taktPending and (if (TAKT_GUARD) screenRevision == taktRevision else true)|    val applies = accepted and taktPending and (if (TAKT_GUARD) screenRevision <= taktRevision else true)|appliedRevisionIsCurrent|violation"
  "decideRegistration の takt-mcp 照合ガードを外しても backend 照合条件は破れない（対照）|    val applies = accepted and taktPending and (if (TAKT_GUARD) screenRevision == taktRevision else true)|    val applies = accepted and taktPending|writesMatchPendingList|none"
)

witnesses=(
  freshRegistrationApplied
  correctAnswerSent
  staleWriteRejected
)

actions=(
  taktRevise
  poll
  render
  decideRegistration
  answer
)

failed=0

# 対照：原本の型検査・筋書きテスト・不変条件と到達条件。
if "$quint" typecheck "$spec" >"$work/log" 2>&1 && "$quint" typecheck "$test_spec" >"$work/log" 2>&1; then
  echo "OK（原本は typecheck を通る）"
else
  echo "NG（原本の typecheck が失敗）"
  tail -5 "$work/log"
  failed=1
fi

total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")
if "$quint" test "$test_spec" --main=pendingCheck_test >"$work/testlog" 2>&1; then
  passed=$(sed -nE 's/^ *ok ([A-Za-z0-9_]+) passed.*/\1/p' "$work/testlog" | wc -l | tr -d ' ')
  if [ "$passed" = "$total_tests" ]; then
    echo "OK（原本は筋書き $total_tests 件がどれも通る）"
  else
    echo "NG（原本の筋書き通過数が $passed / $total_tests）"
    tail -5 "$work/testlog"
    failed=1
  fi
else
  echo "NG（原本の筋書きテストが失敗）"
  tail -5 "$work/testlog"
  failed=1
fi

if "$quint" run "$spec" --main=fixed \
  --invariant="writesMatchPendingList and appliedRevisionIsCurrent" \
  --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本は違反なし）"
  for w in "${witnesses[@]}"; do
    line=$(grep -E "^$w was witnessed in" "$work/log" || true)
    n=$(sed -nE 's/^[A-Za-z0-9_]+ was witnessed in ([0-9]+) trace.*/\1/p' <<<"$line")
    if [ -z "$n" ] || [ "$n" = 0 ]; then
      echo "NG（到達条件 $w が起きない）: ${line:-出力なし}"
      failed=1
    else
      echo "OK（到達条件）: $line"
    fi
  done
else
  echo "NG（原本で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi

# (a) 変異検査。
for m in "${mutants[@]}"; do
  IFS='|' read -r name before after check expect <<<"$m"
  out="$work/mutant.qnt"
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    echo "NG（置き換える行が $count 行）: $name"
    failed=1
    continue
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
  if "$quint" run "$out" --main=fixed --invariant="$check" --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
    if [ "$expect" = none ]; then
      echo "OK（$check に違反が出ない）: $name"
    else
      echo "NG（$check に違反が出ない）: $name"
      failed=1
    fi
  elif grep -q '\[violation\]' "$work/log"; then
    if [ "$expect" = violation ]; then
      echo "OK（$check に違反が出る）: $name"
    else
      echo "NG（$check に違反が出る）: $name"
      grep -m1 'reproduce' "$work/log" || true
      failed=1
    fi
  else
    echo "NG（quint が失敗した）: $name"
    tail -5 "$work/log"
    failed=1
  fi
done

# (b) 各 action が起きた回数。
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
  action_failed=0
  for a in "${actions[@]}"; do
    n=$(awk -v a="$a" '$2 == a { print $1 }' "$work/counts")
    n=${n:-0}
    line="$line $a=$n"
    if [ "$n" = 0 ]; then
      echo "NG（$a が 1 回も起きない）: fixed"
      action_failed=1
      failed=1
    fi
  done
  if [ "$action_failed" = 0 ]; then
    echo "OK（action 到達）: $line"
  else
    echo "$line"
  fi
fi

exit "$failed"
