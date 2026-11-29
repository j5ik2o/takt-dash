#!/bin/zsh
# 試しのプロジェクトを回し続ける：takt run（concurrency 2、mock）、30 秒ごとにタスクを 1 件積む
# （ふつうのタスクとゴールのタスクを交互）、90 秒ごとにゴールへ通知を足す。/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop があれば止める。
rm -f /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop
( while [ ! -f /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop ]; do /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/run-takt.sh >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-run.log 2>&1; sleep 1; done ) &
i=0
while [ ! -f /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop ]; do
  i=$((i+1))
  if [ $((i % 2)) -eq 0 ]; then gid=9dcd2ae7-a52a-4c4f-9ac4-23f14d4660d4; else gid=; fi
  (cd /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj && env -i HOME=$HOME PATH=$PATH TAKT_CONFIG_DIR=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-config node /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/probe2/tools/feed.mjs /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/wf.yaml 1 m$i $gid >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/feed.log 2>&1)
  if [ $((i % 3)) -eq 0 ]; then (cd /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj && env -i HOME=$HOME PATH=$PATH TAKT_CONFIG_DIR=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-config node /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/probe2/tools/goal.mjs /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj notify 9dcd2ae7-a52a-4c4f-9ac4-23f14d4660d4 >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/feed.log 2>&1); fi
  sleep 30
done
wait
