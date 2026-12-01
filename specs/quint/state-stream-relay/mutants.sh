#!/usr/bin/env bash
# stateStreamRelay.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #385）。
# (a) 対照として、原本の `fixed` は `safety`（11 の不変条件の論理積）に違反せず、7 つの到達条件が
#     すべて 1 本以上の跡で起きること、筋書きテスト 19 件がすべて通ること、また修正前の `current` は
#     `safety` に違反することを確かめる。
#     さらに、`stateStreamRelay.qnt` の 1 行だけを置き換えた変異を `fixed` で流し、11 の不変条件の
#     すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (b) `fixed` の跡を `--mbt` で書き出し、12 の action（connect・closeTab・breakPath・dropRequest・
#     arrive・abortArrives・backendEnds・tcpTimeout・nextCancels・backendEmits・nextReads・relayPulls）が
#     どれも 1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/state-stream-relay/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/stateStreamRelay.qnt"
test_spec="$dir/stateStreamRelay_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-40}
samples=${SAMPLES:-20000}
seed=${SEED:-0x385}
traces=${TRACES:-5000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses=(
  witnessSuperseded
  witnessRejected
  witnessSkipped
  witnessTcpTimeout
  witnessAbortThenCancel
  witnessAbandonedHalfOpenSuperseded
  witnessLiveDelivers
)

actions=(
  connect
  closeTab
  breakPath
  dropRequest
  arrive
  abortArrives
  backendEnds
  tcpTimeout
  nextCancels
  backendEmits
  nextReads
  relayPulls
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件|サンプル数（省略時は SAMPLES）
mutants=(
  "M01 nextCancels で canFinish を見ずに閉じ済みの接続も再度 release する|        conns' = conns.set(id, if (canFinish(c)) { ...release(c, Cancelled), cancelCalled: true } else { ...c, cancelCalled: true }),|        conns' = conns.set(id, { ...release(c, Cancelled), cancelCalled: true }),|noDoubleRelease|"
  "M02 arrive で既存の接続を閉じずに新しい接続を開く|      } else if (SUPERSEDE and holder != NONE) all {|      } else if (false) all {|atMostOneOpenPerScreen|"
  "M03 arrive で registry は付け替えるが旧接続を release せず残す|        conns' = conns.set(holder, release(conns.get(holder), Superseded)).set(id, opened(c, arrivals)),|        conns' = conns.set(id, opened(c, arrivals)),|closedOnNextArrival|"
  "M04 arrive で isStale の古い接続を断らずに新しい接続と並べて開く|        conns' = conns.set(id, { ...c, phase: Closed, arrived: true, arrivedAt: arrivals, reason: Rejected }),|        conns' = conns.set(id, opened(c, arrivals)),|staleNeverOpensBesideNewer|"
  "M05 isStale の判定を外し遅れて届いた古い接続を断らない|    SUPERSEDE and REJECT_STALE and reg.get(c.screen) != NONE and cs.get(reg.get(c.screen)).attempt > c.attempt|    false|staleArrivalRejected|"
  "M06 abortArrives で abandoned を見ずに稼働中の接続を閉じる|    all { c.abandoned, c.pathUp, finishWith(id, Aborted) }|    all { c.pathUp, finishWith(id, Aborted) }|liveNotClosedByRelay|"
  "M07 finishWith で接続を閉じても registry から登録を外さない|      registry' = unregister(registry, c, id),|      registry' = registry,|registryPointsToOpen|"
  "M08 release で接続を閉じても backendTask を止めない|    backendTask: false,|    backendTask: c.backendTask,|backendTaskOnlyWhileOpen|"
  "M09 offer で列が埋まっていても間引かず列へ積み続ける|    else if (CONFLATE) { ...c, produced: v, pending: v, skipped: if (c.pending != NONE) c.skipped + 1 else c.skipped }|    else if (false) { ...c, produced: v, pending: v, skipped: if (c.pending != NONE) c.skipped + 1 else c.skipped }|queueBounded|"
  "M10 offer で列へ直接入れるときに古い pending を捨てない|      pending: if (DROP_STALE_PENDING) NONE else c.pending,|      pending: c.pending,|deliveredInOrder|100000"
  "M11 offer で列が埋まっているときに新しい版を pending に保持せず捨てる|    else if (CONFLATE) { ...c, produced: v, pending: v, skipped: if (c.pending != NONE) c.skipped + 1 else c.skipped }|    else if (CONFLATE) { ...c, produced: v, skipped: c.skipped + 1 }|latestNeverDropped|"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# 対照（原本の fixed）：safety に違反せず、7 つの到達条件がすべて起きる。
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
if "$quint" test "$test_spec" --main=stateStreamRelay_test >"$work/testlog" 2>&1 \
  && grep -qE "^ *${total_tests} passing" "$work/testlog"; then
  echo "OK（原本は筋書き $total_tests 件がどれも通る）"
else
  echo "NG（原本の筋書きテストが失敗した）"
  tail -5 "$work/testlog"
  failed=1
fi

# 対照（修正前 current）：safety に違反する。
if "$quint" run "$spec" --main=current --invariant=safety \
  --max-steps=30 --max-samples=10000 --seed="$seed" >"$work/log" 2>&1; then
  echo "NG（current で safety の違反が出ない）"
  failed=1
elif grep -q '\[violation\]' "$work/log"; then
  echo "OK（current は safety に違反する。$(seed_of "$work/log")）"
else
  echo "NG（current の実行で quint が失敗した）"
  tail -5 "$work/log"
  failed=1
fi

# (a) ミュータント：すべて狙った不変条件で [violation]（exit 非 0）を返す。
for m in "${mutants[@]}"; do
  IFS='|' read -r name before after inv msamples <<<"$m"
  run_samples=${msamples:-$samples}
  out="$work/mutant.qnt"
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    echo "NG（置き換える行が $count 行）: $name"
    failed=1
    continue
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
  if "$quint" run "$out" --main=fixed --invariant="$inv" \
    --max-steps="$steps" --max-samples="$run_samples" --seed="$seed" >"$work/log" 2>&1; then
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
  action_failed=0
  for a in "${actions[@]}"; do
    n=$(awk -v a="$a" '$2 == a { print $1 }' "$work/counts")
    n=${n:-0}
    line="$line $a=$n"
    if [ "$n" = 0 ]; then
      echo "NG（$a が 1 回も起きない）: fixed"
      failed=1
      action_failed=1
    fi
  done
  if [ "$action_failed" = 0 ]; then
    echo "OK（各 action の到達）: $line"
  else
    echo "NG（各 action の到達）: $line"
  fi
fi

exit "$failed"
