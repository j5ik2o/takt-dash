#!/usr/bin/env bash
# httpSession.qnt の不変条件が恒真でないことと、各 action・進行の条件に届くことを確かめる（issue #310）。
# (a) 元の正常モデル（fixed）で safety に違反が出ないこと、および進行の条件 6 件すべてが
#     1 本以上の跡で到達することを確かめる。
# (b) 行を 1 つ置き換えた変異（全 6 つの不変条件を網羅する 8 件）を fixed で流し、
#     すべてが対象の不変条件に違反（[violation]、終了コード非 0）することを確かめる。
# (c) fixed の跡を --mbt で書き出し、全 6 つの action（arrive / acquire / call / lostResponse / stop / start）が
#     1 回以上起きることを確かめる。
# リポジトリの根から実行する: specs/quint/mcp-http-session/mutants.sh
# 手数・サンプル数・seed・跡の本数は STEPS・SAMPLES・SEED・TRACES で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/httpSession.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-50000}
seed=${SEED:-0x310}
traces=${TRACES:-1000}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

witnesses=(
  reconnectsAfterRestart
  sessionIsReused
  readSurvivesConnectionFailure
  writeRejectedWhileDown
  writeUnknownAfterLostResponse
  allRequestsSettle
)

actions=(
  arrive
  acquire
  call
  lostResponse
  stop
  start
)

# 名前|置き換える前の行|置き換えた後の行|違反が出るはずの不変条件
mutants=(
  "M01 共有 slot を使わず要求ごとに新規セッションを作る|      if (SHARED and slot != NONE) all {|      if (false) all {|sessionsDoNotGrowWithRequests"
  "M02 新規作成したセッションを slot に記録しない|        slot' = if (SHARED) nextSid else slot,|        slot' = slot,|onlySlotSessionLives"
  "M03 404 で自分の使ったセッション以外でも slot を空ける|        slot' = if (SHARED and slot == r.sid) NONE else slot,|        slot' = if (SHARED) NONE else slot,|onlySlotSessionLives"
  "M04 応答を失った書き込みを結果不明にせず送り直す|        if (r.write) { ...r, phase: Unknown, delivered: r.delivered + 1 }|        if (r.write) { ...r, resent: true, delivered: r.delivered + 1 }|writeDeliveredAtMostOnce"
  "M05 停止中で届いていない書き込みを分類せず結果不明にする（call）|          if (r.write) { ...r, phase: if (CLASSIFY) Rejected else Unknown }|          if (r.write) { ...r, phase: Unknown }|unknownMeansDelivered"
  "M06 404 後のセッション作り直し失敗で書き込みを結果不明にする（acquire）|          { ...r, phase: if (r.phase == Retrying and r.write and not(CLASSIFY)) Unknown else Rejected }),|          { ...r, phase: if (r.phase == Retrying and r.write) Unknown else Rejected }),|unknownMeansDelivered"
  "M07 応答を失った書き込みを結果不明ではなく失敗（Rejected）として返す|        if (r.write) { ...r, phase: Unknown, delivered: r.delivered + 1 }|        if (r.write) { ...r, phase: Rejected, delivered: r.delivered + 1 }|rejectedWriteNotDelivered"
  "M08 応答を失った読み取りの再送上限（resent / retried）を外す|        else if (r.resent or r.retried) { ...r, phase: Rejected, delivered: r.delivered + 1 }|        else if (false) { ...r, phase: Rejected, delivered: r.delivered + 1 }|readDeliveredAtMostThreeTimes"
)

seed_of() {
  sed -n 's/.*Use --seed=\(0x[0-9a-f]*\).*/再現の seed \1/p' "$1" | head -1
}

failed=0

# (a) 対照：壊していない原本（fixed）では safety に違反が出ず、進行の条件がすべて到達する。
if "$quint" run "$spec" --main=fixed --invariant=safety --max-steps="$steps" --max-samples="$samples" --seed="$seed" \
  --witnesses "${witnesses[@]}" >"$work/log" 2>&1; then
  echo "OK（原本の safety は違反なし）"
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
  echo "NG（原本の safety で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi

# (b) 変異検査：すべての変異が対象の不変条件に違反（[violation]、終了コード非 0）すること。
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
  if "$quint" run "$out" --main=fixed --invariant="$inv" --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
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

# (c) 各 action が起きた回数（--mbt）。
rm -rf "$work/itf"
mkdir -p "$work/itf"
if "$quint" run "$spec" --main=fixed --max-steps="$steps" --max-samples="$traces" --n-traces="$traces" \
  --mbt --out-itf="$work/itf/t_{seq}.itf.json" --seed="$seed" >"$work/log" 2>&1; then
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
  echo "OK（action 到達）: $line"
else
  echo "NG（--mbt の跡を書き出せない）: fixed"
  tail -5 "$work/log"
  failed=1
fi

exit "$failed"
