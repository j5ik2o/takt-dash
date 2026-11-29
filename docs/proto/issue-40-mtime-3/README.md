# #40 の試作の測り 3 回目（本番の大きさの tasks.yaml・PR を持つマージ待ちのゴール・gh の間引き）

マージしない試作の枝（`j5ik2o/issue-40-mtime-proto`、コードは `1824af3`）に置く記録。設計は #485 の `docs/design/issue-40.md` の「読みを減らす PR」の 10。1 回目は `docs/proto/issue-40-mtime/`、2 回目は `docs/proto/issue-40-mtime-2/`。

- 順は `fast → fastskip → fastskip → fast`（区間 240 秒 × 3、6 プロジェクト）。
- 試しのプロジェクト（`~/Sources/.takt-dash-trial-40-tmp/proj`。測りの後に消した）は、`bulk.mjs` で終わったタスク 400 件を積んで tasks.yaml を 1.02 MB にし、`goal.mjs create-merge-wait` で PR（#485。読むだけ）を持つ人のマージ待ちのゴールを入れた。git の remote は fetch だけ（push の URL は `DISABLED-no-push`）。
- `drive-trial.sh`：120 秒ごとにタスクを 1 件積み（ふつうのタスクとゴールのタスクを交互）、90 秒ごとにゴールへ通知を足す。
- そのほかのファイルは 2 回目と同じ（`summary.md` は `summarize2.py` の出力、`backend-cycles.log` の周期の行に `gh_probes` が増えた）。
