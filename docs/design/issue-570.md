# issue #570 の設計：run の記録が消えた run の詳細を、backend 不達ではなく 404 で返す

対象の issue：[j5ik2o/takt-dash#570](https://github.com/j5ik2o/takt-dash/issues/570)
関連：[j5ik2o/takt-dash#80](https://github.com/j5ik2o/takt-dash/issues/80)（設計 `docs/design/issue-80.md` の失敗分類）、[j5ik2o/takt-dash#302](https://github.com/j5ik2o/takt-dash/issues/302)

## 原因

本番の所属は `fileHost` を宣言しない（ServerHost::Unknown）ため、GetRunDetail は takt_get_run だけを読みます。run の記録が消えた run を takt が断ると、`fill_from_takt_get_run` はどの断りも UNAVAILABLE（`upstream-failed`）にし、Web は「backend に接続できません」と出していました。

## takt が不在を伝える文面（takt 0.77.0 の `getTaktRun` で確認）

- meta.json が無い（run のディレクトリが無い、meta が空か壊れている）：`Run read failed: Run not found: <runSlug>`
- タスクの worktreePath が残ったまま worktree が消えた：`Run read failed: Worktree directory does not exist: [path]`

## 直し

- backend：run 詳細の経路だけで、takt_get_run の isError の断りが上の 2 つ（前者は要求の runSlug と一致）なら NOT_FOUND「run の記録が残っていません。」を返す。輸送・解析の失敗、権限の拒否、ENOENT を丸めた `not found` などは UNAVAILABLE のまま。GetRunContent と GetRunUpdates の分類は変えない。
- Web：NOT_FOUND はもともと `notFound()` に回る。run 詳細の区画に `app/runs/[slug]/not-found.tsx` を置き、「run の記録が残っていません」を出す。

## issue #80 の判断を改める点

issue #80 では、旧版の takt が不在と meta の読み取り失敗を同じ文面で返すことから、上流の文面では不在としないと決めていました（`docs/design/issue-80.md` の失敗分類の表）。今回は元帥裁定（msg_10e64ff341d0 の (b)）に従い、上の 2 つの文面を「run の記録の不在」として扱います。空や壊れた meta.json も 404 になりますが、読める記録が無いことは同じで、利用者に backend 不達と見せるより誤りが小さいと判断しました。
