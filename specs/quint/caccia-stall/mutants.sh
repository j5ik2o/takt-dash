#!/usr/bin/env bash
# cacciaStall.qnt の不変条件と到達条件が恒真でないことと、各 action に届くことを確かめる（issue #336）。
# (a) 原本の `fixed` が `safety` に違反せず、7 つの到達条件がどれも 1 本以上の跡で起きること、
#     筋書きテスト（currentTest 1 件・fixedTest 8 件）がすべて通ること、
#     修正前の `current` が `noRoundOnRepeatedFindings` に違反することを確かめる。
# (b) 1 行だけを置き換えた変異を `fixed` で流し、狙った不変条件で `[violation]` が出ること（I 変異 6）と、
#     `safety` は通るのに狙った到達条件が 0 本になること（W 変異 2。何もしない版でも安全は満たせるため）を確かめる。
# (c) `fixed` の跡を `--mbt --out-itf` で書き出し、4 個の action すべてが 1 回以上起きることを確かめる。
# (d) 跡で見た異なる状態と遷移の数を、TRACES 本と COUNT_TRACES 本で数える（検査の大きさの下限）。
# リポジトリの根から実行する: specs/quint/caccia-stall/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES・COUNT_TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/cacciaStall.qnt"
test_spec="$dir/cacciaStall_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-12}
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

witnesses=(stalledStop limitStop successStop failedStop partialProgressContinues limitWithChangingFindings stalledAtLimitRound)
actions=(review fixAndPush dismissAll validButNoCommit)
tests=("currentTest:1" "fixedTest:8")
current_violations=("current:noRoundOnRepeatedFindings")

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
invariant_mutants=(
  "I01 停滞の判定を外す|    else if (fixed and stalled(r, p, n)) (Stopped, Stalled)|    else if (false) (Stopped, Stalled)|noRoundOnRepeatedFindings"
  "I02 指摘が1つでも残れば停滞とする|    else if (fixed and stalled(r, p, n)) (Stopped, Stalled)|    else if (fixed and r >= 1 and p.intersect(n) != Set()) (Stopped, Stalled)|stallOnlyOnRepeat"
  "I03 上限の比較を1つずらす|    else if (r >= MAX_ROUNDS) (Stopped, Limit)|    else if (r > MAX_ROUNDS) (Stopped, Limit)|boundedRounds"
  "I04 指摘が1件なら成功とする|    if (n == Set()) (Stopped, Success)|    if (n.size() <= 1) (Stopped, Success)|successMeansClear"
  "I05 上限の1周前で止める|    else if (r >= MAX_ROUNDS) (Stopped, Limit)|    else if (r >= MAX_ROUNDS - 1) (Stopped, Limit)|limitOnlyAtMax"
  "I06 上限の周では停滞を判定しない（上限を先に判定する）|    else if (fixed and stalled(r, p, n)) (Stopped, Stalled)|    else if (fixed and stalled(r, p, n) and r < MAX_ROUNDS) (Stopped, Stalled)|stallBeforeLimit"
)

# 名前|置き換える前の行|置き換えた後の行|0 本になるはずの到達条件
witness_mutants=(
  "W01 push しない（何もしない版）|    phase == Fixing and outcome == InProgress,|    false,|stalledStop"
  "W02 前の周の指紋を次の周へ持ち越さない（毎回止まる）|    prev' = threads,|    prev' = Set(),|partialProgressContinues"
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
