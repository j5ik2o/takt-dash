#!/usr/bin/env bash
# offlineActions.qnt の不変条件が恒真でないことと、各 action に届くことを確かめる（issue #450）。
# (a) 行を 1 つ置き換えた変異を `fixed` で流し、決めた不変条件に違反が出ることを確かめる。違反が
#     出ないと決めた組（M02・M03 を #450 の前の 6 つの条件で見る対照と、等価な変異 M22）は、違反が
#     出ないことを確かめる。決めたとおりでない組が 1 つでもあれば失敗する。
# (b) `fixed` と `withoutReportConfirm` の跡を --mbt で書き出し、各 action が起きた回数を数える。
#     `fixed` では pressReport を除く 9 つ、`withoutReportConfirm` では pressReport が、1 回以上起きる
#     ことを確かめる（`fixed` は CONFIRM_REPORT = true なので pressReport は起きない）。
# リポジトリの根から実行する: specs/quint/decision-offline-actions/mutants.sh
# 手数・サンプル数・seed は STEPS・SAMPLES・SEED で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/offlineActions.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-20000}
seed=${SEED:-0x450}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# #450 の前の 6 つの不変条件（oneSendPerOpen を除いた safety）。
before450="noSendWhileDisconnected and focusNotOnDisabled and focusInsideOpenDialog and restoreWaitsOnlyWhileLocked and noFocusOverwrite and sendOnlyOnConfirm"

# 名前|置き換える前の行|置き換えた後の行|見る不変条件|violation（違反が出る）か none（出ない）
mutants=(
  "M02 確定の有効の条件から送信中を外す|  val confirmEnabled: bool = dialog and not(locked(connected, busy))|  val confirmEnabled: bool = dialog and not(locked(connected, false))|oneSendPerOpen|violation"
  "M03 確定が送信中を立てない|    busy' = true, focus' = \"heading\",|    busy' = busy, focus' = \"heading\",|oneSendPerOpen|violation"
  "M21 結果が返ってもダイアログを閉じない|    if (dialog) restoreAfterClose(connected, false)|    if (dialog) all { dialog' = true, focus' = focus, pendingRestore' = pendingRestore, stolen' = stolen }|oneSendPerOpen|violation"
  "M02 を #450 の前の 6 つの条件で見る（対照）|  val confirmEnabled: bool = dialog and not(locked(connected, busy))|  val confirmEnabled: bool = dialog and not(locked(connected, false))|$before450|none"
  "M03 を #450 の前の 6 つの条件で見る（対照）|    busy' = true, focus' = \"heading\",|    busy' = busy, focus' = \"heading\",|$before450|none"
  "確定の有効の条件から切断を外す|  val confirmEnabled: bool = dialog and not(locked(connected, busy))|  val confirmEnabled: bool = dialog and not(busy)|noSendWhileDisconnected|violation"
  "作業の依頼も確認を開かずに送る|  val opensDialog: bool = kind == \"merge\" or CONFIRM_REPORT|  val opensDialog: bool = kind == \"merge\"|sendOnlyOnConfirm|violation"
  "切断で無効になった確定のフォーカスを動かさない|      if (GUARD and dialog and focus == \"confirm\") \"heading\"|      if (false) \"heading\"|focusNotOnDisabled|violation"
  "開いてもフォーカスをダイアログへ移さない|    dialog' = true, focus' = \"heading\", pendingRestore' = false,|    dialog' = true, focus' = focus, pendingRestore' = false,|focusInsideOpenDialog|violation"
  "押せるようになっても復帰の待ちを解かない|      pendingRestore' = if (due) false else pendingRestore,|      pendingRestore' = pendingRestore,|restoreWaitsOnlyWhileLocked|violation"
  "復帰が項目の外のフォーカスも上書きする|    val keep = FOCUS_GUARD and focus != \"body\"|    val keep = false|noFocusOverwrite|violation"
  "M22 結果の返りの送信中のガードを外す（等価な変異）|    busy,|    true,|safety|none"
)

failed=0
# 対照：壊していない原本では違反が出ない。
if "$quint" run "$spec" --main=fixed --invariant=safety --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本は違反なし）"
else
  echo "NG（原本で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi
for m in "${mutants[@]}"; do
  IFS='|' read -r name before after inv expect <<<"$m"
  out="$work/mutant.qnt"
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    echo "NG（置き換える行が $count 行）: $name"
    failed=1
    continue
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
  label=$([ "$inv" = "$before450" ] && echo "#450 の前の 6 つ" || echo "$inv")
  if "$quint" run "$out" --main=fixed --invariant="$inv" --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
    if [ "$expect" = none ]; then
      echo "OK（$label に違反が出ない）: $name"
    else
      echo "NG（$label に違反が出ない）: $name"
      failed=1
    fi
  elif grep -q '\[violation\]' "$work/log"; then
    if [ "$expect" = violation ]; then
      echo "OK（$label に違反が出る）: $name"
    else
      echo "NG（$label に違反が出る）: $name"
      grep -m1 'reproduce' "$work/log" || true
      failed=1
    fi
  else
    echo "NG（quint が失敗した）: $name"
    tail -5 "$work/log"
    failed=1
  fi
done

# (b) 各 action が起きた回数。
actions=(disconnect reconnect focusTrigger focusElsewhere open pressReport focusInDialog confirm cancel settle)
traces=${TRACES:-1000}
for main in fixed withoutReportConfirm; do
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
    if [ "$main" = fixed ] && [ "$a" = pressReport ]; then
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
