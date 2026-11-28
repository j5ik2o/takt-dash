#!/usr/bin/env bash
# offlineActions.qnt の不変条件が恒真でないことと、各 action と到達条件に届くことを確かめる（issue #450、#451）。
# (a) 行を 1 つ置き換えた変異を `fixed` で流し、決めた不変条件に違反が出ることを確かめる。違反が
#     出ないと決めた組（M02・M03 を #450 の前の 6 つの条件で見る対照と、等価な変異 M22 など）は、
#     違反が出ないことを確かめる。不変条件で捕まえられない変異は、筋書きテスト（offlineActions_test.qnt）
#     を変異の上で流し、決めた筋書きだけが落ちて、ほかは通ることを確かめる。決めたとおりでない組が
#     1 つでもあれば失敗する。
# (b) `fixed` と `withoutReportConfirm` の跡を --mbt で書き出し、各 action が起きた回数を数える。
#     `fixed` では pressReport を除く 9 つ、`withoutReportConfirm` では pressReport が、1 回以上起きる
#     ことを確かめる（`fixed` は CONFIRM_REPORT = true なので pressReport は起きない）。`fixed` の
#     到達条件（witness で始まる val）が、どれも 1 本以上の跡で起きることも確かめる。
# リポジトリの根から実行する: specs/quint/decision-offline-actions/mutants.sh
# 手数・サンプル数・seed は STEPS・SAMPLES・SEED で変えられる（既定は README の値）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/offlineActions.qnt"
test_spec="$dir/offlineActions_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-20000}
seed=${SEED:-0x450}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# #450 の前の 6 つの不変条件（oneSendPerOpen と、#451 の noOpenWhileDisconnected を除いた safety）。
before450="noSendWhileDisconnected and focusNotOnDisabled and focusInsideOpenDialog and restoreWaitsOnlyWhileLocked and noFocusOverwrite and sendOnlyOnConfirm"

# 名前|置き換える前の行|置き換えた後の行|見るもの|期待
# 見るものが不変条件なら、期待は violation（違反が出る）か none（出ない）。
# 見るものが test なら、期待は、変異の上で落ちるはずの筋書きの名前（, で区切る）。ほかの筋書きは通る。
mutants=(
  "M02 確定の有効の条件から送信中を外す|  val confirmEnabled: bool = dialog and not(locked(connected, busy))|  val confirmEnabled: bool = dialog and not(locked(connected, false))|oneSendPerOpen|violation"
  "M03 確定が送信中を立てない|    busy' = true, focus' = Heading,|    busy' = busy, focus' = Heading,|oneSendPerOpen|violation"
  "M21 結果が返ってもダイアログを閉じない|    if (dialog) restoreAfterClose(connected, false)|    if (dialog) all { dialog' = true, focus' = focus, pendingRestore' = pendingRestore, stolen' = stolen }|oneSendPerOpen|violation"
  "M02 を #450 の前の 6 つの条件で見る（対照）|  val confirmEnabled: bool = dialog and not(locked(connected, busy))|  val confirmEnabled: bool = dialog and not(locked(connected, false))|$before450|none"
  "M03 を #450 の前の 6 つの条件で見る（対照）|    busy' = true, focus' = Heading,|    busy' = busy, focus' = Heading,|$before450|none"
  "確定の有効の条件から切断を外す|  val confirmEnabled: bool = dialog and not(locked(connected, busy))|  val confirmEnabled: bool = dialog and not(busy)|noSendWhileDisconnected|violation"
  "M05 トリガーの有効の条件から切断を外す|  val triggerEnabled: bool = not(dialog) and not(locked(connected, busy))|  val triggerEnabled: bool = not(dialog) and not(busy)|noOpenWhileDisconnected|violation"
  "M06 開く入口の守りから切断を外す|    opensDialog and triggerEnabled,|    opensDialog and not(dialog) and not(busy),|noOpenWhileDisconnected|violation"
  "M05 を #451 の前の 7 つの条件で見る（対照）|  val triggerEnabled: bool = not(dialog) and not(locked(connected, busy))|  val triggerEnabled: bool = not(dialog) and not(busy)|$before450 and oneSendPerOpen|none"
  "M06 を #451 の前の 7 つの条件で見る（対照）|    opensDialog and triggerEnabled,|    opensDialog and not(dialog) and not(busy),|$before450 and oneSendPerOpen|none"
  "作業の依頼も確認を開かずに送る|  val opensDialog: bool = kind != Report or CONFIRM_REPORT|  val opensDialog: bool = kind != Report|sendOnlyOnConfirm|violation"
  "切断で無効になった確定のフォーカスを動かさない|      if (GUARD and dialog and focus == Confirm) Heading|      if (false) Heading|focusNotOnDisabled|violation"
  "開いてもフォーカスをダイアログへ移さない|    dialog' = true, focus' = Heading, pendingRestore' = false,|    dialog' = true, focus' = focus, pendingRestore' = false,|focusInsideOpenDialog|violation"
  "押せるようになっても復帰の待ちを解かない|      pendingRestore' = if (due) false else pendingRestore,|      pendingRestore' = pendingRestore,|restoreWaitsOnlyWhileLocked|violation"
  "M10 再接続で復帰を見ない|    resumeRestore(true, busy),|    focus' = focus, pendingRestore' = pendingRestore, stolen' = stolen,|restoreWaitsOnlyWhileLocked|violation"
  "復帰が項目の外のフォーカスも上書きする|    val keep = FOCUS_GUARD and focus != Body|    val keep = false|noFocusOverwrite|violation"
  "M10 待ちが解けてもトリガーへ戻さない|      focus' = if (due and not(keep)) Trigger else focus,|      focus' = focus,|safety|none"
  "M10 待ちが解けてもトリガーへ戻さない（筋書き）|      focus' = if (due and not(keep)) Trigger else focus,|      focus' = focus,|test|confirmLockedAfterOpenTest,settleWhileDisconnectedTest,unguardedRestoreOverwritesElsewhereTest"
  "M22 結果の返りの送信中のガードを外す（等価な変異）|    busy,|    true,|safety|none"
  "M22 結果の返りの送信中のガードを外す（筋書き）|    busy,|    true,|test|settleNeedsBusyWhenClosedTest,settleNeedsBusyWhenOpenTest"
  "ゴール登録の確認にもリンクがあるとする|  val hasLink: bool = kind == Merge|  val hasLink: bool = kind != Report|safety|none"
  "ゴール登録の確認にもリンクがあるとする（筋書き）|  val hasLink: bool = kind == Merge|  val hasLink: bool = kind != Report|test|registrationDialogHasNoLinkTest"
)

# 筋書きテストを $1 の仕様の上で流し、落ちた筋書きの名前を , で区切って（名前の順に）出す。
# 通った数を $work/passing に書く。quint test が筋書きを1つも流せなかった（型の誤りなど）ら失敗する。
failing_tests() {
  local qnt=$1 tdir="$work/test"
  rm -rf "$tdir"
  mkdir -p "$tdir"
  cp "$qnt" "$tdir/offlineActions.qnt"
  cp "$test_spec" "$tdir/offlineActions_test.qnt"
  "$quint" test "$tdir/offlineActions_test.qnt" --main=offlineActions_test >"$work/testlog" 2>&1 || true
  local passed failed
  passed=$(sed -nE 's/^ *ok ([A-Za-z0-9_]+) passed.*/\1/p' "$work/testlog" | wc -l | tr -d ' ')
  failed=$(sed -nE 's/^ *[0-9]+\) ([A-Za-z0-9_]+) failed.*/\1/p' "$work/testlog" | sort | paste -sd, -)
  echo "$passed" >"$work/passing"
  if [ "$passed" = 0 ] && [ -z "$failed" ]; then
    tail -5 "$work/testlog" >&2
    return 1
  fi
  echo "$failed"
}

total_tests=$(grep -cE '^ *run [A-Za-z0-9_]+Test =' "$test_spec")

failed=0
# 対照：壊していない原本では違反が出ず、筋書きテストはどれも通る。
if "$quint" run "$spec" --main=fixed --invariant=safety --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
  echo "OK（原本は違反なし）"
else
  echo "NG（原本で違反か失敗）"
  tail -5 "$work/log"
  failed=1
fi
if got=$(failing_tests "$spec") && [ -z "$got" ] && [ "$(cat "$work/passing")" = "$total_tests" ]; then
  echo "OK（原本は筋書き $total_tests 件がどれも通る）"
else
  echo "NG（原本で落ちる筋書きがある）: ${got:-}"
  failed=1
fi
for m in "${mutants[@]}"; do
  IFS='|' read -r name before after check expect <<<"$m"
  out="$work/mutant.qnt"
  count=$(grep -cxF -- "$before" "$spec" || true)
  if [ "$count" != 1 ]; then
    echo "NG（置き換える行が $count 行）: $name"
    failed=1
    continue
  fi
  BEFORE="$before" AFTER="$after" awk '$0 == ENVIRON["BEFORE"] { print ENVIRON["AFTER"]; next } { print }' "$spec" >"$out"
  if [ "$check" = test ]; then
    want=$(tr ',' '\n' <<<"$expect" | sort | paste -sd, -)
    want_passing=$((total_tests - $(tr ',' '\n' <<<"$expect" | wc -l | tr -d ' ')))
    if got=$(failing_tests "$out") && [ "$got" = "$want" ] && [ "$(cat "$work/passing")" = "$want_passing" ]; then
      echo "OK（筋書き $want だけが落ちる）: $name"
    else
      echo "NG（落ちた筋書きが ${got:-なし}、通った数が $(cat "$work/passing")。決めたのは $want と $want_passing 件）: $name"
      failed=1
    fi
    continue
  fi
  case $check in
    "$before450") label="#450 の前の 6 つ" ;;
    "$before450 and oneSendPerOpen") label="#451 の前の 7 つ" ;;
    *) label=$check ;;
  esac
  if "$quint" run "$out" --main=fixed --invariant="$check" --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$work/log" 2>&1; then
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

# (b) 到達条件。`fixed` で、witness で始まる val がどれも 1 本以上の跡で起きる。
witnesses=$(sed -nE 's/^  val (witness[A-Za-z0-9_]+): bool =.*/\1/p' "$spec")
# shellcheck disable=SC2086
if "$quint" run "$spec" --main=fixed --invariant=safety --max-steps="$steps" --max-samples="$samples" --seed="$seed" \
  --witnesses $witnesses >"$work/log" 2>&1; then
  for w in $witnesses; do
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
