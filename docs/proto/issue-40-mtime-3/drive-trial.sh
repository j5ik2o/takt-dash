#!/bin/zsh
# 試しのプロジェクトを回し続ける（3 回目）：takt run（concurrency 2、mock）、120 秒ごとにタスクを 1 件積む
# （ふつうのタスクとゴールのタスクを交互）、90 秒ごとにゴールへ通知を足す。/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop があれば止める。
rm -f /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop
( while [ ! -f /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop ]; do /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/run-takt.sh >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-run.log 2>&1; sleep 1; done ) &
i=0
while [ ! -f /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/stop ]; do
  i=$((i+1))
  if [ $((i % 4)) -eq 1 ]; then
    if [ $((i % 8)) -eq 1 ]; then gid=95a66637-12ac-4e8c-824c-c242fd276f89; else gid=; fi
    (cd /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj && env -i HOME=$HOME PATH=$PATH TAKT_CONFIG_DIR=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-config node /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/probe2/tools/feed.mjs /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/wf.yaml 1 m$i $gid >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/feed.log 2>&1)
  fi
  if [ $((i % 3)) -eq 0 ]; then (cd /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj && env -i HOME=$HOME PATH=$PATH TAKT_CONFIG_DIR=/private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/takt-config node /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/probe2/tools/goal.mjs /Users/j5ik2o/Sources/.takt-dash-trial-40-tmp/proj notify 95a66637-12ac-4e8c-824c-c242fd276f89 >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/trial/feed.log 2>&1); fi
  sleep 30
done
wait
