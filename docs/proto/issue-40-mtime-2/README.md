# #40 の試作の測り 2 回目（中身の比べ・goal.json の鍵・試しのプロジェクトで tasks.yaml が書かれる区間）

マージしない試作の枝（`j5ik2o/issue-40-mtime-proto`、コードは `302999e`）に置く記録。設計は #485 の `docs/design/issue-40.md` の「読みを減らす PR」の 10。1 回目は `docs/proto/issue-40-mtime/`。

- `raw-<回>-<読み方>.jsonl`：`tools/measure-refresh/measure_refresh.py run` の生の記録（区間 240 秒 × 3、1 回ずつ、6 プロジェクト）。
- `rep-raw-*.txt`：同じ道具の `report`。
- `backend-cycles.log`：試作の backend のログの周期の行と、試作の警告の行（ANSI を除いた）。
- `summary.md`：`summarize2.py backend-cycles.log watch.jsonl raw-*.jsonl` の出力。
- `watch.jsonl`：試しのプロジェクトの tasks.yaml と goal.json を 250 ms ごとに見た、stat と中身の変化の記録（`watch.py`）。
- `drive.sh`：読み方を `off → fast → fastskip → fastskip → fast → off` と切り替えて道具を流した手順。
- `drive-trial.sh`・`run-takt.sh`・`feed.mjs`・`goal.mjs`：試しのプロジェクト（`~/Sources/.takt-dash-trial-40-tmp/proj`。測りの後に消した）を、隔離した TAKT（`TAKT_CONFIG_DIR` は使い捨て、`provider: mock`、`concurrency: 2`）で回した手順。
- `claim.mjs`：本番の dist の `TaskRunner.claimNextTasks` を使い捨ての場所で呼び、空の claim が同じ中身を書き直すことを確かめた手順。
