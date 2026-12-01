#!/usr/bin/env bash
# stateStreamWatchdog.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #383）。
# (a) 対照として、原本の `fixed` と `fixedOpenSession` が `safety`（10 の不変条件の論理積）に違反せず、
#     それぞれの到達条件すべてに届くこと、筋書きテスト 17 件がすべて通ること、また修正前の `current` が
#     `silentConnectionMustDisconnect` に違反することを確かめる。
#     さらに、`stateStreamWatchdog.qnt` の 1 行だけを置き換えた変異を `fixed` で流し、10 の不変条件の
#     すべてについて、狙った不変条件で `[violation]`（exit 非 0）が出ることを確かめる。
# (b) `fixed`（`ALLOW_CLOSE = true`）と `fixedOpenSession`（`ALLOW_CLOSE = false`）の跡を `--mbt` で書き出し、
#     `fixed` では 10 個の action すべてが、`fixedOpenSession` では `closeStream` を除く 9 個すべてが 1 回以上
#     起きることを確かめる。
# リポジトリの根から実行する: specs/quint/state-stream-watchdog/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・OPEN_STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/stateStreamWatchdog.qnt"
test_spec="$dir/stateStreamWatchdog_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-40}
open_steps=${OPEN_STEPS:-60}
samples=${SAMPLES:-20000}
seed=${SEED:-0x383}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses_fixed=(
  witnessMessageReceived
  witnessWatchdogDisconnect
  witnessWakeDisconnect
  witnessReconnectAndRecover
  witnessWatchdogTimerRecover
  witnessWakeCheckRecover
  witnessStaleEventIgnored
  witnessStreamClosed
)

witnesses_open=(
  witnessMessageReceived
  witnessWatchdogDisconnect
  witnessWakeDisconnect
  witnessReconnectAndRecover
  witnessWatchdogTimerRecover
  witnessWakeCheckRecover
  witnessStaleEventIgnored
)

actions=(
  tick
  goHalfOpen
  deliverMessage
  deliverError
  receiveInvalidMessage
  watchdogFire
  wakeFromSleep
  rewindWallClock
  reconnectFire
  closeStream
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "wakeFromSleep で期限未満のときに残り時間で見張りを張り直さない|      } else if (WATCHDOG and REARM_ON_WAKE and elapsed >= 0 and elapsed < STALE_TIMEOUT) all {|      } else if (false) all {|silentConnectionMustDisconnect"
  "wakeFromSleep の切断時に現在接続を Closed にしない|        conns' = conns.set(activeConn, Closed),|        conns' = conns,|atMostOneUnclosedConn"
  "wakeFromSleep の切断時に再接続タイマーを 2 本予約する|        pendingReconnects' = 1,|        pendingReconnects' = 2,|atMostOnePendingReconnect"
  "deliverError で古い接続からの遅延エラーを無視しない|    if (closed or (STALE_GUARD and id != activeConn)) all {|    if (closed) all {|noReconnectWhileConnected"
  "deliverMessage で古い・閉じた接続からの遅延受信を無視しない（切断解除）|    if (STALE_GUARD and (closed or id != activeConn)) all {|    if (false) all {|connectedImpliesValidActiveConn"
  "deliverMessage で古い接続からの遅延受信を無視しない（状態上書き）|    if (STALE_GUARD and (closed or id != activeConn)) all {|    if (false) all {|appliedStateMatchesActiveWhenConnected"
  "watchdogFire の期限判定しきい値を STALE_TIMEOUT 未満（2）に縮める|    } else if (wallNow - lastActivityWall < STALE_TIMEOUT) all {|    } else if (wallNow - lastActivityWall < 2) all {|noPrematureWatchdogDisconnect"
  "wakeFromSleep の切断しきい値を WAKE_CUTOFF 未満（2）に縮める|      if (WATCHDOG and elapsed >= WAKE_CUTOFF) all {|      if (WATCHDOG and elapsed >= 2) all {|noPrematureWatchdogDisconnect"
  "deliverError で現在接続を閉じても見張りタイマーを解除しない|      watchdogArmed' = if (id == activeConn) false else watchdogArmed,|      watchdogArmed' = watchdogArmed,|watchdogMatchesActiveConn"
  "reconnectFire で開き直した接続に見張り対象を紐づけない|    watchdogConn' = if (WATCHDOG) nextConn else NONE,|    watchdogConn' = NONE,|activeConnHasWatchdog"
  "closeStream で見張りタイマーを止めない|    watchdogArmed' = false,|    watchdogArmed' = watchdogArmed,|nothingActiveWhenClosed"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# 対照（原本の fixed）：safety に違反せず、8 つの到達条件すべてが起きる。
if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses_fixed[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
  for w in "${witnesses_fixed[@]}"; do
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

# 対照（原本の fixedOpenSession）：safety に違反せず、closeStream 以外の 7 つの到達条件すべてが起きる。
if "$quint" run "$spec" --main=fixedOpenSession --invariant=safety --witnesses "${witnesses_open[@]}" \
  --max-steps="$open_steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本 fixedOpenSession の safety は違反なし）"
  for w in "${witnesses_open[@]}"; do
    line=$(grep -E "^$w was witnessed in" "$work/log" || true)
    n=$(sed -nE 's/^[A-Za-z0-9_]+ was witnessed in ([0-9]+) trace.*/\1/p' <<<"$line")
    if [ -z "$n" ] || [ "$n" = 0 ]; then
      echo "NG（fixedOpenSession の到達条件 $w が起きない）: ${line:-出力なし}"
      failed=1
    else
      echo "OK（fixedOpenSession 到達条件）: $line"
    fi
  done
else
  echo "NG（原本 fixedOpenSession で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi

# 対照（原本の筋書きテスト）：すべて通る。
total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")
if "$quint" test "$test_spec" --main=stateStreamWatchdog_test >"$work/testlog" 2>&1 \
  && grep -qE "^ *${total_tests} passing" "$work/testlog"; then
  echo "OK（原本は筋書き $total_tests 件がどれも通る）"
else
  echo "NG（原本の筋書きテストが失敗した）"
  tail -5 "$work/testlog"
  failed=1
fi

# 対照（修正前 current）：silentConnectionMustDisconnect に違反する。
if "$quint" run "$spec" --main=current --invariant=silentConnectionMustDisconnect \
  --max-steps=25 --max-samples=10000 --seed="$seed" >"$work/log" 2>&1; then
  echo "NG（current で silentConnectionMustDisconnect の違反が出ない）"
  failed=1
elif grep -q '\[violation\]' "$work/log"; then
  echo "OK（current は silentConnectionMustDisconnect に違反する。$(seed_of "$work/log")）"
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
for cfg in "fixed:$steps" "fixedOpenSession:$open_steps"; do
  main=${cfg%%:*}
  cfg_steps=${cfg#*:}
  rm -rf "$work/itf"
  mkdir -p "$work/itf"
  if ! "$quint" run "$spec" --main="$main" --max-steps="$cfg_steps" --max-samples="$traces" --n-traces="$traces" \
    --mbt --out-itf="$work/itf/t_{seq}.itf.json" --seed="$seed" >"$work/log" 2>&1; then
    echo "NG（--mbt の跡を書き出せない）: $main"
    tail -5 "$work/log"
    failed=1
    continue
  fi
  jq -r '.states[]."mbt::actionTaken"' "$work/itf"/*.itf.json | sort | uniq -c >"$work/counts"
  line="$main（$traces 本・$cfg_steps 手）:"
  for a in "${actions[@]}"; do
    n=$(awk -v a="$a" '$2 == a { print $1 }' "$work/counts")
    n=${n:-0}
    line="$line $a=$n"
    want=1
    if [ "$main" = fixedOpenSession ] && [ "$a" = closeStream ]; then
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
