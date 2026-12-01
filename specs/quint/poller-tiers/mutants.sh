#!/usr/bin/env bash
# pollerTiers.qnt の不変条件が恒真でないことを確かめる（設計 docs/design/issue-40.md の「読みを減らす PR」の Quint の (a)）。
# 変異のモジュール（MUTANT で 1 つだけ壊したもの）ごとに、違反が出るはずの不変条件を渡して
# quint run を流し、どれも違反が出ることを確かめる。対照として、原本（fixed）の safety は違反なし。
# --matrix を付けると、変異 20 × 不変条件 10 の 200 回を流し、違反した組が下の表と過不足なく一致することも確かめる。
# リポジトリの根から実行する: specs/quint/poller-tiers/mutants.sh [--matrix]
# 手数・サンプル数・seed は STEPS・SAMPLES・SEED で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/pollerTiers.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-100}
samples=${SAMPLES:-10000}
seed=${SEED:-0x40}
matrix=0
case "${1:-}" in
  --matrix) matrix=1 ;;
  "") ;;
  *)
    echo "使い方: $0 [--matrix]" >&2
    exit 2
    ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

invariants=(
  tasksFresh
  goalsFresh
  noMixedSnapshot
  notificationsCurrent
  outsideBounded
  writeReflected
  backoffRespected
  neverLaterThanToday
  goalsNotOverRead
  tasksNotOverRead
)

# 変異のモジュール|違反が出るはずの不変条件（空白区切り）。README の表と同じ。
mutants=(
  "oneTier|goalsNotOverRead"
  "noSlowDeadline|outsideBounded"
  "noWriteForce|writeReflected"
  "statusSkip|notificationsCurrent"
  "recordOnFailure|notificationsCurrent"
  "noBackoff|backoffRespected"
  "uncappedBackoff|neverLaterThanToday"
  "noStartCap|neverLaterThanToday"
  "wakeCutsBackoff|backoffRespected"
  "noUpgrade|noMixedSnapshot"
  "noGoalsKey|goalsFresh"
  "noSettle|tasksFresh"
  "noContentCompare|tasksNotOverRead"
  "recordAtEnd|tasksFresh"
  "skipInFull|outsideBounded"
  "upgradeResetsDeadline|outsideBounded"
  "stallDropsTaskChange|noMixedSnapshot"
  # 書き込みで捨てた周期の後は書き込みで全部読みになる（規則 5）ので、どの不変条件にも違反しない（期待は空）。
  "staleDropsTaskChange|"
  "noGoalsSettle|goalsFresh"
  "goalsReupgrade|goalsNotOverRead"
  "idleWhileBusy|neverLaterThanToday"
)

# 1 回流して violation・none・error のどれかを出す。
run_one() {
  local main=$1 inv=$2
  if "$quint" run "$spec" --main="$main" --invariant="$inv" --max-steps="$steps" --max-samples="$samples" \
    --seed="$seed" >"$work/log" 2>&1; then
    echo none
  elif grep -q '\[violation\]' "$work/log"; then
    echo violation
  else
    echo error
  fi
}

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

contains() {
  local needle=$1
  shift
  local item
  for item in "$@"; do
    [ "$item" = "$needle" ] && return 0
  done
  return 1
}

failed=0

result=$(run_one fixed safety)
if [ "$result" = none ]; then
  echo "OK（原本の safety は違反なし）"
else
  echo "NG（原本で $result）"
  tail -5 "$work/log"
  failed=1
fi

for m in "${mutants[@]}"; do
  IFS='|' read -r main expected_raw <<<"$m"
  expected=()
  [ -n "$expected_raw" ] && read -r -a expected <<<"$expected_raw"
  if [ "$matrix" = 1 ]; then
    targets=("${invariants[@]}")
  else
    targets=(${expected[@]+"${expected[@]}"})
  fi
  for inv in ${targets[@]+"${targets[@]}"}; do
    result=$(run_one "$main" "$inv")
    if contains "$inv" ${expected[@]+"${expected[@]}"}; then
      if [ "$result" = violation ]; then
        echo "OK（$main は $inv に違反する。$(seed_of "$work/log")）"
      else
        echo "NG（$main は $inv に違反するはずが $result）"
        [ "$result" = error ] && tail -5 "$work/log"
        failed=1
      fi
    else
      case "$result" in
        none) echo "OK（$main は $inv に違反しない）" ;;
        violation)
          echo "NG（表に無い違反：$main が $inv に違反する。表を直すか変異を見直す）"
          failed=1
          ;;
        *)
          echo "NG（$main の $inv で quint が失敗した）"
          tail -5 "$work/log"
          failed=1
          ;;
      esac
    fi
  done
done
exit "$failed"
