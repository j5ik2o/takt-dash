#!/usr/bin/env bash
# runTargetExclusion.qnt の不変条件と到達条件が恒真でないことと、各 action に届くことを確かめる（issue #336）。
# (a) 原本の `fixed` が `safety` に違反せず、12 の到達条件がどれも 1 本以上の跡で起きること、
#     筋書きテスト（currentTest 4 件・currentConcurrentTest 1 件・fixedTest 13 件）がすべて通ること、
#     修正前の `current`・`currentConcurrent` が経路ごとの重なりの不変条件に違反し、
#     `current`（concurrency: 1）が親の生きている run どうしの同じチェックアウトの重なりには違反しないことを確かめる。
# (b) 1 行だけを置き換えた変異を `fixed` で流し、狙った不変条件で `[violation]` が出ること（I 変異 10）と、
#     `safety` は通るのに狙った到達条件が 0 本になること（W 変異 3。何でも止める版でも安全は満たせるため）を確かめる。
# (c) `fixed` の跡を `--mbt --out-itf` で書き出し、14 個の action すべてが 1 回以上起きることを確かめる。
# (d) 跡で見た異なる状態と遷移の数を、TRACES 本と COUNT_TRACES 本で数える（検査の大きさの下限）。
# リポジトリの根から実行する: specs/quint/run-target-exclusion/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES・COUNT_TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/runTargetExclusion.qnt"
test_spec="$dir/runTargetExclusion_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-20}
samples=${SAMPLES:-20000}
seed=${SEED:-0x336}
traces=${TRACES:-1000}
count_traces=${COUNT_TRACES:-5000}

T=$(mktemp -d) || exit 1
cleanup() {
  rm -rf "${T:?}/w"
  rmdir "${T:?}"
}
trap cleanup EXIT
mkdir "${T:?}/w"
work="${T:?}/w"

witnesses=(twoTargetsConcurrently twoTargetsInOneCheckout reacquiredAfterCrash pipelineRefused queueWaitsForTarget staleLockRecovered claimAbandonedReleased claimInProgressBlocksOthers leakedThenCrashedRecovered forceFailedHolderKept orphansBlockRecovery staleReadOutdated)
actions=(start claim markRunning abandonClaim refusePipeline finish finishLeaked forceFail crash reapOrphans crashLeaked recover readStale commitStale)
tests=("currentTest:4" "currentConcurrentTest:1" "fixedTest:13")
current_violations=("current:noOverlapViaPipeline" "current:noOverlapAcrossCheckouts" "current:noOverlapInOneCheckout" "currentConcurrent:noOverlapInOneCheckout")
# 修正前でも違反しないはずの組（concurrency: 1 は、親が生きている run どうしの同じチェックアウトの重なりを防ぐ）。
current_holds=("current:noLiveOverlapInOneCheckout")

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
invariant_mutants=(
  "I01 --pipeline が対象のロックを見ない|    rs.get(s).status == Pending and projectAllows(rs, s) and targetAllows(fixed, lock, rs.get(s).target)|    rs.get(s).status == Pending and projectAllows(rs, s) and (rs.get(s).entry == Pipeline or targetAllows(fixed, lock, rs.get(s).target))|noTargetOverlap"
  "I02 キューの取り出しが対象のロックを見ない|    rs.get(s).status == Pending and projectAllows(rs, s) and targetAllows(fixed, lock, rs.get(s).target)|    rs.get(s).status == Pending and projectAllows(rs, s) and (rs.get(s).entry == Queue or targetAllows(fixed, lock, rs.get(s).target))|noTargetOverlap"
  "I03 (a) が持ち主のプロセスが生きていても取り戻す|    holderDead(runs, targetLock, t),|    targetLock.get(t) != FREE,|noTargetOverlap"
  "I04 (b) が動いている持ち主（記録 running）からも取り戻す|    lock.get(t) != FREE and st.get(t) == Finished|    lock.get(t) != FREE and st.get(t) != Starting|noTargetOverlap"
  "I05 --pipeline が始めるときにロックを取らない|      targetLock' = if (FIXED) targetLock.set(t, s) else targetLock,|      targetLock' = targetLock,|noTargetOverlap"
  "I06 (b) が取り出しの途中（記録 starting）の持ち主からも取り戻す|    lock.get(t) != FREE and st.get(t) == Finished|    lock.get(t) != FREE and st.get(t) != Holding|noTargetOverlap"
  "I07 取り出しをやめてもロックを返さない|    targetLock' = releaseBy(targetLock, runs.get(s).target, s),  // 取り出しをやめたら返す|    targetLock' = targetLock,|lockHolderValid"
  "I08 (b) がタスクストアを読み、force-fail のタスクの持ち主からも取り戻す|    lock.get(t) != FREE and st.get(t) == Finished|    lock.get(t) != FREE and (st.get(t) == Finished or rs.get(lock.get(t)).storeFailed)|noTargetOverlap"
  "I09 (b) が消す前に確かめ直さない|    seen.get(t) != FREE and lock.get(t) == seen.get(t) and staleRecoverable(rs, lock, st, t)|    seen.get(t) != FREE|runningHoldsLock"
  "I10 (a) が親の死だけを見て、子が残るうちに取り戻す|    lock.get(t) != FREE and rs.get(lock.get(t)).status == Crashed|    lock.get(t) != FREE and (rs.get(lock.get(t)).status == Crashed or rs.get(lock.get(t)).status == Orphaned)|noTargetOverlap"
)

# 名前|置き換える前の行|置き換えた後の行|0 本になるはずの到達条件
witness_mutants=(
  "W01 ロックを対象ごとでなく1つにする（粗すぎる鍵）|    not(fixed) or lock.get(t) == FREE|    not(fixed) or TARGETS.forall(u => lock.get(u) == FREE)|twoTargetsConcurrently"
  "W02 持ち主が死んだロックを取り戻さない|    holderDead(runs, targetLock, t),|    false,|reacquiredAfterCrash"
  "W03 消し忘れのロックを (b) で取り戻さない|    staleRecoverable(runs, targetLock, lockState, t),|    false,|staleLockRecovered"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

witness_count() {
  sed -nE "s/^$2 was witnessed in ([0-9]+) trace.*/\1/p" "$1"
}

mutate() {
  local before=$1 after=$2 out=$3 count
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    return 1
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
}

failed=0

# (a) 対照（原本の fixed）。
if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
  for w in "${witnesses[@]}"; do
    n=$(witness_count "$work/log" "$w")
    if [ -z "$n" ] || [ "$n" = 0 ]; then
      echo "NG（fixed の到達条件 $w が起きない）"
      failed=1
    else
      echo "OK（fixed 到達条件）: $w $n / $samples"
    fi
  done
else
  echo "NG（原本 fixed で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi

for mod_spec in "${tests[@]}"; do
  mod=${mod_spec%%:*}
  expected=${mod_spec#*:}
  if "$quint" test "$test_spec" --main="$mod" >"$work/testlog" 2>&1; then
    passing=$(sed -nE 's/^ *([0-9]+) passing.*/\1/p' "$work/testlog" | tail -1)
    if [ "$passing" = "$expected" ]; then
      echo "OK（筋書きテスト $mod は $expected 件がどれも通る）"
    else
      echo "NG（筋書きテスト $mod の通過数が ${passing:-0}、期待は $expected 件）"
      failed=1
    fi
  else
    echo "NG（筋書きテスト $mod が失敗した）"
    tail -5 "$work/testlog"
    failed=1
  fi
done

for pair in "${current_violations[@]}"; do
  main=${pair%%:*}
  inv=${pair#*:}
  if "$quint" run "$spec" --main="$main" --invariant="$inv" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（$main で $inv の違反が出ない）"
    failed=1
  elif grep -q '\[violation\]' "$work/log"; then
    echo "OK（$main は $inv に違反する。$(seed_of "$work/log")）"
  else
    echo "NG（$main の実行で quint が失敗した: $inv）"
    tail -5 "$work/log"
    failed=1
  fi
done

for pair in "${current_holds[@]}"; do
  main=${pair%%:*}
  inv=${pair#*:}
  if "$quint" run "$spec" --main="$main" --invariant="$inv" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
    echo "OK（$main は $inv に違反しない）"
  else
    echo "NG（$main が $inv に違反した。$(seed_of "$work/log")）"
    failed=1
  fi
done

# (b) I 変異：狙った不変条件で [violation]。
for m in "${invariant_mutants[@]}"; do
  IFS='|' read -r name before after inv <<<"$m"
  if ! mutate "$before" "$after" "$work/mutant.qnt"; then
    echo "NG（置き換える行が 1 行でない）: $name"
    failed=1
    continue
  fi
  if "$quint" run "$work/mutant.qnt" --main=fixed --invariant="$inv" \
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

# (b) W 変異：safety は通るが、狙った到達条件が 0 本。
for m in "${witness_mutants[@]}"; do
  IFS='|' read -r name before after wit <<<"$m"
  if ! mutate "$before" "$after" "$work/mutant.qnt"; then
    echo "NG（置き換える行が 1 行でない）: $name"
    failed=1
    continue
  fi
  if ! "$quint" run "$work/mutant.qnt" --main=fixed --invariant=safety --witnesses "$wit" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（W 変異で safety が通らない）: $name"
    tail -5 "$work/log"
    failed=1
    continue
  fi
  n=$(witness_count "$work/log" "$wit")
  if [ "$n" = 0 ]; then
    echo "OK（safety は通り、$wit は 0 本）: $name"
  else
    echo "NG（$wit が ${n:-出力なし} 本）: $name"
    failed=1
  fi
done

# (c) 各 action の到達確認（--mbt）。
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

# (d) 検査の大きさ：跡で見た異なる状態と遷移の数（下限）。跡の本数を COUNT_TRACES に増やして伸びを見る。
counter="$(cd "$dir/.." && pwd)/count_itf_states.py"
for n in "$traces" "$count_traces"; do
  rm -rf "$work/count"
  mkdir -p "$work/count"
  if "$quint" run "$spec" --main=fixed --max-steps="$steps" --max-samples="$n" --n-traces="$n" \
    --mbt --out-itf="$work/count/t_{seq}.itf.json" --seed="$seed" >"$work/log" 2>&1; then
    if size=$(python3 -I "$counter" "$work/count"); then
      echo "OK（検査の大きさ、$steps 手）: $size"
    else
      echo "NG（跡の状態を数えられない）: 検査の大きさ $n 本"
      failed=1
    fi
  else
    echo "NG（--mbt の跡を書き出せない）: 検査の大きさ $n 本"
    failed=1
  fi
done

exit "$failed"
