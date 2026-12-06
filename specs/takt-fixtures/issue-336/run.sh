#!/usr/bin/env bash
# issue #336 の fixture を、TAKT の指定のコミットのソースで流す。
# 使い方（リポジトリの根から）:
#   specs/takt-fixtures/issue-336/run.sh <TAKT のコミット>
# TAKT_REPO（既定 ~/Sources/github.com/j5ik2o/takt）からコミットを git archive で一時ディレクトリへ出し、
# 一時ディレクトリで npm ci を流し、fixture を src/__tests__/ に写して vitest で流す。
# TAKT の作業ツリーにも、配った TAKT（~/local/takt-custom）の node_modules にも触れない
# （vitest は node_modules/.vite にキャッシュを書くため、node_modules は借りない）。
set -euo pipefail

commit=${1:?TAKT のコミットを渡す}
# cd する前に絶対パスにする（TAKT_REPO に相対パスを渡しても、一時ディレクトリ基準で読まない）。
repo=$(cd "${TAKT_REPO:-$HOME/Sources/github.com/j5ik2o/takt}" && pwd)
here=$(cd "$(dirname "$0")" && pwd)

T=$(mktemp -d) || exit 1
cleanup() {
  rm -rf "${T:?}/takt"
  rmdir "${T:?}"
}
trap cleanup EXIT
cd "${T:?}"

mkdir "${T:?}/takt"
git -C "$repo" archive "$commit" | tar -x -C "${T:?}/takt"
cd "${T:?}/takt"
npm ci --ignore-scripts --no-audit --no-fund >/dev/null

cp "$here/runOverlap.fixture.test.ts" src/__tests__/issue336-run-overlap.test.ts
cp "$here/cacciaStall.fixture.test.ts" src/__tests__/issue336-caccia-stall.test.ts
echo "TAKT $(git -C "$repo" rev-parse "$commit")"
./node_modules/.bin/vitest run --config vitest.config.ts \
  src/__tests__/issue336-run-overlap.test.ts src/__tests__/issue336-caccia-stall.test.ts
