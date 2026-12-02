#!/usr/bin/env bash
# statePersistence.qnt の不変条件が恒真でないことと、各到達条件に届くことを確かめる（issue #181）。
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
spec="$dir/statePersistence.qnt"
test_spec="$dir/statePersistence_test.qnt"
quint=${QUINT:-./node_modules/.bin/quint}
if [ ! -x "$quint" ]; then
  quint=$(command -v quint)
fi
steps=${STEPS:-30}
samples=${SAMPLES:-20000}
seed=${SEED:-181}
T=$(mktemp -d) || exit 1
trap 'rm -rf "${T:?}"' EXIT

witnesses=(
  restoredWitness
  clearedAfterRestartWitness
  corruptRecoveredWitness
)

mutants=(
  "M01 readFailure で永続行を空にしてしまい非破壊性を破る|    persistedKind' = persistedKind, // keep-persisted-on-failure|    persistedKind' = PersistedEmpty, // keep-persisted-on-failure|nonDestructive"
  "M02 restart で復元直後に ConnConnected にしてしまい鮮度不変条件を破る|      conn' = ConnNone, // disconnected-on-restart|      conn' = if (canRestore) ConnConnected else ConnNone, // disconnected-on-restart|restoredFreshness"
  "M03 readSuccess で restoredFromCache を解除し忘れる|    restoredFromCache' = false, // clear-on-read-success|    restoredFromCache' = restoredFromCache, // clear-on-read-success|immediateClear"
  "M04 restart で persistedFinishRequested を復元せず終了依頼を落とす|      memFinishRequested' = if (canRestore) persistedFinishRequested else false,|      memFinishRequested' = false,|terminationNoGhost"
  "M05 switchHostLive で永続行を削除せず旧所属を残す|      persistedKind' = PersistedEmpty,|      persistedKind' = persistedKind,|hostIsolation"
  "M06 restart で破損行を復元対象に含めてしまう|    val canRestore = persistedKind == PersistedValid and persistedHost == currentHost|    val canRestore = persistedKind != PersistedEmpty and persistedHost == currentHost|corruptFallback"
)

failed=0

if "$quint" run "$spec" --main=fixed --invariant=safety --witnesses "${witnesses[@]}" \
  --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$T/log" 2>&1; then
  echo "OK（原本 fixed の safety は違反なし）"
  for w in "${witnesses[@]}"; do
    line=$(grep -E "^$w was witnessed in" "$T/log" || true)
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
  tail -10 "$T/log"
  failed=1
fi

if "$quint" test "$test_spec" --main=statePersistence_test >"$T/testlog" 2>&1; then
  echo "OK（筋書きテスト通過）"
else
  echo "NG（筋書きテスト失敗）"
  tail -10 "$T/testlog"
  failed=1
fi

for m in "${mutants[@]}"; do
  IFS='|' read -r name before after inv <<<"$m"
  out="$T/mutant.qnt"
  python3 - "$spec" "$out" "$before" "$after" <<'PY'
import sys
src, dst, before, after = sys.argv[1:]
text = open(src, encoding="utf-8").read()
if before not in text:
    print(f"before not found: {before}", file=sys.stderr)
    sys.exit(2)
# 最初の1箇所だけ置換（M01/M02/M03 が複数行に出る場合に対象アクション側を狙うため、必要に応じて行を一意化）
open(dst, "w", encoding="utf-8").write(text.replace(before, after, 1))
PY
  if "$quint" run "$out" --main=fixed --invariant="$inv" \
    --max-steps="$steps" --max-samples="$samples" --seed="$seed" >"$T/mlog" 2>&1; then
    echo "NG（ミュータント $name が $inv に違反しない）"
    failed=1
  elif grep -q '\[violation\]' "$T/mlog"; then
    echo "OK（ミュータント検出: $name → $inv）"
  else
    echo "NG（ミュータント $name で quint 実行エラー）"
    tail -5 "$T/mlog"
    failed=1
  fi
done

exit "$failed"
