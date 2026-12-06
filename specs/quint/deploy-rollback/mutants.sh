#!/usr/bin/env bash
# deployRollback.qnt の不変条件と到達条件が恒真でないことと、各 action に届くことを確かめる（issue #302）。
# (a) 原本の `fixed` が `safety` に違反せず、6 つの到達条件がどれも 1 本以上の跡で起きること、
#     筋書きテスト（currentTest 2 件・fixedTest 8 件）がすべて通ること、
#     修正前の `current` が `onlyGreenDeployed` と `settledVerified` に違反することを確かめる。
# (b) 1 行だけを置き換えた変異を `fixed` で流し、狙った不変条件で `[violation]` が出ること（I 変異 9）と、
#     `safety` は通るのに狙った到達条件が 0 本になること（W 変異 3）を確かめる。
# (c) `fixed` の跡を `--mbt --out-itf` で書き出し、12 個の action すべてが 1 回以上起きることを確かめる。
# (d) 跡で見た異なる状態と遷移の数を、TRACES 本と COUNT_TRACES 本で数える（検査の大きさの下限）。
# リポジトリの根から実行する: specs/quint/deploy-rollback/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES・COUNT_TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/deployRollback.qnt"
test_spec="$dir/deployRollback_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-14}
samples=${SAMPLES:-20000}
seed=${SEED:-0x302}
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

witnesses=(deployedNew rolledBack halted abortedByPreflight skippedRed passedBehindTip)
actions=(pushMain ciFinish envChange pickCandidate buildOk buildFail preflight stopAndBackup switchOver verify rollback rollbackCheck)
tests=("currentTest:2" "fixedTest:8")
current_violations=("current:onlyGreenDeployed" "current:settledVerified")

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
invariant_mutants=(
  "I01 CI を見ずに候補を選ぶ|    VERSIONS.filter(c => c <= tip and c > current and not(rejected.contains(c)) and ci.get(c) == Green)|    VERSIONS.filter(c => c <= tip and c > current and not(rejected.contains(c)))|onlyGreenDeployed"
  "I02 後の確認に落ちても戻さない（報告だけ）|      phase' = if (pass) Idle else if (FIXED) RollingBack else Idle,|      phase' = Idle,|settledVerified"
  "I03 動いているディレクトリで build する（前の版を残さない）|    releases' = if (FIXED) releases.union(Set(c)) else Set(c),|    releases' = Set(c),|previousKept"
  "I04 戻すときに DB を退避から戻さない|    db' = backup,|    db' = db,|dbReadable"
  "I05 戻しで current を付け替えない|    current' = previous,|    current' = cand,|rollbackReturnsPrevious"
  "I06 戻しでジョブを起こし直さない（落ちた版が動き続ける）|    serving' = previous,|    serving' = serving,|unverifiedOnlyInWindow"
  "I07 合格のあとの片づけで current のディレクトリを消す|      releases' = if (pass) releases.filter(v => v == cand or v == previous) else releases,|      releases' = if (pass) releases.filter(v => v == previous) else releases,|currentKept"
  "I08 prod-check が今のまま origin/main を含むことを求める|    healthy.get(v) and envOk and (FIXED or v == tip)|    healthy.get(v) and envOk and v == tip|noFalseReject"
  "I09 戻した版を選び直す|    VERSIONS.filter(c => c <= tip and c > current and not(rejected.contains(c)) and ci.get(c) == Green)|    VERSIONS.filter(c => c <= tip and c > current and ci.get(c) == Green)|noRedeployRejected"
)

# 名前|置き換える前の行|置き換えた後の行|0 本になるはずの到達条件
witness_mutants=(
  "W01 反映の前の確認を外す|    val ok = not(FIXED) or (healthy.get(current) and envOk)|    val ok = true|abortedByPreflight"
  "W02 切り替えない（何もしない版）|    phase == Stopped,|    false,|deployedNew"
  "W03 戻さない（戻し待ちのまま）|    phase == RollingBack,|    false,|rolledBack"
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
