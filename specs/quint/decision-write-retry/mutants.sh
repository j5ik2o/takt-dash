#!/usr/bin/env bash
# writeRetry.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #305、#395）。
# (a) 原本（fixed）が safety・noDuplicateAfterLostResponse に違反せず、writeRetry_test.qnt の筋書きが
#     すべて通ることを対照として確かめたうえで、行を 1 つ置き換えた変異を `fixed` で流し、
#     決めた不変条件に違反（[violation]）が出ることを確かめる。違反が出ない変異が 1 つでもあれば失敗する。
# (b) `fixed` の到達条件（retryLearnsSuccess・otherOperationProceeds・rejectedOperationCanBeRetried）が
#     どれも 1 本以上の跡で起きることを確かめる。
# (c) `fixed` と `fixedWithExpiry` の跡を --mbt で書き出し、各 action が起きた回数を数える。
#     `fixed` では forget を除く 8 つ、`fixedWithExpiry` では forget を含む 9 つすべてが 1 回以上起きる
#     ことを確かめる（`fixed` は EXPIRY = false なので forget は起きない）。
# リポジトリの根から実行する: specs/quint/decision-write-retry/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/writeRetry.qnt"
test_spec="$dir/writeRetry_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-20}
samples=${SAMPLES:-50000}
seed=${SEED:-0x305}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "M01 進行中（InFlight）の鍵で合流せず再送する|            attempts' = attempts.set(id, { ...a, phase: Joined }),|            attempts' = attempts.set(id, { ...a, phase: Writing }),|noDuplicateWrite"
  "M02 成功済み（Succeeded）の鍵を台帳から返さず再送する|            attempts' = attempts.set(id, seen({ ...a, phase: Finished }, SawOk)),|            attempts' = attempts.set(id, { ...a, phase: Writing }),|noDuplicateWrite"
  "M03 結果不明（Unknown）の鍵を台帳から返さず再送する|            attempts' = attempts.set(id, seen({ ...a, phase: Finished }, SawUnknown)),|            attempts' = attempts.set(id, { ...a, phase: Writing }),|noDuplicateAfterLostResponse"
  "M04 初回受付（Absent）で台帳を InFlight にしない|            ledger' = ledger.set(a.key, InFlight),|            ledger' = ledger,|noDuplicateWrite"
  "M05 taktAck で台帳を Succeeded にせず Absent に消す|      ledger' = if (DEDUP) ledger.set(a.key, Succeeded) else ledger,|      ledger' = if (DEDUP) ledger.set(a.key, Absent) else ledger,|noDuplicateWrite"
  "M06 taktTimeout で台帳を Unknown にせず Absent に消す|      ledger' = if (DEDUP) ledger.set(a.key, Unknown) else ledger,|      ledger' = if (DEDUP) ledger.set(a.key, Absent) else ledger,|noDuplicateAfterLostResponse"
  "M07 taktEmptyReply で本文なし応答を SawRejected として返す（#395）|    val v = if (EMPTY_REPLY_UNKNOWN) SawUnknown else SawRejected|    val v = SawRejected|rejectedMeansNotWritten"
  "M08 taktEmptyReply で台帳を Unknown にせず Absent に消す（#395）|      ledger' = if (DEDUP) ledger.set(a.key, if (EMPTY_REPLY_UNKNOWN) Unknown else Absent) else ledger,|      ledger' = if (DEDUP) ledger.set(a.key, Absent) else ledger,|noDuplicateWrite"
  "M09 taktReject が適用済み（Unacked）も拒否できる|      a.phase == Writing,|      a.phase == Writing or a.phase == Unacked,|rejectedMeansNotWritten"
  "M10 taktAck が未適用（Writing）でも成功応答を返す|      a.phase == Unacked,|      a.phase == Writing or a.phase == Unacked,|okMeansWritten"
  "M11 結果不明（Unknown）の台帳記録を SawOk として返す|            attempts' = attempts.set(id, seen({ ...a, phase: Finished }, SawUnknown)),|            attempts' = attempts.set(id, seen({ ...a, phase: Finished }, SawOk)),|okMeansWritten"
  "M12 taktReject が合流中の試行に SawOk を配る|      attempts' = settleJoined(attempts.set(id, seen({ ...a, phase: Finished }, SawRejected)), a.key, SawRejected),|      attempts' = settleJoined(attempts.set(id, seen({ ...a, phase: Finished }, SawOk)), a.key, SawOk),|okMeansWritten"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# (a) 対照：壊していない原本では違反が出ず、筋書きテストはどれも通る。
if "$quint" run "$spec" --main=fixed --invariant="safety and noDuplicateAfterLostResponse" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本の safety と noDuplicateAfterLostResponse は違反なし）"
else
  echo "NG（原本で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi

total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")
if "$quint" test "$test_spec" --main=writeRetry_test >"$work/testlog" 2>&1; then
  passing=$(sed -nE 's/^ *([0-9]+) passing.*/\1/p' "$work/testlog" | tail -1)
  if [ "$passing" = "$total_tests" ]; then
    echo "OK（原本は筋書き $total_tests 件がどれも通る）"
  else
    echo "NG（原本の筋書きテスト通過数が ${passing:-0}、期待は $total_tests 件）"
    failed=1
  fi
else
  echo "NG（原本の筋書きテストが失敗）"
  tail -5 "$work/testlog"
  failed=1
fi

# (a) 各変異で、対応する不変条件に違反が出ることを確かめる。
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

# (b) 到達条件。`fixed` で、3 つの進行条件がどれも 1 本以上の跡で起きる。
witnesses=(retryLearnsSuccess otherOperationProceeds rejectedOperationCanBeRetried)
if "$quint" run "$spec" --main=fixed --invariant=safety \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" \
  --witnesses "${witnesses[@]}" >"$work/log" 2>&1; then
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
  echo "NG（到達条件の run が失敗した）"
  tail -5 "$work/log"
  failed=1
fi

# (c) 各 action が起きた回数。
actions=(submit receive taktApply taktAck taktReject taktEmptyReply taktTimeout callerTimeout forget)
for main in fixed fixedWithExpiry; do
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
    if [ "$main" = fixed ] && [ "$a" = forget ]; then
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
  echo "$line"
done

exit "$failed"
