#!/usr/bin/env bash
# shutdownDeadline.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #364）。
# (a) 対照として、原本の `fixed` が `safety`（6 つの不変条件の論理積）に違反せず、
#     8 つの到達条件すべてに届くこと、筋書きテスト 11 件がすべて通ること、また修正前・途中の 6 モジュール
#     （`current`・`deadlineOnly`・`parallelOnly`・`withoutCycleCancel`・`immediateCancel`・`withoutTaskAbort`）が
#     狙った不変条件に違反することを確かめる。
#     さらに、`shutdownDeadline.qnt` の 1 行だけを置き換えた最小変異を `fixed` で流し、
#     6 つの不変条件すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (b) `fixed` の跡を `--mbt` で書き出し、7 個の action すべてが 1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/backend-shutdown-deadline/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/shutdownDeadline.qnt"
test_spec="$dir/shutdownDeadline_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-60}
samples=${SAMPLES:-50000}
seed=${SEED:-0x364}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses=(
  stoppedWithEverythingClosed
  unresponsiveServerGaveUp
  busyChildAbandoned
  busyChildKilledAfterOperation
  stoppedDuringACycle
  shortCycleCompletedBeforeStop
  longCycleCancelled
  cycleHeldSessionClosedAfterCancel
)

actions=(
  signal
  cycleEnds
  cancelCycle
  complete
  operationEnds
  tick
  finishStop
)

# 修正前・途中の版（モジュール名|違反が出るはずの不変条件）
broken_modules=(
  "current|stopBeforeExitTimeout"
  "deadlineOnly|respondingSessionsClosed"
  "parallelOnly|stopBeforeExitTimeout"
  "withoutCycleCancel|respondingSessionsClosed"
  "immediateCancel|shortCyclesComplete"
  "withoutTaskAbort|respondingSessionsClosed"
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "M01 tick の上限判定（overDeadline）を無効化する|      DEADLINE and (sinceSignal + 1 >= STOP_DEADLINE or (phase == Stopping and nextClock >= SHUTDOWN_DEADLINE))|      false|stopBeforeExitTimeout"
  "M02 tick の上限判定で閉じる段の上限（SHUTDOWN_DEADLINE）を見ない|      DEADLINE and (sinceSignal + 1 >= STOP_DEADLINE or (phase == Stopping and nextClock >= SHUTDOWN_DEADLINE))|      DEADLINE and (sinceSignal + 1 >= STOP_DEADLINE)|closesWithinDeadline"
  "M03 startClosing で並列開始せず 1 件ずつ順に閉じる（応答する HTTP を見捨てる）|    if (PARALLEL) ITEMS.mapBy(i => { ...its.get(i), status: Closing }) else startNext(its)|    startNext(its)|respondingSessionsClosed"
  "M04 cancelCycle で周期の読み取りタスクの鍵を解放しない（応答する HTTP を見捨てる）|    items' = startClosing(if (ABORT_CYCLE_TASKS) releaseCycleHeld(items) else items),|    items' = startClosing(items),|respondingSessionsClosed"
  "M05 tick で Draining のまま CYCLE_GRACE を過ぎても進められる|      phase == Draining implies (cycleElapsed < cycleLength and (not(CANCEL_CYCLE) or cycleElapsed < CYCLE_GRACE)),|      phase == Draining implies (cycleElapsed < cycleLength),|respondingSessionsClosed"
  "M06 startClosing で並列開始せず 1 件ずつ順に閉じる（鍵の空いた子プロセスを見捨てる）|    if (PARALLEL) ITEMS.mapBy(i => { ...its.get(i), status: Closing }) else startNext(its)|    startNext(its)|idleChildrenKilled"
  "M07 cancelCycle で周期の読み取りタスクの鍵を解放しない（鍵の空いた子プロセスを見捨てる）|    items' = startClosing(if (ABORT_CYCLE_TASKS) releaseCycleHeld(items) else items),|    items' = startClosing(items),|idleChildrenKilled"
  "M08 tick で閉じる段の上限より 1 秒早く打ち切って見捨てる|      DEADLINE and (sinceSignal + 1 >= STOP_DEADLINE or (phase == Stopping and nextClock >= SHUTDOWN_DEADLINE))|      DEADLINE and (sinceSignal + 1 >= STOP_DEADLINE or (phase == Stopping and nextClock >= SHUTDOWN_DEADLINE - 1))|abandonOnlyAtDeadline"
  "M09 tickItem で応答しない HTTP の個別打ち切りを GaveUp ではなく Abandoned にする|      else if (it.elapsed + 1 >= CLOSE_BOUND) { ...it, status: GaveUp, elapsed: it.elapsed + 1 }|      else if (it.elapsed + 1 >= CLOSE_BOUND) { ...it, status: Abandoned, elapsed: it.elapsed + 1 }|abandonOnlyAtDeadline"
  "M10 cancelCycle で CYCLE_GRACE を待たず即座に周期を打ち切る|    cycleElapsed == CYCLE_GRACE,|    cycleElapsed == 0,|shortCyclesComplete"
  "M11 cancelCycle の境界条件を cycleElapsed <= cycleLength に緩める|    cycleElapsed < cycleLength,|    cycleElapsed <= cycleLength,|shortCyclesComplete"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# 対照（原本の fixed）：safety に違反せず、8 つの到達条件すべてが起きる。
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

# 対照（原本の筋書きテスト）：すべて通る。
total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")
if "$quint" test "$test_spec" --main=shutdownDeadline_test >"$work/testlog" 2>&1; then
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

# 対照（修正前・途中の 6 モジュール）：狙った不変条件に違反する。
for b in "${broken_modules[@]}"; do
  IFS='|' read -r mod inv <<<"$b"
  if "$quint" run "$spec" --main="$mod" --invariant="$inv" \
    --max-steps="$steps" --max-samples=10000 --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（$mod で $inv の違反が出ない）"
    failed=1
  elif grep -q '\[violation\]' "$work/log"; then
    echo "OK（$mod は $inv に違反する。$(seed_of "$work/log")）"
  else
    echo "NG（$mod の実行で quint が失敗した）"
    tail -5 "$work/log"
    failed=1
  fi
done

# (a) ミュータント：すべて狙った不変条件で [violation]（exit 非 0）を返す。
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

# (b) 各 action の到達確認（--mbt）。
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
