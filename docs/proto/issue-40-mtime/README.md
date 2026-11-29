# #40 の試作の測り（tasks.yaml の鍵で takt_list_tasks を省く）

マージしない試作の枝（`j5ik2o/issue-40-mtime-proto`）に置く記録。設計は #485 の `docs/design/issue-40.md` の「読みを減らす PR」の 10。

- `raw-<回>-<読み方>.jsonl`：`tools/measure-refresh/measure_refresh.py run` の生の記録（区間 240 秒 × 3、1 回ずつ）。
- `rep-raw-*.txt`：同じ道具の `report`（区間が短いので周期の本数で不合格と出る）。
- `backend-cycles.log`：試作の backend のログの周期の行だけ（ANSI を除いた）。
- `summary.md`：`summarize.py backend-cycles.log raw-*.jsonl` の出力（区間ごとの L1・L3・1 周期の呼び出し）。
- `drive.sh`：読み方を `off → fast → fastskip → fastskip → fast → off` と切り替えて道具を流した手順。
- `probe.py`：APFS で、rename の書き込みと同じ大きさの上書きを 2,000 回ずつ続けて、鍵が変わるかを見た手順。
