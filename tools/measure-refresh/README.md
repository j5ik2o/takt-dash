# measure-refresh

#40 PR 1b の「負荷の合格線」（#130）を測る道具。手順の正本は `docs/design/issue-40.md` の「負荷の合格線」の節。

## 使い方

```sh
# 何を実行するかだけを出す（lsof・curl・ps を実行しない）
python3 tools/measure-refresh/measure_refresh.py run --dry-run

# 本番の手順（区間 10 分 × 3 区間 × 2 回 = 60 分）
python3 tools/measure-refresh/measure_refresh.py run --out target/measure-refresh/raw.jsonl

# 試し（区間 20 秒 × 2 回）
python3 tools/measure-refresh/measure_refresh.py run --segment-seconds 20 --rounds 2 --out /tmp/trial.jsonl

# 計算（終了コード 0 が合格、1 が不合格、2 が読めない）
python3 tools/measure-refresh/measure_refresh.py report --raw target/measure-refresh/raw.jsonl --json target/measure-refresh/report.json
```

`run` は、本番の設定（既定は `/Users/j5ik2o/local/takt-dash-app/taktdash.config.json`）と backend のログ（既定は `data/backend-launchd.err.log`）を読むだけで変えない。backend への要求は `127.0.0.1:3000` の読みだけ。`--log` でログの場所、`--mcp-port`・`--backend-port` でポート、`--project`・`--task`・`--run-slug` で L4 の対象、`--with-run-detail` で `/api/runs/[slug]` も読む（PR 2a の後）。

## 生の記録（JSONL）

- 1 行目は `meta`（PID、ポート、L4 の対象と選びの読み、URL、区間の長さ、buildInfo）。設定の `headers` は書かない。
- 区間ごとに `segment`（回、区間、始めと終わりの時刻、`ps -o time=` の始めと終わり、L4 の各読みの `http_code`・`time_total`、要求の接続ごとの `screen`・終わりの時刻 `end`（curl が終わった時刻）・`size_download`・curl の終了コード）。
- `report` は接続ごとの `screen`・終わりの時刻（区間の始めからの秒数も）・curl の終了コード・`size_download` を、外れた回や区間の欠けた回でも出す（合否には入れない）。`end` の無い古い記録は `—`。

## 設計が数で決めていないところの決め

- 区間の窓は [始め, 始め + 区間の長さ)。L2・L3・L5 の分母は区間の長さ（本番は 600 秒）。
- 周期が区間に入るのは、周期の開始（行の時刻 − `cycle_ms`）が窓の中にあるとき。
- 分位は下から floor(p·n)+1 本目。60 本の p95 は上から 3 本目。L1 の p50・p95 も同じ規則。
- L2 の差は区間 2 を基にした比（|区間 3 − 区間 2| ÷ 区間 2）。
- L4 は 200 でない応答・curl の失敗が 1 本でもあれば、その URL を外れとする。本数が区間の長さ ÷ 10 秒に届かなくても外れ。
- L4 の読みは決まった時刻（始め + 10 秒 × k）に別のスレッドで始め、前の読みが長引いても後ろへずらさない。CPU の終わりは区間の終わりの時刻に読む。
- 要求の接続が区間の本数（0・1・3）だけ無いか、区間の終わりまで続かなかった（curl の終了コードが 28 でない）回は外れ。
- L4 の `/api/tasks/[project]` はタスク名が要る（`?task=`）。各プロジェクトの `.takt/tasks.yaml`（`tools/project-status/task_context.py` と同じ読み方）の `run_slug` がいちばん新しいタスクを使い、run はそのタスクの `run_slug`。
- 総合は、区間 1→2→3 の揃った回が 2 回以上あり、どの回も L1〜L4 を満たし、区間の長さが 600 秒以上のときだけ合格。
