# issue #40 の設計：画面の情報をリフレッシュレート（1秒・2秒・5秒・10秒、既定1秒）で要素単位に自動更新する

対象の issue：[j5ik2o/takt-dash#40](https://github.com/j5ik2o/takt-dash/issues/40)
関連：[j5ik2o/takt-dash#130](https://github.com/j5ik2o/takt-dash/issues/130)（毎秒の全ページ再取得の負荷）、[j5ik2o/takt-dash#383](https://github.com/j5ik2o/takt-dash/issues/383)（SSE の無音の見張り）、[j5ik2o/takt-dash#385](https://github.com/j5ik2o/takt-dash/issues/385)（見捨てられた SSE の後始末）
大きさの基準：[j5ik2o/takt-dash#361](https://github.com/j5ik2o/takt-dash/pull/361) = 1（+23 −2、1 ファイル）、[j5ik2o/takt-dash#362](https://github.com/j5ik2o/takt-dash/pull/362) = 5（+1147 −122、18 ファイル）

確かめたコード：`7917195`（`main`）。前の版が見た `d7e6d5b` からの差分は `tools/prod-check/prod_log_test.py` だけで、この設計が参照するコードの行は変わっていない。その後に付け直した `a49595b` までの差分も `.github/workflows/review-thread-resolution.yml` だけ。この版で付け直した `a59ca97` までの差分は `docs/design/issue-134.md` と `specs/quint/review-thread-ack/` だけで、参照する行は変わっていない（3 回目の読みが足した `frontend/cli` の 2 か所、`client.ts:26`、`grpc/mod.rs:80,233,598-665`、`lib.rs:11-25`、`last-loaded.ts:43-44`、`poller.rs:384-393` も `a59ca97` で読み直した）。
この版は、前の版（`584bd07`）への 3 回目の敵対的な読み（A〜O）と、takt-dash中将の採否（すべて採る）と決め 1〜6 を入れたもの。そのうえで、2026-11-29 の本番の実測（不合格）を受けて「読みを減らす PR」の節を実装に入れる細部まで書き足し（その節の行番号は `73fabae` で確かめた）、#483 の切り分けで見つかった D7 の言い方の揺れをそろえ、新しい Quint `specs/quint/poller-tiers/` を足した。どれをどこに入れたかは末尾の「3 回目の読みとの対応表」にある。2 回目（22 件）と 1 回目（20 件）の対応表もその下に残した。

## 先頭のまとめ

### 公開 API・保存データ・秘密・守りの仕組み

| 項目 | 触れるか | 内容 |
| --- | --- | --- |
| 公開 API（proto） | **はい** | enum `RefreshRate` を足し、`WatchStateRequest` に `refresh_rate`・`screen`・`attempt`、`DashboardState` に `applied_refresh_interval_ms` を足す。どれも省略時は 0・空で、古いクライアントと古い BFF は今のまま動く（要求なしの接続は、変化をすぐ送り、15 秒は再送だけ）。 |
| 公開 API（HTTP） | **はい** | `/api/state` に省略可能な `refresh_ms` を足す。BFF に `/api/activity` と `/api/runs/[slug]` を足す。どれも画面専用で、既存の URL と引数の意味は変えない。新しい Route Handler は既存と同じく `dynamic = "force-dynamic"` と `Cache-Control: no-store`。 |
| 保存データ | **いいえ** | DB の表・列・索引・保存形式、設定以外のファイルを変えない。画面の選択は `localStorage`（origin ごと）だけに置く。設定ファイルに任意の `minReadIntervalMs` を足す（無ければ既定 1000）。 |
| 秘密 | **いいえ** | 秘密・認証・接続元の制限を増やさない。LAN・Tailscale・SoftEther VPN の中は信頼する範囲、というオーナーの決定のまま。`refresh_ms`・`screen`・`attempt` は秘密ではない。 |
| 守りの仕組み | **一部** | CI・関門・ルールセット・`make done` の定義は変えない。この設計の PR で `specs/quint/refresh-demand/` を足し（読みを減らす PR の設計の PR で `specs/quint/poller-tiers/` も足した。`fixed` を 100 ステップ・10,000 サンプル、手元で約 2〜17 秒。ほかの負荷による）、`specs/quint/ci-specs.json` に登録するので、既存の `quint` ジョブ（`scripts/quint-check-specs.sh`）がこの仕様も検査する（`fixed` を 150 ステップ・10,000 サンプル。手元で約 7 秒）。変異を流し直す `specs/quint/refresh-demand/mutants.sh` も置くが、CI には載せない（手元で流す道具。`review-thread-ack/mutants.sh` と同じ扱い）。実装の PR はテストを足すだけ。 |

### 大きさ

**合わせて 30 を見込みとする。8 を超えるので 7 本に分ける（1a：2、1b：5、2a：5、2b：3、読みを減らす PR：5、3：8、4：2）。** 分け方と、それぞれが単独でマージできる理由は「分け方」の節にある。

- 読みを減らす PR は、#130 の実測（「負荷の合格線」の節）が合格線を外れたときだけ入れる（決め 1）。**2026-11-29 の本番の実測で外れた**（L1 の p50 5.4 秒・7.9 秒、takt-mcp の CPU 67%・53%）ので入れる。合わせて 30。2 段の読みなどだけでは L1・L3 を満たさない見込みが高い（その節の「測り直しと合格の見込み」）ので、`.takt/tasks.yaml` の鍵で `takt_list_tasks` を省く読みを足した（その節の 10。試作の 2 回の測りで、割り戻した L1・L3 を満たした。L2・L4 は混む時間帯に外れた。大きさは 5 のまま）。goal.json の鍵で全部読みに上げる読み（その節の 1）も足した。
- 2 回目の読みで 20 から 25 に増えたのは、PR 1 の型の追従（`applied` のフィールドを PR 1 に前倒しし、`assembly.rs`・試験の literal・`restore-state.ts`・`client.ts` を直す）、内容の部品を画面の型へ移す変更とそのテスト、ローダーを Provider の外で描くテストの描き方と Context の literal、組み立ての後の寿命の確かめ、時計の一本化、#130 の合格線の実測のため。
- 3 回目の読みで足した作業（PR 1a の `frontend/cli` の literal 2 か所と `client.ts` の import、PR 1b の組み立てを差し替える口、PR 3 の「読み取りに N 秒かかっています」）は、どれも各 PR の段の中に収まり、段を変えない（理由は「分け方」の節）。
- PR 1 は 8 になるので 1a（proto と型の追従）と 1b（backend の要求）に分けた。PR 2 は 8 を超えるので 2a・2b に分けた。PR 3 は変えるファイルが 28 前後で #362 の 18 より多いので 8。

## 目的

- 画面にリフレッシュレート（1秒・2秒・5秒・10秒、既定1秒）の選択を置き、再読み込み後も選択を保つ。
- すべてのページの表示中の情報を、選んだレートで自動更新する。ページ全体を再読み込みせず、情報を持つコンポーネントや要素の単位で差し替える。
- 1秒を選んだときに、takt 側の状態の変化がおおむね1秒程度で画面へ届くよう、backend の読み取りと配信の間隔も選んだレートに追従させる。

## いまの状態（`7917195` で確かめた）

### できていること

- 概要・判断待ち・ゴール一覧・サイドバーは、`StateStreamProvider` が受ける WatchState の SSE の状態をそのまま描画に使っている（`live-overview.tsx:16-24`、`live-decisions.tsx:8-10`、`live-goals.tsx:14-16`、`live-sidebar.tsx:17-19`）。
- タスク詳細・ゴール詳細・会話・run 詳細のログは、ページを保ったまま 1 秒固定の間隔で BFF の Route Handler を読み、値だけを差し替えている（`live-task-detail.tsx:37-38`、`live-goal-detail.tsx:28-29`、`live-conversation.tsx:75-78`、`live-run-log.tsx:55-57`）。間隔は `startPolling`（`polling.ts`）の「前回の完了から次まで」。
- SSE の再接続・無音の見張り（#383）と、見捨てられた接続の後始末（#385）は入っている。

### ページ単位の再取得になっているところ

- プロジェクト・アクティビティ・run 詳細は、SSE の状態を受けるたびに `router.refresh()` を呼び、RSC のページ全体を取り直している（`state-stream.ts:71-82` の `createStateHandlers` が受信ごとに `revalidate`、`state-provider.tsx:132-164`、`state-provider.tsx:188-198` の `StateStreamProviderWithRefresh`）。
  - `projects-loader.tsx:12-21` は要求内で共有する `loadServerState()`（layout の `GetOverview` の結果）を読むだけで、自分では RPC を出さない。
  - `activity-loader.tsx:14-44` は `loadServerState()` と `GetActivity`、`run-detail-loader.tsx:23-65` は `GetRunDetail` と、サーバー名のための `loadServerState()`（`:53-59`）を読む。
- そのため、状態が変わったときだけでなく backend の 15 秒の再送でも、ページ全体の RSC 再取得が走る（#130 の一部）。

### 型の境界

- `ProjectsContent`（`projects-content.tsx:2,9-12`）と `ActivityContent`（`activity-content.tsx:2,7-11`）は proto の `DashboardState` を受ける。`StateStreamProvider` の Context が持つのは画面の型（`restore-state.ts:120-130` の `DashboardState`）で、`GoalsContent`（`goals-content.tsx:2,16`）はこちらを受ける。
- 画面の型は `Omit<ProtoDashboardState, …>` なので、proto に `applied_refresh_interval_ms` を足すと、`restoreDashboardState`・`dashboardStateFromProto`（`restore-state.ts:333-360`）が返す値に足りない欄ができ、型で落ちる。

### できていないこと

- リフレッシュレートの選択と保存がない。
- アクティビティと run 詳細に、要素単位のクライアント側の取得経路がない。
- backend の読み取り間隔は設定の `intervalSeconds`（既定 30 秒、`config.rs:23`、`poller.rs:200`）、WatchState の再送は 15 秒（`grpc/mod.rs:80`）で、画面の選択と結び付いていない。

### 本番の読み取りの実測（2026-11-28 に読んだ）

本番の backend のログ（`data/backend-launchd.err.log` の「定期読み取りの1サイクルを終えました」の行、2026-11-27 06:38〜11-28 07:42 UTC の 1,000 周期）と `ps` から：

| 項目 | 値 |
| --- | --- |
| 設定 | プロジェクト 5、takt-mcp は常駐の HTTP サーバー 1 本（5 プロジェクトとも同じサーバーを読む）、`intervalSeconds` 90 |
| 1 周期の所要（`cycle_ms`） | 最小 4.3 秒、p50 9.4 秒、p90 28.7 秒、p95 43.0 秒、最大 242 秒 |
| 周期の開始の間隔 | p50 90.0 秒、p90 105.5 秒 |
| 1 周期の呼び出し（`tool_calls`） | p50 77 回（27〜82） |
| 道具ごと（最後の周期の例） | `takt_list_tasks` 11 回・合計 9.1 秒・1 回の最大 1.46 秒、`takt_list_goals` 15 回・合計 3.4 秒、`takt_get_goal` 21 回・合計 1.3 秒、ほか 3 つで 30 回・合計 1.0 秒。`takt_list_tasks` の 1 周期の合計は p50 9.2 秒・p90 15.9 秒 |
| 平均の呼び出し | 0.86 回/秒 |
| CPU（`ps` の累積時間 ÷ 経過時間、1 コア比） | takt-mcp の HTTP サーバー 4.3%（4 時間 24 分で 11 分 19 秒）、backend 0.5%（38 時間で 10 分 57 秒。本番は debug ビルド） |
| マシン | Apple M4 Pro、14 コア |

poller の待ちは「周期の開始から `effective`」（`poller_stop.rs:76,99-102,157-162`）なので、1 秒の要求があると周期は休まずに続けて回る。今の読み方のままなら、鮮度はおおむね 1 周期の所要（p50 9.4 秒）になり、呼び出しは約 77 ÷ 9.4 ≒ 8.2 回/秒（今の約 9.5 倍）になる。

## 受け入れ条件ごとの対応

| # | 受け入れ条件 | 対応 | 入る PR |
| --- | --- | --- | --- |
| 1 | 1秒・2秒・5秒・10秒から選べ、既定が1秒 | サイドバーに「更新間隔」の `select`。選択肢は proto の `RefreshRate` から作る。既定は `REFRESH_RATE_ONE_SECOND`。`localStorage` の `taktdash.refreshRateMs` に保存し、再読み込み後に復元する。 | 3 |
| 2 | どのページでも、クリックや再読み込みなしで表示中の情報が選んだレートで更新される | SSE の画面（概要・判断待ち・ゴール・サイドバー・プロジェクト）は backend が接続ごとのレートで送る。ポーリングの画面（アクティビティ・run 詳細・タスク詳細・ゴール詳細・会話・run ログ）は選んだレートで BFF を読む。**例外（中将の決め (a)、2026-11-29）**：`gh` による人のマージ待ちの表示の補正と自動終了は、全部読みの周期（前の全部読みの開始から `intervalSeconds` 以上たって始まる周期、ゴールやゴールに属すタスクが変わった周期、画面からの書き込みの後）だけ。takt-mcp と GitHub の負荷のため（#130）。画面には常には出さない（読みを減らす PR） | 1b・2a・2b・3・読みを減らす PR |
| 3 | ページ全体が再読み込みされない | SSE の受信ごとの `router.refresh()` をやめる。e2e で同じ document・入力値・スクロール位置を確かめる。 | 2b |
| 4 | 1秒で takt の変化がおおむね1秒で現れる | backend に画面ごとの要求の登録簿 `RefreshDemand` を置き、poller はその最小値で読み、各接続は自分の間隔で送る。下限は `minReadIntervalMs`（既定 1000）。**読み取りの所要が 1 秒より長いと満たせない**ので、PR 1b の後に本番で測り、合格線（「負荷の合格線」）を満たすまで PR 3 をマージしない。 | 1b・3 |
| 5 | `make done` が通る | 各 PR で `make done` を通す。proto の生成物は同じ PR でコミットする。#130 の実測を、その経路が入る PR ごとに受け入れに入れる（「負荷の合格線」と影響の「負荷」）。 | 全部 |

## 方針（決めたこと）

番号は本文と対応表から参照する（D1〜D18）。

### D1. レートは origin ごとの設定にする

`localStorage` は origin ごとなので、`localhost`・LAN の IP・tailnet のホスト名では別の値になる。同じ origin のタブは `storage` イベントで同じ値にそろう。同じ origin でも、ブラウザのプロファイルやコンテナ（Firefox の Multi-Account Containers など）が違えば別の値になる。サーバーには保存しない。

### D2. SSE の状態を要素単位の更新の主経路にし、`router.refresh()` をやめる

概要・判断待ち・ゴール・サイドバー・プロジェクトは `StateStreamProvider` の状態から描画する。`createStateHandlers` の `revalidate` と `StateStreamProviderWithRefresh` を消す。

### D3. アクティビティと run 詳細は、RSC の初回表示＋BFF のポーリングにする

初回はサーバーで読んで内容を出し、開いている間は `/api/activity` と `/api/runs/[slug]` を読む。初回が失敗してキャッシュも無いときの表示は D13。

### D4. 要求のある接続だけが間隔で送る。要求の無い接続は今のまま

| 接続 | 送り方 | `applied_refresh_interval_ms` |
| --- | --- | --- |
| 要求なし（`refresh_rate` が 0。古い画面・古い BFF・`refresh_ms` の無い `/api/state`・不正な `refresh_ms`） | 今の `watch_state` と同じ。変化を受けたらすぐ送り、変化がなくても 15 秒ごとに再送する（`grpc/mod.rs:625-661`）。登録簿に触れない。 | 0 |
| 要求あり（1000・2000・5000・10000） | 初期状態はすぐ送る。その後は送信の期限 `next_send`（前の送信の完了から `applied`）まで待ち、変化は合流させ、期限に最後の状態を 1 回だけ組み立てて送る。変化がなくても期限に送る。 | その送信で予定した間隔（D6） |

- 要求のある接続は、送信の間隔に 1 回までしか送らない。変化がすぐ届かない代わりに、遅れは最大でその間隔＋組み立てと送信の時間。
- 期限の計算は純粋関数 `send_schedule(now, last_sent, interval, dirty) -> SendDecision` に切り出し（P3）、`watch_state` はその結果で `sleep_until` する。
- `applied_refresh_interval_ms` は `assemble_state_for`（`grpc/assembly.rs:220-233`）では 0 を入れる（unary の応答と要求なしの接続は 0 のまま）。要求のある接続は、`watch_state` が組み立てた `DashboardState` に、送る直前に入れる。

### D5. 選択肢と受ける範囲は proto の enum 1 か所に置く

`proto/taktdash.proto` に次を置く：

```proto
// 画面が選べる更新間隔。値はミリ秒。0 は要求なし。
enum RefreshRate {
  REFRESH_RATE_UNSPECIFIED = 0;
  REFRESH_RATE_ONE_SECOND = 1000;
  REFRESH_RATE_TWO_SECONDS = 2000;
  REFRESH_RATE_FIVE_SECONDS = 5000;
  REFRESH_RATE_TEN_SECONDS = 10000;
}
```

- frontend は `make proto-gen` が作る `frontend/web/src/proto/taktdash.ts` の `RefreshRate` を使う。`make proto-check` が生成物の食い違いを落とすので、関門に乗る。`frontend/web` の外の JSON を import しないので、`next build` の解決（`outputFileTracingRoot`）にも関わらない。
  - **確かめた**：ts-proto（`frontend/web` の固定版）で上の enum を生成すると `export enum RefreshRate { REFRESH_RATE_UNSPECIFIED = 0, REFRESH_RATE_ONE_SECOND = 1000, …, REFRESH_RATE_TEN_SECONDS = 10000, UNRECOGNIZED = -1 }` になる。
- backend は `backend/build.rs:32` の `tonic_prost_build::configure().compile_protos(...)` がビルド時に生成する `RefreshRate` を使う。
  - **確かめた**（2 回目）：捨てる worktree で proto に足して `cargo check --tests` を流すと、prost は前置きを外して `RefreshRate::{Unspecified, OneSecond, TwoSeconds, FiveSeconds, TenSeconds}` を作る。`WatchStateRequest.refresh_rate` は `i32` の欄になる。
- 画面の選択肢は `Object.values(RefreshRate)` のうち 0 より大きい数値（`UNSPECIFIED` と `UNRECOGNIZED` を除く）。文言は `ms / 1000` から `1秒` などを作る。数値を TypeScript に書き写さない。
- backend が受けるのは enum の 5 つの値だけ。0 は要求なし、4 つの値は要求あり、それ以外（未知の enum 値）は `INVALID_ARGUMENT`。
- 既定の選択は UI の決まりなので frontend の `DEFAULT_REFRESH_RATE = RefreshRate.REFRESH_RATE_ONE_SECOND` の 1 か所に置く（数値ではなく名前）。
- `minReadIntervalMs` と `applied` は 4 つの選択肢と別の量（1000〜10000 の任意の整数）なので、範囲の両端を `RefreshRate` の最小・最大から作る（下の「数値の置き場所」）。

### D6. `applied_refresh_interval_ms` の意味と、下限の変更の効き方

- **値の意味**
  - `0`：その接続には要求が掛かっていない。要求なしの接続、unary の応答、この機能の無い古い backend のどれか。
  - `1000〜10000`：その接続が、この状態を送ったときに**予定した**送信間隔。`max(要求, minReadIntervalMs)`。次の組み立ては、この送信の完了から `applied` の後に始まる。実際の間隔は、これに組み立てと送信の時間が足される（不変条件 8）。
  - 15000 は使わない。要求なしの接続の 15 秒の再送は `applied` に出さない。
  - `applied` はデータの新しさではない。poller の 1 周期が `applied` より長いと、`applied = 1000` の状態が毎秒届いても、中身（`read_at`）は周期ごとにしか変わらない。そのときは画面が読み取りの遅さを知らせる（下の「画面の通知」の 3 つ目。決め 2）。
- **毎回再計算する**。送るたびに `RefreshDemand` が持つ今の `minReadIntervalMs` で計算し直し、その値を `applied` に入れ、次の期限と寿命もその値から決める。接続の開始で固定しない。
- **`minReadIntervalMs` を変えたとき**：poller が設定を読み直した周期（`read_cycle_once_at`）で `RefreshDemand::set_min_read` を呼ぶ。開いている接続は、その後の最初の送信から新しい下限で送り、`applied` も変わる。効くまでの遅れは「poller の 1 周期＋その接続の前の間隔」以内。
- **起動直後と設定の失敗**：`RefreshDemand` の下限の初期値は既定の 1000。設定の読み込みに失敗した周期は、前に読めた値のまま（下げも上げもしない）。失敗した周期の待ちは `refresh_demand.effective(DEFAULT_INTERVAL_SECONDS, now)` を通す（要求があれば要求に従う）。
- **画面の通知**（サイドバーの「更新間隔」の下）。SSE の最初の受信の後にだけ出す。
  - `applied` が選んだ値より大きい：「状態の配信は 5 秒ごとです（backend の下限。選んだ間隔は 1 秒）。概要・判断待ち・プロジェクト・ゴール・アクティビティの内容はこの間隔で変わります。」
  - 要求を出したのに `applied` が 0：「backend が更新間隔の指定に対応していません。状態の配信は、変化のときと 15 秒ごとです。」
  - 読み取りの周期が選んだ間隔より長い（決め 2。PR 3）：「読み取りに N 秒かかっています。概要・判断待ち・プロジェクト・ゴール・アクティビティの内容は、およそ N 秒ごとに変わります。」
    - N は、プロジェクトごとの `lastReadAt`（`DashboardState.projects[].last_read_at`、`assembly.rs:74`）が前の値から進んだ間隔の、全プロジェクトでの最大を秒に丸めたもの。読めていないプロジェクト（`connected` が false）は数えない（応答なしは既存の表示が受け持つ）。`lastReadAt` は読み取りが成功するたびに、中身の変化の有無によらず進む（`store.rs:169-183` の `record_success`）。全体の `read_at`（`assembly.rs:230`）はプロジェクトの最大なので 1 周期の中で何度も進み、周期の長さを表さないので使わない。
    - 間隔は、画面が状態を受けた時刻（ブラウザの時計）どうしの差で測る。backend の時刻とブラウザの時計を比べない（LAN の端末は時計がずれうる）。進んでから次に進むまでの間も、受けた時刻で経過を数え、それが前の間隔より長ければ N に使う（周期が止まっても数字が増える）。精度は送信の間隔（`applied`）の 1 回分。
    - 起点はストリームを開くたびに捨てる（hidden → visible、レート変更、中の再接続。D8 の開き直しの経路のどれでも）。開き直した後の最初の受信は起点を作るだけで、N を出さない。捨てないと、hidden や切断の間の時間が最初の受信で N に出てしまう。
    - 出す条件は `N ≥ 2 × max(選んだ間隔, applied)`。消すのは、それを下回る間隔を 1 回受けたとき。SSE の最初の受信より前と、`applied` が 0（要求なし）のときは出さない。
    - 判定は純粋関数 `readLag(previous, received, nowMs)`（`src/state/refresh-rate.ts`）に置き、`live-sidebar.tsx` が受信ごとに呼ぶ。proto は変えない（PR 1a を開き直さない）。
  - 読みを減らす PR（2 段の読み）を入れたので、1 つ目と 3 つ目の文の「ゴール」は嘘になる。文は「読みを減らす PR」の節の 5 の表の 1・2 の文に替える（`gh` による人のマージ待ちの補正だけが、これより長い間隔で変わる）。N は速い段の周期を表す。替えた文は常には出さない（中将の決め (a)。同じ節の 5 の表の 4）。
  - 通知は SSE の配信と poller に従う内容のことだけを言う。タスク詳細・ゴール詳細・会話・run 詳細・run ログは画面の要求のたびに takt を読むので、`minReadIntervalMs` に関わらず選んだレートで変わる（通知の対象に書かない）。

### D7. 要求の寿命（TTL）は「最後の送信の完了から max(3 × applied, 15 秒)」

- **数値**：寿命 = `max(3 × applied, 15 秒)`。`applied` は 1〜10 秒なので、寿命は 15〜30 秒（1・2・5 秒と、下限で 3 秒になった接続は 15 秒、10 秒は 30 秒）。上限の 30 秒は前の版と同じ。
- **理由**
  - 15 秒の下限は、要求なしの接続の再送の間隔（`WATCH_RESEND_INTERVAL`）と同じ。「健全な接続は 15 秒以内に次を受ける」という今の前提（`state-stream-watchdog` の `RESEND_INTERVAL`）にそろえ、それより短い詰まりでは要求を外さない。前の版の 3 × 1 秒 = 3 秒は、Next の処理の遅れや組み立ての遅れ（本番では数秒ありうる）で健全な接続まで切っていた。
  - 3 倍は、遅い間隔（10 秒）で送信 2 回分の遅れを許して 3 回目で見切る値。
- **寿命が効くのは、backend の送信タスクが期限までに次の送信を終えられないときだけ**（言い方は #483 の切り分けでそろえた）。寿命を延ばすのは送信の完了（列に入ったとき）だけなので、切れる経路は次の 2 つに限られる。どちらも backend の中で送信が進まないときで、#483 の「WatchState の接続が終わりました」の行の `reason` で区別できる（`grpc/mod.rs:793-881`、73fabae）。
  1. **送信の列が詰まる**（`reason=expired_send_queue`）：列 1 件が空かないまま期限が来る。Next が gRPC を読まないとき（Next のプロセスやイベントループが止まる、Next と backend の h2 の窓が埋まる）に起きる。列は 1 件なので、Next が読むのを止めると、h2 の窓に収まらない分の次の 1 件で列が埋まる（状態 1 件は本番で約 93 KB。h2 の窓の大きさは確かめていない）。
  2. **定期の組み立てが寿命より長い**（`reason=expired_after_assembly`）：下の「組み立ての時間」。backend がひどく詰まったとき。
  - Next の中継は gRPC を読み続ける（#385 の間引きで、画面へ送れない間は最新の 1 件だけを持つ）。だから画面と Next の間が半開きでも backend の列は詰まらず、寿命は切れない（下の「寿命で捕まえられないもの」）。
  - takt-mcp の詰まりは、それだけでは寿命を切らない。送信タスクの組み立て（`assemble_state_for`、`grpc/assembly.rs:219-243`）は store と activity と `runs_assembler` だけを読み、takt-mcp を呼ばないため。切れるのは、詰まりが 1 か 2 を経由したときだけ。
- **見張り 40 秒との関係**：前の版の「30 秒 < 40 秒なので、画面が見張りで開き直す前に backend の古い要求が外れる」は、半開きでは偽だった（半開きでは寿命は切れない）。詰まりの場合も、画面が開き直した新しい試行は古い試行を置き換える（D8）ので、置き換えの正しさは 30 < 40 に頼らない。30 < 40 は「詰まった接続の要求が、画面の開き直しより長く poller を速いまま保たない」ための上限として残す（`refresh.rs` の `const` assert）。
- **寿命を延ばすもの**：`sender.send(message)` が完了したときだけ。`touch(&guard, applied, now)` は、期限の前なら `deadline = now + ttl(applied)` にし、期限を過ぎていれば延ばさずに `Err(Expired)` を返す（送信タスクは閉じる）。要求のある接続の送信の列は 1 件（`WATCH_DEMAND_CHANNEL_CAPACITY = 1`）にする。最新の状態だけが意味を持つので、深い列は遅れを増やすだけだから。要求なしの接続は今の 16 件（`grpc/mod.rs:76`）のまま。
- **組み立ての時間**（2 回目の読みの指摘 5）：送信タスクは定期の組み立て（`assemble_state_for`、`grpc/mod.rs:642-647` の `blocking(...)`）の間は `select!` の外にいて、寿命の期限の分岐を待てない。そこで次の 2 つを置く。
  1. 組み立ての後、送る前に `guard.deadline() <= now` と `guard.is_superseded()` を確かめ、どちらかなら送らずに `return` する（guard の `Drop` で登録が外れる）。
  2. 送信の `select!`（`grpc/mod.rs:652-661` の形）にも、寿命の期限と置き換えの分岐を入れる。
  - 期限を過ぎた要求は `effective` が数えないので、確かめずに送ると、poller は `intervalSeconds` に戻ったのに画面には `applied = 1000` が届き、`touch` が寿命を延ばし直して poller がまた速くなる。Quint の変異 `noPostAssemblyCheck` が不変条件 `noSendAfterExpiry` に違反することで、この経路を示した。
  - 組み立てを `select!` に入れる案は採らない。`spawn_blocking` の組み立ては途中で止められず、待つのをやめても CPU を使い続けるので、結果は「組み立ての後に確かめる」と同じで、作りだけが重くなる。
  - 組み立てが寿命より長い（1 秒の要求で 14 秒を超える）のは backend がひどく詰まったときで、そのときストリームを閉じて画面に開き直させるのは正しい（poller はもうその要求を数えていない）。これが上の「寿命が効くのは」の 2（`expired_after_assembly`）で、1（`expired_send_queue`）と並ぶ 2 つ目の経路。
- **寿命切れでしたこと**：登録簿から外し、**送信タスクも閉じる**（`select!` の `sleep_until(guard.deadline())` の分岐、または組み立ての後の確かめで `return`）。ストリームが終わるので、Next の中継が終わり、画面の EventSource は `onerror` から再接続し、次の試行で要求が戻る。寿命切れの後も要求なしとして送り続けて `applied` を偽る経路は無い（Quint の `expiryKeepsTask` と `noPostAssemblyCheck` が違反を返す）。
- **初期の組み立てとの順序**：要求は初期状態を送り終えてから登録する（`acquire` は初期送信の後）。組み立てがどれだけ長くても、最初の送信の前に寿命は切れない。その間、poller はまだ速くならないが、初期状態は組み立てた時点の最新なので困らない（Quint の `acquireEarly` が、受け付けで登録すると最初の送信の前に切れることを示す）。
- **寿命で捕まえられないもの**：画面と Next の間の半開き（上のとおり backend の列は詰まらない）。画面が生きていれば見張り（40 秒）で開き直して置き換わり、画面が消えていれば Next の TCP が再送をあきらめたときに中継が閉じ、backend の `sender.closed()` で外れる（OS の再送の上限まで、分の単位で残りうる）。タブが hidden になれば D9 で画面が先に閉じる。**残る要求は既知の制限として受け入れる**（決め 5。寿命が効くのは backend の送信タスクが期限までに次の送信を終えられないとき、つまり列の詰まりか組み立ての超過だけ、と書いたまま）。Next の中継が「画面へ送れない時間」を見て閉じる案は #385 の作りに触れるので、この issue では入れない。

### D8. 画面の識別子と試行番号は Provider が持ち、開き直しでも戻さない

決めたこと：**`StateStreamProvider` が `screenId`（`useRef` で 1 回だけ作る）と試行番号の数え手 `nextAttempt()`（`useRef` の数値を 1 増やして返す）を持ち、`openStateStream({ screenId, nextAttempt })` に渡す**。

- `openStateStream` は入口で `screenId` を 1 回だけ解決する（`options.screenId ?? createScreenId()`。今の `state-stream.ts:183` と同じく関数の最初に 1 回で、再接続のたびには作らない）。中の再接続は、この `screenId` と `nextAttempt` で次の URL を作る。
- `createAttemptUrls`（`state-stream.ts:163-169`）は、`nextAttempt` を渡されないとき（既存の呼び出しとテスト）だけ今の「1 から数える」数え手を作る。

204 で固まる経路が無いこと：

1. Next の `screen-streams.ts:31-33` と backend の `RefreshDemand` が断るのは「同じ画面にもっと大きい試行が登録済み」のときだけ。
2. `screenId` は Provider のインスタンスに 1 つで、保存しないので、別のタブや再読み込みと共有されない。
3. 同じ `screenId` の試行番号は、`nextAttempt()` だけが出し、`useRef` の値は Provider が生きている間減らないので、新しい URL の番号はそれまでに出したどの番号よりも大きい。
4. よって、画面の最新の試行より大きい番号の登録はどこにも無く、最新の試行は断られない。断られるのは、画面がもう閉じた古い試行だけ。

開き直しの経路ごと：

| 経路 | 何が起きるか | 番号 |
| --- | --- | --- |
| 中の再接続（`onerror`・見張り・`checkStale`） | `openStateStream` の中で `nextAttempt()` | 増える |
| レート変更（選択・`storage` イベント） | effect の依存（`refreshRate`）が変わり、古い stream を `close` して新しい `openStateStream` | 同じ `nextAttempt` なので増える |
| hidden → visible | effect の依存（`visible`）が変わる。hidden で `close`、visible で開き直す | 増える |
| React の StrictMode（開発時の effect の二重実行） | `useRef` は保たれ、effect だけが掃除と再実行をする | 増える |
| ページの移動（App Router） | layout は残るので Provider は作り直されない | 変わらない |
| 再読み込み・新しいタブ | Provider が新しく作られ、新しい `screenId` | 1 から（別の画面） |

この性質は Quint の `latestNeverRejected` と、変異 `resetAttempts`（今の `createAttemptUrls` のまま effect で開き直す版）の違反で確かめた。

### D9. 見えていないタブは取得しない

`usePageVisible()` は `useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot)` で作る。`subscribe` は `document` の `visibilitychange` を聴き、`getSnapshot` は `document.visibilityState === "visible"`、`getServerSnapshot` は `true` を返す。SSR とハイドレーションの最初の描画は `true` でそろい、ハイドレーションの後に実際の値へ変わる（描画中に `document` を読まないので SSR を壊さない）。hidden になったら SSE を閉じ、ポーリングを止める。visible に戻ったら開き直し、ポーリングはすぐ 1 回取得する。既存の `checkStale` の配線（`state-provider.tsx:151-162`）はそのまま。

### D10. レートの復元を最初の接続より先に行う

`RefreshRateProvider` の初期値は既定と `ready = false`（SSR とハイドレーションを一致させるため、描画中は `localStorage` を読まない）。`useEffect` で読み、検証してから `ready = true`。React は子の effect を親より先に実行するので、子（`StateStreamProvider` とポーリングの各コンポーネント）は `ready` を effect の条件と**依存配列**の両方に入れ、`ready` が true になった再実行で始める。

### D11. ポーリングの間隔と失敗の扱い

- 間隔は今のとおり「前回の取得の完了から次まで」。重ねない。`stop`・abort の後は取得も適用もしない。
- **失敗の待ち（決めた値）**：連続 n 回目の失敗の後は `min(intervalMs × 2^(n−1), 30_000)` 待つ。ただし `intervalMs` より短くしない（10 秒の選択なら 10 秒、20 秒、30 秒、30 秒…）。成功したら `intervalMs` に戻す。30 秒は SSE の再接続の上限（`state-stream.ts:88` の `RECONNECT_MAX_DELAY_MS`。PR 3 で export する）とそろえた。
- `startPolling` と `startRunLogUpdates`（`run-log-updates.ts:22-38`）に ready・visible の引数は足さない。呼ぶ側の effect が `ready && visible` のときだけ呼び、依存配列に `refreshRateMs`・`ready`・`visible` を入れ、変わったら古いハンドルを止めて張り直す。張り直しの最初の取得はすぐ。
- ポーリングの画面の遅れは「選んだ間隔＋取得の時間」。1 秒の選択でも取得が 300ms かかれば 1.3 秒周期になる。受け入れ条件 4 の「おおむね1秒」は SSE の画面の約束で、ポーリングの画面は「選んだ間隔＋取得時間」と書く（不変条件 9）。

### D12. requirements は 2.7 の読み取りの行を書き換え、第 5 章は注記だけ

- `docs/requirements.md:66`（2.7）の「バックエンドは Mac mini の takt-mcp から30秒ごとに状態を読み取る。」を、次に書き換える：「バックエンドは Mac mini の takt-mcp から状態を読み取る。画面が開いて更新間隔を求めている間は、タスク・判断待ち・run をその間隔（`minReadIntervalMs` 以上）で読み、ゴールの一覧はゴールが変わったとき（takt のゴールのファイルの変化）と30秒ごと（設定の `intervalSeconds`）に読む（画面からの操作の後は次の読み取りで読む）。画面が無いときは、すべてを30秒ごとに読む。」（読みを減らす PR の 2 段の読みに合わせた）2 章は要件の正なので書き換えてよい。
- `docs/requirements.md:90` は第 5 章を「質疑の記録、要件の正は 2 章」と定めているので、質問 12（`:104`）の回答は書き換えない。行の末尾に「（2.7 で置き換えた。issue #40）」と注記する。
- PR 3 で入れる（画面が実際に要求を出すのが PR 3 からなので）。

### D13. 初回の取得が失敗したときの「空の内容」

- `LiveActivity` の初期値の型は `{ response: GetActivityResponse; readAt: Date } | undefined`、`LiveRunDetail` は `GetRunDetailResponse | undefined`。
- `undefined` のときは、内容の部品（`ActivityContent`・`RunDetailContent`）に空の値を作って渡さない。見出し（「アクティビティ」、run 詳細は slug）と `BackendUnavailableNotice` だけを出し、ポーリングを始める。最初の成功で内容を出す。`RunDetailContent` の `taskName`・`project` が `undefined` で描かれる経路（`run-detail-content.tsx:39-55`）は作らない。
- 404 は今のとおり。初回の 404 はページの 404（`notFound()`）。ポーリング中の 404 は「この run は見つかりません」を出して、その run のポーリングを止める。

### D14. 切断の通知は Live の部品が持ち、Provider の外では使わない

- `LiveProjects`・`LiveActivity`・`LiveRunDetail` は、`BackendUnavailableOver` を自分で描く。ローダーが外側に静的な通知を残すと、回復しても消えないため。
  - `LiveProjects` は自分の RPC を持たないので、初期の失敗も含めて Context（`useLiveState()` の `failure`・`disconnected`・`snapshotLoaded`。layout の `loadServerState()` の結果から Provider が作る）だけから描く。props で失敗を受けない。
  - `LiveActivity`・`LiveRunDetail` は、自分の RPC（`GetActivity`・`GetRunDetail`）の初期の失敗だけをローダーから props で受け、その後はポーリングの結果で変える。backend 全体の切断は Context の `disconnected` から受ける。
- `useLiveState()` が Provider の外で例外を投げる今の守り（`state-provider.tsx:32-39`）は緩めない。本番ではいつも layout の Provider の中にあり、外で黙って既定値に落ちると配線の誤りが隠れるため。
- **ローダーを単体で描いていたテストの描き方（確かめた）**：捨てる worktree で試した。
  - 今の layout（`StateStreamProviderWithRefresh` が `useRouter` を呼ぶ）のままでは、`RootLayout` の要素を `renderToStaticMarkup` で描くと `invariant expected app router to be mounted` で落ちる。
  - `StateStreamProviderWithRefresh` を `StateStreamProvider` に替えた layout なら、`await RootLayout({ children, params })` の要素を描け、子の `useLiveState()` は layout の状態を受ける。
  - そこで、テストは `test/support` に置く 1 つの関数（layout と同じく `loadServerState()` の結果で `StateStreamProvider` を包んで描く）で描く。PR 2a の時点では layout がまだ `useRouter` を使うので、この関数が要る。PR 2b で `RootLayout` が描けるようになったら、ローダーを本物の `RootLayout` の中で描く試験を 1 本足し、layout の配線をそこで確かめる。期待は変えない。

### D15. run ログの読み位置は取り合わない

run ログの追記は `/api/runs/[slug]/updates` が画面の持つ cursor（`GetRunUpdatesRequest.epoch`・`after_sequence`、`proto/taktdash.proto:426-428`）を送って取る。読み位置は画面ごとなので、複数のタブや詳細のポーリングと取り合わない。backend の `RunLogHandles`（`run_progress.rs:643-675`）はプロジェクトごとに積み上げた集計で、`GetRunDetail` の呼び出しは同じ集計を `Mutex` で順に読むだけ。1 秒の詳細のポーリングが増やすのは、この `Mutex` の待ちと組み立ての費用（負荷の節）。run 詳細の 1 ページで定期的に読むのは 2 本（詳細とログ）のままにし、1 本にしない。#80 の設計と重なるので #80 の書き直しで扱い、この issue では 2 本の応答時間を L4 で測る（決め 3）。`LiveRunLog` は詳細の応答の `logTail` で積んだ行を初期化しない（`live-run-log.tsx:40-43,58-76` の今の契約）。

### D16. poller の実効間隔の式

`effective = 生きている要求が無ければ intervalSeconds、あれば min(intervalSeconds, max(minReadIntervalMs, 生きている要求の最小値))`。生きている要求は、期限（`deadline`）が `now` より後の登録。期限ちょうどの登録は切れたものとして数えない。

- 下限 `minReadIntervalMs` は画面の要求にだけ掛かる。運用者が `intervalSeconds` を下限より短く設定した場合は、設定のほうが速い。
- 例：`intervalSeconds = 30`、下限 5 秒、要求 1 秒 → 5 秒。`intervalSeconds = 1`、下限 5 秒、要求 1 秒 → 1 秒。要求なし → `intervalSeconds`。
- 今の設定（`minReadIntervalMs` なし、`intervalSeconds` は 1 以上の整数秒）では、要求なしの間隔は今と同じ。
- 接続の送信間隔（`applied = max(要求, minReadIntervalMs)`）は `intervalSeconds` に左右されない。`intervalSeconds` を下限より短くした場合、poller は速く読むが、各接続へは下限の間隔で送る（Quint の `configFasterThanFloorTest`）。

### D17. 待ちと期限の時計は `tokio::time::Instant` 1 つにする

- 待ち・寿命・送信の期限に使う時計は `tokio::time::Instant` だけにする。
  - `RefreshDemand` の操作は時刻を引数で受ける（`acquire(screen, attempt, rate, now)`、`touch(&guard, applied, now)`、`effective(config, now)`）。
  - `watch_state` の送信タスクは `tokio::time::Instant::now()` を渡し、`next_send` と寿命の期限を `sleep_until` で待つ。
  - poller の待ち（`run_until_stopped`）も同じ時計にする。今は `poller_stop.rs:76` の `started = Utc::now()` と `:157-162` の `sleep_until_next` が壁時計の `Utc::now()` で残りを計算しているので、`started = tokio::time::Instant::now()` と `tokio::time::sleep_until(started + effective)` に替える。
- テストは `tokio::time::pause()`・`advance()` で、登録簿・送信タスク・poller の待ちを同じ時計で進める（E21・E22・E24・E26・E29）。
- 記録の時刻は壁時計のまま変えない。状態の `read_at`、出来事の時刻、`TaktDashServiceImpl` の `clock`（`grpc/mod.rs:137,186-219`、`DateTime<Utc>`）、poller の `read_cycle_once_at(now: DateTime<Utc>)` は、画面に出す時刻と保存する時刻のためのもので、待ちには使わない。

### D18. 内容の部品は画面の型を受ける

- `ProjectsContent` と `ActivityContent` の `state` を、proto の `DashboardState` から画面の型（`restore-state.ts` の `DashboardState`）に変える。`GoalsContent` と同じ形。`LiveProjects`・`LiveActivity` は Context の値をそのまま渡す。
- proto の状態を持つ呼び出し元は、境界で `dashboardStateFromProto` を通す。`app/projects/page.tsx`・`app/activity/page.tsx` の `state` prop（テストの入口）は page の中で変換するので、page を描くテスト（`design.test.ts:311,522,555,631,677`、`preview-truncation.test.ts:130`、`projects-issue78.test.ts`、`pages.test.ts:294`）は変えない。
- **確かめた**：捨てる worktree で型を変えて `tsc -p tsconfig.test.json --noEmit` を流した。落ちたのは `activity-content.tsx:227`（`serverNames` の鍵が `ServerId` の印付きになり、`event.serverId` の文字列で引けない。鍵を文字列にして直す）と、内容の部品を直接描くテスト 5 か所（`navigation.test.ts:150`、`activity-content.test.ts:30,60`、`issue-315-activity-days.test.ts:99`、`issue-315-wording.test.ts:590`）。`issue-317-a11y.test.ts:49,52` は型のゆるい補助で描くので型では落ちないが、同じく変換を通す。
- 変換か props の変更かは「変換を境界で 1 回」に決めた。props を `servers` などに分ける案は、`ProjectsContent` が状態のほぼ全部を使うので分ける意味が無い。

## 数値の置き場所

| 数値 | 正本 | ほかに出る場所 | 一致の確かめ方 |
| --- | --- | --- | --- |
| 選択肢 1000・2000・5000・10000 | `proto/taktdash.proto` の `RefreshRate` | `frontend/web/src/proto/taktdash.ts`（生成）、backend の prost 生成物（ビルド時） | `make proto-check`（生成物の差分）。backend は生成物そのものを使う |
| 既定の選択（1 秒） | `frontend/web/src/state/refresh-rate.ts` の `DEFAULT_REFRESH_RATE` | なし（名前で参照） | `test/state/refresh-rate.test.ts` |
| 選択肢の文言（`1秒` など） | `refreshRateLabel(ms)` が `ms / 1000` から作る | なし | 同 |
| 受ける値（0 と 4 つ） | `RefreshRate` | `refresh.rs` の `parse_refresh_rate`（生成 enum の `try_from`） | `refresh_demand_test.rs` |
| `minReadIntervalMs` の範囲 1000〜10000 | `refresh.rs` の `MIN_REFRESH_MS = RefreshRate::OneSecond as u32`、`MAX_REFRESH_MS = RefreshRate::TenSeconds as u32` | `config.rs` の検証はこの定数を使う | `config_test.rs` |
| `minReadIntervalMs` の既定 1000 | `config.rs` の `DEFAULT_MIN_READ_INTERVAL_MS = MIN_REFRESH_MS` | `taktdash.config.example.json`（例） | `config_test.rs`（例の設定を読む既存の試験に足す） |
| 寿命の倍率 3 | `refresh.rs` の `TTL_FACTOR` | Quint の `TTL_FACTOR` | `refresh.rs` の `const` assert。Quint とは README の表で対応させる（機械的にはつながらない） |
| 寿命の下限 15 秒 | `refresh.rs` の `TTL_MIN = WATCH_RESEND_INTERVAL`（`grpc/mod.rs:80` の定数を参照し、数値を書き写さない） | Quint の `TTL_MIN` | `refresh_demand_test.rs`（1 秒の要求の寿命が 15 秒）、Quint の `ttlStaysUnderWatchdogTest` |
| 寿命の上限 30 秒 < 見張り 40 秒 | `refresh.rs` の `const _: () = assert!(max(TTL_FACTOR * MAX_REFRESH_MS, TTL_MIN_MS) < 40_000)` | frontend の `STATE_STREAM_STALE_TIMEOUT_MS = 40_000`（`state-stream.ts:52`） | frontend の `test/state/refresh-rate.test.ts` が `STATE_STREAM_STALE_TIMEOUT_MS > Math.max(3 × max(RefreshRate), 15_000)` を確かめる（3 と 15,000 は frontend のテストに書く。backend の定数は TS から読めないため、両側で同じ式を 1 本ずつ持つ） |
| 要求なしの再送 15 秒 | `grpc/mod.rs` の `WATCH_RESEND_INTERVAL`（変えない） | Quint の watchdog の `RESEND_INTERVAL = 3`（5 秒×3） | 既存のまま |
| 要求ありの送信の列 1 件 | `grpc/mod.rs` の `WATCH_DEMAND_CHANNEL_CAPACITY` | なし | `watch_state_test.rs` |
| 失敗の待ちの上限 30 秒 | `polling.ts` が `RECONNECT_MAX_DELAY_MS` を import | `state-stream.ts` | `polling.test.ts` |
| `localStorage` のキー | `refresh-rate.ts` の `REFRESH_RATE_STORAGE_KEY` | e2e の spec（文字列） | e2e が再読み込み後の復元を確かめる |
| #130 の合格線（L1 の 1.5 秒・3 秒・300 本、L2 の 10%、L3 の 50%・10%、L4 の 1.5 倍。L5 は記録だけ） | この設計の「負荷の合格線」 | PR 1b の本文、#130 | 実測の記録（コードには置かない） |

## 変える場所（PR ごと）

### PR 1a：proto と型の追従（大きさ 2）

proto に欄を足し、型で落ちる所だけを直す。backend は新しい欄を読まず、どの接続も要求なしで今と同じに動く。`applied` はどこでも 0。

- `proto/taktdash.proto`：`RefreshRate`（D5）、`WatchStateRequest { RefreshRate refresh_rate = 1; string screen = 2; uint64 attempt = 3; }`（今は `:580` の空の message）、`DashboardState.applied_refresh_interval_ms = 9`（uint32、今は `:279-288`）。
- `make proto-gen` の生成物 `frontend/web/src/proto/taktdash.ts` を同じ PR でコミットする。
- **型で落ちる所（捨てる worktree で、proto だけを変えて確かめた全部）**
  - `backend/src/grpc/assembly.rs:229`：`DashboardState` の構造体 literal に `applied_refresh_interval_ms: 0`。
  - `backend/tests/watch_state_test.rs`（58・99・130・163・217・260・311・347・376・443・503 行）、`backend/tests/build_info_test.rs:119`、`backend/tests/write_grpc_test.rs:792`：`WatchStateRequest {}` を `WatchStateRequest::default()` に。
  - `frontend/cli/src/tests/fixtures.rs:32`（`sample_overview`）と `frontend/cli/src/write_command_tests.rs:755`（`pending_state`）：`DashboardState` の構造体 literal に `applied_refresh_interval_ms: 0`。`frontend/cli` も `build.rs:2` で同じ proto をビルドする workspace の member なので、ここが落ちる（E0063。3 回目の読みが `cargo check --workspace --tests --keep-going` で確かめた）。CLI の本体は `WatchState` を引数なしで呼ぶので変わらない。
  - `frontend/web/src/grpc/client.ts:357`：`client.watchState({} satisfies WatchStateRequest)` を `watchState(request: Partial<WatchStateRequest> = {})` と `client.watchState(WatchStateRequest.fromPartial(request))` に（この PR では呼び出し元は引数なし）。`fromPartial` は値なので、`client.ts:26` の `type WatchStateRequest`（`client.ts:3-27` の `import { TaktDashServiceClient, type … } from "../proto/taktdash"` の中で型だけとして読んでいる名前）から `type` を外し、値として import する（型だけのままでは TS1361 になる）。
  - `frontend/web/src/state/restore-state.ts:335-360`：`restoreDashboardState` は `appliedRefreshIntervalMs: asNumber(raw.appliedRefreshIntervalMs)`（無ければ 0）、`dashboardStateFromProto` は `state.appliedRefreshIntervalMs` を返す。
  - `backend/tests/proto_contract.rs:127,157` は `..Default::default()` を使うので落ちない。frontend のテストは `DashboardState.create` で作るので落ちない（`tsc -p tsconfig.test.json` で確かめた）。
  - 一覧が全部であることの確かめ（3 回目の読みが捨てる作業ツリーで流した）：proto と上の直しで `cargo check --workspace --tests` はエラー 0、`tsc`（本体・テスト）もエラー 0、`npm test` は 1061/1061。`make done` の clippy・test は `frontend/cli` も見るので、漏れがあれば PR 1a で落ちる。
- `test/state/restore-state.test.ts`：JSON と proto のどちらの経路でも `appliedRefreshIntervalMs` が読め、無ければ 0（E30）。`:132` の 2 経路の `deepEqual` は両方に欄が増えるので緑のまま。

### PR 1b：backend の要求と BFF の転送（大きさ 5）

backend

- 新規 `backend/src/refresh.rs`
  - `RefreshDemand`（`Arc<Mutex<Inner>>` と `tokio::sync::watch::Sender<()>`）。`Inner` は `entries: BTreeMap<ScreenId, Entry>`、`min_read: Duration`、`next_id: u64`。`Entry { id: DemandId, attempt: u64, rate: Duration, deadline: Instant, superseded: watch::Sender<bool> }`。時刻は `tokio::time::Instant`（D17）。
  - `ScreenId` は 32 文字の 16 進を検証した newtype。`Attempt` は 1 以上。
  - `acquire(screen, attempt, rate, now) -> Result<DemandGuard, Stale>`：同じ画面にもっと大きい試行があれば `Stale`。それ以外は登録を置き換え、古い登録の `superseded` に通知する。
  - `touch(&guard, applied, now) -> Result<(), Expired>`：自分が持ち主で期限の前なら `deadline = now + ttl(applied)`。期限を過ぎていれば延ばさずに `Err(Expired)`（D7）。
  - `ttl(applied) = max(TTL_FACTOR × applied, TTL_MIN)`。
  - `applied_for(&guard) -> Duration`：`max(rate, min_read)`（D6）。
  - `set_min_read(Duration)`：poller から。
  - `effective(config: Duration, now) -> Duration`：D16。期限が `now` 以前の登録は数えない。
  - `subscribe() -> watch::Receiver<()>`：登録・解放・下限の変更で通知する。
  - `DemandGuard`：`Drop` で、登録がまだ自分の `DemandId` を指すときだけ外し、通知する。`deadline()`・`is_superseded()`・`superseded()`（待てる future）を持つ。
  - `TTL_FACTOR = 3`、`TTL_MIN`、`MIN_REFRESH_MS`、`MAX_REFRESH_MS`、`const` assert（数値の置き場所）。
- `backend/src/lib.rs`：`pub mod refresh;`（`lib.rs:11-25` のほかのモジュールと同じく `pub`。`backend/tests` と `main.rs` は別の crate なので、`pub` でないと `RefreshDemand` が見えない）。
- `backend/src/grpc/mod.rs`
  - `WATCH_RESEND_INTERVAL`（`:80`、今は private）を `pub(crate) const` にする。`refresh.rs` の `TTL_MIN = crate::grpc::WATCH_RESEND_INTERVAL` が数値を書き写さずに参照するため。値は変えない。
  - `TaktDashServiceImpl` と `ServiceDeps`（`:156-164`）に `refresh_demand: RefreshDemand`。
  - **組み立てを差し替える口**（E22 の (2)・E26 のため）：今の `watch_state` は固定の関数 `assemble_runs`（`:233`）を `assemble_state_for` に渡す（`:609`・`:646`。unary の `:323`・`:351` も同じ）。注入の口は `with_clock`・`with_run_detail_budget`（`:186`・`:204`）だけで、試験から組み立てを止められない。そこで `TaktDashServiceImpl` に `runs_assembler: RunsAssembler`（`type RunsAssembler = Arc<dyn Fn(&[model::ProjectView], &StateStore, DateTime<Utc>) -> Vec<Run> + Send + Sync>`、既定は `Arc::new(assemble_runs)`）と `pub fn with_state_assembler(mut self, assembler: RunsAssembler) -> Self` を足し、4 か所の呼び出しはこの欄を使う。`assemble_state_for`（`assembly.rs:220-225`）は `impl Fn` を受けるので変えない。試験は、`std::sync::Barrier` などで止められる関数を渡して、`blocking(...)` の中で組み立てを止める。本番の振る舞いは変わらない。
  - `watch_state`（`:598-665`）：`refresh_rate` を検証する（未知の値は `INVALID_ARGUMENT`）。`refresh_rate` が 0 なら今の処理のまま（D4）。0 でなければ `screen` は 32 文字の 16 進、`attempt` は 1 以上でなければ `INVALID_ARGUMENT`。
  - 要求のある接続：購読 → 初期の組み立て → `applied` を入れて送信 → `acquire` → 送信タスクへ guard を移す。`acquire` が `Stale` なら、**handler から `Err(Status::aborted(…))` を返す**（`rx` を返さずに捨てる）。初期状態はすでに列（1 件）に入っていて誰も読まないので、そこへ `Status::aborted` を `tx.send` すると完了せず handler が止まる（今の初期送信は `:606-620` のとおり handler の中で `rx` を返す前に送る）。`Err` を返せば、列の中身は `rx` と一緒に捨てられ、Next には呼び出しの失敗（`ABORTED`）として届く。送信タスクの `select!` は `sender.closed()`・停止・購読の終端・`guard.superseded()`・`sleep_until(guard.deadline())`（寿命切れ）・`sleep_until(next_send)`・変化の受信（dirty にするだけ）。`next_send` の分岐で組み立て、**組み立ての後に寿命と置き換えを確かめ**（D7）、送信は `sender.send` を寿命の期限・置き換え・切断・停止と `select!` し、完了で `touch`（`Err(Expired)` なら `return`）。
  - 列の大きさは要求ありで 1（D7）、要求なしで今の 16。
- `backend/src/poller.rs`：`Poller` に `refresh_demand`。`with_refresh_demand` で共有する（テストで指定しなければ要求なしの `RefreshDemand`）。`read_cycle_once_at` で `refresh_demand.set_min_read(config.min_read_interval)` を呼び、`CycleReport.interval = refresh_demand.effective(Duration::from_secs(config.interval_seconds), Instant::now())`。
- `backend/src/poller_stop.rs`：`run_until_stopped`（`:74-105`）の待ちを、`sleep_until(started + effective)` と `refresh_demand.subscribe().changed()` の `select!` にする。`started` は `tokio::time::Instant`（D17。`:76` と `:157-162` の `Utc::now()` をやめる）。通知を受けたら今の `effective` で期限を計算し直す（短くなれば切り上げ、長くなれば待ち直す）。設定の失敗の周期は D6。停止と `CYCLE_GRACE` は変えない。
- `backend/src/main.rs:82`：`RefreshDemand::new()` を 1 つ作り、`ServiceDeps` と `Poller` へ同じものを渡す。
- `ServiceDeps` を作るほかの 2 か所（捨てる worktree の `cargo check --tests` で確かめた全部）：`backend/tests/grpc_harness/mod.rs:456`、`backend/tests/watch_state_test.rs:301`。どちらも `refresh_demand: RefreshDemand::new()`（要求なしの登録簿。振る舞いは今と同じ）。
- `backend/src/config.rs`：`minReadIntervalMs`（既定 `DEFAULT_MIN_READ_INTERVAL_MS`、範囲は `MIN_REFRESH_MS..=MAX_REFRESH_MS`、外れは `ConfigError::Invalid`）。`DEFAULT_INTERVAL_SECONDS = 30` は変えない。`taktdash.config.example.json` に `"minReadIntervalMs": 1000`。

BFF

- `frontend/web/src/grpc/client.ts`：`watchState({ refreshRate, screen, attempt })` を呼び出し元から渡す。
- `frontend/web/app/api/state/route.ts`：`refresh_ms` を `parseRefreshRateParam`（`src/state/refresh-rate.ts`）で読む。`RefreshRate` の 4 つの値のどれかならその値。それ以外（無い・空・`999`・`1e3`・負・壊れた値・繰り返し）はすべて `REFRESH_RATE_UNSPECIFIED`（要求なし）にし、ストリームを止めない。要求あり（0 でない）で `parseStreamTicket` が無いときも要求なしにする（backend の `INVALID_ARGUMENT` を作らない）。`screen`・`attempt` は ticket から渡す。`screenStreams` の扱いは変えない。
  - 不正な値を既定の 1 秒にしない理由：壊れた URL や古い画面が、気づかれないまま poller を 1 秒にしてしまうため。要求の無い接続は今と同じに動くので、画面は壊れない。
- `frontend/web/src/state/refresh-rate.ts`（新規、この PR では BFF の解析と選択肢だけ）：`REFRESH_RATE_OPTIONS`（生成 enum から）、`DEFAULT_REFRESH_RATE`、`parseRefreshRateParam`。

この PR の後も画面は `refresh_ms` を付けないので、どの接続も要求なしで今と同じに動く。

**受け入れ（#130 の実測）**：この PR をマージして本番へ展開した後に、「負荷の合格線」の手順で測り、結果を #130 と #40 に書く。要求の無い接続は変わらないので、測る前に展開してよい。合格線を外れても 1b は戻さない（画面はまだ要求を出さない）。外れたら PR 3 の前に読みを減らす PR を入れる。

### PR 2a：アクティビティと run 詳細を要素単位にする（大きさ 5）

`router.refresh()` はまだ残す。Live の部品は初期値しか props から読まないので、再取得されても表示は二重にならない。ただしこれは表示の話で、読みは重なる：2a の間は SSE の受信ごとの `router.refresh()` が RSC の `ActivityLoader`（`GetActivity`）と `RunDetailLoader`（`GetRunDetail`）を読み直し、そこに 1 秒のポーリングの `/api/activity`・`/api/runs/[slug]` が加わる。2b でページの再取得をやめるまでの一時的な増え方で、2a の負荷の測りに入れる（影響の「負荷」）。

- 新規 `app/api/activity/route.ts`：`export const dynamic = "force-dynamic"`。`getBackendClient().getActivity()` を `GetActivityResponse.toJSON` で返す。成功も失敗も `Cache-Control: no-store`（`app/api/runs/[slug]/updates/route.ts:8,14` と同じ形）。失敗は既存の `toBackendUnavailableResponse`。成功を `lastActivity` に覚える。
- 新規 `app/api/runs/[slug]/route.ts`：同じく `dynamic` と `no-store`。`getRunDetail(slug)` を JSON で返す。`RunNotFoundError` は 404、`BackendUnavailableError` は 503。成功を `lastRunDetails` に覚える。
- `src/state/last-loaded.ts`（既存）：`lastActivity` と `lastRunDetails` を、すでにある `lastGoalDetails`・`lastTaskDetails`（`:43-44`。Route Handler とローダーが共有する入れ物。`app/api/tasks/[project]/route.ts:4`、`task-detail-loader.tsx:10`）の隣に並べる。今は `activity-loader.tsx:11` と `run-detail-loader.tsx:27` の module 変数なので、そこから移して Route Handler とローダーが同じものを使う。作り方は同じ `createLastLoaded`。新しいファイルは作らない。
- `activity-content.tsx`：`state` を画面の型に（D18）。`:227` の鍵を文字列に。`app/activity/page.tsx` は `dashboardStateFromProto` で変換する。
- 新規 `live-activity.tsx`：初期値（D13）と、`GetActivity` の初期の失敗を props で受け、`useLiveState()` の `state`（サーバー名の解決）と `disconnected` と合わせて描く。`/api/activity` を 1 秒で読む（この PR ではタスク詳細などと同じ固定 1 秒。PR 3 で選んだレートにする）。
- 新規 `live-run-detail.tsx`：初期値（D13）と `GetRunDetail` の初期の失敗を受け、`/api/runs/${slug}` を 1 秒で読む。`serverName` は `useLiveState()` の `state.servers` から引く（**prop では受けない**）。`LiveRunLog` は今と同じ `key={detail.runSlug}`。
- `activity-loader.tsx`：`GetActivity` だけを読み、`<LiveActivity initial=… initialFailure=… />` を返す。`loadServerState()` は呼ばない。
- `run-detail-loader.tsx`：`GetRunDetail` を読み、`<LiveRunDetail initial=… initialFailure=… />` を返す。サーバー名のための `loadServerState()`（`:53-59`）は消す（サーバー名は Context から。`serverName` を決める場所を `LiveRunDetail` の 1 つにする）。404 の `notFound()` は残す。
- `src/state/restore-detail.ts`：`restoreActivityResponse`、`restoreRunDetail` を足す（既存の `restoreGoalDetail` と同じ作り。ブラウザで `@grpc/grpc-js` を読み込まないよう生成コードの `fromJSON` は使わない）。
- 新規 `test/support` の描画の関数（D14）：layout と同じく `loadServerState()` の結果で `StateStreamProvider` を包んで描く。
- 既存テストの直し（「既存テストで変わるもの」の 2a の行）。e2e の `flow-9-run-detail-live-log.spec.ts`。

### PR 2b：ページ単位の再取得をやめる（大きさ 3）

- `state-stream.ts`：`createStateHandlers` から `revalidate` を消す。
- `state-provider.tsx`：`revalidate` prop と `useRouter`、`StateStreamProviderWithRefresh` を消す。`layout.tsx` は `StateStreamProvider` を直接使う。
- `projects-content.tsx`：`state` を画面の型に（D18）。`app/projects/page.tsx` は `dashboardStateFromProto` で変換する。
- 新規 `live-projects.tsx`：`useLiveState()` の `state`・`snapshotLoaded`・`disconnected`・`failure` から `ProjectsContent` と `BackendUnavailableOver` を描く（初期の失敗も Context から。D14）。時計（待ち時間の表示）は `state.readAt ?? new Date()` を起点に 1 秒で進める。取得はしない。
- `projects-loader.tsx`：`measurePage("/projects", async () => <LiveProjects />)`。`loadServerState()` は呼ばない（Provider が layout の結果を持つ）。RPC は出さないので `rpcs=` のまま。
- ローダーを本物の `RootLayout` の中で描く試験を 1 本足す（D14）。
- 既存テストの直し（「既存テストで変わるもの」の 2b の行）。

### 読みを減らす PR（大きさ 5。入れる条件を満たした）

この節の行番号は `73fabae`（`main`）で確かめた。設計は takt-dash中将の決め 1 の中身（2 段の読み・`takt_get_goal` の差分読み・1 プロジェクトの中を並べる）を、実装に入れる細部まで書いたもの。Quint は `specs/quint/poller-tiers/`（新規。下の「Quint」）。

**入れる条件**：満たした。PR 1b の後の本番の実測（2026-11-29、本番 `7532351` = `main` `5e068c7`）は総合で不合格だった（[#40 の記録](https://github.com/j5ik2o/takt-dash/issues/40#issuecomment-7249561447)、[#130 の記録](https://github.com/j5ik2o/takt-dash/issues/130#issuecomment-7249561247)）。L1 は区間 2 の周期 97 本・62 本、p50 5.4 秒・7.9 秒、p95 10.6 秒・20.5 秒。L2・L3・L4 も外れ、takt-mcp の CPU は 67%・53%。takt-mcp が 1 周期に最大 164 秒詰まる時間があり、要求の無い区間（回 2 の区間 1、64 秒）でも起きた。接続が終わった理由のログ（#483、[#484](https://github.com/j5ik2o/takt-dash/pull/484) のテストと `grpc/mod.rs:793-881` の本番）も入ったので、測り直しで閉じた理由が分かる。既定の 1 秒は変えない（受け入れ条件 1）。PR 3 の前に入れ、入れた後に L1〜L5 を測り直す。PR 1b は戻さない（決め 6）。

**先に見込み**（下の「測り直しと合格の見込み」で数を出した）：この PR だけでは **L1 と L3 は通らない見込みが高い**。速い段の 1 周期にも、いちばん重い `takt_list_tasks` が残る。1 回の最大の p50 は 1.6〜2.7 秒で、それだけで L1 の 1.5 秒を超える。周期は休まず回るので、1 周期の読みを減らした分は周期の数に置き換わり、takt-mcp の CPU は下がらない。通らなければ、決め 1 の「それでも 1.5 秒を切らないとき」（takt-mcp 側の変更を別の issue に）へ進む。この PR は、そのときも入れる価値がある：ゴールの一覧（1 周期 15 回）と `takt_get_goal`（21 回）の読みが 1 秒の要求のたびに走らなくなり、`gh` の確かめがゴールごとに間引かれ（1 の「`gh` の確かめを間引く」。鍵を使えず毎周期全部読みになるプロジェクトでも、時間で間引く）、takt-mcp が詰まったときに休まず叩き続けなくなる。

**見込みの後に足したもの**：元帥の許し（2026-11-29）を受けて、速い段の `takt_list_tasks` を `.takt/tasks.yaml` の鍵で省く読みを試作して測り、効いたので 10 として足した。試作の 1 回目（区間 240 秒、tasks.yaml が変わらず takt-mcp がすいていた最良の場合）は、区間 2 の周期の間隔の p50 が 1.00 秒（2 回）、takt-mcp の CPU が 22.6%・24.0% で、L1・L3 を満たした（回 4 は L2・L4 が外れた）。敵対的な読みの採否で中身の比べと goal.json の鍵を足した 2 回目（試しのプロジェクトで tasks.yaml が書かれ、ゴールのタスクが動く区間、混む時間帯）も、割り戻した L1（124・134 本、p50 1.00 秒、p95 2.82・2.77 秒）と L3（23.2%・23.9%）を満たしたが、余裕は小さく、L2・L4 は外れた。1〜4 だけの形（`fast`）は 2 回とも L1 を大きく外れた。

#### 1. 2 段の読み（全部読みと速い段）

**形**：2 本のループにはしない。1 周期の始めに、プロジェクトごとに読みの種類（`ReadScope::Full` か `ReadScope::Fast`）を決める。周期の待ち・重ならないこと（L2 の重なり 0）・停止の扱いは今の `run_until_stopped` のまま。

| 種類 | 呼ぶ道具 | 前回値を使うもの |
| --- | --- | --- |
| 全部読み（`Full`。今の読み方） | `takt_list_goals`、`takt_list_tasks`、`takt_list_standalone_inquiries`、ゴールごとの `takt_list_goal_questions`、ゴールごとの `takt_get_goal`（`path=notifications`。下の 2 の差分読み）、実行中の run の `takt_get_run`（保存場所で読めない run だけ）と `takt_get_workflow`（ステップの位置）、`takt_list_goal_registration_proposals` | なし（今と同じ） |
| 速い段（`Fast`） | `takt_list_tasks`（HTTP の読みで tasks.yaml の鍵が前回と同じなら省く。10）、`takt_list_standalone_inquiries`、ゴールごとの `takt_list_goal_questions`（前回のゴールの一覧の ID で）、run の読み、`takt_list_goal_registration_proposals` | ゴールの一覧（`GoalEntry` の `status`・`execution_status`・`objective`・`integration_branch`・`pull_request_number`・`pull_request_url`・`awaiting_merge_at`・`paused_reason`）、通知、`terminal_reads.notifications` と通知の件数の記録（2） |

**決め方**（純粋関数 `read_scope`。`backend/src/poller.rs` に置く）：次のどれかなら `Full`、どれでもなければ `Fast`。

1. 前回の snapshot が無い（初回、`reset_project_baseline` の後、接続先の作り直しの後）。
2. 全部読みの記録が無い（`full_reads` にそのプロジェクトが無い）。
3. 要求が無い：その周期の `report.interval`（`refresh_demand.effective(intervalSeconds, now)`）が `intervalSeconds` と等しい。要求が無いときは毎周期が全部読みで、**段は今と同じ**になる。`intervalSeconds` が下限より短い設定（D16）でも同じく全部読み。ただし、2 の差分読み・3 の並列・4 の時間切れの後の予算と待ちは、要求が無くても効く。周期の行にも欄が増える（下の「変える場所」）。
4. 期限：前の全部読みの開始（`tokio::time::Instant`）から `intervalSeconds` 以上たった。
5. 書き込み：前の全部読みの始めの書き込みの通し番号（`registry.write_sequence(write_server, project)`、`mcp/registry.rs:373`）と、今の周期の始めの番号が違う。画面からの判断待ちの回答・マージの承認・ゴール登録の承認の後は、次の周期で全部読む（承認したゴールが本番の 90 秒の間「マージ待ち」に残らない）。
6. 鍵を使えない：HTTP の読みでない（stdio）、またはローカルの写しの確かめ（10 の規則 2）が合っていない（ローカルに tasks.yaml が無い・最後に比べた写しが takt の答えと違った・`.takt/goals` はあるが読めない）。`.takt/goals` が無いときは「ゴールが 0 件」として扱い、読めないには入れない（takt の `GoalStore.list` も、ディレクトリが無ければ空を返す。本番の dist `infra/goals/store.js:136-139`）。速い段は goal.json の鍵でゴールの変化を拾う前提なので、鍵を使えないプロジェクトは毎周期全部読み（今の読み方）にする（CodeRabbit の指摘。そうしないと、タスクの変化を伴わないゴールの変化と新しいゴールの質問が次の全部読みまで出ず、受け入れ条件 2 の例外（`gh` の補正だけ）と不変条件 9 に反する）。本番の 5 プロジェクトは HTTP で、ローカルの写しが合う。

**同じ周期で全部読みに上げる**：速い段で読んだタスクのうち、**ゴールに属すタスク**（`goal_id` を持つ。仕上げのタスクを含む）が前回の snapshot から変わっていたら（増えた・消えた・状態が変わった）、その周期のうちに `takt_list_goals` と通知も読み、全部読みとして採用する（`full_reads` も更新する）。

- 理由：古いゴールと新しいタスクを混ぜて採用すると、嘘の判断待ちと出来事が出る。たとえば仕上げのタスクが終わった周期に、ゴールの状態が古い `awaiting_merge` のままだと、`is_human_merge_wait`（`store.rs:539-544`。仕上げのタスクを見る）が人のマージ待ちを作り、`detect_goals`（`events.rs:118-136`）が「人のマージ待ちになりました」を記録する。実際には、そのゴールは仕上げのタスクで完了へ移っているかもしれない。今の読み方でもゴールの一覧をタスクより先に読むので、同じ混ざり方は 1 周期の中の数秒だけ起きうる。2 段の読みのまま上げないと、それが次の全部読みまで（10 の規則 1 の「変化が見えるまで」）続く。
- 費用：タスクの状態は分の単位で変わるので、上げる周期はまれ。ただし、人のマージ待ちへの移り（`completeGoal`）と完了への移り（`checkGoalCompletion`）は goal.json だけを書き、タスクの変化を伴わない（本番の dist `infra/goals/integration.js:156-231`・`:296-337`。manager は最後のタスクが終わった後に別の一手として `takt_complete_goal` を呼ぶ）。だから、これらは下の「goal.json の鍵で上げる」で同じ周期に出す（敵対的な読みの重3）。
- 上げた周期は、読み直したゴールの一覧の ID で質問を読む（試作の `read_snapshot_scoped` も、上げたら一覧を読んでから質問を読む）。
- 上げた周期が時間切れで終わった、または読み中の書き込みで捨てたときは、変化はまだ採用されていないので、次の周期の速い段で同じ変化をまた見て上げる。
- Quint の `noMixedSnapshot`（変異 `noUpgrade` が違反する）。

**goal.json の鍵で全部読みに上げる**（敵対的な読みの重3・中5）：速い段の始めに、`.takt/goals/` の下のゴールの ID の集まりと、各 `goal.json` の stat の鍵（10 の tasks.yaml の鍵と同じ `(dev, ino, size, mtime_ns, ctime_ns)`）を取り、前にゴールを読んで採用したときの記録と比べる。違う・記録が無い・記録が落ち着いていない（記録を取った時刻が mtime・ctime から 2 秒未満）のどれかなら、その周期をはじめから全部読み（`takt_list_goals` と通知）にする。

- 理由：takt がゴールを変える道は、どれも `GoalStore`（本番の dist `infra/goals/store.js`。`.takt/goals/<id>/goal.json` を `writePrivateFile`（一時ファイル＋rename）で書き、`update` は中身が同じでも書く）を通り、tasks.yaml を変えない。人のマージ待ちと完了への移り、一時停止・再開・中断、通知の追記、ゴールの質問の追加と回答、新しいゴールがこれに当たる。新しいゴールはディレクトリが増えるので、前の全部読みの後にできたゴールの質問も、その周期で判断待ちに出る（中5）。
- takt-dash が使うゴールの欄（`parse_goal`、`mcp/tools/goal.rs:142-163`。状態・実行状態・目的・PR の番号と URL・統合ブランチ・一時停止の理由、通知の件数）は、どれも goal.json から来る。`takt_list_goals` が gh と git から足す PR の開閉の状態（`goalPullRequestState`、`operations.ts:72-76`）は takt-dash が読まない。だから鍵が同じ間、前回のゴールを使っても古い値は出ない。
- 記録は、全部読み（上げた周期を含む）の前と後で鍵が同じときだけ、採用した snapshot と一緒に持つ（`TerminalReads.goals_key`。10 の規則 6 と同じ置き場所）。速い段は前の記録を持ち越す。
- 中身は比べない（stat が変われば上げる）。ただし**落ち着き**（記録を取った時刻が mtime・ctime から 2 秒以上）は、粗い刻みのファイルシステムで同じ刻みの上書きを見落とさないための守りとして残す（takt は goal.json を一時ファイル＋rename で書くので、takt の書き込みは inode で必ず分かる。守るのはエディタなどの上書き）。落ち着く前に取った記録は、そのゴールの goal.json の中身も持ち、次の周期で stat が同じなら中身を比べ、同じなら上げ直さずに記録を今の鍵に替える（2 回目の敵対的な読みの軽3。f8b67b7〜410592b の版は、goal.json を書くたびに上げた周期の次の周期でもう一度上げた）。持つ中身は落ち着く前のゴールだけ（ふつうは書いたばかりの 1 つ）。その中身は読みの前に（fd を fstat して同じ fd から）取り、読みの後の stat の鍵と中身が前と同じときだけ記録する（読む間の上書きを古い答えに結びつけない。10 の規則 5 と同じ）。通知の読み（2）が道具エラー・時間切れで縮退した周期は、goal.json の鍵を記録しない（次の速い段でまた上げて読み直す。通知の件数の記録と同じく、読めたときだけ記録する）。goal.json は本番の 5 プロジェクトで 9〜46 個・合わせて 2〜4 MB あり、毎周期読むと重い。takt に goal.json を一定の間隔で書き直す道は無い（`setInterval` を使うのは UI と、tasks.yaml を読むだけの `goalAbortMonitor.ts`）ので、上げるのは出来事のときだけ。
- 費用：上げた周期は全部読みと同じ呼び出し（ゴールの一覧と通知）。期限の起点（`full_reads`）は、`takt_list_tasks` を読んだ全部読みのときだけ進める（10 の規則 1。上げた周期が tasks.yaml を省いたら進めない）。`gh` の確かめと自動終了は、上げた周期でも走る（実際に読んだ種類が `Full`）。ただし `gh` の確かめは下の「`gh` の確かめを間引く」で絞る。
- 対象は 10 の規則 2 と同じ（HTTP の読みで、ローカルの写しが合うプロジェクト）。鍵を使えないプロジェクト（stdio など）は、上の決め方の 6 で毎周期全部読みになるので、速い段は無い。
- Quint の `goalsFresh`（変異 `noGoalsKey` が違反する）。

- 記録 `full_reads: BTreeMap<String, FullRead { started: tokio::time::Instant, write_sequence: u64 }>` は、全部読みの結果を**採用したとき**（`record_success` まで進んだとき）だけ更新する。読みに失敗した全部読み、読み中の書き込みで捨てた全部読み（`read_result_is_stale`、`poller.rs:311-321`）は更新しないので、次の周期も全部読みになる。`reset_project_baseline`（`poller.rs:880`）でそのプロジェクトの記録を消す。
- 時刻は待ちと同じ `tokio::time::Instant`（D17）。周期の始めに 1 回だけ取り、全プロジェクトで同じ値を使う。試験のため、`read_cycle_once_at(now)`（`poller.rs:190`）の中身を `read_cycle_once_on(now: DateTime<Utc>, instant: tokio::time::Instant)`（`pub`）へ移し、`read_cycle_once_at` はそれを `tokio::time::Instant::now()` で呼ぶ。渡した `instant` は、段の決め方と `refresh_demand.effective`（今は `poller.rs:222-224` で `tokio::time::Instant::now()` を渡している）の両方に使う（1 周期に時計は 1 つ）。だから試験で `instant` を 15 秒より先へ進めると、1 秒の要求は寿命で切れたものとして数えられ、要求なしになる。要求を生かしたまま進める試験は、各周期の前に `demand.touch(&guard, 1 秒, instant)` を呼んで寿命を延ばす（E34）。
- 速い段では、ゴールが前回と同じなので、ゴールの出来事は出ない。タスク・判断待ち・run の出来事は今と同じく検出する（`detect_with_terminations`、`poller.rs:348-356`）。ゴールに属すタスクが変わった周期は上で全部読みに上げるので、速い段で採用する snapshot の中で変わるのは、ゴールに属さないタスク・判断待ち・run・登録案だけになる。ゴールの状態だけが変わる出来事（一時停止・マージ待ち・完了など、タスクの変化を伴わないもの）は、goal.json が変わるので、上の goal.json の鍵で上げた周期に出る。
- 組み立て（`assemble_goals`、`grpc/assembly.rs:82-113`）は、ゴールの一覧のゴールごとにタスクを数える。一覧に無いゴールの `goal_id` を持つタスクは、上の規則で同じ周期にゴールを読むので、速い段では採用されない。画面がそういうタスク（一覧に無いゴールを指すタスク）をどう描くかは確かめていない（今も 1 周期の中では起こりうる。E35 で、上げた周期の後に一覧とタスクがそろっていることを確かめる）。
- **`gh` の確かめと自動終了は全部読みだけ**：`refresh_pull_request_states`（`poller.rs:346`。人のマージ待ちのゴールごとに `gh` を 1 回呼ぶ）と、`auto_terminate_closed_goals`（`poller.rs:397`）の対象を、その周期に全部読みを採用したプロジェクトに限る。速い段ではゴールが変わらないので、確かめる意味が無く、1 秒の要求のたびに GitHub を読むことになる（今の `main` は、人のマージ待ちのゴールがあれば、1 秒の要求の間は周期ごとに `gh` を呼んでいる）。
- **`gh` の確かめを間引く**（2 回目の敵対的な読みの中2）：全部読みの周期でも、`gh` を呼ぶのは、ゴールごとに次のどれかのときだけにする。(1) 前回の snapshot でマージ待ちでなかった（新しくマージ待ちになった）、(2) そのゴールの goal.json の鍵が前回から変わった、(3) そのゴールの前の確かめから `intervalSeconds` 以上たった。ほかのゴールは前回の確かめの記録（`record_pull_request`）を使う。`Poller` は `(プロジェクト, ゴール)` ごとに、最後に `gh` で確かめた周期の開始時刻（`read_cycle_once_on` に渡した `instant`）を記録し、次の周期の `instant` との差で期限を判定する。こうすると、goal.json の鍵で上げた周期（通知の追記などで起きる）と、鍵を使えず毎周期全部読みになるプロジェクト（決め方の 6）でも、`gh` は 1 ゴール `intervalSeconds` に 1 回前後になる。`gh` の 1 回は手元で 0.45 秒前後（GitHub の読み。外れで 10 秒）。自動終了（`auto_terminate_closed_goals`）は確かめた記録だけを見るので変えない。自動終了の候補（中止済みで人のマージ待ち、manager が有効）のゴールは、間引きの周期でも、終了を依頼する直前に gh で確かめ直す（前の本番と同じ数、1回 10 秒で打ち切り）。試作（`1824af3`）は周期の行に `gh_probes` を出す。
- `last_read_at`（`store.rs:169` の `record_success`）は、速い段の採用でも進む。だから D6 の `readLag` の N と、応答なしの判定（連続の失敗の数と時間）は**速い段の周期**を表す。ゴールの一覧の新しさは N に入らない（下の 5 の「合わせるもの」）。

変える場所：

統合テストから使う口は次の形にする。表の `Instant` は `tokio::time::Instant`、`Duration` は `std::time::Duration`。

| 公開する型・関数・メソッド | 用途 |
| --- | --- |
| `poller::ReadScope::{Full, Fast}`、`poller::read_scope(has_snapshot: bool, last_full: Option<(Instant, u64)>, effective: Duration, config_interval: Duration, now: Instant, write_sequence: u64, usable_keys: bool) -> ReadScope` | `last_full` は採用済みの全部読みの開始時刻と、その開始時の書き込み番号。1 の決め方に従う。 |
| `poller::next_cycle_at(started: Instant, ended: Instant, effective: Duration, stalls: u32, config_interval: Duration) -> Instant` | 待ちの基数は 5 秒固定。E40 はこの関数を直接呼ぶ。周期を回す E41・E57 は下のメソッドで基数を差し替え、同じ式で待つ。 |
| `Poller::read_cycle_once_on(&mut self, now: DateTime<Utc>, instant: Instant)` | 1 周期を実行する非同期メソッド。戻り値は `read_cycle_once_at` と同じ。 |
| `with_read_timeout(Duration)`、`with_stall_backoff_base(Duration)`、`with_key_settle(Duration)`、`with_tasks_skip(bool)` | 順に、HTTP 読みの期限、詰まりの後の待ちの基数、鍵が落ち着くまでの時間、tasks.yaml による省略の有無を指定する。 |
| `with_read_permits(url: &str, permits: Arc<tokio::sync::Semaphore>)` | HTTP 接続先の URL の文字列を鍵にして、指定したセマフォをその接続先の読みで共有する。 |
| `with_file_key(fn(&std::fs::Metadata) -> (u64, u64, u64, i128, i128))` | 返す順は `dev, ino, size, mtime_ns, ctime_ns`。E55 はこの関数で stat の値を固定する。 |

`with_` で始まるメソッドは `Poller` の公開メソッドで、`self` を受け取って設定後の `Self` を返す。

- `backend/src/poller.rs`
  - `read_cycle_once_at`（`:190-420`）：周期の始めの `tokio::time::Instant` を取り、プロジェクトごとの読み（`:226-282`）の前に `read_scope` で種類を決め、`ReadTask::spawn` の中（`:254-260`・`:270-276`）の `read_snapshot` を `read_snapshot_scoped(prev, &run_logs, scope)` に替える。`read_snapshot_scoped` は `ScopedSnapshot { snapshot, read: ReadScope }`（実際に読んだ種類。速い段から上げた周期は `Full`）を返し、poller はこの後の判断に**始めに決めた種類ではなく実際に読んだ種類**を使う。採用の後（`:361-366`）で、実際の種類が `Full` なら `full_reads` を更新する。`refresh_pull_request_states`（`:346`）は実際の種類が `Full` のときだけ呼ぶ。`adopted_sequences`（`:366`）は実際に `Full` を採用したプロジェクトだけに入れる（自動終了の対象を限るため）。上げた周期は、仕上げのタスクの終わりでマージ待ちが初めて現れうる周期なので、`gh` の確かめと自動終了がその周期に走ることが要る（E43）。
  - 周期の行（`:404-415`）に `full_projects`・`fast_projects`・`upgraded_projects`・`tool_skipped`・`stall_wait_ms`（4）を足す。置き場所は `tool_timeouts` の後、`tools` の前。`tools/prod-check/prod_log.py:18-22` の正規表現が `cycle_ms` から `tool_timeouts` までの並びを前から読み、`tools/measure-refresh/refresh_judge.py:38` が `tools=` を行の末尾まで読むので、その間だけが空いている。
  - `Poller` に `full_reads`、`read_permits`（3）、`stall_count`（4）、試験の口 `with_read_timeout(Duration)`・`with_stall_backoff_base(Duration)`。
  - `CycleReport`（`:100-106`）に `tool_timeouts: usize`（4 の待ちに使う）。`CycleReport` の構造体の literal は `poller.rs` の 1 か所だけ。
- `backend/src/mcp/tools/mod.rs`：`read_snapshot`（`:157-185`）の隣に `read_snapshot_scoped(prev, runs, scope)` を足す。`Full` は今の並びに 2 の差分読みと 4 の予算を足したもの、`Fast` は `prev` のゴール・通知・`awaiting_merge_at` を使い、`list_goals`（`:201`）と `list_notifications`（`:169`）を呼ばない（上げる規則に当たれば、タスクの後に呼ぶ）。poller はこちらだけを呼ぶ。**今の `read_snapshot` は中身も変えずに残す**（直列・差分読みなし・予算なし）。`mcp_client_test.rs`・`http_read_test.rs`・`mcp_lanes_test.rs` が呼ぶ入口で、呼び出しの数と順に頼る期待（`http_read_test.rs:175-199` の「tools/call は 2 回だけ」、`:239-259` の「切れた呼び出しを 1 回だけ送り直す」、`mcp_client_test.rs:1796-1878` の時間切れの縮退）を持つため。
- `backend/src/mcp/tools/sets.rs:42-48`・`backend/src/mcp/http.rs:570-577`：`read_snapshot_scoped` を足す（`read_snapshot` は残す）。

#### 2. `takt_get_goal` の差分読み（通知の件数で）

**前提の直し**：決め 1 は「一覧の更新時刻が変わったゴールだけ」と書いたが、**`takt_list_goals` の応答に更新時刻は無い**。本番が読む takt（`~/local/takt-custom/dist/features/mcp/goalResponse.js:43-70` の `goalSummary`）が返すのは `id`・`status`・`executionStatus`・`branch`・`integrationBranch`・`pullRequest`・`completion`・`objective`・`questions`（未回答の先頭 3 件）・`pendingQuestionCount`・`questionCount`・`workLog`（最後の 3 件）・`workLogCount`・`notificationCount` などで、`updatedAt` は無い（`backend/src/mcp/tools/goal.rs:142-163` の `parse_goal` も読んでいない）。poller の `takt_get_goal` は通知（`path=notifications`、`notifications.rs:66`）を読むためだけに呼んでいるので、**鍵は一覧の `notificationCount`** にする。

- **通知は追記だけ**（確かめた）：takt の通知を書くのは `dist/infra/goals/notifications.js:5-13` の `appendGoalNotification`（同じ ID を拒み、配列の末尾に足すだけ）と、`dist/infra/daemon/persistedFiles.js:90`（同じく末尾に足す）の 2 か所だけで、消す・書き換える・切り詰める経路は無い。保存の schema（`dist/infra/goals/schema.js:173-175`）にも件数の上限は無い。だから件数が同じなら中身も同じ。takt がこの性質を変えたら、この差分読みは通知を取りこぼすので、前提として「影響」に書く。
- **規則**：全部読みで、ゴール g の通知を読むのは次のどれかのとき。
  1. 一覧の応答に `notificationCount` が無い（古い takt。今と同じく毎回読む）。
  2. 前回の snapshot に、g の通知を読めたときの件数の記録が無い（初回、前回の読みが失敗・縮退した）。
  3. 記録した件数と、今回の一覧の件数が違う。
- **記録は読めたときだけ**：`takt_get_goal` を最後のページまで読めたときだけ、そのときの一覧の件数を記録する。道具エラー・時間切れで前回値へ縮退したゴールは記録しない（次の全部読みで読み直す）。今の本番は毎周期 `takt_get_goal` が 3 回失敗している（区間 2 の p50 で `failures=3`）ので、その 3 つのゴールは毎回読み直す。
- 終端のゴールを省く今の規則（`is_unchanged_terminal_goal`、`notifications.rs:31`、`previous.rs`）は残す。
- 置き場所：件数の記録は `TerminalReads`（`model.rs:442-447`）に `notification_counts: BTreeMap<GoalId, u64>` として足す。`GoalEntry`・`ProjectSnapshot` に欄を足すと、構造体の literal（`ProjectSnapshot` は 50 か所を超え、`GoalEntry` は 17 か所前後。`backend/tests` が大半）が落ちるため。`TerminalReads` の literal は `mcp/tools/mod.rs:183` の 1 か所だけで、ほかは `TerminalReads::default()`。`poller_signature.rs:67` は `terminal_reads` を比べないので、記録が変わっても状態の変化の通知は出ない。一覧の件数は `list_goals` が `parse_goal` とは別に読み、`(Vec<GoalEntry>, BTreeMap<GoalId, u64>)` として `list_notifications`（`notifications.rs:22-52`）へ渡す。
- 効き：全部読みの `takt_get_goal` は、通知の増えたゴールと失敗したゴールだけになる（今の 21 回から、ふだんは 3 回前後）。1 で `takt_get_goal` は速い段から消えるので、**L1 にはほぼ効かない**。効くのは全部読みの周期の所要（区間 2 の p50 で `takt_get_goal` の合計 1.0〜1.4 秒）と、要求の無いときの今の周期（90 秒ごと）の読み。

#### 3. 1 プロジェクトの中の呼び出しを並べる（HTTP の読みだけ）

プロジェクトどうしは今も並べている（`poller.rs:254` の `ReadTask::spawn`。5 つとも同じ takt-mcp の HTTP サーバー 1 本を読む）。並べるのは 1 プロジェクトの中の道具の呼び出し。

- **対象は HTTP の読みだけ**：stdio の子プロセス（`McpClient`）は 1 本の標準入出力で要求と応答を順に交わす（`mcp/client.rs:369-411` の `exchange` と `exchange_until_reply`）ので並べられない。stdio のプロジェクトは今のまま直列。本番の 5 プロジェクトは HTTP。
- **形**：`HttpSession` は複製して共有できる（`mcp/http.rs:63-66`、`HttpReadHandle::with_session` は `:402-404`）。`HttpReadHandle` に `fork(&self) -> HttpReadHandle`（同じセッション・同じ期限・同じ再試行）を足し、`read_snapshot_scoped` の中で次の流れを `tokio::join!` で並べる。各流れは自分の `HttpReadHandle` の上に `ReadToolSet` を作る（`ToolSetCore` は `&mut dyn ToolCaller` を持つので、1 つの道具のまとまりの中は直列のまま）。
  1. 全部読みだけ：まず `takt_list_goals`（ゴールの ID が質問と通知に要るので、これだけは先）。
  2. 並べる流れ：(A) `takt_list_tasks` → run の読み（run は実行中のタスクから決まる）、(B) `takt_list_standalone_inquiries` → ゴールごとの `takt_list_goal_questions`、(C) `takt_list_goal_registration_proposals`、(D) 全部読みだけ：ゴールごとの通知（2 の差分読み）。
  3. どの流れも最後まで待ち、結果を合わせる。縮退（前回値）は今と同じ規則。全体の失敗にする誤りが複数あれば、今の直列の順（ゴール → タスク → 問い合わせ → 通知 → run → 登録案）で最初のものを返す（どの順で終わっても同じ誤りになる）。
  4. 道具ごとの集計（`ToolCallMetrics`）は流れごとに取り、合わせる。
- **上限**（takt-mcp を詰まらせない）：接続先（takt-mcp の HTTP サーバー）ごとに `tokio::sync::Semaphore` を 1 つ持ち、poller の道具の呼び出しは 1 回ごとに許可を 1 つ取る（`ToolCaller` を包む `PermitCaller`。`mcp/http.rs:678-690` の `impl ToolCaller for HttpReadHandle` の外側）。許可の数は**その接続先を HTTP で読むプロジェクトの数**（今の同時の呼び出しの最大。本番は 5）。L3（takt-mcp の CPU）と L4（画面の詳細の読み、1.96 倍で外れた）がすでに外れているので、poller が同時に投げる数は今より増やさない。並べた流れは、ほかのプロジェクトが読み終えて空いた許可を使う。だから接続先を 1 プロジェクトだけが読むとき（許可 1）は、そのプロジェクトの中は並ばない（同時の呼び出しは 1 のまま）。画面の読み（タスク詳細など）は別のセッションなので、この上限に入らない。許可は `sync_reads`（`poller.rs:830-862`）で、数が変わったときに作り直す。
- **効き**（控えめに見る）：周期の所要は、いちばん遅いプロジェクトの直列の道のりで決まる。速い段ではその大半が `takt_list_tasks` のページの連なりで、ページは前のページの `nextOffset` が要るので並べられない。並べて縮むのは、そのプロジェクトの `takt_list_tasks` 以外の呼び出し（区間 2 の p50 で、5 プロジェクト合わせて 1 周期 1.0 秒前後。1 プロジェクトでは 0.2〜0.5 秒の見込み）。takt-mcp は node の 1 本（`ps` で確かめた）で、`takt_list_tasks` はページごとに全タスクの状態を同期で読む（`dist/features/mcp/operations.js:152-158` の `listTaktTasks` が、ページごとに `TaskRunner.listTaskStateItems()` で全タスクを読んでから切り出す）ので、同時に投げても takt-mcp の中で順に処理される分は縮まない。

#### 4. takt-mcp が詰まったとき

**今**：HTTP の読みの期限は道具 1 回 15 秒（`poller.rs:38` の `READ_TIMEOUT_SECONDS`。60 秒の `LIST_READ_TIMEOUT`（`mcp/tools/mod.rs:60`）は stdio だけ）。15 秒は応答の頭（`mcp/http.rs:314`）と本文（`:332`）に別々に掛かり、接続の失敗は 1 回送り直し、ゴールとタスクの一覧は時間切れで 1 回読み直す（`mod.rs:201-206`・`:227-232`）。補助の読み（質問・通知・登録案・run）は 1 件ずつ 15 秒待って前回値へ縮退するので、直列のままだと詰まった 1 プロジェクトで分の単位になる。周期は全プロジェクトを待つので、164 秒の周期（`takt_list_tasks` が 4 回時間切れ、合計 89 秒）の間、ほかのプロジェクトも新しくならない。周期が終わると、1 秒の要求があれば休まず次の周期を始め、まだ詰まっている takt-mcp をまた叩く。**詰まりは要求の無い区間でも起きている**（回 2 の区間 1 に 64 秒の周期。5 プロジェクトとも時間切れ）ので、原因は poller だけではない。

**決め**：

1. **1 プロジェクトの読みの中の予算**：1 プロジェクトの読みで**補助の読み**（質問・通知・登録案・run の `takt_get_run`・`takt_get_workflow`）が 1 回時間切れになったら、その読みの残りの補助の読みは呼ばずに前回値にする（今の「時間切れは前回値へ縮退」と同じ結果を、1 件ずつ 15 秒待たずに出す）。並べた流れで共有する印（`Arc<AtomicBool>`）を、補助の読みの `call_json`（`mod.rs:187`）の前と、`PermitCaller` が許可を取った後・HTTP の要求を送る前の 2 か所で見る（許可を待つ間に別の流れが時間切れになることがあるため）。印が立っていれば送らずに省く。すでに送った読みは最後まで待ち、その結果を使う。ゴールとタスクの一覧（全体の失敗になる読み）は、印を立てず、**印を見もしない**（並べた流れの補助の読みが時間切れになっても、`takt_list_tasks` のページの続きは今のとおり読む）。読みが補助か一覧かは、`call_json` を呼ぶ側が渡す（`ReadKind::Core`・`ReadKind::Aux`）。予算は `read_snapshot_scoped` だけに入れ、今の `read_snapshot` には入れない。呼ばなかった読みは呼び出しではないので `tool_calls`・`tool_timeouts` に数えず、周期の行の新しい欄 `tool_skipped` に数える。10 の鍵で `takt_list_tasks` を省いた周期でも、扱いは同じにする：補助の読みが 1 回でも時間切れになったら、その周期のうちに `takt_list_tasks` を読み（省かない）、読めれば今と同じく縮退して採用し、読めなければ今と同じくプロジェクトの失敗にする（10 の規則 8。敵対的な読みの中8）。だから、省くかどうかで遅延中・応答なしの数え方は変わらない。
2. **詰まりの後の待ち**：時間切れのあった周期（`CycleReport.tool_timeouts > 0`）が n 回続いたら、次の周期は「前の周期の開始 + 実効間隔」と「前の周期の終わり + `stall_wait(n)`」の遅いほうまで待つ。**要求が無いとき**は、後者を「前の周期の開始 + `intervalSeconds`」で頭打ちにする（今の本番の `sleep_until(started + intervalSeconds)` より遅く始めない。所要が `intervalSeconds` より長い周期の後は、今と同じくすぐ始める。敵対的な読みの中4）。式は `next_cycle_at = max(started + effective, if 要求あり { ended + stall_wait(n) } else { min(ended + stall_wait(n), started + intervalSeconds) })`。`stall_wait(n) = min(intervalSeconds, STALL_BACKOFF_BASE × 2^(n−1))`、`STALL_BACKOFF_BASE = 5 秒`（本番の `intervalSeconds` 90 なら 5・10・20・40・80・90 秒）。`stall_wait_ms` は、時間切れがあった周期の行に、その周期の終了後に課す `stall_wait(n)` をミリ秒で記録する。要求が無ければ `started + intervalSeconds` までの残りが上限で、終了時に期限を過ぎていれば 0 とする。時間切れの無い周期で n を 0 に戻す。5 秒は今の速い周期の所要（p50 5.4 秒）とほぼ同じで、1 回きりの時間切れなら失うのは 1 周期分。純粋関数 `next_cycle_at(started, ended, effective, stalls, config_interval) -> Instant` を `poller_stop.rs` に置き、`run_until_stopped`（`poller_stop.rs:73-116`）の `sleep_until(started + effective)`（`:105`）をその値にする。
3. **要求の変化で縮めない**：要求の変化の通知（`:101-113` の `demand_changes.changed()`）で期限を計算し直すときも、2 の待ちは残す。詰まりの間は寿命切れや画面の開き直しで要求が変わりやすく、そのたびに待ちを捨てると詰まった takt-mcp をすぐまた読むため（Quint の変異 `wakeCutsBackoff`）。
4. 周期は今のとおり重ならない（L2 の重なり 0）。待ちの上限は、要求があるときは前の終わり + `intervalSeconds`、要求が無いときは今の本番と同じ前の開始 + `intervalSeconds`（2 の頭打ち）。f8b67b7 の版は要求が無いときも前の終わりから待ったので、本番の 11-28〜29 の周期の行 1,554 本に当てると 20 本が今より遅く始まり、遅れは最大 51 秒だった（敵対的な読みの中4）。Quint の `neverLaterThanToday`（変異 `noStartCap` と `uncappedBackoff` が違反する）。
5. 画面への見え方：周期が長くなると、`last_read_at` が進まないので、D6 の「読み取りに N 秒かかっています」が出る（PR 3）。要求の寿命は、takt-mcp の詰まりだけでは切れない（D7。組み立ては takt-mcp を呼ばない）。切れたら #483 の行の `reason` に出る。
6. 応答なしの判定（`connection_failure_count` 回の連続の失敗と `connection_delay_seconds` の両方）は、2 の待ちで失敗の回数が増えにくくなるので、応答なしに移るのが今より遅れうる。両方を満たす最初の失敗で移る規則は変えない。

#### 5. 3 回目の読みの I：ゴールを遅い段で読むことで嘘になるもの、モデルが本番を表さなくなるもの

| # | 嘘になるもの・本番を表さなくなるもの | 合わせ方 |
| --- | --- | --- |
| 1 | D6 の通知の 1 つ目「概要・判断待ち・プロジェクト・ゴール・アクティビティの内容はこの間隔で変わります」 | goal.json の鍵で上げる（1）ので、ゴールの一覧・プロジェクトの画面のゴールの行（`projects-content.tsx:18-27`）・概要のゴールの欄・判断待ちのマージ待ちは、この間隔で変わる。変わらないのは `gh` による人のマージ待ちの補正だけ。文を「概要・判断待ち・プロジェクト・ゴール・アクティビティの内容はこの間隔で変わります。マージ待ちの PR の状態の確かめは、これより長い間隔（backend の設定）で行います。」に替える（PR 3。D6 の文はこの PR を入れた時点で替える）。数（`intervalSeconds`）は画面に届いていない（proto に欄が無い）ので文に入れない |
| 2 | D6 の通知の 3 つ目「読み取りに N 秒かかっています」の N | N は `last_read_at`（速い段の採用でも進む）から出すので、速い段の周期を表す。`gh` の確かめの古さは N に入れない（全部読みの周期だけで、N の通知の文に「マージ待ちの PR の状態の確かめは別」と 1 の文を足す）。`readLag` の式は変えない |
| 3 | 判断待ちのマージ待ち（`store.rs:478-486`。`goal.status == AwaitingMerge` から作る）と、その起点 `awaiting_merge_at`（通知から作る） | ゴールの状態と通知は全部読みでしか変わらない。ゴールに属すタスクが変わった周期と、goal.json の鍵が変わった周期は全部読みに上げる（1）ので、マージ待ちへの移り（`completeGoal`）・完了への移り・マージ待ちからの戻りは、その周期で出る。画面からの承認の後も次の周期が全部読み（決め方の 5）。遅れが残るのは goal.json の外から来るもの：backend の `gh` の確かめ（`refresh_pull_request_states`）による人のマージ待ちの表示の補正と自動終了は、全部読みの周期（上げた周期を含む）だけで走る。質問の判断待ち（`takt_list_goal_questions`）・ゴールに属さない問い合わせ・登録案は速い段で変わる |
| 4 | 受け入れ条件 2「どのページでも表示中の情報が選んだレートで更新される」 | 中将の決め (a)（2026-11-29）：受け入れの対応表の例外として書き、画面には常には出さない。goal.json の鍵で上げるので、外れるのは goal.json の外から来るもの（3 の行の `gh` による補正と自動終了）だけになった。受け入れの対応表の 2 の行に「`gh` による人のマージ待ちの表示の補正と自動終了は、全部読みの周期（前の全部読みの開始から `intervalSeconds` 以上たって始まる周期、ゴールやゴールに属すタスクが変わった周期、画面からの書き込みの後）だけ。takt-mcp と GitHub の負荷のため（#130）」と書く |
| 5 | 受け入れ条件 4「1 秒で takt の変化がおおむね 1 秒で現れる」 | 対象はタスク・質問・問い合わせ・登録案・run と、goal.json で変わるゴールの状態・通知。外れるのは 4 と同じもの |
| 6 | 不変条件 6「poller は生きている要求の最小値で読む」と不変条件 9「1 秒の遅れの約束」 | 6 に「要求の最小値で読むのは速い段。ゴールの一覧と通知は、全部読み（期限・書き込みの後・goal.json やゴールに属すタスクの変化）で読む。時間切れの後は待つ」を、9 に「`gh` による人のマージ待ちの補正は含まない」を足す（この版で両方の文を直した） |
| 7 | D12 の requirements の 2.7 の文「その間隔で読む」 | 「画面が開いて更新間隔を求めている間は、タスク・判断待ち・run をその間隔（`minReadIntervalMs` 以上）で読み、ゴールの一覧はゴールが変わったときと `intervalSeconds` ごとに読む」に替えた（D12） |
| 8 | 影響の「負荷」の「全プロジェクトを 1 秒で読む」 | 速い段の道具だけを 1 秒で読む、に直した |
| 9 | E16（PR 3 の e2e：1 秒のとき SSE の画面の変更が 3 秒以内）と E18（PR 4：既定 30 秒で 3 秒以内） | 変化はタスクか質問で起こす（E16・E18 の行に書いた）。ゴールの状態の変化は goal.json の鍵で上げる周期に出るが、e2e の mock の takt-mcp はファイルを書かないので、鍵の道が通らない。PR 4 の実測で、ゴールの状態の変化を待つ spec は 30 秒の既定では待ち切れないので `fastPollIsolatedStack`（`intervalSeconds` 1）へ移す（PR 4 の判断の基準に足した） |
| 10 | Quint `refresh-demand` の `pollerRead`（1 本の読み、所要 0） | モデルは変えない。`pollerRead` は「周期の開始（速い段か全部読み）」に対応させ、段の選び方・詰まりの後の待ち・所要は新しい `poller-tiers` が受け持つと、(c)・(d) と README に書いた。`pollerNotLate` は、詰まりの後の待ちの間は本番を表さない（`poller-tiers` の `backoffRespected` と `neverLaterThanToday` が代わる） |
| 11 | 出来事（アクティビティ）のうちゴールの状態の変化と、古いゴールと新しいタスクの混ざり | タスクの変化を伴う変化と、goal.json を書く変化は、上げた周期で出る（Quint `goalsFresh`・`noMixedSnapshot`）。全部読みの間（今の要求なしの 90 秒）にマージ待ち → 完了と 2 つ進むと「人のマージ待ちになりました」が出ないことは、今の読み方でも起きる（goal.json を書くたびに上げるので、要求がある間はほぼ起きない） |

**決めたこと（中将の決め (a)、2026-11-29）**：遅れが残るもの（4 の行）は受け入れの対応表の例外として書き、画面には常には出さない。

**決めたこと（中将の決め、2026-11-29。敵対的な読みの中1 の残り）**：`gh` による人のマージ待ちの補正の遅れは、画面に出さない。今の本番も要求なしの周期（`intervalSeconds`）ごとにしか確かめないので、この PR で遅れは増えない。受け入れの対応表の例外（決め (a)）のまま。

#### 6. Quint

**決め**：新しい仕様 `specs/quint/poller-tiers/` にした（`pollerTiers.qnt`・`pollerTiers_test.qnt`・`README.md`・`mutants.sh`。`specs/quint/ci-specs.json` に 1 件足した。CI は `fixed` を 100 ステップ・10,000 サンプル）。`refresh-demand` に足さなかった理由：あちらは登録簿と送信と寿命の状態機械で、どの action も全部の var を代入する作り（14 の action・12 の var）なので、2 段の読みと所要と詰まりを入れると全部の action に手が入り、(a) の 110 回の matrix（約 1 時間半）を流し直すことになる。この PR が変えるのは poller の周期の選び方と待ちだけで、要求は「有る・無い」で足りる。`refresh-demand` のモデルは変えず、README と下の (c)・(d) で対応だけを直した。

**f8b67b7 の版からの作り直し**（敵対的な読みの中9）：前の版は、不変条件の 6 つのうち 5 つが式の形から必ず成り立った（`pollerChoosesFull` と `fullDue` が同じ式、`pollerStallWait` と `stallWait` が同じ式、上げれば必ず全部読み、など）。変異が違反を返しても、それは「定数を外すと式が変わる」ことしか示さなかった。作り直した版は、状態を takt の実の状態（world：tasks.yaml の中身と stat、goal.json の中身と stat、鍵に出ない外の欄、書き込みの効き目、通知の件数）、backend が見せている状態（view：採用した snapshot の各版）、判断に使う記録（keys：記録した鍵・期限の起点・書き込みの通し番号・詰まりの数）に分けた。10 の不変条件のうち 6 つ（`tasksFresh`・`goalsFresh`・`noMixedSnapshot`・`notificationsCurrent`・`outsideBounded`・`writeReflected`）は world と view を比べる（判断の式が使う keys とは別の変数）。2 つ（`backoffRespected`・`neverLaterThanToday`）は待ちの式と別に書いた時刻の境、2 つ（`goalsNotOverRead`・`tasksNotOverRead`）は負荷の性質で、判断と近い条件になる（2 回目の敵対的な読みの中3 を受けて、言い方を実際に比べているものに合わせた）。変異は 1 つの文字列の定数 `MUTANT` で選ぶ（前の版の 9 の真偽の定数は、16 の変異では読めなくなった）。

**410592b の版からの直し**（2 回目の敵対的な読みの中3）：`noMixedSnapshot` は「ゴールに属すタスクの変化を読んだ周期でゴールを読まない」を判断と同じ印（`seenTaskChange`）で見ていたので、式の形から必ず成り立った。world にゴールに属すタスクの版（`goalTaskVer`、`taskChange` で進む）を足し、view に「見せているタスクが含む版」（`shownGoalTaskVer`）と「見せているゴールを読んだ周期の始めの版」（`goalsBasisVer`）を足して、前者が後者より新しい snapshot を採用しない、という比べにした。判断は今のとおり記録の印（`taktTaskChanged`）を見るので、時間切れや書き込みで捨てた周期の後に印を戻すこと（1 の「上げた周期が時間切れで終わった…次の周期の速い段で同じ変化をまた見て上げる」。E58 の道）が、この不変条件の受け持ちになる。変異 `stallDropsTaskChange`（時間切れの周期の後に印を戻さない）は違反する。`staleDropsTaskChange`（書き込みで捨てた周期の後に戻さない）は、どの不変条件にも違反しない。捨てた周期は書き込みの後なので、次の周期は決め方の 5 で全部読み（ゴールを読む）になるから。だから捨てた周期の後に印を戻すのは、書き込みの規則が受け持つ二重の守り。

**確かめたこと（quint 0.32.0、2026-11-29）**：`quint typecheck` は 2 ファイルともエラーなし、`quint test` は 36 件すべて成功、`fixed` の `safety` は 100 ステップ・10,000 サンプル（`--seed=0x40`）と、seed を固定しない 50,000 サンプル × 2 回で反例なし（手元で約 13〜17 秒・15 秒。ほかの負荷のある機械）。`bash scripts/quint-check-specs.sh`（CI の `quint` ジョブと同じ）は、1 回目に poller-tiers の `quint run` の出力が途中で切れて（反例ではなく、統計の行が無い）失敗し、2 回目は全仕様で終了コード 0、同じ形の単体の実行 5 回もすべて成功した。

- (a) 不変条件が恒真でない：20 の変異に 10 の不変条件を 1 つずつ渡した（`mutants.sh --matrix`、200 回、100 ステップ・10,000 サンプル・seed 0x40）。違反した組は次の表と過不足なく一致し、表に無い違反は無かった（手元で約 43 分（ほかの負荷のある機械）、終了コード 0）。どの不変条件も少なくとも 1 つの変異で違反し、`staleDropsTaskChange` を除くどの変異もちょうど 1 つの不変条件に違反する。`staleDropsTaskChange` はどの不変条件にも違反しない（上の直しの理由。表の期待も「なし」）。原本の `safety` は違反なし。

  | 不変条件 | 違反を返す変異（壊したもの） |
  | --- | --- |
  | `tasksFresh`：採用したタスクは、周期の始めの tasks.yaml の中身と同じ | `noSettle`（落ち着く前の stat の鍵も信じる。粗い刻みで同じ stat のまま中身が変わる）、`recordAtEnd`（読みの前後を比べず、読みの後の鍵と中身を記録する） |
  | `goalsFresh`：採用したゴールは、周期の始めの goal.json の中身と同じ | `noGoalsKey`（goal.json の鍵で上げない。f8b67b7 の版の振る舞い）、`noGoalsSettle`（落ち着く前の記録でも stat だけを信じる。粗い刻みの同じ inode の上書きを見落とす） |
  | `noMixedSnapshot`：見せているタスクが含むゴールに属すタスクの変化は、見せているゴールを読んだ時より新しくない（world と view の版の比べ） | `noUpgrade`（上げない）、`stallDropsTaskChange`（時間切れの周期の後に印を戻さない） |
  | `notificationsCurrent`：ゴールを読んだ周期は、一覧の件数の通知を持つ | `statusSkip`（件数でなく「一度読めたか」で省く）、`recordOnFailure`（失敗でも件数を記録する） |
  | `outsideBounded`：鍵に出ない外の欄の変化から `intervalSeconds` 以上たってから、`takt_list_tasks` を読まない周期を始めない | `noSlowDeadline`（期限なし）、`skipInFull`（全部読みでも省く）、`upgradeResetsDeadline`（tasks を省いて上げた周期でも期限の起点を進める） |
  | `writeReflected`：画面からの書き込みの後に始めた周期は、その効き目を見せてから採用する | `noWriteForce`（書き込みの後も速い段） |
  | `backoffRespected`：時間切れの周期の後、`min(前の終わり + 3, 前の開始 + intervalSeconds)` より前に次の周期を始めない | `noBackoff`（今の `run_until_stopped`）、`wakeCutsBackoff`（要求の変化で待ちを捨てる） |
  | `neverLaterThanToday`：待ちの間の時刻は、前の開始 + 実効間隔・前の終わり（要求があって詰まった後は前の終わり + `intervalSeconds`）・要求が最後に変わった時刻のいちばん遅いものを越えない | `noStartCap`（要求なしでも前の終わりから待つ。f8b67b7 の版の式。中4）、`uncappedBackoff`（待ちに上限なし） |
  | `goalsNotOverRead`：要求がある間、理由（期限・書き込み・goal.json の変化・初回・鍵の記録が無い）の無いゴールの読みをしない（落ち着く前の記録でも、中身が同じなら上げ直さない） | `oneTier`（毎周期全部読む。今の読み方）、`goalsReupgrade`（落ち着く前の記録では必ず上げる。410592b の版の振る舞い。CodeRabbit の指摘） |
  | `tasksNotOverRead`：要求がある間、tasks.yaml の中身が見せているものと同じなら、速い段で `takt_list_tasks` を読まない | `noContentCompare`（stat だけの鍵。試作の 1 回目の形。重1 の空の claim のたびに読む） |

  36 件のテストのうち 19 件は、変異が違反に至る筋書き（`goalsReupgradeOverReadsTest`・`noGoalsSettleMissesSameGrainGoalWriteTest`・`noSettleMissesSameGrainRewriteTest`・`noGoalsKeyShowsStaleGoalsTest`・`upgradeResetsDeadlineHidesOutsideChangeTest`・`stallDropsTaskChangeMixesTheSnapshotTest` など）、1 件は変異 `staleDropsTaskChange` が書き込みの規則で守られる筋書き、16 件は案の筋書き（時間切れの周期の後もゴールに属すタスクの変化で上げる、落ち着く前の goal.json の記録は中身で比べて上げ直さない、同じ刻みの上書きでは上げる、要求の無い周期は全部読み、期限まで省いて期限で読む、空の claim を中身で省く、落ち着く前の鍵を信じない、読み中の書き込みは記録しない、goal.json の変化で上げる、外の欄は期限の全部読みで見せる、書き込みの後は全部読み、タスクの変化で上げる、通知は上げた周期に読み失敗は読み直す、詰まりの後は要求の変化でも待つ、要求なしの待ちは前の開始 + `intervalSeconds` で頭打ち）。
  - 恒真でないことの読み方：`tasksFresh`・`goalsFresh`・`outsideBounded`・`writeReflected` は world の版と view の版の比べで、判断は記録した鍵・期限の起点・書き込みの通し番号を見る。鍵と中身の関係（書き込みが stat を変えること、粗い刻みでは変えないことがあること）は world の遷移が持つので、判断が正しいことは式の形からは出ない。`backoffRespected`・`neverLaterThanToday` は待ちの式（指数の待ち・上限・頭打ち）と別の、弱い・強い境の式で書いた。`goalsNotOverRead`・`tasksNotOverRead` は負荷の性質で、判断と近い条件になる（とくに `tasksNotOverRead` は、記録した中身と見せているタスクが同じことに頼る）。
- (b) 各 action が少なくとも 1 回起きる：`--witnesses` で 31 の到達条件を数えた（100 ステップ・10,000 サンプル・seed 0x40、`noMixedSnapshot` と goal.json の落ち着きを直した後の版）。13 の遷移はどれも 77% 以上の跡で起き、意味のある到達（速い段 3 回以上 84.0%、stat で省く 98.4%、中身で省く 28.5%、同じ中身の書き直し 85.6%、同じ刻みの tasks.yaml の上書き 65.1%、同じ刻みの goal.json の上書き 85.7%、goal.json で上げる 62.8%、タスクの変化で上げる 3.6%、期限による全部読み 86.3%、書き込みによる全部読み 39.2%、書き込みで捨てる 49.6%、通知を省く 92.2%、通知の読みの失敗 76.3%、読み直し 35.1%、詰まりの後に待った 74.7%、待ちが上限で止まる 2.6%、読み中の変化で記録しない 37.1%、外の欄を見せる 100%）もすべて 1% を超えた。どの跡も 101 状態まで伸びた。world を変える遷移は、それぞれ 4 回までにした（上限が無いと手数を食い、待ちが上限に届く跡が薄くなる）。
- (c) 本番との対応：

  | Quint | 本番（予定） |
  | --- | --- |
  | `State.kind`（`Full`・`Fast`）、`begin` の `choosesFull` | `ReadScope`、`read_scope`（周期の始めにプロジェクトごと） |
  | `begin` の `upgradeGoals`・`goalsUpgrade`、`recGoals*` | goal.json の鍵で上げる（1）、`TerminalReads.goals_key`。**ずれ**：本番は速い段の始めに goal.json の鍵で上げ、タスクを読んだ後にゴールに属すタスクの変化でも上げる（1 周期の途中で決める）。モデルは前者を `begin`、後者を `finish` の `taskUpgrade` で決め、どちらも周期の始めの world を読んだものとして採用する（読みの途中の変化は次の周期） |
  | `begin` の `statSame`・`contentSame`・`skip`、`recTasks*` | 10 の規則 4 の手順、`TerminalReads.tasks_key`（stat の鍵・落ち着いたか・中身） |
  | `finish` の `tasksStable`・`recTasks*` の更新 | 10 の規則 5（前後の中身を比べ、後の stat と中身を記録する） |
  | `finish` の `taskUpgrade` | ゴールに属すタスクの変化で上げる（1） |
  | `lastFullStart`（`resetsDeadline`）・`fullWriteSeq` | `full_reads` の `FullRead { started, write_sequence }`（起点は `takt_list_tasks` を読んだ全部読みだけ進める） |
  | `writeSeq`・`startWriteSeq`、`finish` の `stale` | `registry.write_sequence`、読みの始めの `write_sequence_at_start`、`read_result_is_stale`（`poller.rs:311-321`） |
  | `demand`・`eff` | `refresh_demand.effective(intervalSeconds, now) < intervalSeconds`（要求あり） |
  | `finish(notifFails)` | 時間切れの無い周期の採用。`notifFails` は通知の読みの縮退 |
  | `finishStalled` | 一覧の読み（または 10 の規則 8 の読み直し）が時間切れになった周期（採用しない。プロジェクトの失敗）。本番では、時間切れのあった周期を採用することもある（補助の読みの縮退、規則 8 の読み直しの成功）。その周期も詰まりの数に入るが、モデルの `finish` は詰まりの数を 0 に戻す（下の (d)） |
  | （対応なし） | 時間切れでない失敗（輸送の失敗・解析の失敗でプロジェクトの読みが失敗する周期）。本番は採用せず、詰まりの数にも入れない。モデルの失敗は `finishStalled`（時間切れ）だけで、時間切れでない失敗の道は無い（その周期は `finish` の `stale` と同じく何も進めないが、書き込みが無いので次の周期を全部読みにしない。だから「失敗した周期の後に印を戻す」ことは、モデルでは `finishStalled` の分しか見ていない。**ずれ**） |
  | `stallCount`・`stallWait`・`pollerDue` | `Poller.stall_count`、`next_cycle_at`（4 の 2。要求なしは前の開始 + `intervalSeconds` で頭打ち） |
  | `demandChange`（`stallCount` を残す） | `demand_changes.changed()` で期限を計算し直す分岐 |
  | `tasksWrite(changes, sameGrain)`・`taskChange`・`goalTaskVer` | takt の `TaskStore.update`（空の claim は `changes = false`）。`sameGrain` は粗い刻みのファイルシステムの上書き。`goalTaskVer` はゴールに属すタスクの版（`shownGoalTaskVer`・`goalsBasisVer` と比べる） |
  | `goalWrite(sameGrain)`・`notify`、`recGoalsContent` | takt の `GoalStore.update`（`completeGoal`・`checkGoalCompletion` など）、`appendGoalNotification`（追記だけ）。`sameGrain` は粗い刻みの同じ inode への上書き（takt はしない）。`recGoalsContent` は落ち着く前の記録が持つ goal.json の中身（1 の「goal.json の鍵」） |
  | `outsideChange` | tasks.yaml の外の欄（`currentStep` など）の変化 |
  | `write`・`writeEffect` | 画面からの書き込み（判断待ちの回答・マージの承認など）と、その takt での効き目 |
  | `shown*`・`staleTasksAdopted` ほかの記録、`fired` | 対応なし（不変条件と witness のための記録） |

- (d) 範囲と見られないもの：1 プロジェクト（プロジェクトどうしは同じ規則を独立に満たす）、時刻 80 秒まで、world を変える遷移はそれぞれ 4 回まで、`intervalSeconds` 10・実効間隔 1・待ち 3/6/10・時間切れ 3・落ち着き 2・刻み 2（本番の数を縮めた。式は同じ）。読みは周期の始めの world を写す（本番はページごとに読むので、読みの途中の変化が答えに入りうる。その分は 10 の規則 5 の前後の比べが受け持ち、モデルは「前後で中身が違えば記録しない」だけを表す）。ゴールに属すタスクの変化は「有った・無かった」だけ。見られないもの：速い段の中身（どの道具を呼ぶか。E34）、並べた呼び出しの数と上限（E38）、4 の決め 1 の「1 プロジェクトの読みの中の予算」（E39）、10 の規則 8 の読み直しの中身（読み直しが成功した周期は `finish`、失敗した周期は `finishStalled` で表すだけ）、**時間切れのあった周期を採用する道**（本番は 4 の 2 で詰まりの数に入れて待つが、モデルは採用した周期の後は待たない。だから「採用したのに待つ」組み合わせの `backoffRespected`・`neverLaterThanToday` は見ていない。入れると 160 回の matrix を流し直すことになるので、E41 の試験が受け持つ）、`gh` の確かめを全部読みに限ること（E35）、上げた周期の中身と出来事の検出（E43）、ローカルの写しの確かめ（10 の規則 2。E49）、workflow の覚え（E56）、複数プロジェクトが 1 つの takt-mcp を取り合う所要、要求の登録簿（`refresh-demand`）。**仮定**：stat と中身を一度に読める（本番は fd を fstat してから同じ fd を読む。10 の規則 4。同じ inode への読む間の上書きは takt がしないので見ない）。時計は飛ばない（本番の落ち着きは壁の時計と mtime・ctime の差で決め、待ちと期限は `tokio::time::Instant`。壁の時計が戻ると、落ち着いたかの判断が遅れる向き（省く周期が減る）に外れ、進むと落ち着く前の鍵を落ち着いたと見なしうる。その分は全部読みで直る）。`gh` の確かめの間引き（1 の「`gh` の確かめを間引く」。E35 に足す）、時間切れでない失敗の道（(c) のずれ）も見ていない。「反例が見つからなかった」のは上の大きさでサンプルした跡の中だけ。
- `refresh-demand` の側：モデル・テスト・CI の設定は変えていない（`quint test` 21 件と `quint run` の結果は前と同じ。PR に記録した）。`mutants.sh` は流し直していない（モデルを変えていないため）。

#### 7. テストの観点（red を書く人向け）

置き場所は、純粋関数は `backend/src` の中の `#[cfg(test)]`（`poller_stop.rs` の `stop_deadline_tests` と同じ形）、poller を回すものは新しい `backend/tests/poller_tiers_test.rs`（`poller_test.rs` は 3,451 行あるので足さない）。mock の takt-mcp（`backend/tests/mock_mcp_server.mjs`・`mock_mcp_http_server.mjs`）は、状態に `"listNotificationCount": true` があるときだけ `takt_list_goals` の各ゴールに `notificationCount`（通知の数）を出す（既定では出さない。既存のテストが「通知の中身を書き換える」筋書きを持つため。下の「変わるもの」）。

| ID | 性質 | 確かめ方 | 置き場所 |
| --- | --- | --- | --- |
| E33 | `read_scope`：前回なし・全部読みの記録なし・要求なし（`effective == intervalSeconds`）・期限（開始から `intervalSeconds` 以上。ちょうども全部読み）・書き込みの通し番号の違い・鍵を使えない（stdio、ローカルの写しが合わない）、のどれかで `Full`、どれでもなければ `Fast` | 例＋PBT（任意の入力で、`Fast` なら 6 つとも偽） | `backend/src/poller.rs` の `#[cfg(test)]` |
| E34 | 段ごとの読みの回数と間隔：`intervalSeconds` 30 で 1 秒の要求を登録し、`read_cycle_once_on(now, base + k 秒)` を k = 0・1・2・…・29・30・31 で呼ぶ（各周期の前に `demand.touch(&guard, 1 秒, base + k 秒)` で寿命を延ばす。延ばさないと k = 15 で要求が切れて全部読みになる。その性質も 1 本で確かめる）。k = 0 と 30 だけ `takt_list_goals` を呼び、ほかの周期は呼ばない。`takt_list_tasks`・`takt_list_standalone_inquiries`・`takt_list_goal_registration_proposals` は毎周期 1 回（ページ 1 枚のとき）（プロジェクトには mock の状態と同じ写し（`(name, status)` の tasks.yaml と、ゴールと同じ ID の `.takt/goals/<id>/goal.json`）を置き、試験の口 `with_tasks_skip(false)` で tasks.yaml の省きだけを切る）、`takt_list_goal_questions` は前回のゴールの数だけ。`takt_get_goal` は速い段で 0 回。要求なしでは毎周期 `takt_list_goals` を呼ぶ（今と同じ） | 例（mock の呼び出しの記録） | `backend/tests/poller_tiers_test.rs` |
| E35 | 速い段は前回のゴール・通知・`awaiting_merge_at` を保ち、ゴールの出来事を出さない。ゴールに属さないタスクの出来事は出す。`gh`（偽の `gh`、`with_gh_program`）は全部読みの周期だけ呼ぶ。全部読みの周期でも、新しくマージ待ちになったゴール・goal.json が変わったゴール・前の確かめから `intervalSeconds` 以上たったゴールだけ呼ぶ（鍵を使えず毎周期全部読みになるプロジェクトでも、1 ゴール `intervalSeconds` に 1 回。偽の `gh` の呼び出しの記録で数える）。自動終了の依頼も全部読みの周期だけ | 例 | 同 |
| E43 | 全部読みに上げる：速い段の周期で、ゴールに属すタスク（仕上げのタスクを含む）が増える・消える・状態が変わると、同じ周期で `takt_list_goals` と通知を読み、採用した snapshot のゴールは新しい（`full_reads` も更新し、`read_snapshot_scoped` は実際に読んだ種類として `Full` を返す）。上げた周期でも偽の `gh` が呼ばれ、自動終了の依頼も走る。筋書き：ゴール g が `awaiting_merge`、仕上げのタスクが `running` の状態で前回を作り、mock を「仕上げのタスクが `completed`、g が `completed`」に書き換えて速い段を回すと、人のマージ待ちの判断待ちも「人のマージ待ちになりました」の出来事も出ない（上げない版では出る）。一覧に無いゴールを指すタスクが現れた周期も上げ、採用の後はゴールの一覧とタスクがそろう。ゴールに属さないタスクだけが変わった周期は上げない | 例 | 同 |
| E36 | 書き込みの後：`record_write` の後の最初の周期は、期限の前でも全部読み。全部読みの途中で書き込みがあれば、その結果を捨て（`full_reads` を更新しない）、次の周期も全部読み | 例（`poller_write_gate_tests.rs` の止め方を使う） | `backend/src/poller_write_gate_tests.rs` |
| E37 | 差分読み：`listNotificationCount` ありで、件数が同じゴールは `takt_get_goal` を呼ばない。通知を 1 件足すと、そのゴールだけ呼ぶ。`notificationCount` の無い応答では毎回呼ぶ（今と同じ）。`takt_get_goal:g1` を `isError` にした周期は件数を記録せず、次の全部読みで呼ぶ。失敗の後も通知の表示は前回値 | 例 | `backend/tests/poller_tiers_test.rs` |
| E38 | 並べた呼び出しの数：mock の HTTP サーバーが各呼び出しの始めと終わりを記録する（`delayMs` で各道具を 200ms 遅らせる）。(1) 同じ接続先を読むプロジェクト 2 つ（A は読むものが少なく早く終わる、B はゴールと問い合わせを持つ）で、A が終わった後、B の `takt_list_standalone_inquiries` が B の `takt_list_tasks` の終わりより前に始まる（空いた許可で並ぶ）。(2) どの時点でも、同じ接続先の同時の呼び出しは、その接続先を読むプロジェクトの数以下。(3) 1 プロジェクトだけが読む接続先では、同時の呼び出しは常に 1 以下（並ばない）。(4) stdio では要求があっても毎周期 `takt_list_goals` を読む（E49 と共通の試験） | 例 | `backend/tests/poller_tiers_test.rs`（mock に記録を足す） |
| E39 | 1 プロジェクトの読みの中の予算（`takt_list_tasks` を読んだ周期。省いた周期は E51。10 のテストの観点の共通の指示の例外として、プロジェクトに `.takt/tasks.yaml` を置かない。鍵を使えないので毎周期全部読みになり、予算は全部読みにも効く）：`takt_list_goal_questions` を最初のゴールで時間切れにする（`with_read_timeout(200ms)` と mock の `delayMs`）。mock の記録の時刻で、**時間切れの後に始まるはずだった**補助の読み（残りのゴールの質問、時間切れの後に許可を取った通知・登録案）は送られず前回値になり、`tool_skipped` に数えられ、`tool_calls` に入らない。時間切れの前に終わった補助の読みは、その成功した結果を使う。プロジェクトは失敗にしない。補助の読みの時間切れの後も、並べた `takt_list_tasks` のページの続きは送られ、タスクの一覧は今回の値になる（印は一覧を止めない）。許可を 1 個にした試験では、補助の読みがその許可を持って時間切れになった後、許可待ちだった補助の呼び出しが mock に届かない。タスクの一覧だけが時間切れになったときは 1 回読み直し、成功すればそのタスクから見つかった run の補助の読みを送る。読み直しも失敗ならプロジェクトの失敗になる | 例 | `backend/tests/poller_tiers_test.rs` |
| E40 | `next_cycle_at`：時間切れが無ければ `started + effective`。n 回続いたら、要求ありは `max(started + effective, ended + min(intervalSeconds, base × 2^(n−1)))`、要求なしは `max(started + intervalSeconds, min(ended + stall_wait(n), started + intervalSeconds))`。PBT：要求なしでは、どんな `started ≤ ended`・n でも、値は今の `max(started + intervalSeconds, ended)` 以下（今より遅く始めない。中4）。要求ありでは `ended + intervalSeconds` 以下 | 例＋PBT | `backend/src/poller_stop.rs` の `#[cfg(test)]` |
| E41 | 詰まりの後の待ち：`with_read_timeout(200ms)`・`with_stall_backoff_base(1s)` と、`takt_list_tasks` を遅らせた mock で、時間切れの周期の後の次の周期は終わりから 1 秒以上あとに始まる。続けば 2 秒。時間切れの無い周期の後は元の間隔。待ちの間に 1 秒の要求を登録し直しても待ちは縮まない | 例（実時間。周期の行の時刻と `cycle_ms` で数える） | `backend/tests/poller_tiers_test.rs` |
| E42 | 周期の行：`full_projects`・`fast_projects`・`upgraded_projects`・`tool_skipped`・`stall_wait_ms` が `tool_timeouts` の後・`tools` の前にあり、`tools/prod-check/prod_log.py` の `CYCLE_RE` と `tools/measure-refresh/refresh_judge.py` の `parse_cycles` で読める | 例（ログを取り込み、Python の 2 つの正規表現と同じ並びを Rust の試験で確かめる。加えて、測りの道具の試験 `measure_refresh_test.py` に新しい行の見本を 1 本足す） | `backend/tests/tool_metrics_test.rs`、`tools/measure-refresh/measure_refresh_test.py` |

**既存のテストで変わるもの**：

| テスト | 変わるか | 理由 |
| --- | --- | --- |
| `backend/tests/poller_test.rs`（130 本。stdio の mock で読むので並列は効かない。道具の呼び出しを数える `completed_goals_do_not_increase_tool_calls_between_cycles`・`terminal_goal_skips_aux_reads_and_keeps_pending_items_without_new_events`・`awaiting_merge_goal_is_read_on_every_cycle`・`status_transition_to_completed_reads_auxiliary_data_again`・`aborted_goals_do_not_increase_tool_calls_between_cycles`（`:1330-1500`）を含む） | 変えない | 要求を登録しないので毎周期が全部読み。mock は既定で `notificationCount` を出さないので、差分読みは今と同じく毎回読む。`:1437-1462` の筋書き（同じ件数のまま通知の中身を書き換える）は takt では起きないが、既定の mock では今のまま通る。補助の読みを時間切れにする試験は無い（`delayMs` は `:1676` の 1 秒だけで、期限 15 秒より短い）ので、予算は効かない |
| `poller_test.rs:3272-3451`（E24・E27 など、要求のある周期を数える） | 変えない | プロジェクトの無い設定なので、段は関係しない。時間切れが無いので待ちも同じ |
| `cycle_log_reports_duration_projects_and_per_tool_call_counts`（`poller_test.rs:1279`） | 変えない | 欄を足す位置が `tools` の前で、試験は `contains` で読む |
| `backend/src/poller_rebuild_tests.rs`・`poller_write_gate_tests.rs` | 変えない（E36 を足す） | 要求なし |
| `backend/tests/http_read_test.rs` の `read_snapshot` の呼び出し（`:62`・`:100`・`:105`・`:117-118`・`:170`・`:186`・`:220`・`:232`・`:247` など）、`mcp_client_test.rs`（時間切れの縮退 `:1796-1878` を含む）、`mcp_lanes_test.rs` | 変えない | `read_snapshot` は中身も変えずに残す（直列・差分読みなし・予算なし）。並列・差分読み・予算は poller が呼ぶ `read_snapshot_scoped` だけに入る |
| `backend/tests/poller_http_test.rs`（HTTP の mock を poller で読む 6 本） | 変えない | 呼び出しの順と数に頼らない（`:242-243` は `takt_list_goals` を呼んだことだけを見る）。要求なしなので段は全部読み。並列は効くが、期待は変わらない |
| `backend/src/poller_rebuild_tests.rs`（`:763` は `takt_list_goals` を 10 秒遅らせて周期の途中で止める） | 変えない | 全部読みは `takt_list_goals` を先に 1 本で読むので、止める位置は変わらない |
| `backend/tests/mock_mcp_server.mjs`・`mock_mcp_http_server.mjs` | 足す | `listNotificationCount` と、呼び出しの始めと終わりの記録（E38）。既定の応答は変えない |
| `tools/measure-refresh`・`tools/prod-check` の試験 | 変えない（E42 の見本を 1 本足す） | 正規表現は足す欄の位置を読まない |
| `specs/quint/refresh-demand/` | 変えない | モデルは変えない（README の対応の注記だけ） |

#### 8. 測り直しと合格の見込み

**手順**（`tools/measure-refresh`。手順の正本は「負荷の合格線」）：この PR を本番へ展開した後、`python3 tools/measure-refresh/measure_refresh.py run --out <場所>/raw.jsonl`（区間 10 分 × 3 区間 × 2 回）と `report` を、前回と同じ本番の設定（5 プロジェクト、`intervalSeconds` 90、`minReadIntervalMs` なし）で流す。道具は変えなくてよい（周期の行の読み方は E42 で守る）。前回と比べるために、次も記録に書く。

- 区間 1（要求なし）で `fast_projects=0`（毎周期が全部読みで、今と同じ読み方）であること。
- 速い段から全部読みに上げて採用したプロジェクトは `full_projects` に数え、`fast_projects` から除く。`upgraded_projects` は上げたプロジェクトの総数で、goal.json の鍵で上げた `goals_upgraded` を含む。
- 区間 2・3 の周期の数を種類ごとに（`full_projects` と `fast_projects` の行の数）。L1 の p50・p95 は、区間 2 の全周期（全部読み、速い段、両方が混在した周期）を開始順に並べ、隣り合う開始時刻の差から求める（全部読みの周期は 90 秒に 1 回なので、区間 2 の 300 本に対して 7 本前後）。
- 道具ごとの内訳（周期の行の `tools=`）は、その周期で読んだ全プロジェクトの合計として記録する。`upgraded_projects > 0`（上げた）・`stall_wait_ms > 0`（その周期の終了後に待つ時間を記録した。要求が無ければ 4 の頭打ちを適用した値）・`tool_skipped > 0`（予算で省いた）の周期の数。
- 接続の終わりの理由（`WatchState の接続が終わりました。` の行の `reason`）を区間ごとに数える。区間の終わりより前に閉じた要求の接続があれば、その理由を書く（前回の回 1・区間 3 の 3 本の切り分けの続き）。
- 10 の欄（`tasks_skipped`・`content_skipped`・`goals_upgraded`・`forced_tasks`・`local_mismatch`）の数と、道具ごとの内訳の `takt_get_workflow`・`takt_get_run` の 1 周期あたりの回数（中3）。
- 判定は L1〜L4 のすべてで行う（PR 3 の門は L1〜L4。中6）。takt-mcp の混み具合で 1 秒の周期の数が減ると、L2（区間 2・3 の 1 秒あたりの呼び出しの差）はタブの数と関係なく 10% を超えうる（試作の 1 回目の回 4 は 28%）。外れたら、周期の行の時間切れの数と、要求の無い区間 1 の周期の所要を並べて書き、混み具合によるものかを切り分ける。

**元帥の決め：tasks.yaml が書かれる区間を少なくとも 1 回入れる**（2026-11-29。敵対的な読みの重2）：ゴールのタスクが実行中で tasks.yaml が書かれる区間を、区間 2（要求 1 本）として少なくとも 1 回入れ、**その区間で L1〜L4 のどれかが外れたら合格にしない**。今日の試作の 1 回目は tasks.yaml が一度も変わらない最良の場合だったので、この区間が無いと、重1 の空の claim・run の始めと終わり・仕上げのタスクの記録・中3 の run の読み・上げる周期が、本番の測りで一度も通らない。区間の作り方は次のどちらか（TAKT の利用を止めている間は (ii)）。

- (i) TAKT の利用を再開した後、本番の 5 プロジェクトのどれかでゴールのタスクが動いている時間に、本番の手順（600 秒 × 3 区間 × 2 回）を流す。区間 2 の間に、そのプロジェクトの tasks.yaml の stat と中身の変化を 250 ms ごとに記録し（下の (ii) の見張りと同じ）、区間の中の中身の変化の回数（10 の「中身の変化の予算」と比べる）と、空の claim（stat だけの変化）があったことを記録に書く。
- (ii) **試しのプロジェクト**を足す：本番の 5 プロジェクトとは別の、使い捨ての git の repo を takt-mcp の許す根（launcher の作業ディレクトリ `~/Sources`。`assertCwdAllowedByMcpRoot`）の下に作り（試作では `~/Sources/.takt-dash-trial-40-tmp/proj`）、backend の設定の `projects` に一時だけ足す（本番の設定を変えるときは測りの間だけ。試作は試作の backend の設定にだけ足した）。takt は隔離した設定（`TAKT_CONFIG_DIR` を使い捨ての場所に、`provider: mock`、`concurrency: 2`。共有 TAKT の設定・daemon・youtube-build の TAKT は使わない）で `takt run --provider mock` を回し、mock の各ステップに `delay_ms` を置いてタスクを実行中に保つ。30 秒ごとにタスクを 1 件積み（ふつうのタスクとゴールのタスクを交互）、90 秒ごとにゴールへ通知を足す（goal.json の書き込み）。こうすると、積む・取る・run の始め・終わり・ゴールのタスクの終わり・goal.json の書き込みと、枠が 1 つ空いている間の空の claim（500 ms ごと）が区間の中で起きる。測りの後は試しのプロジェクトを消し、設定から外す。
  - **(ii) の区間を数える条件**（2 回目の敵対的な読みの中1）：試しのプロジェクトの tasks.yaml は本番の大きさ（0.7〜1.1 MB。終わったタスクを積んで作る）にし、PR を持つ人のマージ待ちのゴールを 1 つ入れる（`gh` の確かめを走らせる。PR は読むだけ）。そのうえで、区間 2 が次の 3 つをすべて満たしたときだけ、tasks.yaml が書かれる区間として数える：`goals_upgraded ≥ 1`（goal.json の変化で上げた周期がある）、`content_skipped ≥ 1`（空の claim を中身の比べで省いた周期がある）、大きいファイル（0.7 MB 以上の tasks.yaml）の中身の変化が **600 秒の区間で 6 回以上**（240 秒の試しなら 3 回以上）。6 回は、本番でゴールのタスクが 2 本並んで動くときの見込み（10 の「中身の変化の予算」）。満たさない区間は数えず、流し直す。数えた区間は、(i) と同じく中身の変化の回数（goal.json の変化を足す）を 10 の予算（600 秒に 18 回前後）と比べて書く。

**合格の見込み**（区間 2 の本番の記録から。1 周期の道具ごとの内訳は `data/backend-launchd.err.log` の周期の行から集計した。回数と合計の所要は p50）

| 道具 | 回数（今） | 合計の所要（回 1・回 2、ミリ秒） | 1 回の最大の p50（ミリ秒） | 速い段 | 全部読み（この PR の後） |
| --- | --- | --- | --- | --- | --- |
| `takt_list_tasks` | 11 | 10,017・16,191 | 1,602・2,690 | 11 | 11 |
| `takt_list_goals` | 15 | 3,103・4,214 | 284・412 | 0 | 15 |
| `takt_get_goal` | 21 | 984・1,402 | 88・147 | 0 | 3 前後（差分読み） |
| `takt_list_goal_questions` | 20 | 127・153 | 48・56 | 20 | 20 |
| `takt_list_standalone_inquiries` | 5 | 461・821 | 148・253 | 5 | 5 |
| `takt_list_goal_registration_proposals` | 5 | 454・808 | 178・353 | 5 | 5 |
| 合わせて | 77 | 15,146・23,589 | — | **41**（−47%） | 59 前後 |

- **呼び出し**：速い段は 1 周期 41 回（今の 77 回の 53%）。合計の所要は 11.1 秒・18.0 秒（今の 73%・76%）。全部読みは 90 秒に 1 回。
- **1 周期の所要（L1）**：周期はいちばん遅いプロジェクトの直列の道のりで決まり、速い段ではそれは `takt_list_tasks` のページの連なり（1 回の最大の p50 が 1.6 秒・2.7 秒。2 ページなら 2 回分）。並べても縮むのは残りの 0.2〜0.5 秒。速い段の周期は p50 で 2〜4 秒、と見る。**L1（p50 ≤ 1.5 秒、p95 ≤ 3 秒、300 本以上）は外れる見込み**。
- **takt-mcp の CPU（L3）**：区間 2 の CPU から区間 1 の CPU を引いて周期の数で割ると、今の 1 周期は takt-mcp の CPU で 3.5 秒・4.0 秒・3.8 秒（回 1 の区間 2、回 2 の区間 2・3。#40 の記録の表から（区間 2・3 の CPU − 区間 1 の CPU）× 600 ÷ 周期の数。f8b67b7 までの版は 3.8・4.5・4.2 秒と書いていたが、同じ式で出ない値だった。敵対的な読みの軽2）。速い段は、回数の比（53%）なら 2.0〜2.4 秒、所要の比（73%）なら 2.8〜3.3 秒。takt-mcp は node の 1 本なので、休まず回る周期は 1 周期あたりの CPU 秒より短くならず、CPU は 1 コアに近づく。区間 1 の 11% を除いた 39% に収めるには、周期が 5〜9 秒以上要る。**L3（takt-mcp 50% 以下）も外れる見込み**。L1 と L3 を同時に満たすには、速い段の 1 周期が takt-mcp の CPU で 0.6 秒以下（今の 1/6 前後）であることが要る。
- **L2**：周期は 1 つなので、区間 2 と 3 の差は今と同じく小さい見込み（前回の回 1 は区間 3 の途中で要求が無くなって比べられなかった）。
- **L4**：takt-mcp の詰まりの間に画面の読みが 503・60 秒になったのが外れの主因で、4 の待ちで詰まりの間に poller が叩く回数は減るが、詰まりそのもの（要求の無い区間でも起きる）は残る。外れる見込みのまま。
- **測り直しで決め手になる数**：区間 2 の全周期（全部読み、速い段、両方が混在した周期）の開始間隔の p50 と p95（1.5 秒・3 秒との差）と、takt-mcp の CPU（50% との差）。どちらも外れたら、決め 1 のとおり takt-mcp 側の変更（軽い「変化の有無」の道具、または `takt_list_tasks` の軽い版）を別の issue にし、受け入れ条件 4 の読み方を元帥経由でオーナーに仰ぐ（下の「中将の判断が要る点」の 2 つ目）。

**決めたこと（中将の決め (b)、2026-11-29）**：takt-mcp 側の issue（軽い「変化の有無」の道具、または `takt_list_tasks` の軽い版）は、この PR を本番に入れて測り直した後に立てる。決め 1 の「それでも 1.5 秒を切らないとき」の手前に置くだけで、決め 1 の順・受け入れ条件 2・D6・不変条件とは食い違わない。

**（f8b67b7 までの）中将の判断が要る点の 2 つ目**（見込みから）：この PR を入れても L1・L3 が外れる見込みが高い。(a) この PR を入れて測り、外れたら takt-mcp 側の issue を立てる（決め 1 の順。この設計の前提）か、(b) takt-mcp 側の issue を今立てて並べて進めるか。あわせて、takt-dash の中で取れる案として「backend が `.takt/tasks.yaml` の更新時刻を見て、変わっていない周期は `takt_list_tasks` を省く」がある（backend は run の `meta.json` をすでに保存場所から読んでいる。ただしゴールとの統合の状態（`goalIntegration`）は git から決まるので更新時刻では分からない、SSH 越しのプロジェクトでは使えない）。決め 1 の範囲の外なので、この設計には入れていない。→ **その後**：元帥の許し（2026-11-29）を受けて試作して測り、効いたので 10 に入れた。ゴールとの統合の状態は takt-dash が使わない欄なので省きの外とし、SSH 越しがありうる stdio のプロジェクトは対象から外した。敵対的な読みを受けて、中身の比べ（重1）と goal.json の鍵（重3）を足し、試しのプロジェクトで tasks.yaml が書かれる区間も測った（10 の「試作の測り（2 回目）」）。

#### 9. 大きさ

5 のまま。変えるファイルは本番が `poller.rs`・`poller_stop.rs`・`mcp/tools/mod.rs`・`mcp/tools/notifications.rs`・`mcp/tools/goal.rs`・`mcp/tools/sets.rs`・`mcp/http.rs`・`model.rs` の 8、試験が `poller_tiers_test.rs`（新規）・`tool_metrics_test.rs`・`poller_write_gate_tests.rs`・mock 2 本・`measure_refresh_test.py` の 6 で、14 前後。#362（18 ファイル・+1147）とほぼ同じ幅。Quint はこの設計の PR で入れた。10 の鍵で省く・上げる読みは、本番 1 ファイル（`read_keys.rs`）を足し、`mcp/tools/sets.rs` と `poller.rs` の変える量が増え、試験は `poller_tiers_test.rs` に E44〜E58 を足すだけなので、段は変えない。

#### 10. `.takt/tasks.yaml` の鍵で `takt_list_tasks` を省く（試作で測って入れる）

**入れた経緯**：8 の見込みどおり、1〜4 だけでは速い段にも `takt_list_tasks` が残り、L1・L3 は通らない。元帥の許し（2026-11-29）を受けて、「ローカルのプロジェクトで `.takt/tasks.yaml` の鍵が前の周期と同じなら `takt_list_tasks` を呼ばず前の答えを使う」を試作して測り（1 回目、`ebfe1ae`）、敵対的な読み（重 3・中 10・軽 6）の採否で直して測り直し（2 回目、`302999e`）、2 回目の敵対的な読み（中 5・軽 7）の採否でまた直して測った（3 回目、`1824af3`）。試作は [`j5ik2o/issue-40-mtime-proto`](https://github.com/j5ik2o/takt-dash/tree/j5ik2o/issue-40-mtime-proto)（マージしない）。測りの記録は同じ枝の `docs/proto/issue-40-mtime/`（1 回目）・`docs/proto/issue-40-mtime-2/`（2 回目）・`docs/proto/issue-40-mtime-3/`（3 回目）。

**規則**（1 の 2 段の読みの速い段の中だけ）：

1. **省くのは速い段だけ**。全部読み（`read_scope` が `Full`。要求が無い周期、前の全部読みから `intervalSeconds` 以上、書き込みの後、前回なし）は、鍵が同じでも必ず `takt_list_tasks` を呼ぶ。これが**逃げ道**（元帥の条件 3）。期限の起点（`full_reads`）を進めるのは、`takt_list_tasks` を読んで採用した全部読みだけ（goal.json の鍵やゴールに属すタスクの変化で上げた周期が tasks.yaml を省いたときは進めない。進めると、goal.json が変わり続ける間、逃げ道が延び続ける。Quint の変異 `upgradeResetsDeadline`）。`intervalSeconds` は全部読みを**始める**条件で、変化が見えるまでの時間ではない。
   - **全部読みの開始**：前の全部読みの開始から `intervalSeconds`（本番 90 秒）以上たって始まる最初の周期が全部読みになる。周期は重ならないので、その時点で走っている速い段の周期の終わりを待つ。4 の詰まりの後の待ち（`stall_wait(n)`。5・10・20・40・80・90 秒）の間は、周期の始まりそのものが遅れる。
   - **変化が見えるまで**：全部読みの開始に、その全部読みの所要（試作の測りで 4.5〜22 秒）を足した時刻。時間切れの無いときは、見落とした変化が画面に出るのは前の全部読みの開始から `intervalSeconds` に、直前の速い段の開始間隔（読みの所要と実効間隔のうち長い方）と、全部読みの所要を足した時間以内（本番で 90 秒＋数秒〜数十秒）。時間切れがあると、その周期の所要（道具 1 回 15 秒、一覧は 1 回読み直す）と詰まりの後の待ち（最大 `intervalSeconds`）が足される。全部読みが失敗した周期は `full_reads` を更新しないので次の周期も全部読みになり、全部読みが採用されるまで直らない（その間、そのプロジェクトは遅延中・応答なしとして画面に出る）。
2. **対象は HTTP の読みのプロジェクトだけで、ローカルの写しと takt の答えが合うときだけ**（敵対的な読みの中10）。HTTP の接続先は型で `127.0.0.1` に限られる（`HttpServerEndpoint`、`config.rs:134-149`）が、`ssh -L` のポート転送やポートを公開したコンテナの takt-mcp も `127.0.0.1` に見えるので、「同じ機械の同じファイル」は型だけでは言えない。そこで、鍵を記録するたびに、backend が読んだ tasks.yaml の項目の `(name, status)` の並び（takt の `stringifyYaml` の形：`tasks:` の下の 2 字下げの `- ` が項目の始まり、4 字下げが項目の直下の鍵。ブロックスカラーの本文は読み飛ばす）と `takt_list_tasks` の答えの `(name, status)` の並びを、ゴールを読んだ周期は `.takt/goals` の下のゴールの ID の集まりと `takt_list_goals` の答えのゴールの ID の集まりも比べ（2 回目の敵対的な読みの軽2）、違えば鍵を記録しない。合わない間は、そのプロジェクトを速い段にせず毎周期全部読みにする（1 の決め方の 6。goal.json の鍵も、ローカルの写しが takt の見るものと同じでなければ使えないため）。周期の行の `local_mismatch` に数える。ファイルが無いときも同じ。stdio の接続先は、`command` が `ssh` で別の機械の takt を起こす形がありうるので外す（本番の 5 プロジェクトは HTTP）。前提として「影響」に書く：同じパスに別の写し（古い clone）があり、名前の並びまで同じで中身だけ違う、という組み合わせは見分けられない（そのときも全部読みで直る）。
3. **鍵**（元帥の条件 2）：`.takt/tasks.yaml` の `symlink_metadata` から `(dev, ino, size, mtime_ns, ctime_ns)`（stat の鍵）と、**中身のバイト列**。通常のファイルでない・無い・読めないときは鍵なしで、省かない。
4. **省くか決める手順**（敵対的な読みの重1・軽1）：
   1. stat の鍵が記録と同じで、記録が落ち着いていれば（記録を取った時刻（壁の時計）が、その stat の `max(mtime, ctime)` から 2 秒以上たっていた。git の racy-clean と同じ考え）、中身を読まずに省く。
   2. そうでなければ中身を読み、記録した中身とバイト列で同じなら省く。そのとき記録の stat の鍵を今のものに替える（中身は同じなので、答えは前回と同じ）。**読み方**（2 回目の敵対的な読みの中5）：lstat で通常のファイルかを見てから開き、**開いた fd を fstat し、同じ fd から読む**（開いた後の inode が lstat と違えば読まない）。こうすると、記録に入れる stat と中身が同じ inode のものになる（stat を取ってからパスで読み直すと、その間の rename で別の版の stat と中身を組にしうる）。「落ち着いたか」は、その fstat の時刻とそのときの壁の時計から、記録するたびに決め直す（前の記録の値を持ち越さない）。同じ inode への上書き（takt はしない）が読む間に起きると、中身が混ざりうる。これは (d) の「見られないもの」に書いた仮定（stat と中身を一度に読める）で、takt の書き方（rename）では起きない。
   3. どちらでもなければ `takt_list_tasks` を呼ぶ。
   - 理由：takt は、claim するものが無くても tasks.yaml を書き直す（`claimNextTasks`、`taskLifecycleService.ts:266-330`。mutator が `undefined` でなく `{ tasks }` を返すので `TaskStore.update` が書く）。`takt run` は `taskPollIntervalMs`（既定 500 ms）ごとに、枠が空いていれば claim するので、concurrency 2 のプロジェクト（本番の 5 つのうち 4 つ）でタスクが 1 つだけ動いている間は、500 ms ごとに inode と mtime が変わる。中身は変わらない（下の「見落としの確かめ」）。stat だけの鍵では、その間ずっと省けない（試作の 1 回目の形）。
   - 中身は比べるだけなので、ハッシュの crate を足さず、記録はバイト列のまま持つ（`Arc<[u8]>`。本番で 1 プロジェクト 0.3〜1.1 MB）。stat が変わった周期だけ読む。backend は debug ビルドなので、ハッシュを毎周期回すより `memcmp` の比べのほうが軽い。
   - 1 回目の形は、書き込みの後に落ち着く前の鍵を記録すると、次の周期も読み直した（書き込み 1 回につき `takt_list_tasks` を少なくとも 2 回。軽1）。2 の手順で、2 回目は中身が同じなので省く。
5. **鍵は `takt_list_tasks` の前と後で中身を読み、同じときだけ記録する**。記録するのは後の stat の鍵と後の中身（前と同じ）。前だけで記録すると、ページを読む間の書き込みを見落とす。前後を比べずに後を記録すると、読んだのより新しい中身に古い答えを結びつける（Quint の変異 `recordAtEnd`）。中身が同じで stat だけ違うとき（読む間の空の claim）は記録する。読む間に中身が変わって元に戻る（A → B → A）と見落とす。状態の移りは `started_at`・`completed_at`・`owner_pid` などを伴うのでふつうは戻らないが、削除の印（`deletion`）を付けて外すと同じバイト列に戻りうる（その印は takt の答えに出ないので、見落としても表示は変わらない）。どの場合も全部読みで直る。
6. **鍵は採用した snapshot と一緒に持つ**：`TerminalReads` に `tasks_key: Option<TasksKeyRecord>`（stat の鍵・落ち着いたか・中身）と、1 の `goals_key` を足す（2 の `notification_counts` と同じ置き場所。`poller_signature.rs:67` は `terminal_reads` を比べないので、鍵が変わっても状態の変化の通知は出ない）。`TasksKeyRecord` の `Debug` は中身の長さだけを出す（ログに中身を出さない）。採用しなかった読み（失敗、読み中の書き込みで捨てた、記録に失敗した）の鍵は残らないので、古いタスクに鍵が結びつかない。`reset_project_baseline` で前回ごと消える。
7. **`currentStep` は省きの外**：省いた周期は、実行中のタスクの `current_step` を、その周期に backend が保存場所から読んだ run（`get_running_runs`。`run_progress.rs:317-321` が同じ `meta.json` の `currentStep` を読む）の値で埋める。保存場所で読めず前回値へ縮退した run は前回値のまま。保存場所の run と takt が読む meta.json（worktree の側のこともある）が違うと、全部読みとの間で値が入れ替わり、状態の変化の送信が余分に出うる（表示は変わらない。`TaskEntry.current_step` は画面に出ない）。
8. **省いた周期で補助の読みが時間切れになったら、その周期のうちに `takt_list_tasks` を読む**（敵対的な読みの中8）。読めれば、省かなかった周期と同じく補助の読みは前回値へ縮退して採用する。読めなければ、今と同じくプロジェクトの失敗にする。1 回目の形（省いた周期だけ失敗にする）は、同じ時間切れの扱いが省いたかどうかで分かれ、混む時間帯に遅延中・応答なしを増やした。省いた周期は一覧の読みが無いので、補助の読みが縮退しただけで採用すると、takt-mcp が詰まっていても `last_read_at` が進み、応答なしの判定が働かない。一覧を読み直せば、takt-mcp が一覧に答えたことで「読めた」と言えるので、省かなかった周期と同じ根拠で採用できる。周期の行の `forced_tasks` に数える。
9. 速い段から上げる規則（1）は変えない。省いた周期はタスクが前回と同じなので、ゴールに属すタスクの変化では上げない（goal.json の鍵では上げる）。
10. **実行中の run の `takt_get_workflow` を、速い段では前の周期の覚えで済ませる**（敵対的な読みの中3）：今は道具のまとまりを周期ごとに作るので、workflow のステップの覚え（`ToolSetCore.workflows`、`mcp/tools/mod.rs:113`・`:451-459`）が周期をまたがず、実行中の run ごとに毎周期 `takt_get_workflow` を呼ぶ。poller がプロジェクトごとに覚えを持ち、速い段だけ前の周期の覚えを渡す。全部読み（周期の始めに `Full` と決めた周期）は覚えを捨てて読み直す（workflow の YAML を変えたときも、次の全部読みで直る）。速い段から上げた周期（goal.json の鍵・ゴールに属すタスクの変化）は、周期の始めでは速い段なので覚えを使い、捨てない（上げる理由はゴールの変化で、workflow とは関係が無い。2 回目の敵対的な読みの軽4）。
11. 周期の行に `tasks_skipped`（`takt_list_tasks` を省いたプロジェクトの数）・`content_skipped`（そのうち stat は違ったが中身が同じだった数）・`goals_upgraded`（goal.json の鍵で上げた数）・`forced_tasks`（規則 8）・`local_mismatch`（規則 2）を足す。置き場所は 1 の欄と同じく `tool_timeouts` の後・`tools` の前。

**欄ごとの出どころ**（元帥の条件 1）：takt の先端（`~/Sources/github.com/j5ik2o/takt` の `origin/integration/takt-mcp`、`d5e61e070`）と、本番が動かす共有 TAKT（`~/local/takt-custom`、`DEPLOYED_FROM_COMMIT` `94e7318`）の `dist` で確かめた。`listTaktTasks`（`dist/features/mcp/operations.js`。src の `operations.ts:200-214` と同じ）は、`TaskRunner.listTaskStateItems()`（`taskQueryService.ts:53-56`。`TaskStore.read()` で tasks.yaml だけを読み、`toTaskState` で写す）でタスクを作り、ページごとに `taskSummary`（`operations.ts:155-197`）と `getTaskGoalIntegrations`（`goalTaskIntegration.ts`）を足す。

| 欄 | 出どころ | takt-dash が使うか（`parse_task`、`mcp/tools/goal.rs:165-191`） | この省き方での扱い |
| --- | --- | --- | --- |
| `name`・`executionId`・`goalId`・`summary`・`status`・`mergeTask`・`prNumber`・`completion`（仕上げのタスク）・`startedAt`・`createdAt`・`completedAt`・`sourceRunSlug`・`workflow`（tasks.yaml にあるとき）・`runtimeAssignment`・`runSlug` | tasks.yaml の項目（`toTaskState`、`mapper.ts:200-236`） | `name`・`goalId`・`status`・`startedAt`・`completedAt`・`runSlug`・`sourceRunSlug`・`mergeTask` を使う | 鍵で省く |
| ページ（`totalCount`・`nextOffset`） | tasks.yaml の項目の数 | `nextOffset` を使う | 鍵で省く |
| 先端だけにある `workerName`・`retryReservation`・`restartReason`・`waitingReason` | tasks.yaml の `worker_name`・`remote_assignment`・`waiting_reason` | 使わない | 鍵で省く（使うようになっても tasks.yaml から来る） |
| `currentStep` | run の `meta.json`（`readRunMetaBySlug`。`<runCwd>/.takt/runs/<runSlug>/meta.json`。`runCwd` は `worktree_path` か cwd、先端では遠隔の割り当てのとき cwd） | `TaskEntry.current_step` に入る。画面には出ない（画面のステップは `RunEntry.current_step`、`grpc/mod.rs:280`） | **省きの外**：規則 7 で、実行中のタスクは同じ周期の run の読みで埋める。終わったタスクの値は、次の全部読みで直る（規則 1 の「変化が見えるまで」） |
| `workflow`（tasks.yaml に無いとき） | `meta.json` | 使わない | 外（使わないので古さが表示に出ない） |
| `error` | `meta.json` の読みの失敗、worktree の持ち主の確かめ（`assertTaskStateWorktreeOwnership`） | 使わない | 外（同上） |
| `goalIntegration`・`goalIntegrationReason` | git（ゴールのブランチの SHA と `completion.sha` の包含、`git cat-file`）と `GoalStore`（ゴールのブランチ名） | 使わない | 外（同上）。使うようになったら、その欄は全部読みでだけ読むか、ゴールのブランチの ref（`.git/refs/heads/…`・`packed-refs`）の鍵を足す |

- 画面の読み（タスク詳細の `read_task_detail`、ゴール詳細の `read_goal_detail`。`mcp/tools/mod.rs:497-714`）は `takt_list_tasks` をその場で呼び、省かない。`goalIntegration` を使いうるのはこちら。
- takt が tasks.yaml を書くのは `TaskStore.update` だけ（空の claim でも書く。規則 4）（`store.ts:40-54`。`enqueuedTaskFile.ts`・`persistedFiles.ts` などは読むだけか、別のファイル）。書き方は `writeAtomic`（`private-file.ts:105-167`、`dist` も同じ）：同じディレクトリの一時ファイル `.tasks.yaml.<uuid>.tmp` を `wx` で作り、書いて `fsync` し、`renameSync` で置き換える。読みも `TaskStore.read()` がロック（`tasks.yaml.lock`）の中で読むので、書きかけを読まない。

**見落としの確かめ**（元帥の条件 2。この機械の APFS、`/System/Volumes/Data`）：

| 確かめ | 結果 | 鍵での扱い |
| --- | --- | --- |
| takt と同じ書き方（一時ファイル＋rename、同じ大きさ）を 2,000 回続けて書く | inode は毎回変わった（2,000 回で前と同じ 0 回、別の inode 2,000 個）。`mtime_ns` も前と同じ 0 回 | stat の鍵で分かる |
| 同じ inode に同じ大きさで 2,000 回続けて上書き（エディタの書き方の一つ） | `mtime_ns` が前と同じだったのは 0 回。ns の下 3 桁は 200 回で 185 通り（粒度は ns に近い） | stat の鍵で分かる |
| **空の claim**（本番の dist の `TaskRunner.claimNextTasks(1)` を、使い捨ての場所で呼ぶ。`TAKT_CONFIG_DIR` も使い捨て） | 本番の tasks.yaml の写し（842 KB、pending なし）で 3 回：3 回とも inode と mtime が変わり、sha256 は同じ。タスク 1 件を claim して running にした後の空の claim 3 回も同じ（重1） | 規則 4 の 2（中身が同じなので省く） |
| 同じ秒に 2 回書く | 上の 2 つに含まれる（どちらも 1 秒に数百回書いた） | APFS では分かる。粒度の粗いファイルシステム（HFS+ の 1 秒、FAT の 2 秒）で同じ inode・同じ大きさの上書きが同じ刻みに入ると stat の鍵が変わらない → 規則 4 の 1 の落ち着き（Quint の変異 `noSettle`） |
| mtime を戻す書き方（`cp -p`・`touch -r`・`rsync -t` の上書き） | ctime は利用者が戻せない | stat の鍵（`ctime_ns`）が変わり、中身を比べる |
| inode の使い回し（ext4 などで、2 回の rename の間に元の inode 番号が戻る） | APFS では起きなかった（上の 2,000 回） | 戻っても `mtime`・`ctime` が変わる。同じ刻みに入る粗いファイルシステムでは落ち着きで外す |
| ページを読む間の書き込み | — | 規則 5（前後の中身が違えば記録しない。Quint の変異 `recordAtEnd`） |

- 試作の確かめの試験（`backend/tests/proto_tasks_key_test.rs`。mock の HTTP の takt-mcp）で、stat が同じで落ち着いていれば省く・同じ中身の rename の書き直しは省く・違う中身の rename で読み、次の周期は落ち着く前でも省く・同じ inode の上書きで読む・goal.json ができると上げて tasks は省いたまま・goal.json の記録が落ち着いた後は上げない・tasks.yaml の外の変化は `takt_list_tasks` を読んだ全部読みの開始から `intervalSeconds` 以上たって始まる全部読みで現れる（上げた周期は起点を進めない）・ローカルの写しと takt の答えが合わなければ省かない・試作を切れば毎周期読む、を確かめた。

**試作の測り（1 回目、`ebfe1ae`）**（2026-11-29 07:13〜08:26Z、`tools/measure-refresh`）：本番の backend（`127.0.0.1:50051`・`:3000`、launchd）は止めず、試作の backend を `127.0.0.1:50151`、別の Next（本番の build を写したもの）を `127.0.0.1:3101` で起こした。takt-mcp は本番と共有（`127.0.0.1:43117`、PID 23828）。設定は本番の `taktdash.config.json` を写し、`listen`・`sqlite.path` を変え、`autoTerminateClosedGoals` を false にした（5 プロジェクト、`intervalSeconds` 90）。同じ試作の backend の読み方を、ファイル（`TAKTDASH_PROTO_MODE_FILE`）で回ごとに切り替えた：`off`（今の読み方）、`fast`（1 の 2 段の読みの最小の形。並べる・差分読み・予算・待ちは入れていない）、`fastskip`（`fast` に stat の鍵で省くのを足したもの）。区間は 240 秒（設計の 600 秒より短い）× 3 区間を 1 回とし、`off → fast → fastskip → fastskip → fast → off` の順に 6 回。L4 の対象は全回で同じ（takt-dash、`issue-112-https-github-com-j5i`）。

| 回 | 読み方 | 区間 2 の周期（240 秒） | 間隔 p50 | 間隔 p95 | takt-mcp の CPU | 1 周期の呼び出し | 1 周期の `takt_list_tasks` | L2 | L4 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `off` | 47 | 4.96 秒 | 6.34 秒 | 81.0% | 77 | 11.0 | 合格（4.3%） | 合格（1.40） |
| 2 | `fast` | 76 | 2.87 秒 | 5.87 秒 | 64.2% | 41 | 11.0 | 外れ（33.2%） | 外れ（2.70） |
| 3 | `fastskip` | 229 | 1.00 秒 | 1.00 秒 | 22.6% | 30 | 0.1 | 合格（0.9%） | 合格（1.30） |
| 4 | `fastskip` | 156 | 1.00 秒 | 2.90 秒 | 24.0% | 30 | 0.2 | **外れ（28.0%）** | **外れ（200 でない応答 4 本）** |
| 5 | `fast` | 54 | 3.09 秒 | 10.54 秒 | 52.0% | 41 | 11.1 | 外れ（49.9%） | 合格（1.32） |
| 6 | `off` | 27 | 7.77 秒 | 12.81 秒 | 63.5% | 77 | 11.1 | 合格（3.6%） | 外れ（1.27、200 でない応答） |

- f8b67b7 の版の 10 は L1・L3 だけを書いていた。回 4 は L2・L4 も外れていた（敵対的な読みの中6）。L2 は区間 2・3 の 1 秒あたりの呼び出しの差で、周期の数が要求の 1 秒で頭打ちになる `fastskip` では、takt-mcp の混み具合で区間ごとの周期の数が変わると、タブの数と関係なく差が出る。
- **1 回目は、tasks.yaml が一度も変わらず（5 つの最後の書き込みは 11-21〜11-28）、実行中のタスクも run も無く、takt-mcp がすいていた最良の場合**だった（中7）。本番の backend のログ（要求なしの 90 秒ごとの周期）で、07 時台（測りの 07:13〜08:26Z）は `cycle_ms` の p50 6.5 秒・時間切れ 6 回だが、00 時台は 14.6 秒・85 回、04 時台は 22.1 秒・66 回だった。

**試作の測り（2 回目、`302999e`）**（2026-11-29 09:40〜10:53Z）：敵対的な読みの採否で直した試作（中身の比べ・goal.json の鍵・時間切れの周期の読み直し・workflow の覚え・ローカルの写しの確かめ）を、1 回目と同じ手順で測った。違いは 2 つ：

- **tasks.yaml が書かれる区間**（元帥の決め、8 の (ii)）：試しのプロジェクト `trial-40`（`~/Sources/.takt-dash-trial-40-tmp/proj`。測りの後に消した）を試作の backend の設定にだけ足し（6 プロジェクト）、隔離した TAKT（`TAKT_CONFIG_DIR` は使い捨て、`provider: mock`、`concurrency: 2`）で `takt run --provider mock` を全区間で回した。mock の 8 ステップに 5 秒ずつ置いてタスク 1 件を約 40 秒の実行中に保ち、30 秒ごとにタスクを 1 件積み（ふつうのタスクとゴールのタスクを交互）、90 秒ごとにゴールへ通知を足した。区間ごとに、試しのプロジェクトの tasks.yaml は 233〜284 回書かれ（250 ms ごとの見張りで数えた。中身が変わったのは 20〜28 回、残りは空の claim）、goal.json は 2〜3 回書かれた。共有 TAKT の設定（`~/.takt`）に書き込みが無いことも確かめた。
- **混む時間帯**：測りの間、機械の load average は 12〜76（ほかの利用者の sbt の java が 465%、node 2 本が 150% ずつ）。本番の backend の要求なしの周期は 14〜118 秒で、時間切れが続いた。takt-mcp の CPU は 1 本で 8〜86% だった。

| 回 | 読み方 | 区間 2 の周期（240 秒） | 間隔 p50 | 間隔 p95 | takt-mcp の CPU（区間 2） | 区間 1 を引いた 1 周期の takt-mcp の CPU | backend の CPU | 1 周期の呼び出し（p50） | 1 周期の `takt_list_tasks` | 1 周期の `takt_get_workflow` | 省いた（うち中身で）／goal.json で上げた | 時間切れ・失敗 | L2 | L4 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `off` | 17 | 7.38 秒 | 54.69 秒 | 41.9% | 3.3 秒 | 1.5% | 84 | 12.4 | 1.0 | —／— | 20・6 | 外れ（62.5%） | 外れ（比 0.76、200 でない応答） |
| 2 | `fast` | 5 | 60.45 秒 | 63.95 秒 | 19.4% | 2.4 秒 | 1.0% | 55 | 15.0 | 0.2 | —／— | 28・6 | 外れ | 外れ（200 でない応答） |
| 3 | `fastskip` | **124** | **1.00 秒** | **2.82 秒** | **23.2%** | 0.13 秒 | 2.8% | 33 | 0.5 | 0.0 | 712（59）／8 | 1・0 | 外れ（43.0%） | 外れ（比 2.44、200 でない応答 4 本） |
| 4 | `fastskip` | **134** | **1.00 秒** | **2.77 秒** | **23.9%** | 0.11 秒 | 2.8% | 33 | 0.5 | 0.0 | 773（87）／5 | 1・0 | 外れ（64.5%） | 外れ（200 でない応答 5 本） |
| 5 | `fast` | 24 | 5.20 秒 | 32.01 秒 | 34.4% | 1.8 秒 | 1.4% | 47 | 14.2 | 0.0 | —／— | 27・11 | 合格（9.8%） | 外れ（比 5.27） |
| 6 | `off` | 26 | 8.61 秒 | 12.89 秒 | 62.9% | 4.3 秒 | 2.0% | 86 | 14.0 | 1.0 | —／— | 0・0 | 外れ（48.1%） | 合格（1.36） |

- 区間 3（要求 3 本）：`fastskip` は 181 本・225 本で間隔 p50 1.00 秒、`fast` は 20 本・25 本、`off` は 8 本・14 本。
- `fastskip` の速い段で、試しのプロジェクトの空の claim を中身の比べで省いた周期は区間あたり 59〜149。中身が変わった書き込みの後に読み、次の周期は中身の比べで省いた（読みの回数は試作の試験で確かめた。測りでは区間 2 の `takt_list_tasks` が全プロジェクトで 1 周期 0.5 回）。`local_mismatch` は全回 0、`forced_tasks` も 0（省いた周期で補助の読みの時間切れが無かった）。
- **読み直しの所要は試しのプロジェクトのほうが軽い**：試しのプロジェクトの tasks.yaml は小さく（タスクが溜まり、終わりには 3 ページ）、中身が変わった周期の `takt_list_tasks` は 1 周期 1〜3 回・1 回の最大の p50 0.53 秒・p95 3.2 秒、その周期の所要の p50 1.05 秒だった（`fastskip` で試しのプロジェクトだけが読んだ周期 35 本）。本番の大きいプロジェクト（takt・takt-dash・fraktor-ng-rs。tasks.yaml 0.7〜1.1 MB）は、同じ時間帯の全部読みで 1 回の最大の p50 が 4.0 秒（1 回目の測りの本番のログでは 1.6〜2.7 秒）あり、1 プロジェクト 2〜3 ページなので、中身が変わった周期は 1 回ごとに 3 秒を超えると見る。
- **中身の変化の予算**（敵対的な読みの軽1 の p95 の計算。2 回目の読みの中2 で `gh` の分を足した）：600 秒の区間 2 で周期が 1 秒ごとなら間隔は約 500 本で、p95 は上から 25 本目。全部読みの周期（7 本前後）を引くと、3 秒を超えてよい周期は 18 本前後。だから、大きいプロジェクトの tasks.yaml の**中身の変化**が区間 2 の 600 秒に 18 回（33 秒に 1 回）を超えると、p95 ≤ 3 秒は外れる見込み（空の claim は中身が変わらないので数えない）。300 本の下限は、遅い周期 1 本で 3〜12 秒を失うとして、18 回なら 100 秒前後を失うだけなので届く。`gh` の確かめ（1 回 0.45 秒前後、外れで 10 秒）は 1 の「`gh` の確かめを間引く」で 1 ゴール `intervalSeconds` に 1 回前後になり、その多くは全部読みの周期（もとから 3 秒を超える 7 本前後）に入る。goal.json の変化で上げた周期に入る分（変わったゴールと新しくマージ待ちになったゴールだけ）は、上げた周期そのもの（ゴールの一覧と通知を読むので 3 秒を超えうる）と合わせて、中身の変化 1 回と同じ 1 本に数える。だから予算は「区間 2 の 600 秒に、大きいプロジェクトの tasks.yaml の中身の変化と goal.json の変化を合わせて 18 回前後」と読む。本番でゴールのタスクが動くとき、1 タスクの中身の変化は積む・取る・run の始め・終わり・仕上げの記録の 5 回前後で、タスクは分の単位なので、2 本が並んで 1 本 10 分なら 600 秒に 6 回前後（予算の中）。測り直しの tasks.yaml が書かれる区間（8）は、この数を数えて書く。
- 回 4 の L2 の「重なる周期 1 本」は、開始（ログの時刻 − `cycle_ms`）が前の周期の終わりより 0.18 ms 前に出たもので、壁の時計（ログの時刻）と単調な時計（`cycle_ms`）の差による見かけのもの。
- 回 1・2（`off`・`fast`）は load average が 24〜76 の時間で（`uptime` を数回見た値）、周期の多くが時間切れになった。`fastskip`（回 3・4）は 12〜23、回 5・6（`fast`・`off`）は 14〜34 の時間だった。だから、回 1・2 と回 3・4 の差の一部は時間帯による。回 4 と回 5（隣り合う回）でも、周期は 134 → 24 本、時間切れは 1 → 27 回だった。

**試作の測り（3 回目、`1824af3`）**（2026-11-29 12:00〜12:49Z）：2 回目の敵対的な読みの採否で直した試作（写しの確かめを `(name, status)` とゴールの ID に、鍵を使えなければ毎周期全部読み、`gh` の確かめの間引き、fd で stat と中身を読む、落ち着く前の goal.json は中身で比べる）を、8 の (ii) の数える条件で測った。試しのプロジェクトの tasks.yaml は、終わったタスク 400 件を積んで 1.02 MB（9 ページ）にし、PR（#485。`gh pr view` で読むだけ。git の push の URL は無効にした）を持つ人のマージ待ちのゴールを入れた。120 秒ごとにタスクを 1 件積み（ふつうのタスクとゴールのタスクを交互）、90 秒ごとにゴールへ通知を足した。順は `fast → fastskip → fastskip → fast`（240 秒 × 3 区間、6 プロジェクト）。load average は 6〜21 で、2 回目より空いていた。

| 回 | 読み方 | 区間 2 の周期（240 秒） | 間隔 p50 | 間隔 p95 | takt-mcp の CPU | 1 周期の takt-mcp の CPU（区間 1 を引く） | 1 周期の呼び出し | `goals_upgraded`・`content_skipped` | 1 MB の tasks.yaml の中身の変化・goal.json の書き込み | 時間切れ | L2 | L4 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | `fast` | 36 | 5.37 秒 | 16.03 秒 | 60.9% | 2.8 秒 | 54 | —・— | 6・3 | 0 | 合格（7.8%） | 合格（1.04） |
| 2 | `fastskip` | **135** | **1.00 秒** | **2.69 秒** | **26.2%** | 0.20 秒 | 34 | 4・128 | 8・3 | 5 | 外れ（51.3%） | 外れ（比 5.07） |
| 3 | `fastskip` | **206** | **1.00 秒** | **1.00 秒** | **26.3%** | 0.15 秒 | 34 | 4・200 | 7・3 | 0 | 外れ（11.1%） | 合格（1.18） |
| 4 | `fast` | 58 | 3.76 秒 | 7.17 秒 | 75.9% | 2.6 秒 | 54 | —・— | 8・3 | 0 | 外れ（28.7%） | 外れ（比 1.86） |

- **数える条件**：`fastskip` の 2 回の区間 2 は、`goals_upgraded ≥ 1`・`content_skipped ≥ 1`・1 MB の tasks.yaml の中身の変化 3 回以上（240 秒）をすべて満たしたので、tasks.yaml が書かれる区間として数える。中身の変化と goal.json の書き込みは合わせて 10・11 回（240 秒）で、600 秒に直すと 25〜28 回。予算（600 秒に 18 回前後）を超えていたが、p95 は 2.69 秒・1.00 秒で 3 秒以内だった。試しのプロジェクトだけを読み直した周期（13 本）の所要は p50 1.38 秒・p95 3.7 秒（1 ページの最大の p50 0.37 秒）で、混まない時間は予算の見込み（1 回ごとに 3 秒を超える）より軽かった。予算は混む時間を見た控えめな数のまま残す。
- **`gh` の確かめの間引き**：`fastskip` の 775 周期で `gh` は 40 回（24 周期）。試しのプロジェクトのマージ待ちのゴールは、全部読みと、通知の追記で goal.json が変わった上げた周期で確かめた。
- **L2 は `fastskip` で 2 回とも外れた**（中将の決めのとおり、読み替えない）。切り分け：回 2 は区間 2 に時間切れが 5 回（間隔の最大 48 秒）あり区間 3 は 0 回で、周期が 135 本・207 本と分かれた（混み具合）。回 3 は時間切れが 0 回で、周期が 206 本・182 本、差 11.1%（線 10%）。区間 1 の周期の所要（全部読み）は 4 回とも 90 秒ごとの 2 本で同じ。1 周期の呼び出しは区間 2・3 とも 34 回。本番の後の測り直しで外れたら、副元帥へ上げる。
- L4 は回 2 で外れ（区間 2 のタスク詳細の読みが p95 19.3 秒。同じ区間の時間切れ 5 回と重なる）、回 3 は合格。

**効き**：**効いた**ので設計に入れる（元帥の条件 4）。ただし、合格の見込みは 1 回目より弱い。 3 回目（本番の大きさの tasks.yaml、PR を持つマージ待ちのゴール、空いた時間）は、割り戻した L1・L3 を 2 回とも余裕をもって満たした（135・206 本、p95 2.69・1.00 秒、takt-mcp 26%）。L2 は 2 回とも外れた。

- tasks.yaml が書かれ（空の claim が 1 秒に 1 回前後、中身の変化が 10 秒に 1 回前後）、ゴールのタスクが動き、goal.json が書かれる区間でも、`fastskip` は割り戻した L1（240 秒で 120 本以上、p50 ≤ 1.5 秒、p95 ≤ 3 秒）を 2 回とも満たした（124・134 本、p50 1.00 秒、p95 2.82・2.77 秒）。ただし本数と p95 の余裕は小さい（120 本と 3 秒に対して）。試しのプロジェクトの読み直しは本番の大きいプロジェクトより軽いので、本番で中身の変化が多い区間は、上の予算（600 秒に 18 回前後）を超えると p95 が外れる。L3（takt-mcp ≤ 50%、backend ≤ 10%）も 2 回とも満たした（23.2%・23.9%、2.8%）。`off`・`fast` は 4 回とも L1 を満たさない。
- 1 周期あたりの takt-mcp の CPU（区間 1 を引く）は `fastskip` 0.11〜0.13 秒で、8 で要るとした 0.6 秒を下回る（`off` 3.3〜4.3 秒、`fast` 1.8〜2.4 秒）。速い段の 1 周期の呼び出しは 33 回（6 プロジェクト：問い合わせ 6・ゴール質問 21・登録案 6）。`takt_list_tasks` は全部読みと、中身が変わった書き込みの後だけ。
- 実行中の run（試しのプロジェクトで常に 1〜2 本）の `takt_get_workflow` は、`off` で 1 周期 1 回、速い段（`fast`・`fastskip`）で 0 回（規則 10。中3）。
- **L2 と L4 は `fastskip` でも外れた**。L2 は区間 2・3 の周期の数が混み具合で変わったため（1 周期の呼び出しは区間 2・3 とも 33 回で、タブの数で変わっていない）。L4 は、タスク詳細の読み（画面の読みで、大きいプロジェクトの `takt_list_tasks` を呼ぶ。省かない）が混む時間に 15〜30 秒・200 でない応答になったため。この 2 つは 10 の省き方では直らない。L2 の読み方は中将の判断の点（下）。L4 は takt-mcp 側の issue（中将の決め (b)）の対象。
- 合否は 8 の測り直し（本番に入れた後、600 秒 × 3 区間 × 2 回、tasks.yaml が書かれる区間を含む）で決める。

**中将の決め（2026-11-29）**：L2 は今の文のまま（読み替えない）。外れたら、時間切れの数と区間 1 の周期の所要を並べて混み具合かを切り分け、本番の後の測り直しで外れたら副元帥へ上げる。

**変える場所**（1〜4 に足すもの）：

- `backend/src/mcp/tools/read_keys.rs`（新規）：`FileKey`・`TasksKeyRecord`（stat の鍵・落ち着いたか・中身。`Debug` は中身の長さだけ）・`GoalsKeyRecord`、`capture_tasks(cwd)`・`capture_goals(cwd)`（規則 3・4、1 の goal.json の鍵）、ローカルの写しのタスク名の抜き出し（規則 2）。試作の `proto_scoped.rs` の前半と同じ。
- `backend/src/mcp/tools/mod.rs`：`read_snapshot_scoped` に `use_keys: bool` を足し、速い段の始めの goal.json の鍵（1）、タスクの読みの「省くか決める → 読む → 前後の中身を比べて記録する」（規則 4・5・2）、規則 7・8 を入れる。今の `read_snapshot` は変えない。
- `backend/src/mcp/tools/sets.rs`：workflow の覚えを渡す・取り出す口（規則 10）。
- `backend/src/model.rs`：`TerminalReads` に `tasks_key`・`goals_key`（規則 6）。literal は `mcp/tools/mod.rs:183` の 1 か所。
- `backend/src/poller.rs`：HTTP の読み（`ReadTask::spawn` の 1 つ目）だけ `use_keys = true`。`full_reads` は `takt_list_tasks` を読んだ全部読みだけ更新する（規則 1）。プロジェクトごとの workflow の覚え（規則 10）。周期の行の欄（規則 11）。

**テストの観点**（red を書く人向け。置き場所は `backend/tests/poller_tiers_test.rs`、HTTP の mock。tasks.yaml と goal.json は各テストの一時のプロジェクトの `.takt/` に置き、mock の状態ファイルとは別に書く。tasks.yaml は、mock の状態のタスクと同じ `(name, status)` の並びを、takt の形（`tasks:`、2 字下げの `- name:`、4 字下げの `status:`）で書く。mock の状態にゴールがあれば、同じ ID の `.takt/goals/<id>/goal.json` を置く（中身は空でよい。鍵は stat だけを見る）。どちらも規則 2 の確かめのため（写しが答えと違うと、鍵を使えず毎周期全部読みになる）。mock の状態でタスクの状態を変える・ゴールを足す・消す筋書きは、同じ周期に tasks.yaml とディレクトリも同じように直す。落ち着きの 2 秒は、試験の口 `with_key_settle(Duration)` で縮めてよい。省くのは要求のある周期の速い段の HTTP の読みだけなので、既存のテスト（要求を登録しないか、要求を登録する `poller_test.rs:3272-3451` はプロジェクトの無い設定）と E33〜E43 は変わらない。E33〜E43 の一時のプロジェクトにも、上と同じ写し（tasks.yaml と、mock のゴールと同じ ID の `.takt/goals/<id>/goal.json`）を置く（置かないと鍵を使えず、1 の決め方の 6 で毎周期全部読みになる。E39 だけは例外で、tasks.yaml を置かない）。ゴールの状態の変化は mock の状態だけで起こし、goal.json は書き直さない（goal.json の鍵は変わらない。E33〜E43 は写しと mock の食い違いに頼らない）。試験の口 `with_tasks_skip(false)` で tasks.yaml の省きだけを切る（E34 の回数を今の期待のまま数えるため）。省きと上げ方を確かめるのは E44〜E58）：

| ID | 性質 | 確かめ方 |
| --- | --- | --- |
| E44 | 速い段で、stat の鍵が同じで落ち着いていれば `takt_list_tasks` を呼ばず、採用したタスクは前回と同じ。全部読みでは鍵が同じでも呼ぶ（逃げ道）。要求なしの周期は毎回呼ぶ（今と同じ） | 例（mock の呼び出しの記録で数える） |
| E45 | 空の claim：同じ中身を rename で書き直す（inode と mtime が変わる）と、中身が同じなので呼ばない（`content_skipped`）。続けて 10 回書き直しても呼ばない | 例 |
| E46 | rename の書き込み（一時ファイル＋rename、中身が違う）の後の最初の速い段で呼び、新しいタスクを採用する。次の周期は（落ち着く前でも）中身が同じなので呼ばない（書き込み 1 回につき 1 回。軽1） | 例 |
| E47 | 同じ inode に中身を変えて上書きした後で呼ぶ。上書きの後に mtime を元の値へ戻しても（`File::set_modified`）、stat（ctime）が変わるので中身を読み、違うので呼ぶ | 例 |
| E48 | 読みの途中の書き込み：mock の `takt_list_tasks` を 2 ページにして 1 ページ目の後で tasks.yaml の中身を変えると、鍵を記録せず、次の速い段で呼ぶ。1 ページ目の後で同じ中身を書き直しただけなら記録する | 例（mock の `delayMs` と書き込みの合図） |
| E49 | ローカルの写しの確かめ：tasks.yaml の `(name, status)` の並びが mock の答えと違う（名前は同じで状態だけ違う場合を含む）か、`.takt/goals` の下のゴールの ID の集まりが mock の答えと違うと、鍵を記録せず毎周期呼ぶ（`local_mismatch`）。そのプロジェクトは速い段にせず毎周期全部読み（1 の決め方の 6）。tasks.yaml が無い・シンボリックリンク・ディレクトリのときも同じ。stdio のプロジェクトは毎周期全部読み（要求があっても `takt_list_goals` を毎周期呼ぶ） | 例 |
| E50 | 逃げ道：tasks.yaml を変えずに mock の状態だけを変えると、その変化は、前の全部読みの開始から `intervalSeconds` 以上たって始まる最初の周期（全部読み）を採用したときに現れ、それより前の速い段では現れない。時間切れの無い筋書きでは、その全部読みの開始は前の全部読みの開始から `intervalSeconds` に、直前の速い段の所要と実効間隔のうち長い方を足した時刻まで。時間切れを起こす筋書き（`delayMs` と `with_read_timeout`）では、全部読みの開始が詰まりの後の待ちの分だけ遅れ、変化は全部読みが採用された周期で現れる（`intervalSeconds` 以内には現れないことも確かめる） | 例（実時間。`intervalSeconds` を小さく。周期の行の時刻と `cycle_ms`・`full_projects` で、全部読みの開始と採用を数える） |
| E51 | 省いた周期で補助の読みが時間切れになると、同じ周期で `takt_list_tasks` を呼び（`forced_tasks`）、読めれば補助の読みは前回値へ縮退して採用する（プロジェクトは失敗にしない。省かなかった周期と同じ）。`takt_list_tasks` も時間切れなら、今と同じくプロジェクトの失敗で、snapshot も `last_read_at` も進まない。失敗が続いたときに応答なしへ移るまでの数（`connection_failure_count`・`connection_delay_seconds`）は、省かなかった周期と同じ | 例（`with_read_timeout(200ms)` と `delayMs`） |
| E52 | 省いた周期の実行中のタスクの `current_step` は、その周期の run の `meta.json` の `currentStep` | 例（保存場所の run を用意する。`poller_rebuild_tests.rs:235` の形） |
| E53 | 鍵は採用した snapshot と一緒にだけ進む：読み中の書き込みで捨てた周期（`read_result_is_stale`）と記録に失敗した周期の後は、次の周期で呼ぶ。`reset_project_baseline` の後も呼ぶ | 例（`poller_write_gate_tests.rs` の止め方） |
| E54 | 周期の行の `tasks_skipped`・`content_skipped`・`goals_upgraded`・`forced_tasks`・`local_mismatch` が `tool_timeouts` の後・`tools` の前にあり、`CYCLE_RE` と `parse_cycles` で読める | E42 に足す |
| E55 | goal.json の鍵：速い段の周期の前に goal.json を書く（中身を変えて rename）と、その周期をはじめから全部読みにし（`takt_list_goals` と通知を呼ぶ）、採用したゴールは新しい。tasks.yaml が同じなら `takt_list_tasks` は省いたまま。新しいゴールのディレクトリができたときも上げ、そのゴールの質問をその周期で読む（中5）。上げた周期で偽の `gh` が呼ばれ、自動終了の依頼も走る。上げた周期は `full_reads` を進めない（tasks.yaml を省いたとき）。goal.json が変わらない周期は上げない。記録が落ち着く前（書き込みから 2 秒未満に取った）でも、次の周期に goal.json の中身が同じなら上げ直さない（記録を今の鍵に替える）。stat が変わらず中身だけ違えば上げる。この入力は、ファイルシステムの上では作れない（`File::set_modified` で mtime を戻しても ctime が変わる）ので、試験の口 `with_file_key(fn)`（鍵を取る関数を差し替える）で `(dev, ino, size, mtime_ns, ctime_ns)` を記録と同じ値に固定し、goal.json の中身だけを書き換えて作る。対照として、鍵を固定したまま中身も同じなら上げないことを確かめる（中身の比べを消した実装では、前者で上がらず落ちる）。上げた周期で通知の読みが縮退したら、次の速い段でまた上げる | 例 |
| E56 | workflow の覚え：実行中の run が 1 本ある間、速い段では `takt_get_workflow` を呼ばない（前の周期の覚え）。全部読みでは呼ぶ | 例（mock の呼び出しの記録） |
| E57 | 停止：詰まりの後の待ち（4 の 2）の間に停止の合図が来たら、待ちの明けを待たずに抜ける。並べた流れ（`tokio::join!`）の途中で停止したとき、許可（`Semaphore`）が全部返る（敵対的な読みの軽4） | 例（`poller_stop.rs` の `stop_deadline_tests` の形、`start_paused`） |
| E58 | 上げた周期の `takt_list_goals` が失敗・時間切れになったとき、プロジェクトは失敗になり、次の速い段で同じ変化（ゴールに属すタスクの変化、goal.json の鍵の変化）を見てまた上げる（軽4） | 例 |

**Quint**：`poller-tiers` を作り直した（6）。tasks.yaml と goal.json の鍵で省く・上げる規則は `tasksFresh`・`goalsFresh`・`outsideBounded`・`tasksNotOverRead` が受け持つ。鍵とファイルの関係（書き込みが stat を変えること、粗い刻みでは変えないことがあること、空の claim は中身を変えないこと）は world の遷移で表した。ローカルの写しの確かめ（規則 2）と workflow の覚え（規則 10）は E49・E56 が受け持つ。

**大きさ**：5 のまま（9 の 14 ファイルに、本番 1（`read_keys.rs`）と、試験は既存の `poller_tiers_test.rs` に足すだけ）。

### PR 3：画面のレートの選択と、レートに従う取得（大きさ 8）

**マージの条件**：PR 1b の後の #130 の実測が「負荷の合格線」を満たしていること（外れたら、読みを減らす PR が先に入って満たしていること）。合格線で止めるのはこの PR だけ（決め 6。1 秒を利用者に出す所だから）。

- `src/state/refresh-rate.ts`：`parseStoredRefreshRate(value: unknown): RefreshRate`（4 つのどれかでなければ既定、例外を投げない）、`refreshRateLabel`、`REFRESH_RATE_STORAGE_KEY`、読み取りの遅さの判定 `readLag`（D6 の 3 つ目の通知。純粋関数）。
- 新規 `components/refresh-rate-provider.tsx`：`RefreshRateProvider`・`useRefreshRate()`（`refreshRate`・`ready`・`setRefreshRate`）。D10。`setRefreshRate` は state を変え、`localStorage.setItem` を試す（`SecurityError`・容量不足でも state は変える）。`storage` イベントで同じ origin の別のタブの変更を受ける。
- 新規 `components/page-visibility.ts`：`usePageVisible()`（D9。`useSyncExternalStore`、server snapshot は `true`）。
- 新規 `components/refresh-rate-select.tsx`：`<label for="refresh-rate">更新間隔</label>` と `<select id="refresh-rate">`。
- `app/layout.tsx`：`RefreshRateProvider` で `StateStreamProvider` を包む。
- `state-provider.tsx`：`screenId` と `nextAttempt`（D8）。`ready && visible` のときだけ `openStateStream({ url: "/api/state?refresh_ms=" + refreshRate, screenId, nextAttempt, … })`。依存は `[refreshRate, ready, visible]`。Context に `liveStateReceived: boolean`（SSE で一度でも状態を受けたか。必須の欄）を足し、`reduceLiveState`（`:65-80`）は `state` で `true`、`error` で前の値を保つ。
- `state-stream.ts`：`OpenStateStreamOptions` に `nextAttempt?: () => number`。渡されたらそれで URL を作る。`screenId` の解決は入口の 1 回のまま（D8）。`RECONNECT_MAX_DELAY_MS` を export する。
- `sidebar.tsx`・`live-sidebar.tsx`：「更新間隔」の節と D6 の通知（3 つ目の「読み取りに N 秒かかっています」を含む。`live-sidebar.tsx` は受信ごとに `readLag` を呼び、前の値を `useRef` に持つ）。`refreshRate?`・`appliedRefreshIntervalMs?`・`liveStateReceived?` は任意の prop で、渡さない既存のテストは今のまま。
- `polling.ts`：D11 の失敗の待ち。
- `live-task-detail.tsx`・`live-goal-detail.tsx`・`live-conversation.tsx`・`live-run-log.tsx`・`live-activity.tsx`・`live-run-detail.tsx`：`intervalMs = refreshRate`、effect の条件と依存に `ready`・`visible`（D10・D11）。会話の `setInterval` は `startPolling` に置き換える。
- `docs/requirements.md`：D12。
- 新規 e2e `e2e/tests/issue-40-refresh-rate.spec.ts`（E13〜E17）。この PR の時点では e2e の backend は 1 秒のまま。

### PR 4：e2e の既定を 30 秒にする（大きさ 2）

**受け入れの先頭**：既定 30 秒で `make e2e` を全部流し、落ちた spec から「1 秒が要る spec」を実測で決める。下の静的な一覧は予想で、実測が正とする。

- `e2e/support/stack.ts`：`StartStackOptions` に `intervalSeconds?: number`（既定 30）と `minReadIntervalMs?: number`（既定なし）を足し、`buildConfig` へ渡す。`stack.ts:308` の `intervalSeconds: 1` を `input.intervalSeconds` にする。
- `startStack` を直接呼ぶ 5 本（`decisions-layout`・`issue-311-confirm-dialogs`・`issue-315-narrow`・`overview-responsive`・`screenshot-states`）は、新しい口を渡さず既定を使う。
- `e2e/support/test.ts`：名前付きの stack（13・51・71・82 行の `twoProjectStack`・`longServerStack`・`longTitleStack`・`conversationStack`、103 行の `stack`、115 行の `isolatedStack`）は既定（30 秒）のまま。新しい fixture `fastPollIsolatedStack`（`startStack({ intervalSeconds: 1 })`）を足す。
- 実測で 1 秒が要ると決まった spec を `fastPollIsolatedStack` へ移し、理由をコメントに書く。
- E18 は**新しい spec ファイル** `e2e/tests/issue-40-default-interval.spec.ts` に置く（PR 3 の `issue-40-refresh-rate.spec.ts` を変えないので、PR 4 は PR 3 の spec の中身に依存しない）。

## 負荷の合格線（#130。PR 1b の後に測り、PR 3 で止める）

### 測り方

- PR 1b を本番へ展開した後、本番の設定（上の「本番の読み取りの実測」と同じ）のまま測る。backend は本番と同じ debug ビルド。
- **測る前に決めるもの**（3 回目の読みの M）
  - 対象のプロセス：takt-mcp の HTTP サーバーは、backend の設定の `mcpServers.<名前>.url` のポート（例の設定では `43117`）で待ち受けているプロセス（`lsof -nP -iTCP:<ポート> -sTCP:LISTEN -t`）。backend は設定の `listen`（無ければ `config.rs` の `DEFAULT_LISTEN`）のポートで待ち受けているプロセス（同じ `lsof`）。PID を記録に書く。
  - L4 で読むもの：区間の前に、5 つのプロジェクトの `/api/tasks/[project]` を 3 回ずつ読み、応答の p50 がいちばん遅いプロジェクトを選んで全区間で使う。run は、そのプロジェクトのいちばん新しい run の slug を 1 つ選んで全区間で使う。
- **区間**：1. 要求なし（基準）、2. 1 秒の要求 1 本、3. 1 秒の要求 3 本。それぞれ 10 分。
  - 要求は `curl -sN --max-time 600 -o /dev/null -w '%{size_download}\n' "http://127.0.0.1:3000/api/state?refresh_ms=1000&screen=<32 桁の 16 進>&attempt=1"` で出し、読み続ける（読まないと列が詰まり、寿命で要求が外れる）。区間 3 は `screen` を変えた `curl` を 3 本。`size_download` は L5 に使う。
- **順序（3 回目の読みの J）**：1 → 2 → 3 → 1 → 2 → 3 のように、区間を交互に **2 回以上** 繰り返す（合わせて 60 分以上）。takt のエージェントの負荷は時間で変わるので、区間をまたぐ比べ方（L2・L4）は同じ回の中の区間どうしで行い、**どの回でも満たすことを合格とする**。1 回でも外れれば不合格。
- **記録**（既存のものだけ）：backend のログの周期の行（`poller.rs:384-393` の「定期読み取りの1サイクルを終えました」。時刻・`cycle_ms`・`tool_calls`・道具ごとの内訳）、区間の始めと終わりの `ps -o time= -p <PID>`（backend と takt-mcp の HTTP サーバー）、L4 の応答時間、L5 の `size_download`。
- **L4 の読み方**：各区間で、10 秒ごとに次を 1 回ずつ読み、`curl -w '%{time_total}'` で応答時間を記録する（区間あたり各 60 本。p95 は上から 3 本目）。
  - `/api/tasks/[project]`（タスク詳細の読み。takt-mcp を読む）。
  - `/api/runs/[slug]/updates`（run 詳細のログの読み。今もある。`epoch`・`after` を付けない初回の形で読む。`route.ts` は両方無ければ位置なしとして受ける）。
  - `/api/runs/[slug]`（run 詳細の読み。PR 2a で入るので、PR 3 の前の測り直しから）。
  - run 詳細の 2 本のポーリングは今は 1 本にしない（決め 3。#80 の書き直しで扱う）ので、2 本とも L4 で見る。
- 結果は、回ごと・区間ごとに分位と本数を書く（本番の周期の裾は重く、最大 242 秒の周期がある）。
- **測り直し**：読みを減らす PR を入れたとき（入れたなら）と、PR 3 をマージする前（画面からの要求で。PR 2a の後なので `/api/runs/[slug]` も入る）。

### 合格線

| # | 何を | 合格線 | 理由 |
| --- | --- | --- | --- |
| L1 | **周期の間隔**：区間 2 の poller の周期の開始の間隔（周期の行の時刻から `cycle_ms` を引いた開始どうしの差） | p50 ≤ 1.5 秒、p95 ≤ 3 秒。区間 2 ごとに周期が 300 本以上。**300 本に届かなければ不合格**（10 分で 300 本は平均 2 秒以下の周期。届かないのは周期が遅いということなので、判定できないではなく外れとして扱う） | L1 が測るのは poller の周期の間隔だけ。SSE の画面の鮮度は、これに送信の間隔（`applied` 以下。1 秒の要求で 1 秒以下）と組み立て・送信・描画が足される（不変条件 9）。合格線の数値は決め 1 のまま。周期は休まず続けて回るので、間隔は `max(cycle_ms, 1 秒)` に近い |
| L2 | 読みがタブに比例しない：同じ回の区間 2 と区間 3 の 1 秒あたりの呼び出し数（周期の行の `tool_calls` の合計 ÷ 区間の秒数） | 差が 10% 以内。かつ、周期が重ならない：どの周期の開始（時刻 − `cycle_ms`）も、前の周期の行の時刻より後 | 設計の約束（poller は 1 つで、要求の最小値で読む。D16）。前の版の「1 秒あたりの呼び出し ≤ 1 周期の呼び出しの最大」は、ほぼいつも成り立ち、重ならないことの確かめにならなかったので、周期の行の開始と終わりを直接比べる形に替えた |
| L3 | CPU：区間 2 の 10 分（`ps -o time=` の差 ÷ 600 秒） | takt-mcp の HTTP サーバーが 1 コアの 50% 以下、backend が 1 コアの 10% 以下 | この Mac mini の主な仕事は takt のエージェントで、ダッシュボードの読み取りが使うのは半コアまでとした。今の 4.3%・0.5% のおよそ 10 倍・20 倍 |
| L4 | 詳細の読みが遅れない：同じ回の区間 2 と区間 1 の応答時間 p95 の比（`/api/tasks/[project]`、`/api/runs/[slug]/updates`、PR 2a の後は `/api/runs/[slug]`。それぞれで） | どれも 1.5 倍以下 | タスク詳細・ゴール詳細・会話・run 詳細は、要求のたびに読む。前の 3 つは同じ takt-mcp の HTTP サーバーを読み、run 詳細は backend の集計（D15）を読む。判断待ちの回答も同じサーバーへ書くので、本番で書き込みを測る代わりに L4 で見る |
| L5 | 送る大きさ：区間 2・3 の 1 接続あたり毎秒のバイト数（`size_download` ÷ 600 秒。SSE として Next が画面へ送る大きさ） | **合格線は置かず、値を記録する**（決め 4） | 要求のある接続には、変化が無くても間隔ごとに `DashboardState` 全体が届く。軽くするか（変化が無ければ送らない、`read_at` だけの軽いイベント）は、記録を見て別に決める（D7 の寿命の延ばし方と画面の見張りに触れるため） |

### 今の実測からの見込み

- L1 は外れる見込みが高い。1 秒の要求で周期は休まず回るが、1 周期の所要は p50 9.4 秒・p95 43 秒で、合格線の 6 倍以上。
- L3 は、今の読み方のままなら通る見込み（呼び出しは約 8.2 回/秒、今の約 9.5 倍。takt-mcp の CPU を線形に見積もると 1 コアの約 40%）。
- 読み方を変えずに周期を 1 秒にできたとしても、呼び出しは約 77 回/秒（今の約 90 倍）になり、L3 は外れる見積もり。**今の読み方（1 周期 77 回）では、L1 と L3 を同時に満たす周期は無い。**

### 外れたときにすること

**2026-11-29 の実測で外れた**（[#40 の記録](https://github.com/j5ik2o/takt-dash/issues/40#issuecomment-7249561447)）。細部は「変える場所」の「読みを減らす PR」の節にあり、そこで次の 1〜3 の前提を 2 つ直した（2 の鍵は一覧の更新時刻ではなく `notificationCount`。3 の効きは小さい）。

既定の 1 秒は変えない（受け入れ条件 1。決め 1）。PR 3 の前に「読みを減らす PR」（大きさ 5。「変える場所」の節）を入れ、L1〜L4 を満たすまで PR 3 をマージしない。PR 1b は戻さない（決め 6）。中身は道具ごとの内訳からの次の 1〜3（決め 1 で採った）：

1. 要求がある間に速く読むのは、変わりやすく画面の 1 秒に効く読みだけにする：`takt_list_tasks`（実行中の行）と判断待ちの 3 つ（`takt_list_goal_questions`・`takt_list_standalone_inquiries`・`takt_list_goal_registration_proposals`）。`takt_list_goals`・`takt_get_goal`（1 周期 36 回）は `intervalSeconds` のまま。
2. `takt_get_goal` を、一覧の更新時刻が変わったゴールだけにする（1 周期 21 回の差分読み）。
3. 1 プロジェクトの中の呼び出しを並べる（今は直列）。
4. `takt_list_tasks` は 1 回で最大 1.46 秒かかるので、1〜3 でも 1 周期は 1.5 秒を切らない見込みがある。そのときは、takt-mcp 側の変更（軽い「変化の有無」の道具など）を別の issue にし、受け入れ条件 4 の「おおむね1秒」の読み方は元帥経由でオーナーに仰ぐ（決め 1。takt-dash中将からオーナーには聞かない）。

## 状態と遷移

### 画面のレート

| 状態 | 値 | 遷移 |
| --- | --- | --- |
| 初期（SSR） | 既定、`ready = false` | 保存値を読まない。SSE もポーリングも始めない |
| 復元 | 4 つのどれか | effect で読み、検証し、`ready = true`。ここから最初の接続 |
| 利用者の選択 | 4 つのどれか | state と保存。SSE は同じ `screenId` の次の試行で開き直す。ポーリングは張り直す |
| 別のタブの選択（同じ origin） | 4 つのどれか | `storage` イベントで同じ値へ。開き直しは選択と同じ |
| hidden | 値は保つ | SSE を閉じ、ポーリングを止める |
| visible に戻る | 値は保つ | 次の試行で開き直し、ポーリングはすぐ取得 |
| 保存できない | 選んだ値（メモリだけ） | 例外を握りつぶして動く |

### backend の要求と読み取り

```
画面（ready かつ visible）
  → /api/state?refresh_ms=1000&screen=…&attempt=n（n は Provider の数え手）
  → Next の screen-streams（同じ画面の古い試行を閉じる）
  → WatchStateRequest { refresh_rate, screen, attempt }
  → watch_state：初期状態を送る → RefreshDemand.acquire（同じ画面の古い要求を置き換える。古い試行なら handler が Err(ABORTED) を返す）
  → 送信タスク：next_send で組み立て → 寿命と置き換えを確かめる → 送る（applied を入れる）→ touch（寿命を延ばす）
  → poller：effective = min(intervalSeconds, max(minReadIntervalMs, 期限前の要求の最小値))
  → 変化通知 → 送信タスクは dirty にするだけ
```

| 登録の状態 | 入る | 出る |
| --- | --- | --- |
| 無い | — | 初期送信の後の `acquire` で「ある」へ |
| ある（`deadline` を持つ） | `acquire`、`touch` で `deadline` を延ばす（期限の前だけ） | 接続の終わり（guard の `Drop`）、同じ画面の新しい試行による置き換え、寿命切れ（送信タスクも閉じる。組み立て中に切れたら組み立ての後に閉じる）。期限を過ぎてから外れるまでの間は、`effective` が数えない |

## 守る不変条件

1. **レートは 4 つのどれか**：画面の `refreshRate` は `RefreshRate` の 4 つのどれか。保存値が壊れていれば既定。backend が受けるのは 0 と 4 つだけ。BFF は不正な `refresh_ms` を要求なしにする。
2. **既定は 1 秒、再読み込み後も保つ**：保存値が無ければ既定。保存できた値は次の読み込みで戻る。復元は最初の接続より先。
3. **データ更新でページ全体を再取得しない**：SSE の受信で `router.refresh()` を呼ばない。ポーリングは対象の BFF だけを読む。
4. **要求のある接続は、その間隔に 1 回までしか送らない**：初期状態の後は、前の送信の完了から `applied` が過ぎるまで送らない。変化は合流させ、最後の状態を送る。
5. **要求の無い接続は今のまま**：変化をすぐ送り、変化が無くても 15 秒で再送する。`applied` は 0。
6. **poller は生きている要求の最小値で読む**：D16 の式。期限切れ・解放済み・置き換え済みの要求は入れない。要求が変わったら、残りの待ちを計算し直す。要求の最小値で読むのは速い段で、ゴールの一覧と通知は全部読み（前の全部読みの開始から `intervalSeconds` 以上、画面からの書き込みの後、goal.json やゴールに属すタスクの変化）で読む。takt-mcp の時間切れのあった周期の後は、終わりから `min(intervalSeconds, 5 秒 × 2^(n−1))` 待つ。要求が無いときは前の開始 + `intervalSeconds` より遅く始めない（読みを減らす PR。Quint `poller-tiers`）。
7. **要求は残らない**：接続の終わり・置き換え・寿命切れで外れる。寿命切れでは送信タスクも閉じる。古い guard の解放は新しい要求を消さない。画面の最新の試行は断られない。
8. **`applied` は予定した送信間隔**：要求のある接続が送る `applied` は、その送信で予定した `max(要求, 今の下限)`。実際の間隔はこれに組み立てと送信の時間が足される。下限を変えたら、次の送信から新しい値。0 は要求なし。寿命の切れた要求で `applied` を付けて送らない。
9. **1 秒の遅れの約束**：SSE の画面の遅れは「poller の周期の間隔＋送信の間隔（`applied` 以下）＋組み立て・送信・描画」。LAN で 1〜2 秒を目標にし（合格線ではない）、e2e は 3 秒以内で確かめる（E16）。本番で合格線を置くのは、このうち周期の間隔だけ（「負荷の合格線」の L1。p50 1.5 秒なら、送信の間隔の平均 0.5 秒を足しておよそ 2 秒）。周期の間隔 N が `2 × max(選んだ間隔, applied)` 以上になったら、画面が「読み取りに N 秒かかっています」と知らせる（D6）。ポーリングの画面は「選んだ間隔＋取得時間」。読み取りに 1 秒より長くかかれば、その分だけ遅れる（今の本番は p50 9.4 秒）。`gh` による人のマージ待ちの表示の補正と自動終了は、この約束に入らない（全部読みの周期だけ。読みを減らす PR）。ゴールの一覧・ゴールの行・判断待ちのマージ待ちは、goal.json の変化で上げるので約束に入る。
10. **取得は重ならず、失敗したら間隔を空ける**：D11。
11. **失敗しても内容を消さない**：直前の内容を残して通知を出し、次の成功で戻す（#309）。初回で内容が無ければ D13。
12. **見えていないタブは取得しない**：D9。
13. **LAN・VPN の使い方を壊さない**：Next の待ち受け（`0.0.0.0:3000`）・gRPC の待ち受け・認証・接続元の制限を変えない。新しい経路は同じ origin の HTTP だけで、ブラウザから backend へ直接つながない。
14. **保存データを変えない**：DB と保存形式を変えない。選択は `localStorage` だけ。

## テストにできる性質

| ID | 性質 | 確かめ方 | 置き場所 | PR |
| --- | --- | --- | --- | --- |
| E1 | 選択肢は `RefreshRate` の 4 つで、既定は 1 秒。保存値の検証。見張り 40 秒 > max(3 × 最大の選択肢, 15 秒) | 例 | `test/state/refresh-rate.test.ts` | 1b・3 |
| E2 | 復元が最初の接続より先（`ready` の前に EventSource もポーリングも作らない）。保存できない環境でも動く。`storage` イベント | 例 | `test/components/refresh-rate-provider.test.ts` | 3 |
| E3 | `select` の選択肢が 4 つ、既定が `1秒`、変更が state と保存へ | 例 | 同 | 3 |
| E4 | レート変更・hidden→visible・中の再接続・StrictMode の二重実行のどれでも、EventSource は 1 本だけで、同じ `screenId`（入口で 1 回だけ作ったもの）の試行番号が増え続ける | 例 | `test/components/live-provider-wiring.test.ts` | 3 |
| E5 | 状態を受けても再取得を促さない | 例 | `test/components/state-revalidation.test.ts`（置き換え） | 2b |
| E6 | プロジェクトは Provider の状態だけで更新される。初期の失敗も Context から描く | 例 | `test/components/live-projects.test.ts` | 2b |
| E7 | アクティビティは定期的に `/api/activity` だけを読む（RSC のページ全体を取り直さない）。初回失敗でも見出しと通知を出してポーリングし、成功で内容を出す | 例 | `test/components/live-activity.test.ts`、`test/api/activity-route.test.ts` | 2a |
| E8 | run 詳細は定期的に `/api/runs/[slug]`（詳細）と `/api/runs/[slug]/updates`（ログ。今のまま）を読み、サーバー名は layout の `GetOverview` の結果（Context）から引く。RSC のページ全体を取り直さない。ログを初期化しない。ポーリング中の 404 で止まる | 例 | `test/components/live-run-detail.test.ts`、`test/api/run-route.test.ts` | 2a |
| E9 | 前回の完了から次まで。失敗の待ちの列（D11）。abort 後 0 回 | 例 | `test/components/polling.test.ts` | 3 |
| E10 | `RefreshDemand`：最小値、置き換え、古い試行の拒否、解放、古い guard の解放が新しい要求を消さない、寿命（1 秒の要求で 15 秒、10 秒で 30 秒）、期限ちょうどの登録を `effective` が数えない、期限後の `touch` が `Err(Expired)` で延ばさない、下限 | 例（注入した `Instant`） | `backend/tests/refresh_demand_test.rs` | 1b |
| E11 | 1 秒の要求で、変化がなくても 1 秒ごとに送られ、`applied = 1000`。初期状態にも入る | 例（同じプロセスで `service.watch_state` を呼ぶ形は `watch_state_test.rs:299-330` と同じ。今の `watch_state_test.rs` は `tokio::time::pause` を使っていない（grep で 0 件）ので、`#[tokio::test(start_paused = true)]` か `pause()` を新しく入れる） | `backend/tests/watch_state_test.rs` | 1b |
| E12 | 要求なし（`WatchStateRequest::default()`）は今のまま：変化ですぐ送り、15 秒の再送、`applied = 0` | 例 | 同 | 1b |
| E13 | レートの選択が再読み込み後も残る | e2e | `e2e/tests/issue-40-refresh-rate.spec.ts` | 3 |
| E14 | 全ページで、状態の変更が再読み込みなしで現れる（同じ document の印） | e2e | 同、既存の flow | 2a・2b・3 |
| E15 | 入力値とスクロール位置が状態の更新の後も残る | e2e | 同 | 2b |
| E16 | 1 秒のとき、SSE の画面の変更が 3 秒以内に現れる（変化はタスクか質問で起こす。e2e の mock はゴールのファイルを書かないので、ゴールの状態の変化は goal.json の鍵で上がらない） | e2e | 同 | 3 |
| E17 | 5 秒にすると、ポーリングの要求の間隔が 5 秒になる（要求の時刻を数える） | e2e | 同 | 3 |
| E18 | e2e の backend の既定 30 秒のまま、画面の 1 秒の要求で 3 秒以内に変化が出る（変化はタスクか質問で起こす） | e2e | `e2e/tests/issue-40-default-interval.spec.ts`（新規、PR 4 だけで足す） | 4 |
| E19 | hidden では取得せず、visible ですぐ取得する。`usePageVisible` のサーバー描画は `true`（SSR で `document` を読まない） | 例（`visibilityState` を差し替え、`renderToStaticMarkup`） | `test/components/page-visibility.test.ts` | 3 |
| E20 | 通知：`applied` > 選択で「backend の下限」、要求したのに 0 で「対応していない」。初回の RSC の状態では出さない | 例 | `test/components/live-sidebar.test.ts` | 3 |
| E32 | 読み取りの遅さ（`readLag`）：N はプロジェクトごとの `lastReadAt` が進んだ間隔（受けた時刻どうしの差）の最大。`connected` が false のプロジェクトは数えない。`N ≥ 2 × max(選択, applied)` で出し、下回る間隔を 1 回受けたら消す。進まない間も経過で N が増える。全体の `readAt` だけが進んでも N は変わらない。`applied` が 0 か最初の受信の前は出さない。ストリームを開き直すと起点を捨て、開き直しの後の最初の受信では出さない（hidden の時間を N に入れない） | 例（受けた時刻を注入） | `test/state/refresh-rate.test.ts`、`test/components/live-sidebar.test.ts` | 3 |
| E21 | `applied` の真実性：`minReadIntervalMs = 3000` の設定で、1 秒を要求した接続の各状態の `applied = 3000`、連続する送信の間隔は 3 秒以上（`pause` の下では組み立てが 0 秒なので 3 秒ちょうど）。設定を書き換えて次の周期の後、`applied` と間隔が新しい値に変わる | 例（同じプロセスで Poller と `service.watch_state`、`pause`） | `backend/tests/watch_state_test.rs` | 1b |
| E22 | 寿命切れで送信タスクが閉じる：(1) 要求ありの接続でストリームを読まずに持ち続けると、列 1 件が埋まって送信が待ちに入り、15 秒（1 秒の要求）の後にストリームが終わり、登録が外れる。(2) 定期の組み立てを止めて寿命を越えるまで時刻を進めると、組み立ての後に送らずにストリームが終わり、登録が外れ、`effective` は `intervalSeconds` に戻る（`noSendAfterExpiry`） | 例（同じプロセスで `service.watch_state`。組み立ては `with_state_assembler`（PR 1b の `grpc/mod.rs`）で渡した止められる関数で止める。`pause`。h2 の窓は通らない） | 同 | 1b |
| E23 | `refresh_ms` の解析：4 つはそのまま。無い・空・`999`・`10001`・`1e3`・負・文字・繰り返しは要求なし（`refreshRate: 0`）。ticket が無ければ要求なし。`screen`・`attempt` が渡る | 例 | `test/api/state-route.test.ts` | 1b |
| E24 | poller の待ち：30 秒の待ちの途中で 1 秒の要求が来たら切り上げて読み、要求が消えたら 30 秒で待ち直す（`pollerNotLate` に対応）。待ちは `Instant` の時計で進む | 例（`pause`） | `backend/tests/poller_test.rs` | 1b |
| E25 | 置き換え：同じ画面の次の試行が登録されたら、古いストリームが終わる（`guard.superseded()`）。古い試行が後から来たら、`watch_state` の呼び出しそのものが `Err(ABORTED)` を返し（handler は止まらない）、登録は新しいまま | 例 | `backend/tests/watch_state_test.rs` | 1b |
| E26 | 初期の組み立てが寿命より長くても（`with_state_assembler` の関数で組み立てを止めて時刻を進める）、最初の送信の前に寿命は切れず、送った後に登録される（`noExpiryBeforeFirstSend`） | 例（`pause`） | 同 | 1b |
| E27 | 設定の読み込みに失敗した周期は、前に読めた下限のままで、待ちは `effective` を通る | 例 | `backend/tests/poller_test.rs` | 1b |
| E28 | `minReadIntervalMs` の既定 1000、範囲 1000〜10000、外れは `ConfigError::Invalid`、例の設定を読める | 例 | `backend/tests/config_test.rs` | 1b |
| E29 | 遅れ：1 秒の要求のストリームを 4 秒ごとにしか読まない（送信が毎回 4 秒待たされる）と、寿命（15 秒）は切れず、ストリームは続き、登録は残る。読むのを 16 秒止めると切れる | 例（`pause`、読み手を遅らせる） | `backend/tests/watch_state_test.rs` | 1b |
| E30 | `restoreDashboardState` と `dashboardStateFromProto` が `appliedRefreshIntervalMs` を返す。無ければ 0 | 例 | `test/state/restore-state.test.ts` | 1a |
| E31 | `/api/activity`・`/api/runs/[slug]` は `dynamic = "force-dynamic"` を export し、成功も失敗も `Cache-Control: no-store` で返す | 例 | `test/api/activity-route.test.ts`、`test/api/run-route.test.ts` | 2a |
| P1 | `parseStoredRefreshRate` と `parseRefreshRateParam` はどんな入力でも例外を投げない。前者は 4 つのどれか、後者は 4 つのどれかか `UNSPECIFIED` を返す | PBT | `test/state/refresh-rate.test.ts` | 1b・3 |
| P2 | 任意の acquire・drop・置き換え・touch・時刻の列で、`effective` は D16 の式（期限前の登録だけ）で、登録を置き換えるのは同じ画面のもっと新しい試行だけ、古い guard の drop は新しい登録を消さない、期限後の touch は延ばさない | PBT | `backend/tests/refresh_demand_test.rs` | 1b |
| P3 | 任意の変化の到着と時刻の列で、`send_schedule` は間隔より速く送らず、最後の変化を落とさない | PBT | `backend/src/grpc` の `send_schedule` | 1b |
| P4 | 任意の取得完了・失敗・abort・レート変更の列で、取得は重ならず、待ちは D11 の列で、abort 後 0 回 | PBT | `test/components/polling.test.ts` | 3 |
| P5 | 任意のベース URL に `refresh_ms` と ticket を足しても両方が残る | PBT | `test/support/stream-url.ts` の拡張 | 3 |
| P6 | 任意の開き直しの列（レート変更・hidden・visible・中の再接続）で、`nextAttempt` が出す番号は狭義に増え、`screenId` は 1 つのまま | PBT | `test/components/state-stream.test.ts` | 3 |

PBT は既存の frontend と同じく、シード固定の PRNG で操作列を作る。backend は `proptest`（既存の使い方に合わせる）。

### テストにできない・しにくいところ

| # | 箇所 | どう扱うか |
| --- | --- | --- |
| 1 | TTL の値 | `max(3 × applied, 15 秒)` に決めた（D7）。時刻を引数で受けるので E10・P2 で、遅れの許し方は E29 と Quint の `delayedSendsKeepDemandTest` で確かめる |
| 2 | 寿命切れで送信タスクを閉じるか | E22 で、同じプロセスの呼び出しを読まずに列を埋めて、また組み立てを止めて確かめる。h2 の窓が埋まるまでの遅れ（実際のネットワーク越し）はテストしない。窓は送信の待ちを遅らせるだけで、待ちに入った後の寿命切れの扱いは同じ |
| 3 | `applied` の真実性 | E21（設定 → 予定の送信間隔 → `applied`）と E20（`applied` → 通知）。両者をつなぐのは `DashboardState` の値だけなので、間は型で保つ。データの新しさ（周期の所要）は `applied` では保たない（D6、L1） |
| 4 | 15 秒と `applied` の矛盾 | 要求なしは 0 と決めて消えた（D6）。E12 |
| 5 | frontend と Rust の定数の一致を 1 本で | 数値は proto だけに置き、両側は生成物を使う（D5）。`make proto-check` が生成物を守る。40 秒との関係だけは両側に 1 本ずつ（数値の置き場所） |
| 6 | origin ごとの `localStorage` | Playwright の 1 つのコンテキストでは別 origin を作れない。単体テスト（E2）で「キーは origin に依存しない 1 つ」を確かめ、origin ごとに分かれるのはブラウザの仕様として扱う。e2e では同じ origin の再読み込み（E13）だけ |
| 7 | hidden の実際の挙動（タイマーの抑制、EventSource の停止） | 単体テスト（E19）で `visibilitychange` への反応を確かめる。実ブラウザのタイマーの抑制はテストしない。抑制されても、visible に戻った時点で開き直してすぐ取得するので、遅れは戻った時点で消える |
| 8 | 1 秒で 1 秒 | 約束を書き分けた（不変条件 9）。e2e は SSE の画面を 3 秒以内、ポーリングの画面は要求の間隔（E17）で見る。本番の鮮度は L1 で測る |
| 9 | 本番の負荷 | 「負荷の合格線」の L1〜L4 を本番で測り、L5 を記録する。自動の試験にはしない（本番の takt-mcp と、takt のエージェントの負荷に依存するため） |
| 10 | 試行番号の単調性 | D8 の決定と Quint（`latestNeverRejected`、`resetAttemptsRejectsLatestTest`）、E4、P6 |
| 11 | 既存テストの更新 | 下の表 |

## 既存テストで変わるもの

弱めずに直す。「変えない」ものは理由を書く。型で落ちるものは捨てる worktree の `tsc`・`cargo check --tests` で全部を出した。実行時に落ちるもの（ローダーを Provider の外で描くテスト）は、`grep -rn "ProjectsLoader\|ActivityLoader\|RunDetailLoader" frontend/web/test` の結果を全部並べた。

| テスト | 今の期待 | 直し方 | PR |
| --- | --- | --- | --- |
| `backend/tests/watch_state_test.rs` の `WatchStateRequest {}`（58・99・130・163・217・260・311・347・376・443・503 行）、`build_info_test.rs:119`、`write_grpc_test.rs:792` | 要求なしの購読 | 欄が増えると構造体の literal は通らないので `WatchStateRequest::default()` にする。意味は同じ（要求なし）。期待は変えない | 1a |
| `frontend/cli/src/tests/fixtures.rs:32`（`sample_overview`）、`frontend/cli/src/write_command_tests.rs:755`（`pending_state`） | ダミーの概要と判断待ちの状態の `DashboardState` literal | `applied_refresh_interval_ms: 0` を足す（欄が増えると literal は通らない。E0063）。値は「要求なし」で、CLI の期待は変えない | 1a |
| `test/state/restore-state.test.ts:132` | JSON と proto の 2 経路が同じ | 変えない（両方に `appliedRefreshIntervalMs` が増える）。E30 を足す | 1a |
| `backend/tests/watch_state_test.rs:301`、`tests/grpc_harness/mod.rs:456` | `ServiceDeps` の literal | `refresh_demand: RefreshDemand::new()` を足す。期待は変えない | 1b |
| `test/api/state-route.test.ts` | `watchState()` を引数なしで呼ぶ | 引数なしの `/api/state` で `watchState` に `{ refreshRate: 0 }`（要求なし）が渡ることを期待に足す。既存の付け替え・204 の期待は変えない | 1b |
| `test/components/activity-content.test.ts:30,60`、`issue-315-activity-days.test.ts:99`、`test/pages/issue-315-wording.test.ts:590`、`issue-317-a11y.test.ts:52` | `ActivityContent` に proto の状態 | `dashboardStateFromProto(createDashboardState())` を渡す（D18）。期待は変えない | 2a |
| `test/pages/unavailable.test.ts:47`（アクティビティ）、`:58`・`:91`（run 詳細） | ローダー単体の HTML に不通の旨 | D14 の描画の関数で描く。期待（不通の旨、設定の案内を出さない）は変えない | 2a |
| `test/pages/run-detail.test.ts:41`（`renderRunDetail` の補助。`:45-165` の 9 本が使う） | ローダー単体の HTML | 同じく D14 の関数で描く。`:40` の「page は `RunDetailLoader` に params を渡す」は変えない。404 の 2 本（`:151`・`:165`）は描く前に `notFound()` に届くので期待は同じ | 2a |
| `test/pages/issue-315-wording.test.ts:435-436`（D16 の 2 本、`:438`・`:451`） | ローダー単体で、概要から引いたサーバー名を出す。概要が NOT_FOUND なら ID で代える | D14 の関数で描く（関数は layout と同じ `loadServerState()` を通すので、概要の失敗は空の状態になる）。サーバー名は Context から引くので、期待（表示名、失敗なら ID）は同じ | 2a |
| `test/pages/disconnected-keeps-content.test.ts:90-97`（アクティビティ・run 詳細の前の内容を残す）、`:137`・`:143`、`:222-246`（切断中は読めた時刻を出す）、`:248-273`（run 詳細は接続中と切断中で内容を同じ位置に同じ型で） | ローダー単体の HTML | D14 の関数で描く。期待（バナー・見出し・前の内容・バナーが上・読めた時刻）は変えない。`:248-273` は、ローダーの返す要素がどちらも `LiveRunDetail` であること、`LiveRunDetail` を描いた HTML で内容の区画が同じ位置にあることの 2 つに分ける（React が状態を保つ条件は「同じ位置に同じ型」なので、確かめる性質は同じ） | 2a |
| `test/pages/state-sharing.test.ts:52-66` | `ActivityLoader` 単体で `["GetOverview","GetActivity"]`（`:65`） | `["GetActivity"]` に。サーバー名（`Mac mini`）は D14 の関数の中で描いて確かめる | 2a |
| `e2e/tests/flow-9-run-detail-live-log.spec.ts:78` | `rsc: 1` の応答（`router.refresh`）を待つ | `/api/runs/[slug]` の応答を待つ形にし、毎回の応答でログの積んだ行が残ることを確かめる | 2a |
| `test/components/state-revalidation.test.ts:51`「受信のたびに再取得を促す」 | `revalidate` が受信ごとに呼ばれる | 「受信しても再取得を促さず、状態を適用する」に置き換える（E5）。受信が状態に反映されることの確かめは残す | 2b |
| 同 `:73`「切断時は再取得を促さず再接続する」 | 切断で `revalidate` なし | `revalidate` の口が無くなるので、再接続の確かめだけを残す | 2b |
| `test/components/live-provider-wiring.test.ts:736-763` | 受信で `revalidate` が 1 回 | 受信で Context の状態が変わり、`router` に触れない、に置き換える | 2b |
| 同 `:808-836` | 再描画で effect が再実行されない（`revalidate` の同一性） | 「依存が変わらない再描画では開き直さない」に置き換える（2b では依存が空、PR 3 で `refreshRate`・`ready`・`visible`） | 2b・3 |
| `test/components/state-stream.test.ts`（2b の時点） | — | 変えない。`createStateHandlers` も `revalidate` も使っていない（`grep -rln "StateStreamProviderWithRefresh\|revalidate\|router.refresh" frontend/web/test e2e/tests` の結果は `state-revalidation`・`live-provider-wiring`・flow-9・issue-430 の 4 本だけで、どれもこの表にある） | — |
| `test/pages/state-sharing.test.ts:32-46` | `ProjectsLoader` 単体で `["GetOverview"]`（`:46`） | ローダーは RPC を出さないので `[]` に。内容（`corporate-site`・`run-aaa`・`判断待ち`）は `RootLayout` の中で描いて確かめる（layout の 1 回の `GetOverview` で描けることの確かめになる） | 2b |
| 同 `:71-85`（同じクライアントの再利用） | `ProjectsLoader` を 2 回で `["GetOverview","GetOverview"]`（`:85`） | RPC を出す `ActivityLoader` を 2 回呼び、`["GetActivity","GetActivity"]` と同じクライアントを確かめる（確かめる性質は同じ） | 2b |
| `test/pages/navigation.test.ts:150`、`issue-317-a11y.test.ts:49` | `ProjectsContent` に proto の状態 | `dashboardStateFromProto(...)` を渡す（D18）。期待は変えない | 2b |
| `test/pages/unavailable.test.ts:52`・`:116`、`disconnected-keeps-content.test.ts:83` | `ProjectsLoader` 単体の HTML | D14 の関数か `RootLayout` の中で描く。期待は変えない | 2b |
| `test/pages/timing-wiring.test.ts:56-69` | `layout` は `rpcs=GetOverview`、`/projects` は `rpcs=`、`/activity` は `rpcs=GetActivity` | 変えない。ローダーを呼ぶだけで描かないので Provider は要らない。ローダーに `measurePage` を残し、`/activity` は `GetActivity` だけを読むので同じ行が出る | — |
| `e2e/tests/issue-430-error-reload.spec.ts` | 「状態ストリームの受信で `router.refresh` が走る」前提のコメント | コメントを直す。ボタンの再取得の確かめはそのまま | 2b |
| `test/components/live-provider-wiring.test.ts:78-82`・`:99-105`、`test/components/state-stream.test.ts:355` | Context の値の literal | 必須の `liveStateReceived` を足す（`connected()` は `true`、切断の初期値は `false`）。期待は変えない | 3 |
| `test/components/live-provider-wiring.test.ts:841-` | `revalidate` が変わると 1 本だけ開き直す | 「レートが変わると 1 本だけ開き直し、試行番号が増える」に置き換える（E4） | 3 |
| `test/components/state-stream.test.ts` | — | `nextAttempt` を渡したときの番号と、`screenId` が 1 つのままであることを足す（P6） | 3 |
| `test/components/polling.test.ts` | 固定間隔、失敗でも同じ間隔 | 失敗の待ちの期待を D11 に直す。重ならない・abort の期待は変えない | 3 |
| `test/components/live-sidebar.test.ts`・`sidebar.test.ts` | 更新間隔の節なし | 任意 prop なので既存の期待は変えない。E3・E20 を足す | 3 |
| `test/components/run-log-updates.test.ts` | — | 変えない（`startRunLogUpdates` の口を変えないため。D11） | — |
| `backend/tests/poller_test.rs:2541-2620`、`backend/src/poller_rebuild_tests.rs:689,789`（`run_until_stopped` を回す試験） | 最初の周期の後に停止の合図で戻る | 変えない。実時間で動き、待ちは停止の合図で切り上がるので、待ちの時計を `Instant` に替えても（D17）進み方は変わらない。`Poller::new` は要求なしの `RefreshDemand` を持つので、待ちは今と同じ `intervalSeconds` | — |
| page を描くテスト（`design.test.ts`・`preview-truncation.test.ts`・`projects-issue78.test.ts`・`pages.test.ts`） | page に proto の状態 | 変えない（page の中で変換する。D18） | — |
| `e2e/support/stack.ts:308` | `intervalSeconds: 1` 固定 | PR 4 で口にする | 4 |

## e2e の既定を 30 秒にする（PR 4）

- 判断の基準：**画面が要求を出していない間（ページを開く前、SSE が切れている間）に、poller の読み取りで起きる変化を待つ spec は 1 秒が要る**。ページを開いて待つ spec は、画面の 1 秒の要求で poller が 1 秒になるので 30 秒の既定でよい。ただし、ゴールの状態の変化（ゴールの一覧・マージ待ち）を待つ spec は、読みを減らす PR の後は `intervalSeconds` ごとにしか読まないので、ページを開いていても 1 秒が要る（`fastPollIsolatedStack`）。
- 手順：PR 4 の受け入れの先頭で、既定 30 秒の `make e2e` を全部流す。落ちた spec を、機能の誤り（画面の要求で poller が速くならない）か、要求の無い間の読み取りに頼る spec かに分け、後者だけを `fastPollIsolatedStack` へ移し、理由をコメントに書く。
- 静的に読んだ予想（実測が正）：

| spec | 理由 | 予想 |
| --- | --- | --- |
| `issue-317-layout.spec.ts:92-135`（1280px の種類の列） | `goto` の前に状態ファイルへ通知を足し、アクティビティに poller が記録した出来事を待つ | `fastPollIsolatedStack` |
| `issue-329-kind-column.spec.ts:16-59` | 同じ（`goto` の前に状態を書く） | `fastPollIsolatedStack` |
| `flow-6-unavailable.spec.ts` | 1 本目はページを開いたまま mock を止める（要求あり）。2 本目は backend を止める（poller と無関係） | 既定のまま |
| `flow-7-delay-recovery.spec.ts` | ページを開いたまま遅延を入れる（要求あり） | 既定のまま |
| `issue-307-disconnected-decisions.spec.ts` | 切断中は SSE が無く要求も無い。回復の判定は画面の再接続に依存 | 既定のまま（落ちたら `fastPollIsolatedStack`） |
| `issue-383-half-open-sse.spec.ts`・`issue-385-abandoned-sse.spec.ts` | SSE の切断と再接続。要求ありの接続は 1 秒で送るので、無音の時間は今より短い | 既定のまま |
| `decisions-layout`・`issue-311-confirm-dialogs`・`issue-315-narrow`・`overview-responsive`・`screenshot-states` | `startStack` を直接呼ぶ。状態は `mockState` で起動前に置き、起動直後の 1 回目の読み取りで足りる | `startStack` の既定（30 秒）のまま |
| ほかの 16 本 | ページを開いてから待つか、状態を変えない | 既定のまま |

## 壊しうる入力

| 入力・状況 | 期待する振る舞い |
| --- | --- |
| `localStorage` が無い・読めない・書けない | 例外を握りつぶし、メモリの値で動く |
| 保存値が `""`・`"0"`・`"1001"`・`"1e3"`・`"NaN"`・`"１０秒"`・巨大な文字列 | 既定に戻す。例外を投げない |
| `refresh_ms` が無い・空・負・小数・`999`・`10001`・`1e3`・繰り返し | すべて要求なし。SSE を止めない（E23） |
| backend に未知の `refresh_rate`・不正な `screen`・0 の `attempt` | `INVALID_ARGUMENT`。BFF からは作らない |
| `minReadIntervalMs` が要求より大きい（例：5 秒） | 送信と poller は 5 秒、`applied = 5000`、画面に D6 の通知 |
| 運用中に `minReadIntervalMs` を変える | 次の poller の周期の後の最初の送信から新しい値（D6、E21） |
| `intervalSeconds` が下限より短い（例：2 秒、下限 3 秒） | poller は 2 秒、接続は 3 秒で送る（D16） |
| 古い backend（`applied` を返さない） | 最初の SSE の受信の後に「対応していません」と知らせる。接続は今の送り方で続く |
| 古い画面の JavaScript（`refresh_ms` を付けない） | 要求なしで今のまま |
| レートを 1→10→1 と素早く変える | そのたびに次の試行で開き直し、古い接続は Next と backend で置き換わる。断られるのは古い試行だけ（D8） |
| 同じ origin の複数タブ | `storage` で同じ値にそろう。backend は画面ごとに要求を持ち、最小値で読む。読み取りの回数はタブの数に比例しない（L2） |
| Next が gRPC を読まない（Next のプロセスやイベントループが止まる、h2 の窓が埋まる） | 列 1 件と h2 の窓が埋まってから寿命（1 秒の要求で 15 秒）で切れ、送信タスクが閉じ、画面は再接続する（D7 の 1。ログは `reason=expired_send_queue`） |
| 画面と Next の間だけが遅い・半開き | Next の中継が読み続けるので backend の寿命は切れない。画面が生きていれば 40 秒の見張りで開き直し、新しい試行が古い要求を置き換える（D7・D8） |
| Next の読みが毎回 4 秒遅れる | 寿命 15 秒の中なので要求は残り、送信は遅れたまま続く（E29） |
| 初期の組み立てが遅い | 要求は初期送信の後に登録するので寿命は切れない（D7） |
| 定期の組み立てが寿命より長い | 期限を過ぎた要求は poller が数えず、組み立ての後に送らずに閉じ、画面は再接続する（D7 の 2、E22。ログは `reason=expired_after_assembly`） |
| タブを閉じる・VPN が切れる | 閉じれば `sender.closed()` で外れる。届かない半開きは D7 の「寿命で捕まえられないもの」 |
| 取得がレートより遅い・失敗が続く | D11 |
| 読み取りの 1 周期が要求の間隔より長い（今の本番） | poller は休まずに続けて回る。鮮度は周期の所要で決まる（L1）。画面は「読み取りに N 秒かかっています」を出す（D6、決め 2）。合格線を外れたら読みを減らす PR（決め 1） |
| run が消える（404） | D13 |
| アクティビティの応答が壊れた JSON | 取得の失敗として扱い、直前の内容を残す |
| `intervalSeconds` が 1 秒・30 秒・大きい値 | D16 の式。0 は今のとおり設定エラー |

## 影響

- **上流（takt、takt-mcp）**：変えない。takt の読み取りは、画面が開いて見えている間だけ増える。画面が無いとき・すべて hidden のときは `intervalSeconds`（既定 30 秒、本番は 90 秒）。読みを減らす PR の通知の差分読みは、takt の通知が追記だけであること（`appendGoalNotification`）と、`takt_list_goals` が `notificationCount` を返すことに頼る。takt がどちらかを変えたら、件数の無い応答は毎回読むので壊れないが、件数を残したまま通知を書き換えるようになると取りこぼす。`takt_list_tasks` を鍵で省く読み（読みを減らす PR の 10）は、takt-dash が使う `takt_list_tasks` の欄が tasks.yaml だけから作られること（`currentStep` は除く）と、takt が tasks.yaml を一時ファイル＋rename で書くこと（`writeAtomic`）に頼る。takt が tasks.yaml の外から作る欄を足し、takt-dash がそれを使うようになったら、その欄は省きの外にする（10 の欄の表）。どちらが崩れても、見落としは次の全部読み（前の全部読みの開始から `intervalSeconds` 以上たって始まり、所要と詰まりの後の待ちの分だけ遅れる。10 の規則 1）が採用されたときに直る。goal.json の鍵で上げる読み（1）は、takt がゴールを `GoalStore`（`.takt/goals/<id>/goal.json`）にだけ書き、takt-dash が使うゴールの欄がそこから作られることに頼る。takt の先端には、tasks.yaml を `<globalConfig>/state/projects/<stateId>/tasks.yaml` に置く名前空間がある（`src/core/execution/locations.ts`。今の `TaskStore` は `<cwd>/.takt/tasks.yaml` のまま）。takt がそちらへ移ると、鍵は見るファイルを失い、省かなくなるだけ（安全な向き。敵対的な読みの軽6）。鍵で省く・上げる読みは、HTTP の接続先の takt-mcp が backend と同じ機械の同じファイルを読むことにも頼る。`ssh -L` のポート転送やコンテナの takt-mcp は `127.0.0.1` に見えるので、型では言えない。backend は鍵を記録するたびに、ローカルの tasks.yaml のタスク名の並びと takt の答えを比べ、違えば省かない（10 の規則 2。敵対的な読みの中10）。名前の並びまで同じ別の写しは見分けられない（そのときも全部読みで直る）。
- **保存データ**：なし。
- **公開 API**：先頭の表のとおり。CLI は変えない。
- **守りの仕組み**：先頭の表のとおり。
- **LAN・VPN（`0.0.0.0:3000`）**：待ち受け・ポート・認証・接続元の制限を変えない。
- **負荷**：
  - `router.refresh()` をやめるので、SSE の受信ごとのページ全体の RSC 再取得（layout の `GetOverview` を含む）が無くなる。
  - poller は、どれかの画面が 1 秒を求めている間、全プロジェクトの速い段（タスク・判断待ち・run・登録案）を 1 秒（または下限）で読み、ゴールの一覧と通知は全部読み（期限・書き込みの後・goal.json やゴールに属すタスクの変化）で読む（読みを減らす PR）。tasks.yaml の中身が変わらない周期は `takt_list_tasks` を省く。周期が 1 秒より長ければ休まずに回る。takt-mcp の時間切れの後は待つ。読み取りの回数はタブの数によらず 1 つ。
  - タブの数だけ増えるもの（見えているタブ N 枚）：要求のある WatchState の組み立て（各タブに毎秒 1 回、ストアから）と SSE の送信、ポーリングの画面の BFF の要求（アクティビティは毎秒 `GetActivity` の 7 日分の集計、run 詳細は毎秒 `GetRunDetail` の組み立て）。N は端末ごとの見えているタブの数で、hidden は 0。
  - #130 の実測は、その経路が入る PR の受け入れに入れる。
    - PR 1b：「負荷の合格線」の L1〜L4（数値の合格線）と L5（記録）。外れてもマージしてよく、止めるのは PR 3（決め 6）。
    - PR 2a：`/api/activity` と `/api/runs/[slug]` の 1 秒のポーリング。`GetActivity` と `GetRunDetail` の所要時間と 1 分あたりの回数。2a の間は、SSE の受信ごとの `router.refresh()` による RSC の読み直し（`ActivityLoader` の `GetActivity`、`RunDetailLoader` の `GetRunDetail`）と 1 秒のポーリングが重なり、同じ RPC が一時的に増える（2b で前者が消える）。測るときはこの 2 つを分けて数え（backend のログの RPC と、Next の `measurePage` の行）、2b の後にもう一度数えて前者が消えたことを確かめる。
    - PR 2b：`router.refresh()` をやめる前後の RSC の要求数。
    - 読みを減らす PR（入れたなら）：L1〜L5 を測り直す。
    - PR 3：見えているタブ 1 枚と 3 枚で、WatchState の組み立ての回数と送信の大きさ。L1〜L5 をもう一度測る（画面からの要求で）。

## Quint

### 置き場所と範囲

- 置き場所：**`specs/quint/refresh-demand/`**。`refreshDemand.qnt`（状態機械）、`refreshDemand_test.qnt`（21 件のテスト）、`README.md`（実行の記録）、`mutants.sh`（変異を流し直す道具。下の (a)）。`specs/quint/ci-specs.json` に登録したので、CI の `quint` ジョブが `typecheck`・`test`・`quint run --main=fixed --invariant=safety --max-steps=150 --max-samples=10000` を流す。`mutants.sh` は CI に載せず、仕様を直したときに手元で流す（`review-thread-ack/mutants.sh` と同じ扱い）。
- `state-stream-relay` に足さなかった理由：あちらは Next の中継（`route.ts`）の状態機械で、この仕様は backend の登録簿と poller と画面の試行番号の組み合わせ。マニフェストは仕様ごとに不変条件と実行条件を持つので、分けたほうが CI の記録が読める。
- 範囲：登録簿（登録・置き換え・古い試行の拒否・解放・寿命）、送信の間隔と `applied`、定期の組み立ての時間と、その後の寿命の確かめ、poller の待ちと実効間隔（期限前の要求だけを数える。`intervalSeconds` の変更を含む）、画面の試行番号。変化の合流と送信スケジュールの細部は P3、要求なしの接続は E12 が受け持つ。
- 時計は注入した `now`（1 目盛り = 1 秒）だけ。期限は素通りできない（`tick` は最も近い期限で止まる）。ただし定期の組み立て中の接続の寿命は、その送信タスクが `select!` の外にいるので時計が越えられる（D7）。

### 3 回目の読みで変えたこと（指摘 N・O）

- モデル（`refreshDemand.qnt`・`refreshDemand_test.qnt`）は変えていない。
- 手数を 100 から 150 にした（CI の `max_steps` も）。100 手では `witnessExpiredAfterAssembly` が 0.87% で、手数を増やした理由の「1% を切らない」を満たしていなかった（N）。150 手では最も薄い跡も 2% を超える（下の (b)）。`fixed` の 10,000 サンプルは手元で約 7 秒（100 手で約 6 秒）。
- 変異を流し直す `mutants.sh` を足した（O）。(a) の表は、この道具の `--matrix`（110 回）で 150 手で取り直した。
- (c) の表の `isStale`・`Rejected` の行を、handler が `Err(Status::aborted)` を返す形（B）に直し、組み立てを止める試験の口（C）を書いた。

### 2 回目の読みで変えたこと（指摘 5・16・18・19）

- 寿命を `max(3 × applied, 15)` にした（`TTL_MIN = 15`）。
- `effective` を「期限が `now` より後の登録だけを数える」にした（D16。前の版は期限切れの登録も数えていた）。
- 定期の送信を `beginSend`（組み立てを始める）と `deliver`（組み立ての後に寿命を確かめて送る）の 2 つに分けた。組み立て中は `expire` が起きず、その接続の寿命の期限で時計が止まらない。定数 `CHECK_AFTER_ASSEMBLY` と、それを外した変異 `noPostAssemblyCheck`、不変条件 `noSendAfterExpiry` を足した。`noOverdueEntry` は「期限を過ぎた登録が残るのは、その送信タスクが組み立て中の間だけ」に言い直した。
- `intervalSeconds` を変数 `configInterval`（2 秒・30 秒）にし、`configChange` が下限と一緒に変える。下限より短い設定（2 秒 < 3 秒・10 秒）を表す。
- 誰も増やさない欄 `Fired.clientClose` を消した。
- 1 秒の要求があると `tick` は 1 秒ずつしか進まないので、寿命 15 秒に届くには約 30 ステップかかる。60 ステップでは寿命切れの跡が 1% を切ったので、CI の `max_steps` を 100 にした（3 回目の読みで 150 にした。上）。

### 確かめたこと（quint 0.32.0、`quint-modeling` の見直しの手順）

`quint typecheck` は 2 ファイルともエラーなし。`quint test` は 21 件すべて成功。`bash scripts/quint-check-specs.sh` は全仕様で成功（終了コード 0）。そのうえで、Quint が通ったことだけを根拠にしないよう、次の 4 つを確かめ直した。

#### 見直しの手順の報告（`quint-modeling` の review.md）

```
── Spec review: specs/quint/refresh-demand/refreshDemand.qnt ──
Structural
  guarded actions               ⚠ arrive・initialSend・deliver は、登録するか・断るか・閉じるかの分岐を
                                  action の中に持つ（register・isStale・dropGuard は pure def。分岐を
                                  別 action に分けると、同じ状態から両方が選べてしまい、実装の 1 本の
                                  if と合わなくなるため残した）
  enums over strings            ✓ Phase・CloseReason は和型
  record grouping               ✓ Conn・Entry・Client・Fired（Fired の欄は 14 の遷移と 1 対 1。
                                  誰も増やさない欄は無い）
  witnesses present & per-action✓ 14 の遷移すべてに firedX、意味のある到達 8
  right abstraction             ✓ 識別子は整数、時刻は秒の整数、直列化・再試行の詳細なし
  non-trivial invariants        ✓ 10 とも var を参照し、どれも変異で違反する（(a)）
Runtime
  init assigns all vars         ✓
  var assignment per action     ✓ どの action も全 var を代入する（typecheck と quint run が通る）
  step exists & complete        ✓ 14 の action すべてが step の any に入る
  invariants hold at init       ✓
  no counterexample after acts  ✓ 反例なし（(d) の大きさで）
```

#### (a) 不変条件が恒真でない

11 の定数のうち 1 つだけを `false` にした変異 11 個に、不変条件を 1 つずつ渡して `quint run --max-steps=150 --max-samples=20000 --seed=0x40` を流した（110 回）。3 回目の読みの後は、この手順を `specs/quint/refresh-demand/mutants.sh --matrix` で流し直せるようにし、150 手で流し直した（負荷の高い手元で約 1 時間半。違反しない組は 20,000 本を流し切るため）。結果：違反した組は下の表と過不足なく一致し、表に無い違反は無かった（100 手での 3 回目の読みの結果とも同じ）。10 の不変条件は、どれも少なくとも 1 つの変異で違反する。11 の変異は、どれも少なくとも 1 つの不変条件に違反する。原本の `safety` は違反なし。

`mutants.sh` を引数なしで流すと、表の 16 組と原本と `resetAttemptsRejectsLatestTest` だけを流す（約 1 分半）。下の seed はそのときに出たもので、`--seed=<値> --max-samples=1 --backend=rust` で 1 本目に違反が出る（`noPostAssemblyCheck`／`pollerNotLate`、`acquireEarly`／`liveConnsRegistered`、`lazyExpiry`／`noOverdueEntry` で再現を確かめた）。

| 不変条件 | 違反を返す変異（外したガード・変えた遷移） | 再現の seed（150 手） |
| --- | --- | --- |
| `liveConnsRegistered` | `keepSuperseded`（置き換えた古い送信タスクを閉じない）、`noOwnerCheck`（解放が持ち主を確かめない）、`expiryKeepsTask`（寿命切れで登録だけ外す）、`acquireEarly`（受け付けで登録する） | `0x2368`、`0x2368`、`0x2368`、`0x70138`（再現した） |
| `registryPointsToOpen` | `leakOnClose`（接続の終わりで guard を落とさない） | `0x40` |
| `supersededOnlyByNewer` | `noRejectStale`（古い試行の拒否を外す）、`resetAttempts`（開き直しで番号を 1 に戻すと、同じ番号の試行どうしが置き換え合う） | `0x40`、`0x40` |
| `latestNeverRejected` | `resetAttempts` | 無作為の探索では見つからない（150 手・20,000 サンプル・seed 0x40 で反例なし。2 回目の読みの後は 100 手・100,000 サンプルでも反例なし）。決まった手順の `resetAttemptsRejectsLatestTest` で違反を確かめる（`mutants.sh` は、そのテストが 1 件だけ流れて通ったことも確かめる。`--match` が何も選ばなくても `quint test` は 0 で終わるため） |
| `noOverdueEntry` | `lazyExpiry`（寿命の期限を時計が素通りする） | `0x2368`（再現した） |
| `noExpiryBeforeFirstSend` | `acquireEarly` | `0x40` |
| `appliedTracksFloor` | `fixedAtStart`（`applied` を接続の開始で固定） | `0x5e00` |
| `pollerNotLate` | `noRewake`（poller が要求の増加で起きない）、`noPostAssemblyCheck`（期限後の送信の `touch` が要求を生き返らせ、poller が知らないまま速くなる） | `0x40`、`0x127ea0`（再現した） |
| `closedReleasedGuard` | `leakOnClose` | `0x40` |
| `noSendAfterExpiry` | `noPostAssemblyCheck`（組み立ての後に寿命を確かめない） | `0x17b0` |

`refreshDemand_test.qnt` の 21 件のうち 7 件は、変異が違反に至る筋書き（`acquireEarlyExpiresBeforeFirstSendTest`、`fixedAtStartIgnoresFloorTest`、`noOwnerCheckDropsNewDemandTest`、`expiryKeepsTaskLiesTest`、`noPostAssemblyCheckLiesTest`、`noRewakeSleepsThroughDemandTest`、`resetAttemptsRejectsLatestTest`）。残りの 14 件は、同じ筋書きや新しい筋書き（遅れ・遅い組み立て・下限より短い `intervalSeconds`）を設計の案でたどって不変条件が保たれることを確かめる。`slowAssemblyClosesAfterExpiryTest` と `noPostAssemblyCheckLiesTest` は同じ手順を案と変異でたどる対で、案は組み立ての後に閉じ、変異は `applied = 1` を付けて送って寿命を 45 秒まで延ばす。

前の版で見つけたこと（残す）：最初に書いた不変条件「登録は登録まで進んだ試行の最大」は、設計の案でも違反した。新しい試行が解放された後に、画面がもう閉じた古い試行が遅れて届くと登録される。これは画面の閉じた接続が 1 本登録されるのと同じで、`sender.closed()` か寿命で外れる。守りたいのは「新しい要求を古い試行が置き換えない」なので、不変条件を `supersededOnlyByNewer` に言い直した。backend に試行の最大を覚え続ける墓標は置かない（画面の数だけ増え続けるため）。

この版で見つけたこと：`noPostAssemblyCheck` は `noSendAfterExpiry` だけでなく `pollerNotLate` にも違反した。期限を過ぎて poller が数えなくなった要求を、送信の `touch` が延ばし直すと、要求の変化の通知（`lastDemandChangeAt`）なしに実効間隔が 30 秒から 1 秒へ戻る。D7 の「`touch` は期限後に延ばさない」はこの経路も閉じる。

#### (b) 各 action が実行の中で少なくとも 1 回起きる

遷移ごとに回数を数える変数 `fired` を持ち、`--witnesses` で数えた（`--main=fixed --max-steps=150 --max-samples=10000 --seed=0x40`。3 回目の読みの後に 150 手で取り直した）。quint の「Trace length statistics」は max=151・min=151 で、どの跡も 151 状態（150 ステップ）まで伸び、途中で止まる跡は無かった。

| action | 起きた跡の数（10,000 本中） |
| --- | --- |
| `connect` | 10,000 |
| `arrive` | 9,942 |
| `initialSend` | 8,717 |
| `beginSend` | 1,924 |
| `deliver` | 918 |
| `stall` | 5,352 |
| `changeRate` | 10,000 |
| `hide` | 10,000 |
| `show` | 10,000 |
| `releaseArrives` | 10,000 |
| `expire` | 1,291 |
| `configChange` | 10,000 |
| `pollerRead` | 10,000 |
| `tick` | 10,000 |

意味のある状態：置き換え 1,358、古い試行の拒否 671、詰まった接続の寿命切れ 916、組み立ての後の寿命切れ 208（2.08%。決まった手順の `slowAssemblyClosesAfterExpiryTest` でも確かめた）、下限で `applied` が上がる 5,764、poller が 1 秒で読む 4,275、2 つの画面が違うレートで同時に登録 1,560、`intervalSeconds` が下限より短く poller が設定の間隔で読む 7,913。22 の到達条件は、どれも 1% を超える（最も薄いのは組み立ての後の寿命切れの 2.08%）。

手数ごとの薄い跡（同じ seed・10,000 本）：

| 手数 | `deliver` | `expire` | 詰まった接続の寿命切れ | 組み立ての後の寿命切れ | `fixed` の 10,000 本の時間（witness なし） |
| --- | --- | --- | --- | --- | --- |
| 60 | 143 | 99 | 56 | — | — |
| 100 | 569 | 568 | 382 | 87（0.87%） | 約 6 秒 |
| 150 | 918 | 1,291 | 916 | 208（2.08%） | 約 7 秒 |
| 200 | 1,066 | 1,591 | 1,144 | 258（2.58%） | — |

寿命の下限 15 秒に届くまで、1 秒の要求の下では約 30 ステップかかるので、跡は手数で増える。2 回目の読みの後は「寿命切れの跡が 1% を切らない」ことを理由に 100 にしたが、組み立ての後の寿命切れは 100 手で 0.87% で、その理由を満たしていなかった（3 回目の読みの N）。サンプル数で埋めず、手数を 150 にし、CI の `max_steps` も 150 にした。200 手は 150 手からの増え方が小さく、時間だけが増えるので採らない。

#### (c) 状態・action と本番のコードの対応

| Quint | 本番（予定の関数・状態） | 備考 |
| --- | --- | --- |
| `now` | `RefreshDemand` の操作と送信タスクと poller の待ちに渡す `tokio::time::Instant`（D17） | |
| `registry`（画面 → `Entry`） | `RefreshDemand.Inner.entries: BTreeMap<ScreenId, Entry>` | |
| `Entry.conn`・`attempt`・`rate`・`deadline` | `Entry.id: DemandId`・`attempt`・`rate`・`deadline` | |
| `unexpiredEntries`・`effective` | `RefreshDemand::effective(config, now)` の「`deadline > now` の登録だけ」 | D16 |
| `minRead`・`configInterval`・`configChange` | `Inner.min_read`・`RefreshDemand::set_min_read`（`Poller::read_cycle_once_at` が呼ぶ）、`config.interval_seconds` | |
| `ttlOf`・`TTL_FACTOR`・`TTL_MIN` | `refresh.rs` の `ttl(applied)`・`TTL_FACTOR`・`TTL_MIN = WATCH_RESEND_INTERVAL` | |
| `floorEpoch`・`Conn.floorEpochAtSend` | 対応なし | 不変条件 `appliedTracksFloor` のための記録。本番は送るたびに `min_read` を読むので世代を持たない |
| `Conn.phase = Requested` | 画面が `/api/state` を開いた後、backend の `watch_state` が呼ばれる前 | |
| `arrive` | `watch_state` の入口（検証と購読） | |
| `Assembling`・`initialSend` | 初期の `assemble_state_for` と最初の `tx.send`、その後の `RefreshDemand::acquire` | |
| `Live`・`beginSend` | 送信タスクの `sleep_until(next_send)` の分岐（`send_schedule`）→ `blocking(assemble_state_for)` の await | 組み立ての関数は `TaktDashServiceImpl` の `runs_assembler`。試験は `with_state_assembler` で止められる関数を渡し、組み立て中に時刻を進める（E22 の (2)・E26） |
| `Conn.assembling` | 送信タスクが `blocking(...)` を待っていて、`select!` の外にいる間 | この間 `expire` は起きず、時計はこの接続の期限で止まらない |
| `deliver` | 組み立ての後の `guard.deadline() <= now`・`guard.is_superseded()` の確かめ → `sender.send` → `touch` | `CHECK_AFTER_ASSEMBLY` |
| `Conn.applied` | 送った `DashboardState.applied_refresh_interval_ms`（`applied_for`） | |
| `Conn.lateSends` | 対応なし | 不変条件 `noSendAfterExpiry` のための記録 |
| `stall` | `sender.send` が終わらない（列 1 件と h2 の窓が埋まった） | |
| `clientClosed`・`releaseArrives` | 画面の `EventSource.close` → Next の中継の終わり → backend の `sender.closed()` の分岐 | |
| `Conn.held`・`releases`・`closed()` の guard | `DemandGuard` の所有と `Drop` | 本番の `Drop` は 1 回だけなので「2 回落とさない」は不変条件に入れていない（型で保つ） |
| `register` の置き換え・`CLOSE_SUPERSEDED` | `acquire` が古い `Entry.superseded` に通知 → 古い送信タスクの `guard.superseded()` の分岐、または組み立ての後の `is_superseded()` | |
| `isStale`・`Rejected` | `acquire` の `Err(Stale)` → handler が `Err(Status::aborted)` を返す（`rx` を捨てる）。Next の `screen-streams.ts` の `admit` の `undefined` → 204 | 断る時点は Next が受け付け、backend が初期送信の後。規則は同じなので 1 つで代表した |
| `expire` | 送信タスクの `sleep_until(guard.deadline())` の分岐 → `return`（guard の `Drop`） | |
| `pollerRead`・`lastReadAt` | `run_until_stopped` の 1 周期（`read_cycle_once_at`）の開始。読みを減らす PR の後は、速い段か全部読みのどちらか | 読み取りにかかる時間は 0 として扱う。段の選び方・所要・時間切れの後の待ちは `specs/quint/poller-tiers/` が受け持つ |
| `capturedInterval` | 変異 `noRewake` だけが使う（前回の `CycleReport.interval` で待つ） | 本番は `subscribe().changed()` で計算し直す |
| `lastDemandChangeAt` | `RefreshDemand` の `watch` の通知 | |
| `clients`・`connect`・`Client.attempt` | `StateStreamProvider` の effect、`screenId`（`useRef`）と `nextAttempt`（D8）、`openStateStream` | |
| `changeRate` | `RefreshRateProvider` の `setRefreshRate`・`storage` イベント → effect の依存 | |
| `hide`・`show` | `usePageVisible` → effect の依存 | |
| `tick` | 時間の経過 | |
| `fired`、`supersededBy`、`MAX_CONNS`、`MAX_TIME` | 対応なし | witness と不変条件のための記録、状態空間を閉じるための上限 |

#### (d) 検査の大きさと、それで見られないもの

- 大きさ：画面 2、接続 6 本、時刻 200 秒まで、`tick` は 1・4・15 秒、レート 1・2・5・10 秒、下限 1・3・10 秒、`intervalSeconds` 2・30 秒。CI は `fixed` を 150 ステップ・10,000 サンプル（seed は毎回乱数）。変異は 150 ステップ・20,000 サンプル（`mutants.sh` の既定）。
- `fixed` の `safety` は、seed 0x40 の 10,000 サンプルに加え、CI と同じく seed を固定しない 200,000 サンプル × 5 回（合わせて 100 万本、150 ステップ。3 回目の読みの後に流し直した。どの回も跡は 151 状態まで伸びた。1 回あたり約 2 分）で反例なし。CI の乱数の探索が無関係な PR を止める見込みは、この範囲では小さい。
- 「反例が見つからなかった」のは、上の大きさでサンプルした跡の中だけ。「成り立つ」とは言えない。
- 見られないもの：
  - 画面 3 つ以上、接続 7 本以上、200 秒より長い開きっぱなし、150 ステップより長い列。
  - ミリ秒の端数（例：下限 1500ms）。秒の整数だけ。`intervalSeconds` は 2 と 30 だけ。
  - 要求なしの接続、変化の合流、`DashboardState` の中身、組み立ての失敗、停止の合図（E12・P3・既存の `watch_state_test.rs`）。
  - **組み立てと送信にかかる時間のうち、モデルにないもの**：組み立ての時間は任意の長さで入れた（`beginSend` と `deliver` の間の `tick`）。送信は「すぐ終わる」か「`stall` で永久に詰まる」かの 2 つだけで、遅れて終わる送信は遅れて起きる `beginSend`・`deliver` で近似した。送信の待ちの間に寿命が切れる経路は `stall` の後の `expire` で表した。送信の待ちが途中で解ける場合の順序（解けるのと期限が同時）は見ていない。
  - poller の読み取りにかかる時間（0 として扱う）。今の本番の 1 周期（p50 9.4 秒）が鮮度をどう縛るかは、このモデルでは見えない。設計の「負荷の合格線」の L1 で本番を測る。
  - 読みを減らす PR の 2 段の読みと、takt-mcp の時間切れの後の待ち。待ちの間は `pollerNotLate` が本番を表さない（本番は前の周期の終わりから待つ）。この 2 つは `specs/quint/poller-tiers/` の `outsideBounded`・`goalsNotOverRead`・`backoffRespected`・`neverLaterThanToday` が受け持つ。
  - 期限切れの登録を `effective` が数えてしまう誤りは、変異を置いていない。poller が速すぎることは、この仕様の安全性（遅すぎない・嘘を送らない）の違反ではないため。P2 で確かめる。
  - 置き換えの通知を組み立て中に受けられないこと。モデルは置き換えの時点で古い接続を閉じる（実装は組み立ての後に閉じる）。どちらも古い接続は置き換えの後に送らない。
  - 画面と Next の間の半開き。Next の中継が読み続けるので backend の寿命は切れない（D7）。この経路は `state-stream-relay` と `state-stream-watchdog` の範囲。
  - OS の TCP の再送の上限、Next のプロセスが複数ある場合、tokio のスケジュールの遅れ。
  - 進行（「いつかは外れる」）は時間の性質としては書いていない。期限を素通りできない作り（`EXPIRY_URGENT`）と `noOverdueEntry`（組み立て中を除く）、組み立ての後の確かめ（`noSendAfterExpiry`）で代える。

### 既存の Quint の定数は合うか

- `state-stream-watchdog` は 1 目盛り 5 秒、`RESEND_INTERVAL = 3`（15 秒）、`STALE_TIMEOUT = 8`（40 秒）。要求のある接続の送信間隔は 1〜10 秒で、15 秒より短い。この仕様が使うのは「健全な接続は `RESEND_INTERVAL` ごとに受信がある」という上限の側なので、短い間隔は保守的に含まれる。1 目盛り 5 秒なので 1 秒の細かさは表せないが、見張りの性質は細かさに依存しない。`STALE_TIMEOUT > 2 × RESEND_INTERVAL` は、要求ありの 2 × 10 = 20 秒 < 40 秒、要求なしの 2 × 15 = 30 秒 < 40 秒で保たれる。仕様の冒頭のコメント「backend が 15 秒ごとに送り直す」は「最大 15 秒ごと」に古くなるので、PR 1b でコメントと README の 1 行を直す（定数と不変条件は変えない）。
- この仕様の寿命の下限 15 秒は、`state-stream-watchdog` の `RESEND_INTERVAL`（15 秒）と同じ値で、「健全な接続は 15 秒以内に次を受ける」という同じ前提に立つ（D7）。
- 寿命切れや古い試行の拒否で backend がストリームを終えると、画面から見ると `onerror` になる。`state-stream-watchdog` の `deliverError` と、`state-stream-relay` の `backendEnds`（gRPC の終わりで中継を閉じる）が受け持つ経路で、新しい遷移は要らない。
- `state-stream-relay` の `connect` は試行番号を `cl.attempt + 1` で増やす（画面ごとに単調）。D8 はこの前提を本番でも保つ。今のコードは effect が 1 回しか走らないので保たれているが、PR 3 で開き直しの経路が増えるので、D8 が無いと前提が崩れて既存の仕様もコードを表さなくなる。

### 直したあとの食い違いの読み直し

Quint を書いて分かったことを、ほかの節へ戻した：

- 登録は初期送信の後（D7）→ 変える場所の `watch_state`、壊しうる入力の「初期の組み立てが遅い」、E10。
- `supersededOnlyByNewer` の言い直し（新しい試行が解放された後の、遅れた古い試行の登録はありうる）→ D8 の「断られるのは古い試行だけ」、P2 の性質を「置き換えるのは新しい試行だけ」にした。
- poller の式（D16）と「期限前の要求だけを数える」→ 不変条件 6、変える場所の `poller.rs`・`refresh.rs` の `effective`、E10。
- 寿命が延びるのは送信の完了だけで、期限後は延ばさない（D7）→ `touch` の `Err(Expired)`、E10・E22・P2、壊しうる入力の「Next が gRPC を読まない」。
- 組み立ての時間（`noSendAfterExpiry`）→ D7、変える場所の `watch_state`、E22 の (2)、壊しうる入力の「定期の組み立てが寿命より長い」、不変条件 8 の最後の文。
- 寿命の下限 15 秒（`delayedSendsKeepDemandTest`）→ D7、数値の置き場所、E10・E29、壊しうる入力の「Next の読みが毎回 4 秒遅れる」。
- `intervalSeconds` が下限より短い場合（`configFasterThanFloorTest`）→ D16、壊しうる入力。
- 置き換えの通知を組み立て中に受けられないこと → D7 の「組み立ての後に置き換えも確かめる」。Quint は置き換えの時点で古い接続を閉じる（組み立ての後に閉じるのと、古い接続が送らないことでは同じ）。

## 分け方

条件：各 PR が単独でマージでき、その時点で機能が嘘をつかず、既存のテストが緑であること。

| PR | 内容 | 大きさ | 単独でマージしたとき |
| --- | --- | --- | --- |
| 1a | proto（`RefreshRate`、要求の欄と `applied`）と生成物、型で落ちる所の追従（`assembly.rs`・試験の literal 13 か所・`frontend/cli` の literal 2 か所・`client.ts` の呼び出しと import・`restore-state.ts`） | 2 | backend は新しい欄を読まず、`applied` はどこでも 0。0 は「要求なし」の意味なので嘘にならない。画面は何も変わらない |
| 1b | backend の `RefreshDemand`・`watch_state`（古い試行は handler の `Err(ABORTED)`）・組み立てを差し替える口・poller・時計・config、BFF の `refresh_ms` の転送、#130 の実測（展開の後。L1〜L5） | 5 | 画面はまだ `refresh_ms` を付けないので、すべての接続が要求なしで今と同じ。新しい経路は E10〜E12・E21〜E29 と BFF のテストで確かめる。選択の UI が無いので、嘘になる表示は無い。**合格線を外れてもマージしてよい**（決め 6） |
| 2a | アクティビティと run 詳細の要素単位の更新、2 つの Route Handler、`ActivityContent` の型、既存テストの描き方、flow-9 | 5 | `router.refresh()` は残る。Live の部品は初期値しか props から読まないので、再取得されても表示は二重にならない（読みは 2b まで重なる。影響の「負荷」の 2a）。アクティビティと run 詳細はタスク詳細などと同じ固定 1 秒のポーリング |
| 2b | `router.refresh()` の廃止、`LiveProjects`、`ProjectsContent` の型、残りの既存テスト | 3 | プロジェクトは SSE の状態で動く。アクティビティと run 詳細は 2a のポーリングで動き続ける。受け入れ条件 3 を満たす |
| 読みを減らす PR | poller の 2 段の読み（速い段は `takt_list_tasks` と判断待ちの 3 つと run。ゴールの一覧と通知は全部読みで、期限・書き込みの後・goal.json やゴールに属すタスクの変化のとき）、tasks.yaml の鍵（stat と中身）で `takt_list_tasks` を省く、goal.json の鍵で全部読みに上げる、`takt_get_goal` の差分読み（一覧の `notificationCount` で）、HTTP の読みのプロジェクト内の並列（接続先ごとの上限は今の同時数）、takt-mcp の時間切れの後の待ち、`gh` の確かめを全部読みに限る。Quint `poller-tiers`。**#130 の合格線を外れたので入れる**（2026-11-29） | 5 | 画面はまだ要求を出さない（PR 3 の前）ので、本番の画面からは要求が無く、毎周期が全部読みで今と同じ段になる。変わるのは、通知の差分読み・プロジェクト内の並列・時間切れの後の待ちの 3 つで、どれも表示する値を変えない（通知は件数が同じなら同じ中身。前提は「影響」の上流）。待ちは、要求が無いときに前の開始 + `intervalSeconds` で頭打ちにするので、今より遅く始まる周期は無い（4 の 2）。ゴールの一覧が遅い段になることの画面の言い方は PR 3 で入れる（中将の判断を受けてから）。入れた後に L1〜L5 を測り直す |
| 3 | レートの選択・保存・復元、hidden の停止、試行番号（D8）、`applied` の通知と「読み取りに N 秒かかっています」（決め 2）、ポーリングのレート、requirements、e2e の新しい spec | 8 | PR 1b の backend が要求に従うので、SSE の画面も選んだレートで動く。e2e の backend は 1 秒のまま。受け入れ条件 1・2・4 を満たす。**#130 の合格線を満たすまでマージしない** |
| 4 | e2e の既定 30 秒、`StartStackOptions.intervalSeconds`、実測で決めた spec の切り替え、E18（新しい spec ファイル） | 2 | e2e だけ。受け入れ条件 4 を、本番と同じ既定の backend で確かめる |

- 順序は 1a → 1b →（#130 の実測）→ 2a → 2b →（合格線を外れたら、読みを減らす PR）→ 3 → 4。実測は外れたので、読みを減らす PR を入れる。読みを減らす PR は 2a・2b に依存しない（poller と mcp の中だけ）ので、2a・2b と並べてよい。2a・2b は 1a・1b に依存しない（並べてもよい）が、2a は 2b より先（2b を先に入れると、アクティビティと run 詳細が `router.refresh()` を失って止まる）。3 は 1a・1b・2a・2b に依存する（`applied` の型、`LiveActivity`・`LiveRunDetail`、`router.refresh()` の廃止）。
- 1 つの PR にまとめると 30（読みを減らす PR を入れない場合も 25）になるので、まとめない。
- **大きさの見直し（3 回目の読みと決めを入れた後）**：合わせて 30 = 1a 2 + 1b 5 + 2a 5 + 2b 3 + 読みを減らす PR 5 + 3 8 + 4 2。
  - 1a：`frontend/cli` の 2 行と `client.ts` の import の 1 語が増えるだけで、ファイルは 9 から 11 になる（proto・生成物・`assembly.rs`・試験 3・`client.ts`・`restore-state.ts`・その試験、と `frontend/cli` の 2）。#361（1）より大きく #362（5）よりずっと小さいので 2 のまま。
  - 1b：`with_state_assembler`（欄 1 つと関数 1 つ、呼び出し 4 か所の差し替え）、`pub mod`・`pub(crate)` の 2 語。触るファイルは増えない（`grpc/mod.rs`・`lib.rs` は前から一覧にある）。5 のまま。
  - 2a：新しいファイル `last-loaded-caches.ts` を作らず既存の `last-loaded.ts` に並べるので、ファイルは 1 つ減る。負荷の測りの一言は本文の作業。5 のまま。
  - 3：「読み取りに N 秒かかっています」は、純粋関数 `readLag` を PR 3 で新しく作る `refresh-rate.ts` に、表示を前から触る `live-sidebar.tsx`・`sidebar.tsx` に、試験（E32）を前から触る `refresh-rate.test.ts`・`live-sidebar.test.ts` に置く。新しいファイルは増えず、増えるのは 100 行前後の見込み。8 の幅（#362 の 18 ファイル・+1147 より大きい PR）の中に収まるので、**8 を超えない**と見た。実装で 8 の幅を超えたら（目安：ファイル 35 以上か +2,500 行以上）、3a（選択・保存・試行番号・通知）と 3b（ポーリングのレートと失敗の待ち、requirements、e2e）に分ける。そのときは合わせて 30 を超えるので、分ける前に takt-dash中将に諮る。

## 決まっていない点（閉じた）

前の版で残した 6 つは、takt-dash中将の決め（11/28）で閉じた。設計の本文に入れた場所を書く。

1. **合格線を外れたとき**：既定 1 秒は変えず、PR 3 の前に読みを減らす PR（大きさ 5）を入れる。中身は案のとおり（速く読むのは `takt_list_tasks` と判断待ちの 3 つだけ、`takt_get_goal` は差分読み、プロジェクト内は並列）。それでも 1.5 秒を切らなければ、takt-mcp 側の変更を別の issue にし、受け入れ条件 4 の読み方は元帥経由でオーナーに仰ぐ（中将からオーナーには聞かない）。→ 「変える場所」の「読みを減らす PR」、「負荷の合格線」の「外れたときにすること」、分け方の表。
2. **周期が間隔より長いときの知らせ**：画面に「読み取りに N 秒かかっています」を小さく出す。PR 3 の範囲。→ D6 の「画面の通知」の 3 つ目、PR 3、E32、不変条件 9。
3. **run 詳細の 2 本のポーリング**：今は 1 本にしない。#80 の設計と重なるので #80 の書き直しで扱う。L4 で測る。→ D15、「負荷の合格線」の L4。
4. **全状態を送る大きさ**：PR 1b の測りに L5（1 接続あたり毎秒のバイト数）として足す。合格線は置かず、値を記録する。→ 「負荷の合格線」の L5。
5. **画面と Next の間の半開きで残る要求**：既知の制限として受け入れる（TTL は backend の送信が期限までに終わらないとき、つまり列の詰まりか組み立ての超過だけで効く）。→ D7 の「寿命で捕まえられないもの」。
6. **合格線で止める PR**：PR 3（1 秒を利用者に出す所）。PR 1b は測るだけで、外れてもマージしてよい（画面の選択はまだ無いので、機能が嘘をつかない）。外れたら PR 3 の前に 1 の PR を入れる。→ PR 1b の受け入れ、PR 3 のマージの条件、分け方の表。

大きさは 1 の PR を入れた 30 を見込みとする（先頭の「大きさ」と分け方の節）。

## 範囲の外

- SSE の再接続・無音の見張り（#383）と、見捨てられた接続の後始末（#385）の作り。今回は送り方と要求の寿命だけを足す。
- 判断待ちの回答・マージ承認・ゴール登録の書き込みの流れ。
- 認証、待ち受けアドレス（`0.0.0.0:3000`）、接続元の制限、VPN の設定。
- DB の表・列・索引・保存形式。
- takt と takt-mcp の変更（読みを減らすために takt-mcp の道具が要るときも、別の issue にする）。
- 全端末で同じレートにすること（サーバー側の設定や Cookie。D1）。

## 3 回目の読みとの対応表

`584bd07` への 3 回目の敵対的な読み（2 回目の 22 件のうち 2〜22 は直っていて、1 は一部。新しい穴は A〜O）と、takt-dash中将の採否（すべて採る。A は PR 1a のテストに入る条件）、中将の決め 1〜6。

### 指摘 A〜O

| # | 指摘の要点 | 直したところ |
| --- | --- | --- |
| A | PR 1a の型の落ち先に `frontend/cli` の `DashboardState` の literal 2 か所が無い。`client.ts:26` の型だけの import では `fromPartial` が TS1361 | PR 1a の「型で落ちる所」（`fixtures.rs:32`・`write_command_tests.rs:755` に `applied_refresh_interval_ms: 0`、`client.ts:26` の `type` を外す、一覧が全部であることの確かめ）、分け方の表の 1a |
| B | 古い試行を断るとき handler の中で `Status::aborted` を `tx.send` すると、列 1 件が初期状態で埋まっていて完了しない | PR 1b の `watch_state`（handler から `Err(Status::aborted)` を返し `rx` を捨てる）、E25、状態と遷移の図、Quint の (c) の `isStale` の行 |
| C | E22 (2)・E26 の「止められる `assemble_runs`」を差し込む口が無い | PR 1b の `grpc/mod.rs` の「組み立てを差し替える口」（`with_state_assembler`）、E22・E26 |
| D | E11 の「`watch_state_test.rs:299-330` と同じ形（`pause`）」は合わない（今は `pause` を使っていない） | E11（同じプロセスで呼ぶ形。`pause` は新しく入れる） |
| E | `mod refresh;` では `backend/tests` と `main.rs` から見えない。`WATCH_RESEND_INTERVAL` が private | PR 1b の `lib.rs`（`pub mod refresh;`）と `grpc/mod.rs`（`pub(crate) const WATCH_RESEND_INTERVAL`） |
| F | 新しい `last-loaded-caches.ts` は要らない | PR 2a（既存の `last-loaded.ts` に並べる） |
| G | 2a の間は `router.refresh()` の RSC の読み直しと 1 秒のポーリングが重なる | PR 2a の冒頭、影響の「負荷」の 2a（分けて数え、2b の後に消えたことを確かめる）、分け方の表の 2a |
| H | 中将の決めが設計に入っていない | 下の「中将の決め」の表のとおり全部入れた。分け方の表に「読みを減らす PR」の行、合わせて 30、PR 3 の大きさの見直し |
| I | ゴールを遅い段で読むと、D6 の通知文と受け入れ条件 2 が嘘になり、Quint の `pollerRead` が 2 段を表さない | 「変える場所」の「読みを減らす PR」の 5（嘘になるもの 11 件と合わせ方。D6・D12・不変条件 6・9・影響の「負荷」・E16・E18・PR 4 の判断の基準へ戻した）と 6（Quint `poller-tiers`）。受け入れ条件 2 の言い方と、常に知らせるかは中将の判断待ち |
| J | 区間が各 1 回で、時間の違いと区別できない | 「負荷の合格線」の「順序」（区間を交互に 2 回以上、どの回でも満たすことを合格に。比べるのは同じ回の中） |
| K | L1 の周期 300 本に届かないとき判定できない | L1（届かなければ不合格） |
| L | L1 は周期の間隔だけで、画面の鮮度ではない | L1 を「周期の間隔」と言い直した（合格線の数値は決め 1 のまま）。理由の欄と不変条件 9 に、鮮度＝周期の間隔＋送信の間隔＋組み立て・送信・描画と書いた |
| M | L4 の読み方、L2 の後半、L3 のプロセスの特定が無い | 「負荷の合格線」の「測る前に決めるもの」（`lsof` で PID、L4 のプロジェクトと run の選び方）、「L4 の読み方」（10 秒ごと、区間あたり 60 本）、L2（周期の行の開始と終わりを直接比べる） |
| N | `witnessExpiredAfterAssembly` が 0.87% で、手数を増やした理由の 1% を下回る | Quint の手数を 150 にした（CI の `max_steps` も）。(b) の表を 150 手で取り直した |
| O | 変異を流し直す道具が無い | `specs/quint/refresh-demand/mutants.sh`（既定は表の組だけ、`--matrix` で 110 回）。(a) をこの道具で流し直した |

### 中将の決め 1〜6

| # | 決め | 入れたところ |
| --- | --- | --- |
| 1 | 外れたら既定 1 秒は変えず、PR 3 の前に読みを減らす PR（5）。それでも 1.5 秒を切らなければ takt-mcp 側を別 issue、受け入れ条件 4 の読み方は元帥経由でオーナーへ | 「読みを減らす PR」の節、「外れたときにすること」、分け方の表、先頭の「大きさ」、決まっていない点 1 |
| 2 | 周期が間隔より長いときは「読み取りに N 秒かかっています」。PR 3 | D6 の「画面の通知」の 3 つ目、PR 3、E32、不変条件 9、壊しうる入力、分け方の表の 3 |
| 3 | run 詳細の 2 本は今は 1 本にしない。#80 の書き直しで扱う。L4 で測る | D15、L4、「L4 の読み方」 |
| 4 | 全状態を送る大きさは L5 として記録する（合格線なし） | 「負荷の合格線」の L5、区間の `curl` の `size_download`、影響の「負荷」 |
| 5 | 半開きで残る要求は既知の制限として受け入れる | D7 の「寿命で捕まえられないもの」 |
| 6 | 止めるのは PR 3。PR 1b は測るだけで、外れてもマージしてよい | PR 1b の受け入れ、PR 3 のマージの条件、「負荷の合格線」の見出し、分け方の表の 1b |

## 2 回目の読みとの対応表

`bbc7fe0` への 2 回目の敵対的な読み（22 件）と、takt-dash中将の採否（すべて採る）。

### 重い

| # | 指摘の要点 | 直したところ |
| --- | --- | --- |
| 1 | PR 1 が型で緑にならない（`applied` の欄、view の型、`assembly.rs:229`、`ServiceDeps` の構築） | PR 1a（欄の追加と、捨てる worktree の `tsc`・`cargo check --tests` で出した型の落ち先の全部）、PR 1b（`ServiceDeps` の 3 か所）、既存テストの表 |
| 2 | `ProjectsContent`・`ActivityContent` が proto の型を受ける | D18（画面の型へ変え、境界で変換。`tsc` で確かめた落ち先）、いまの状態の「型の境界」、既存テストの表（7 か所） |
| 3 | 既存テストの表がローダーの直接の描画と `liveStateReceived` の literal で足りない | D14（描き方。`RootLayout` が描けない理由と描ける条件を確かめた）、既存テストの表（`unavailable`・`run-detail`・`issue-315-wording`・`disconnected-keeps-content`・`state-sharing`・`live-provider-wiring`・`state-stream`） |
| 4 | 既定 1 秒の負荷の合格線を数値で | 「本番の読み取りの実測」と「負荷の合格線」（L1〜L4、理由、見込み、外れたときにすること）、PR 1b の受け入れ、PR 3 のマージの条件、決まっていない点 1・6 |
| 5 | TTL が組み立て時間を見ない | D7 の「組み立ての時間」（組み立ての後に寿命と置き換えを確かめる、`touch` は期限後に延ばさない）、PR 1b の `watch_state`、E22 の (2)、Quint の `beginSend`・`deliver`・`noPostAssemblyCheck`・`noSendAfterExpiry` |

### 中

| # | 指摘の要点 | 直したところ |
| --- | --- | --- |
| 6 | 時計を `Instant` に一本化し、poller の待ちも注入 | D17、PR 1b の `poller_stop.rs`、E24 |
| 7 | 「30 秒 < 40 秒で古い要求が先に外れる」は半開きでは偽 | D7（寿命が効くのは送信が期限までに終わらないときだけ（列の詰まりか組み立ての超過。#483 で言い方をそろえた）、40 秒との関係の言い直し）、壊しうる入力（「Next が gRPC を読まない」と「画面と Next の間だけが遅い・半開き」を分けた） |
| 8 | run 詳細の `serverName` を 1 つに | PR 2a（`LiveRunDetail` が Context から引き、ローダーの `loadServerState()` と prop を消す） |
| 9 | `requirements.md:66` の書き換え | D12（2.7 の行を書き換え、第 5 章は注記だけ。行番号も直した） |
| 10 | PR 4 の受け入れの先頭に既定 30 秒の `make e2e`、E18 の置き場所 | PR 4、「e2e の既定を 30 秒にする」、E18（新しい spec ファイル） |
| 11 | `screenId` は `openStateStream` の入口で 1 回 | D8、E4、P6 |
| 12 | `usePageVisible` は `useSyncExternalStore` | D9、E19 |
| 13 | `applied` は「予定した間隔」 | D4・D6、不変条件 8、E21 |
| 14 | 新しい Route Handler に `dynamic` と `no-store` | PR 2a、先頭の表、E31 |
| 15 | 不正な `refresh_ms` は要求なし | PR 1b の BFF（理由も書いた）、D4、E23、P1、不変条件 1、壊しうる入力 |
| 16 | TTL は `max(3 × applied, 15 秒)`、最大 30 秒、遅延の試験 | D7、数値の置き場所、E10・E29、Quint の `TTL_MIN` と `delayedSendsKeepDemandTest` |

### 軽い

| # | 指摘の要点 | 直したところ |
| --- | --- | --- |
| 17 | 行参照 | `state-sharing.test.ts` は `:46`・`:65`・`:85`、`activity-loader.tsx:14-44`、`run-detail-loader.tsx:23-65`、`proto/taktdash.proto:426-428`、`requirements.md:90,104`、`grpc/mod.rs` の行。`7917195` で確かめ直した |
| 18 | Quint の `Fired.clientClose` | 消した |
| 19 | Quint の `effective` の期限切れと `intervalSeconds < minRead` | モデルに入れた（`unexpiredEntries`、`configInterval`、`witnessConfigFasterThanFloor`、`configFasterThanFloorTest`） |
| 20 | E8 の「`/api/runs/[slug]` だけを読む」 | E8（`/updates` と layout の `GetOverview` も書いた）、E7 |
| 21 | D14 の `LiveProjects` の初期の失敗 | D14（Context から受ける）、PR 2b、E6 |
| 22 | 組み立て・送信の所要時間 | Quint の「見られないもの」（組み立ての時間はモデルに入れ、送信の有限の時間と読み取りの時間は見られないものに書いた） |

## 1 回目の読みとの対応表（前の版から残す）

| # | 読み直しの要点 | 直したところ |
| --- | --- | --- |
| ① | watchdog の Quint の 15 秒 | Quint の「既存の Quint の定数は合うか」 |
| ② | 既定 1 秒の数値は実装 PR 送り、N タブ × 毎秒が負荷に無い | 影響の「負荷」、「負荷の合格線」（2 回目で数値にした） |
| ③ | TTL が「数倍」、寿命切れで送信タスクを閉じない、初期組み立てとの順序 | D7、Quint の `expiryKeepsTask`・`acquireEarly`、E22 |
| ④ | backoff の上限が「例」、ポーリングは 1 秒＋取得時間、run ログに ready/visible の口が無い | D11、不変条件 9 |
| ⑤ | 要求なし 15 秒と `applied` の矛盾、通知が SSE 限定と書いていない、固定か再計算か | D4・D6 |
| ⑥ | 正本 JSON が生成・関門・ビルドの外、数値が 4 か所 | D5、数値の置き場所 |
| ⑦ | 「空の内容」の型と表示、Provider 無しで落ちるテスト | D13・D14、既存テストの表 |
| ⑧ | e2e の既定 30 秒の口と対象 spec | PR 4、e2e の既定を 30 秒にする |
| ⑨ | プロファイル・コンテナで分かれる注記 | D1 |
| ⑩ | 直っている | — |
| ⑪ | Quint の置き場所・倍率・watchdog・make done が回さない | Quint の節 |
| ⑫ | 複数タブと run ログの読み位置 | D15 |
| ⑬ | 子の effect が先に走り、ready を依存に入れないと止まる | D10・D11 |
| ⑭ | 起動直後の設定失敗で下限が未設定 | D6 |
| ⑮ | 決まっていない点 4 が方針 1 と矛盾 | D1（消した） |
| ⑯ | e2e の待ち先の書き換え | 既存テストの表（flow-9） |
| ⑰ | 第 5 章の書き換えは記録の改変 | D12 |
| ⑱ | `projects-loader` は RPC を出していない、state-sharing が落ちる | いまの状態、PR 2b の `projects-loader.tsx`、既存テストの表 |
| ⑲ | 試行番号の either/or、204 で固まる | D8、Quint の `latestNeverRejected` |
| ⑳ | `readAt` を更新しない（既存と同じ） | PR 2b の `live-projects.tsx`（今と同じ扱い） |
