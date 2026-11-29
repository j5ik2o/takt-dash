#!/bin/zsh
cd /Users/j5ik2o/orca/workspaces/takt-dash/bowhead
n=0
for mode in off fast fastskip fastskip fast off; do
  n=$((n+1))
  echo $mode > /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/mode
  echo "$(date -u +%FT%TZ) start run $n $mode" >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/drive.log
  python3 tools/measure-refresh/measure_refresh.py run --config /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/taktdash.config.json --log /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/backend.err.log \
    --base-url http://127.0.0.1:3101 --backend-port 50151 --mcp-port 43117 \
    --project takt-dash --task issue-112-https-github-com-j5i --run-slug setup-ebbb63ad-ba64-41b3-b077-efd3728f0ed1 \
    --segment-seconds 240 --rounds 1 --out /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/raw-$n-$mode.jsonl >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/drive.log 2>&1
  echo "$(date -u +%FT%TZ) end run $n $mode exit=$?" >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/drive.log
done
echo off > /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/mode
echo ALLDONE >> /private/tmp/claude-501/-Users-j5ik2o-orca-workspaces-takt-dash-bowhead/a0282107-daa3-435e-a105-a3a69bc226bf/scratchpad/proto2/drive.log
