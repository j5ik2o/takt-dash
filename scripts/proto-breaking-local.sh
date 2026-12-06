#!/usr/bin/env bash
# proto の破壊的変更を、CI の「Check proto compatibility」と同じ比べ方で手元と machine_gate から検査する。
# 作業ツリー（未コミットの変更と未追跡のファイルを含む）を main の先端へ試しにマージし、その proto を
# main の先端の proto と、main の先端の方針（buf.yaml と check-proto-compatibility.sh）で比べる。
# 手順の根拠は docs/design/issue-177.md の §3.3。本物の index・ブランチ・作業ツリーには触れない。
#
# 終了コード:
#   0    破壊的変更が無い
#   100  buf が破壊的変更を見つけた（buf の JSON の行に規則の名前が出る）
#   2    比較元を解決できない（「NG: 比較元を解決できません」で始まる行を出す）
# macOS の bash 3.2 でも動くように書く。
set -euo pipefail

MAIN_URL=https://github.com/j5ik2o/takt-dash.git

ng() {
  printf 'NG: 比較元を解決できません: %s\n' "$1" >&2
  exit 2
}

command -v buf >/dev/null 2>&1 || ng "buf がありません。ルートで npm ci を実行してください"
repo_root=$(git rev-parse --show-toplevel 2>/dev/null) || ng "git のリポジトリの中で実行してください"
cd "$repo_root"
git_dir=$(git rev-parse --absolute-git-dir)

tmp=$(mktemp -d "${TMPDIR:-/tmp}/proto-breaking.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

# 1. main の先端。takt のタスクのクローンには origin が無いので、公開のリポジトリから直接取る。
main_ref=${PROTO_BREAKING_MAIN:-}
if [ -z "$main_ref" ]; then
  git fetch --no-tags --quiet "$MAIN_URL" main || ng "main の先端を ${MAIN_URL} から取得できません"
  main_ref=FETCH_HEAD
fi
main_sha=$(git rev-parse --verify --quiet "${main_ref}^{commit}") || ng "main の先端 ${main_ref} がコミットではありません"

# 2. 作業ツリーをそのまま表すコミット。一時の index で作り、どの参照からも指さない。
export GIT_AUTHOR_NAME=proto-breaking GIT_AUTHOR_EMAIL=proto-breaking@invalid
export GIT_COMMITTER_NAME=proto-breaking GIT_COMMITTER_EMAIL=proto-breaking@invalid
export GIT_AUTHOR_DATE='@0 +0000' GIT_COMMITTER_DATE='@0 +0000'
index="$tmp/index"
GIT_INDEX_FILE="$index" git read-tree HEAD
GIT_INDEX_FILE="$index" git add -A
work_tree=$(GIT_INDEX_FILE="$index" git write-tree)
work=$(git commit-tree -p HEAD -m proto-breaking "$work_tree")

# 3. 作業ツリーのコミットを main の先端へ試しにマージする。proto/ の外だけの衝突なら、その木の proto/ を使う。
merge_status=0
merge_out=$(git merge-tree --write-tree --name-only --no-messages "$main_sha" "$work") || merge_status=$?
case "$merge_status" in
  0 | 1) ;;
  *) ng "main の先端との試験マージを作れません（git merge-tree の終了コード ${merge_status}）" ;;
esac
merged_tree=$(printf '%s\n' "$merge_out" | sed -n '1p')
if [ "$merge_status" -eq 1 ]; then
  proto_conflicts=$(printf '%s\n' "$merge_out" | sed -n '2,$p' | grep -E '^"?proto/' || true)
  if [ -n "$proto_conflicts" ]; then
    ng "proto/ の下のファイルが main の先端と衝突しています。main を取り込んでから比べてください: $(printf '%s ' $proto_conflicts)"
  fi
fi

# 4. 方針は main の先端から取り出す。作業ツリーの buf.yaml と check-proto-compatibility.sh は使わない。
policy="$tmp/policy"
input="$tmp/input"
mkdir "$policy" "$input"
git cat-file blob "${main_sha}:buf.yaml" >"$policy/buf.yaml" 2>/dev/null ||
  ng "main の先端 ${main_sha} に buf.yaml がありません"
git cat-file blob "${main_sha}:scripts/check-proto-compatibility.sh" >"$policy/check-proto-compatibility.sh" 2>/dev/null ||
  ng "main の先端 ${main_sha} に scripts/check-proto-compatibility.sh がありません"
git archive "$merged_tree" proto | tar -x -C "$input" || ng "試験マージの木に proto/ がありません"

# 5. 試験マージの proto/ を入力にして、main の先端の方針のスクリプトで比べる。終了コードはそのまま返す。
printf 'Proto policy %s\nComparing proto schemas at %s and the trial merge of the working tree (%s)\n' \
  "$main_sha" "$main_sha" "$merged_tree"
cd "$input"
GIT_DIR="$git_dir" bash "$policy/check-proto-compatibility.sh" "$main_sha" "$policy/buf.yaml"
