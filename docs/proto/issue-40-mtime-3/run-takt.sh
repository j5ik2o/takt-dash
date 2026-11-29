#!/bin/zsh
# 試しのプロジェクトだけで takt run を回す（隔離した TAKT_CONFIG_DIR・mock の provider）。
cd /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj
exec env -i HOME=$HOME PATH=$PATH TAKT_CONFIG_DIR=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-config GIT_CONFIG_GLOBAL=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/gitconfig GIT_TERMINAL_PROMPT=0 TAKT_NO_TTY=1 TAKT_MOCK_SCENARIO=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/scenario.json \
  node /Users/j5ik2o/local/takt-custom/bin/takt run --provider mock
