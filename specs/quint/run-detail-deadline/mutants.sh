#!/usr/bin/env bash
# runDetailDeadline.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #59、#180）。
# (a) 対照として、原本の `fixed` が `safety`（8 つの不変条件の論理積）に違反せず、
#     `runDetailDeadline_test.qnt` の筋書きテスト 12 件がすべて通ることを確かめる。
#     あわせて修正前の `current` が `backendAnswersFirst` に違反することも確かめる。
# (b) `runDetailDeadline.qnt` の 1 行だけを置き換えた最小変異を `fixed` で流し、8 つの不変条件の
#     すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (c) 原本の `fixed` で、`--witnesses` に渡した 2 つの到達条件
#     （`not(recoveryAfterInitTimeoutUnreachable)`・`not(slowSuccessUnreachable)`）が
#     それぞれ 1 本以上の跡で起きることを確かめる。
# (d) `fixed`・`withoutWaiterCheck`・`current` の跡を `--mbt --out-itf` で書き出し、各モジュールで
#     有効な action がすべて 1 回以上起きること、無効な action は 0 回であることを確かめる。
#     （`fixed` では `abandonedDequeue` と `webDeadlineExpires` を除く 7 つ、`withoutWaiterCheck` では
#     `abandonedDequeue` を含む 8 つ、`current` では `webDeadlineExpires` を含む 6 つ。）
# リポジトリの根から実行する: specs/quint/run-detail-deadline/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・MUTANT_SAMPLES・SEED・TRACES で変えられる（既定は README / ci-specs.json の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/runDetailDeadline.qnt"
test_spec="$dir/runDetailDeadline_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-60}
samples=${SAMPLES:-100000}
mutant_samples=${MUTANT_SAMPLES:-20000}
seed=${SEED:-0x59}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses=(
  "not(recoveryAfterInitTimeoutUnreachable)"
  "not(slowSuccessUnreachable)"
)

actions=(
  startRequest
  dequeue
  abandonedDequeue
  initDone
  callDone
  budgetExpires
  webDeadlineExpires
  advance
  stutter
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "M01 fixed の BUDGET を WEB_DEADLINE より大きい 55 にする|  import runDetailDeadline(WEB_DEADLINE = 50, BUDGET = 45, DETACH = \"call\", CHECK_WAITER = true).*|  import runDetailDeadline(WEB_DEADLINE = 50, BUDGET = 55, DETACH = \"call\", CHECK_WAITER = true).*|backendAnswersFirst"
  "M02 fixed の BUDGET を CALLS * CALL_TIMEOUT 未満の 30 に縮める|  import runDetailDeadline(WEB_DEADLINE = 50, BUDGET = 45, DETACH = \"call\", CHECK_WAITER = true).*|  import runDetailDeadline(WEB_DEADLINE = 50, BUDGET = 30, DETACH = \"call\", CHECK_WAITER = true).*|readyReadsWithinCallTimeoutsSucceed"
  "M03 endRequest で切り離し分岐を外し打ち切りで子プロセスを捨てる|    } else if (DETACHED or (DETACH == \"init\" and opPhase == OpInit)) all {|    } else if (false) all {|noKillByCancel"
  "M04 endRequest で初期化だけを切り離し呼び出し中の打ち切りで子プロセスを捨てる|    } else if (DETACHED or (DETACH == \"init\" and opPhase == OpInit)) all {|    } else if (opPhase == OpInit) all {|noKillByCancel"
  "M05 initDone で初期化完了後に procReady を true にしない|    procReady' = true,|    procReady' = false,|spawnsOnce"
  "M06 advance で BUDGET の期限を次の出来事時刻に含めない|      if (reqActive) min2(reqStartedAt + WEB_DEADLINE, if (BUDGET > 0) reqStartedAt + BUDGET else now + 1000)|      if (reqActive) reqStartedAt + WEB_DEADLINE|requestsAreBounded"
  "M07 startRequest で鍵待ちの waitingTasks を二重計上する|      waitingTasks' = waitingTasks + 1,|      waitingTasks' = waitingTasks + 2,|waitingTasksBoundedByWaiters"
  "M08 fixed で BUDGET = 15・CHECK_WAITER = false にする（鍵待ち要求が期限切れ後に読み取りを始める）|  import runDetailDeadline(WEB_DEADLINE = 50, BUDGET = 45, DETACH = \"call\", CHECK_WAITER = true).*|  import runDetailDeadline(WEB_DEADLINE = 50, BUDGET = 15, DETACH = \"call\", CHECK_WAITER = false).*|noReadsForAbandonedWaits"
  "M09 initDone で孤立した初期化のあとに DETACH == call で止めず呼び出しを始める|    if (opOrphan and (DETACH == \"init\" or DETACH == \"call\")) all {|    if (opOrphan and DETACH == \"init\") all {|noCallsAfterAbandon"
  "M10 callDone で孤立した呼び出しのあとに DETACH == call で止めず次の呼び出しを始める|    if (opCallsLeft > 1 and not(opOrphan and DETACH == \"call\")) all {|    if (opCallsLeft > 1) all {|noCallsAfterAbandon"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# (a) + (c) 対照（原本の fixed）：safety に違反せず、2 つの到達条件がどちらも 1 本以上の跡で起きる。
if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
  for w in "${witnesses[@]}"; do
    line=$(grep -F -- "$w was witnessed in" "$work/log" | head -1 || true)
    n=$(sed -nE 's/.* was witnessed in ([0-9]+) trace.*/\1/p' <<<"$line")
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

# (a) 対照（原本の筋書きテスト）：すべて通る。
total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")
if "$quint" test "$test_spec" --main=runDetailDeadline_test >"$work/testlog" 2>&1; then
  passing=$(sed -nE 's/^ *([0-9]+) passing.*/\1/p' "$work/testlog" | tail -1)
  if [ "$passing" = "$total_tests" ]; then
    echo "OK（原本は筋書き $total_tests 件がどれも通る）"
  else
    echo "NG（原本の筋書きテスト通過数が ${passing:-0}、期待は $total_tests 件）"
    failed=1
  fi
else
  echo "NG（原本の筋書きテストが失敗した）"
  tail -5 "$work/testlog"
  failed=1
fi

# (a) 対照（修正前 current）：backendAnswersFirst に違反する。
if "$quint" run "$spec" --main=current --invariant=backendAnswersFirst \
  --max-steps=40 --max-samples="$mutant_samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "NG（current で backendAnswersFirst の違反が出ない）"
  failed=1
elif grep -q '\[violation\]' "$work/log"; then
  echo "OK（current は backendAnswersFirst に違反する。$(seed_of "$work/log")）"
else
  echo "NG（current の実行で quint が失敗した）"
  tail -5 "$work/log"
  failed=1
fi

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
    --max-steps="$steps" --max-samples="$mutant_samples" --seed="$seed" >"$work/log" 2>&1; then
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

# (d) 各 action の到達確認（--mbt --out-itf）。
for main in fixed withoutWaiterCheck current; do
  rm -rf "$work/itf"
  mkdir -p "$work/itf"
  if ! "$quint" run "$spec" --main="$main" --max-steps="$steps" --max-samples="$traces" --n-traces="$traces" \
    --mbt --out-itf="$work/itf/t_{seq}.itf.json" --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（--mbt の跡を書き出せない）: $main"
    tail -5 "$work/log"
    failed=1
    continue
  fi
  jq -r '.states[]."mbt::actionTaken"' "$work/itf"/*.itf.json | sort | uniq -c >"$work/counts"
  line="$main（$traces 本・$steps 手）:"
  for a in "${actions[@]}"; do
    n=$(awk -v a="$a" '$2 == a { print $1 }' "$work/counts")
    n=${n:-0}
    line="$line $a=$n"
    want=1
    if [ "$main" = fixed ] && { [ "$a" = abandonedDequeue ] || [ "$a" = webDeadlineExpires ]; }; then
      want=0
    elif [ "$main" = withoutWaiterCheck ] && [ "$a" = webDeadlineExpires ]; then
      want=0
    elif [ "$main" = current ] && { [ "$a" = dequeue ] || [ "$a" = abandonedDequeue ] || [ "$a" = budgetExpires ]; }; then
      want=0
    fi
    if [ "$want" = 1 ] && [ "$n" = 0 ]; then
      echo "NG（$a が 1 回も起きない）: $main"
      failed=1
    fi
    if [ "$want" = 0 ] && [ "$n" != 0 ]; then
      echo "NG（$a は起きないはずが $n 回起きた）: $main"
      failed=1
    fi
  done
  echo "OK（各 action の到達）: $line"
done

exit "$failed"
