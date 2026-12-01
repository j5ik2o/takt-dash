#!/usr/bin/env bash
# sessionEndpoint.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #364）。
# (a) 対照として、原本の `fixed` は `safety`（4 つの不変条件の論理積）に違反せず、筋書きテスト 10 件が
#     すべて通ること、また修正前の `current` は `slotMatchesReflected` に違反することを確かめる。
#     さらに、`sessionEndpoint.qnt` の 1 行だけを置き換えた変異を `fixed` で流し、4 つの不変条件の
#     すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (b) `fixed` の到達条件（staleRequestServed・slotShared・slotMovedToNewEndpoint・oldSlotClosedOnReflect）が
#     どれも 1 本以上の跡で起きることと、`--mbt` で書き出した跡で 5 つの action（editConfig・reflect・
#     resolve・acquire・finish）がどれも 1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/mcp-http-session-endpoint/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/sessionEndpoint.qnt"
test_spec="$dir/sessionEndpoint_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-25}
samples=${SAMPLES:-50000}
seed=${SEED:-0x364}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses=(
  staleRequestServed
  slotShared
  slotMovedToNewEndpoint
  oldSlotClosedOnReflect
)

actions=(
  editConfig
  reflect
  resolve
  acquire
  finish
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "MATCH_ENDPOINT 照合を外す（旧接続先の要求を ephemeral にしない）|      and (reflectedEndpoint == REMOVED or (MATCH_ENDPOINT and reflectedEndpoint != endpoint))|      and (reflectedEndpoint == REMOVED)|slotMatchesReflected"
  "reflect で接続先が変わった slot を手放さない|    if (s.sid != NONE and s.endpoint == endpoint) s else EMPTY_SLOT|    if (s.sid != NONE) s else EMPTY_SLOT|slotMatchesReflected"
  "finish で未所有セッションを閉じない|      sessions' = closeUnowned(sessions, slot, nextRequests),|      sessions' = sessions,|noOrphanSession"
  "reflect で手放した slot のセッションを閉じない|      sessions' = closeUnowned(sessions, nextSlot, requests),|      sessions' = sessions,|noOrphanSession"
  "acquire で slot を置き換えるときに旧セッションを閉じない|          sessions' = closeUnowned(sessions.put(nextSid, { endpoint: r.endpoint, live: true }), nextSlot, nextRequests),|          sessions' = sessions.put(nextSid, { endpoint: r.endpoint, live: true }),|noOrphanSession"
  "sharesSlot で接続先の一致を確認しない|  pure def sharesSlot(s: Slot, endpoint: int): bool = s.sid != NONE and s.endpoint == endpoint|  pure def sharesSlot(s: Slot, endpoint: int): bool = s.sid != NONE|requestUsesItsEndpoint"
  "ephemeral セッションを要求の接続先ではなく reflected の接続先で作る|        sessions' = sessions.put(nextSid, { endpoint: r.endpoint, live: true }),|        sessions' = sessions.put(nextSid, { endpoint: reflected, live: true }),|requestUsesItsEndpoint"
  "closeUnowned で slot のセッションを所有者に含めない|    val owned = heldSids(rs).union(if (s.sid == NONE) Set() else Set(s.sid))|    val owned = heldSids(rs)|slotSessionIsLive"
  "acquire の slot 登録で更新前の slot・requests で closeUnowned を呼ぶ|          sessions' = closeUnowned(sessions.put(nextSid, { endpoint: r.endpoint, live: true }), nextSlot, nextRequests),|          sessions' = closeUnowned(sessions.put(nextSid, { endpoint: r.endpoint, live: true }), slot, requests),|slotSessionIsLive"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# 対照（原本の fixed）：safety に違反せず、4 つの到達条件がすべて起きる。
if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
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
  echo "NG（原本 fixed で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi

# 対照（原本の筋書きテスト）：すべて通る。
total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")
if "$quint" test "$test_spec" --main=sessionEndpoint_test >"$work/testlog" 2>&1 \
  && grep -qE "^ *${total_tests} passing" "$work/testlog"; then
  echo "OK（原本は筋書き $total_tests 件がどれも通る）"
else
  echo "NG（原本の筋書きテストが失敗した）"
  tail -5 "$work/testlog"
  failed=1
fi

# 対照（修正前 current）：slotMatchesReflected に違反する。
if "$quint" run "$spec" --main=current --invariant=slotMatchesReflected \
  --max-steps=15 --max-samples=10000 --seed="$seed" >"$work/log" 2>&1; then
  echo "NG（current で slotMatchesReflected の違反が出ない）"
  failed=1
elif grep -q '\[violation\]' "$work/log"; then
  echo "OK（current は slotMatchesReflected に違反する。$(seed_of "$work/log")）"
else
  echo "NG（current の実行で quint が失敗した）"
  tail -5 "$work/log"
  failed=1
fi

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
