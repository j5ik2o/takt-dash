# issue #176 の設計（第2版）：起動時に backend と Web と takt-mcp の版一致を確かめる関門

対象の issue：[j5ik2o/takt-dash#176](https://github.com/j5ik2o/takt-dash/issues/176)
関連：[j5ik2o/takt-dash#177](https://github.com/j5ik2o/takt-dash/issues/177)（互換性を壊す変更を CI と machine_gate で止める設計）

**照合が済むまで業務を閉じる。必須 MCP の一つが失効した場合は、全接続先への新しい業務送信を止める。** 失効と送信開始の前後は、backend が同じ排他区間で決める。送信開始は、実際のパイプまたはソケットが当該要求の先頭バイトを受け入れた時点とする。診断 RPC は別のサービスとして先に待ち受け、業務の復旧を待っている間も理由を返す。

設計レビューで確定した判定と指摘を反映した第2版である。以下は固定ソースと配備記録に基づく決定で、末尾の受入表はすべて未実行の期待結果である。

配置した実体の取り違えは起動前の指紋照合で止める。相手の申告を読むための待受け、stdio 子の起動、HTTP の初期化はそれより後に行う。`ready` は業務要求を受け付けられる状態を指す。

## 読解の基点

| リポジトリ | 固定した完全コミット ID と出所 |
| --- | --- |
| takt-dash | `9c4c27087451df7d553e75dda6c0f6ecd9e5b755`。保存された `refs/remotes/origin/main` と作業ツリーの `HEAD` が指すコミットを、今回の main とした。ローカルブランチ `refs/heads/main` はその祖先 `8fdee82222541ffbaba5d2b0f6b5183cb6ac6b7d`。 |
| takt | `9416940f1329c3abd8a121e9ac261d0e2800b688`。先行して固定した j5ik2o/takt の版を、同じローカル Git オブジェクト庫で読んだ。共有インストールや常駐サーバーが使っている版は未確認。 |

以下のソースリンクはこの2コミットの行を指す。takt の製品版を比較する箇所だけは、固定コミットの第1親も参照する。Web 側の gRPC クライアントは Next.js のサーバー側にあり、CLI も backend に直接接続する。照合の対象は Web と backend の間、および backend が接続する各 MCP サーバーまでとする。TAKT と manager の間は従来の扱いを保つ。[requirements.md 32–38](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/docs/requirements.md#L32-L38)

## 現行の Web は業務データを読んだ後で版を表示する

1. Web のビルドでは `readGitBuildInfo` が Git の `rev-parse --short HEAD` と `--abbrev-ref HEAD` の結果を受け取り、Next が両値を埋め込む。backend の `build.rs` も同じ2値を埋め込み、`build_info::current()` が実行時に読む。どちらも commit は前後の空白を除いた7〜40桁の16進文字列を受け付ける。Git の失敗・空・不正な commit は `"unknown"`、branch の空・`HEAD` も `"unknown"` になる。[next.config.ts 5–25](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/next.config.ts#L5-L25) [build-info.ts 15–49](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/state/build-info.ts#L15-L49) [build.rs 7–16](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/build.rs#L7-L16) [build.rs 35–47](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/build.rs#L35-L47) [build_info.rs 17–42](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/build_info.rs#L17-L42)
2. 初回の `RootLayout` は `loadServerState()` から `GetOverview` を呼ぶ。backend の `get_overview` はプロジェクト・run・判断待ちを組み立て、同じ `DashboardState` の `build_info`（フィールド8）に `BuildInfo { commit, branch }` を入れる。更新時は `/api/state` の SSE が `WatchState` を購読して同じ形式を受け取る。現行 proto に版だけを照合する RPC はない。[layout.tsx 17–47](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/app/layout.tsx#L17-L47) [server-state.ts 25–47](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/state/server-state.ts#L25-L47) [grpc/mod.rs 422–429](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L422-L429) [grpc/assembly.rs 281–307](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/assembly.rs#L281-L307) [taktdash.proto 7–65](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/proto/taktdash.proto#L7-L65) [taktdash.proto 494–510](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/proto/taktdash.proto#L494-L510) [state/route.ts 24–38](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/app/api/state/route.ts#L24-L38) [grpc/mod.rs 742–757](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L742-L757)
3. Web の生成型ではメッセージ自体の欠落は `buildInfo: undefined`、メッセージ内の省略された文字列は `""` になる。復元と表示用の正規化を経て `unknown` と表示する。RPC 取得失敗時には `lastLoadedState` または空の状態を返すので、画面には以前の正常な commit が残ることもある。サイドバーの `commitsDiffer` は既知の commit 文字列どうしが異なるときだけ警告し、要求の受付は続く。`/activity` の文書応答でも概要と活動を並行して読んだ後に同じ比較をする。保存時の表示例は両側とも `40ef08b (deploy-goal-6cdd6540)`。[taktdash.ts 7022–7024](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/proto/taktdash.ts#L7022-L7024) [taktdash.ts 7106–7118](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/proto/taktdash.ts#L7106-L7118) [restore-state.ts 329–338](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/state/restore-state.ts#L329-L338) [server-state.ts 6–39](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/state/server-state.ts#L6-L39) [live-sidebar.tsx 17–31](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/components/live-sidebar.tsx#L17-L31) [sidebar.tsx 99–109](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/components/sidebar.tsx#L99-L109) [activity-document-data.ts 58–76](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/server/activity-document-data.ts#L58-L76) [activity-document.tsx 52–79](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/components/activity-document.tsx#L52-L79) [保存された表示と指紋](https://github.com/j5ik2o/takt-dash/issues/546)

通常の短縮表示から、完全 SHA、ビルドした tree の変更の有無、Cargo の debug/release、生成物のバイト列、API の互換性は確定できない。短い SHA が同じでも判定は未確認。省略長が異なる同一コミットにも文字列比較は警告を出し得る。Git の作業ツリーに変更があっても HEAD は同じで、現行の取得処理は dirty を調べない。ブランチ名や `unknown` 同士の一致も版の証拠にしない。

## 現行の backend は MCP の応答を版の照合に使っていない

| 経路 | 現在の順序、値、欠落の扱い |
| --- | --- |
| 共通の要求 | `initialize.params.protocolVersion` は文字列 `"2025-06-18"`。`clientInfo` は `{"name":"taktdash-backend","version":"0.1.0"}`。後者は backend 自身の Cargo パッケージ版である。設定の `mcpServers` は接続方法や用途を持つ。接続先の期待製品版を宣言する欄はない。[protocol.rs 5–7](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/protocol.rs#L5-L7) [Cargo.toml 1–9](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/Cargo.toml#L1-L9) [config.rs 247–255](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/config.rs#L247-L255) [config.rs 272–290](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/config.rs#L272-L290) |
| stdio | `McpClient::call_tool` が `ensure_started` を通る。新規なら `spawn` が子を起こし、改行区切りの JSON-RPC で `initialize` を送る。応答 ID が合えば `exchange_until_reply` は生の `result` を返す。`result` の欠落・null は `Value::Null` になる。`spawn` は返った値を捨て、`notifications/initialized` を送って子を保存した後に `tools/call` を許す。起動失敗・期限切れ・応答の解釈失敗・対応する RPC エラーは失敗として返る。[mcp/client.rs 349–367](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L349-L367) [mcp/client.rs 392–419](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L392-L419) [mcp/client.rs 425–460](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L425-L460) [mcp/client.rs 494–535](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L494-L535) [protocol.rs 61–72](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/protocol.rs#L61-L72) |
| 常駐 HTTP | `HttpReadHandle::connect` または最初の `tools_call` が `ensure_session` を通る。`SessionInner::establish` は常駐先へ `initialize` を POST し、応答本文を JSON または SSE として読む。RPC エラーや `Mcp-Session-Id` ヘッダー欠落は失敗するが、`result.protocolVersion` と `result.serverInfo` は検査しない。空本文も内部では null の結果になり得る。ID を付けて `notifications/initialized` を送り、成功したらセッションを保存する。以降の要求の `MCP-Protocol-Version` ヘッダーには要求側の定数が入る。[mcp/http.rs 173–215](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L173-L215) [mcp/http.rs 280–288](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L280-L288) [mcp/http.rs 330–362](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L330-L362) [mcp/http.rs 475–495](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L475-L495) [mcp/http.rs 515–527](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L515-L527) [mcp/http.rs 600–606](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L600-L606) |

**takt が提供する製品情報**。固定した takt の stdio と HTTP はともに `createTaktMcpServer` を使う。ここで SDK に渡す `serverInfo` 相当の値は `{"name":"takt","version":"0.78.0"}`。名前は固定文字列、版は `shared/package-info.ts` が配布元の `package.json` から読む文字列である。実行名 `takt-mcp`、SDK の版 `1.32.1`、JSON-RPC の版 `"2.0"` は、それぞれ別の情報である。[takt mcp/index.ts 95–103](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/app/mcp/index.ts#L95-L103) [takt mcp/index.ts 152–160](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/app/mcp/index.ts#L152-L160) [takt mcp/server.ts 1](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/app/mcp/server.ts#L1) [takt mcp/server.ts 417–420](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/features/mcp/server.ts#L417-L420) [takt package-info.ts 1–6](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/shared/package-info.ts#L1-L6) [takt package.json 1–3](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/package.json#L1-L3) [takt package-lock.json 3807–3808](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/package-lock.json#L3807-L3808)

応答で読む項目は `result.protocolVersion`、`result.serverInfo.name`、`result.serverInfo.version` の3文字列。dash の固定 mock は要求した日付を返し、名前と版に stdio では `taktdash-mock / 0.0.0`、HTTP では `taktdash-mock-http / 0.0.0` を返す。takt 本体は交渉した通信版を含む応答の生成を SDK に委ねる。要求値の echo はテスト用の応答であり、本体の交渉結果を記録したものではない。固定した stdio の試験ソースも `2025-06-18` を**要求**してエラーの不在を調べるまでで、返却日付を記録していない。稼働先が実際に返す3値は未確認である。同じ製品版でも、固定した takt とその第1親は異なる tree を持ち、両方とも `0.78.0` を名乗る。3値から特定フォークの修正や配布した実体、選択したツールセットで使える道具までは特定できない。[mock_mcp_server.mjs 737–745](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/tests/mock_mcp_server.mjs#L737-L745) [mock_mcp_http_server.mjs 552–565](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/tests/mock_mcp_http_server.mjs#L552-L565) [takt serverHttpTransport.ts 49–67](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/infra/mcp/serverHttpTransport.ts#L49-L67) [takt it-finish-hook-notice-mcp-stdio.test.ts 202–211](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/__tests__/it-finish-hook-notice-mcp-stdio.test.ts#L202-L211) [takt の第1親のパッケージ版](https://github.com/j5ik2o/takt/blob/f88d759d06de9c3d52639a6bab291d2fdb57d0e1/package.json#L2-L3)

## 配備台帳が指定する組

配備責任者が、採用したコミット・実際のソース tree・API 契約・成果・各接続先の期待値を、配備単位の `compatibility.json` に固定する。API 担当が共有 proto に宣言する正の整数 `dashApiRevision` は、クライアントの対応を要する契約変更で上げる。この台帳は配備記録に追加し、Web と backend の両方へ同じ読み取り専用の版を指定する。台帳・埋込み ID・診断 RPC・業務に対する照合は本設計で新設する。稼働中の Web、backend、MCP から得た値はすべて比較する側の値である。

| 照合対象 | 信頼する期待値 | 許可する条件 |
| --- | --- | --- |
| 配備台帳 | 配備責任者が選んだ完成済み台帳のバイト列の SHA-256 を、成果の外にある配備定義へ固定する。 | 起動側はその定義から台帳を選び、全バイトの SHA-256 を確認する。未登録・欠落・不一致なら業務受付を閉じる。相手が示した ID や台帳パスから期待値を選び直す処理は置かない。 |
| Web と backend | 台帳の1組に Web の `BUILD_ID` と配布指紋、backend の `buildId`・Cargo プロファイルと実行ファイル指紋、共通の `dashApiRevision` を記す。 | 配置時は各指紋、実行時は各役割の埋込み ID、backend の埋込みプロファイル、双方の API revision がそれぞれ対応欄に完全一致することを求める。 |
| backend と MCP | `mcp[server_id]` に許可する `protocolVersion`、`serverInfo.name`、`serverInfo.version` を宣言する。通信版は backend の対応定数、製品名と版は採用する配布版から選ぶ。固定ソースからの候補は `("2025-06-18","takt","0.78.0")`。 | backend の対応版を手元で先に確認する。実接続で、送った ID に対応する成功応答から3つの文字列を読み、有効な日付文字列・非空の名前・非空の製品版を、大小文字を区別して文字列完全一致で比べる。接頭辞や SemVer 範囲で一致を広げない。省略・null・不正型・`unknown`・取得失敗は未確認。 |

短縮 SHA や branch は表示用に残す。detached HEAD で branch が読めても読めなくても、照合に使うのは証拠のそろった成果と契約である。dirty な候補は、実際の差分を含む tree と成果の指紋を固定して初めて登録できる。MCP の3値の一致は今回の相手の宣言までを確認する。同じ製品版を名乗る別ビルド、道具の有無、動作互換性は未確認である。誤った組を正本に登録すると、指紋比較だけでは選定の誤りを検出できない。機能は配備時の画面・APIの読み戻しで別に確かめる。

### 含める Web 配布物と指紋のバイト列

計算の根は、その版の Web を実際に起動する**専用の配布ディレクトリ**一つとする。そこに配る Next の `.next/BUILD_ID`、サーバー側出力、静的ファイルと各マニフェスト、`public`、`package.json`・lockfile・起動時に読む設定やソース、および外部の `@grpc/grpc-js` を含む実行依存の実体を入れる。根の下は隠しファイル・空ディレクトリ・リンクを含めて全件を対象とし、拡張子による除外はしない。ビルドキャッシュ（`.next/cache`）やビルド時のトレース（`.next/trace`）、`.git`、運用中に変わるログ・外部設定・DB、台帳自身は配布根の外に置く。これらが配布根に混入した候補は登録を拒否する。Node や OS はこの Web 指紋の外にあり、配備記録に対象環境を残す。[web/package.json 5–22](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/package.json#L5-L22) [web/next.config.ts 11–14](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/next.config.ts#L11-L14)

配備元と配置先が同じ手順で次の1本のバイト列を作り、その SHA-256 を Web 指紋とする。

1. 内容の確定した根を `lstat` 相当で列挙する。根自体と `.`・`..` は記録しない。各成分の OS 上の生バイトを `/`（0x2F）で結んだ相対パスを使う。先頭の `./`・末尾の `/` は付けず、大小文字変換や Unicode 正規化を行わない。全パスを符号なしバイトの辞書順にソートする。リンク先には降りない。
2. 先頭に ASCII `takt-dash-web/1` と1バイトの 0x00 を置く。以降は1項目につき、順に「種別1バイト」「パス長4バイト」「パスの生バイト」「`lstat` の mode 下位12ビットを2バイト」「内容欄の長さ8バイト」「内容欄」を連結する。整数はすべて符号なしビッグエンディアンで、レコード間の区切りと末尾改行は付けない。
3. 種別はディレクトリが ASCII `D`、通常ファイルが `F`、シンボリックリンクが `L`。内容欄は順に空、ファイル全バイトの SHA-256 の生の32バイト、`readlink` のリンク先文字列の生バイトとする。mtime、所有者、inode は入力に含めない。ハードリンクの各パスは通常ファイルとして記録する。未対応の種別、読取失敗、記録中の差替え、絶対リンク・配布根の外へ出るリンク・循環・リンク切れでは台帳を発行しない。比較する最終指紋は省略しない小文字64桁の16進表示とする。

### 実行ファイル、プロファイル、役割別 ID

Web と backend はビルド前に**役割別の新しい不透明な ID** を採番する。形式は128ビットの乱数を表す小文字16進32桁で、既存 ID との競合は発行時に検出する。Web は同じ値を Next の `BUILD_ID` と実行コードに、backend は自分の `buildId` と実際に選んだ Cargo プロファイルをバイナリに埋め込む。ビルド担当は成果が完成した後、Web は上記の配布指紋、backend は strip・署名など配布処理を終えた実行ファイルの先頭から末尾までの SHA-256 を算出する。backend のパス名や `debug_assertions` はプロファイルの根拠に使わない。

発行者はリリースをまたぐ索引に `(役割, ID)` を一意キーとして原子的に登録する。既存の指紋・プロファイル（backend）・契約が同じなら同一登録として扱い、一項目でも違えば登録を拒否する。競合する候補を後から上書きしない。全登録がそろってから台帳を公開する。成果に埋め込むのは事前に採番した ID と対応する契約・プロファイルである。指紋は成果の完成後に外側の台帳へ記録するので、自分を含む成果のハッシュを自分自身に埋め込む循環は生じない。配置時は照合した読み取り専用の版別実体をそのまま起動する。実行時の ID はこの対応表に登録した成果を指す。

## 待受けと業務サービスの初期化順

**現在の副作用。** `main::run` は設定を読み、DB の親ディレクトリを作成し、listen を bind する。その後、閲覧範囲の権威ファイルを更新し、SQLite を開いて WAL・スキーマを設定し、保存スナップショットを復元して「有効」を記録する。それから gRPC と poller を並行起動する。poller は初回周期の先頭で起動イベントを書き、条件により書込用 stdio 子の `warm_up` も始める。現行の `GetOverview` で版を読んだ時点では、これらが先行し得る。権威ファイルの「有効」、TCP の接続成功、HTTP 200 は互換性の ready を示さない。[backend/main.rs 66–96](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/main.rs#L66-L96) [backend/main.rs 100–131](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/main.rs#L100-L131) [authority.rs 93–115](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/authority.rs#L93-L115) [activity.rs 122–137](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/activity.rs#L122-L137) [poller_cycle.rs 60–75](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller_cycle.rs#L60-L75) [poller.rs 472–485](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller.rs#L472-L485) [poller.rs 615–633](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller.rs#L615-L633)

**設計では同じ listener に最初から二つの gRPC サービスを登録する。** 一つは診断専用の `CompatibilityService/CheckCompatibility`。もう一つは既存の `TaktDashService` の全メソッドを受け、業務実装に委譲する薄いサービスである。起動時の委譲先は空にする。診断にはメモリ上の状態の読み取り口だけを渡し、現行の `TaktDashServiceImpl::new(ServiceDeps)` は SQLite と store が準備できた後に一度組み立てる。稼働中の tonic サーバーにサービスを追加し直す必要はない。[grpc/mod.rs 188–203](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L188-L203) [grpc/mod.rs 214–237](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L214-L237) [grpc/mod.rs 1060–1077](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L1060-L1077)

1. **診断待受け。** 待受けアドレスが確保できる条件で、backend は起動ごとに異なる識別子 `bootId` と世代番号を発行する。以下の世代 `G` は `(bootId, 番号)` の組を表す。埋込み版と `Starting / ready=false` をメモリに置き、業務未接続のまま listener で両サービスを提供する。bind 自体に失敗したときはこの RPC の到達範囲外である。
2. **台帳と MCP の確認。** 別の初期化処理が期待台帳・実効設定・backend 自身を確認し、`CheckingMcp` に進む。各必須接続先に `initialize` を送り、その応答を照合した先だけに初期化完了通知を送る。設定の読取、stdio 子とパイプの生成・子自身のコード実行・作業ディレクトリの解決、HTTP セッションの割り当ては照合前に起こる。失敗すれば `Blocked` に対象と理由を記録する。たとえば期限超過なら `MCP_INITIALIZE_TIMEOUT(X)` を返す。[takt mcp/index.ts 75–103](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/app/mcp/index.ts#L75-L103) [takt mcpRoot.ts 29–37](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/features/mcp/mcpRoot.ts#L29-L37) [takt serverHttpTransport.ts 41–67](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/infra/mcp/serverHttpTransport.ts#L41-L67) [config.rs 327–339](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/config.rs#L327-L339)
3. **業務サービスの準備。** 全必須先が合ったときだけ `OpeningStore` に進む。初期化処理が DB 親ディレクトリ、権威ファイル、`ActivityStore::open`、状態ストアの復元、`ServiceDeps` の構築を引き受ける。同期の SQLite I/O は診断を処理するタスクから外す。開けなければ `Blocked / SQLITE_OPEN_FAILED` として部分構築した委譲先を公開しない。作成済みのディレクトリや開こうとした DB などの起動時副作用はあり得る。
4. **公開と復旧。** すべての準備が済んだ現在の世代についてだけ、委譲先と `Ready / ready=true` を同じ排他区間で公開し、業務 poller を動かす。失敗中も listener は保ち、初期化処理が期限と再試行間隔を設けて復旧を試みる。復旧は新世代で行い、必須先を照合して DB と業務実装の準備がそろった時点で再公開する。Web が先に起動した場合は診断だけを期限付きで再試行し、照合前に業務 RPC を送らない。backend は Web の ready を待たない。Web が不一致で止まっている間にも、正しく初期化できた backend は DB 準備と定期読取を進められる。

`CheckCompatibility` の入力は呼出元の役割、対応 API revision、期待 backend ID・プロファイル、Web の場合は自身の `BUILD_ID`。初回に現在世代の提示は求めない。診断は**公開済みの一つのスナップショットだけ**を読み、呼出元との照合結果（`一致／不一致／未確認`）、backend の実際の ID・プロファイル・revision、`G`、段階、`ready`、対象 ID と理由を gRPC `OK` の応答で返す。ここでの `ready` は backend 全体の業務可否で、Web は「自分の台帳とも一致し、かつ `ready=true`」の場合だけ `GET /readyz` に HTTP 200 を返す。その他は 503。診断・`/readyz` の照会によって backend が DB を開く、MCP に接続する、設定を読み直す、業務サービスを生成する、復旧処理を始めることはない。

## 各組の判定と業務 RPC の受付

既知の有効値が違えば「不一致」、必須値やその取得結果が欠ければ「未確認」。以下の読取には一覧、詳細、購読を含む。

### Web から backend へ

| 判定 | プロセス起動と ready | 業務読取 | 業務書込み |
| --- | --- | --- | --- |
| 両側の成果・契約が台帳どおり | 版照合後、backend の準備が完了すれば Web も ready | 現世代で SSR・詳細・SSE を許可 | 現世代の要求を共通受付へ渡す |
| 既知の ID・プロファイル・revision が違う | 配置時に分かれば実体の起動前で止める。通信で判明すれば当該 Web は診断のみ | 業務表示を止める | Web の直接 POST も、対応しない直接 gRPC も拒否 |
| Web 側または期待値が欠落・取得失敗 | 手元で分かった時点で通常起動を打ち切り、Web は非 ready | 診断のみ | 未提示の要求を拒否 |
| backend 側が欠落・旧版 RPC・取得失敗 | 接続して初めて分かる場合がある。`UNIMPLEMENTED` も未確認で Web は非 ready | 前回の表示で代用しない | 操作を転送しない |
| 呼出元との版は一致するが必須 MCP または DB が非 ready | 診断は応答、Web は非 ready | 全プロジェクトで拒否 | 全プロジェクトで書込台帳を引く前に拒否 |
| 切替前の旧 backend に直接到達する経路 | 配備側が旧経路の業務受付を閉じたことを確認してから新しい組を公開 | 旧コードへの直接受付は配備側が遮断 | 新 Web と新 backend は旧実行物への直書きを遮断できない |

Web のサーバー側 `getBackendClient` は gRPC チャネルを共有しても、**業務要求ごと**に診断で照合する。合った世代と本人の版情報をその要求の metadata に付ける。非 ready の間は `/api/decisions/*` の `runWrite`、layout を経由しない `/activity`、既存キャッシュからの描画・SSE の新規配信も止める。既存ストリームは失効通知で閉じ、新規接続から照合し直す。[client.ts 377–413](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/src/grpc/client.ts#L377-L413) [_shared.ts 225–230](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/app/api/decisions/_shared.ts#L225-L230) [answer/route.ts 59–67](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/app/api/decisions/answer/route.ts#L59-L67) [activity-document/route.ts 9–18](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/app/activity-document/route.ts#L9-L18) [v1/route.ts 22–34](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/web/app/api/activity/changes/v1/route.ts#L22-L34)

backend の業務サービスは、Web 経由・直接 gRPC・CLI とも同じ受付を通す。正規の CLI は自分の対応 revision と独立に指定した期待 backend で照合でき、Web の来訪を待たない。各要求ではまず metadata の役割・期待実体・契約・世代・Web の ID を検査する。欠落・不一致・旧世代は `FAILED_PRECONDITION`（Web の書込みは HTTP 409）。台帳の読込中は、現世代と必要な項目を提示した要求を準備中として扱う。台帳読込後も正しい現世代の要求で依存先が未準備なら `UNAVAILABLE`（同 503）。診断サービスはこの業務受付を通らない。[grpc/mod.rs 1060–1077](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L1060-L1077) [cli/main.rs 210–215](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/cli/src/main.rs#L210-L215) [cli/main.rs 360–381](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/frontend/cli/src/main.rs#L360-L381)

`GetOverview` などの読取、`WatchState` の購読、`AnswerInquiry`、`WithdrawInquiry`、`ApproveGoalMerge`、`ApproveGoalRegistration`、`RejectGoalRegistration` の全書込みに適用する。書込みでは、後述する共通の排他の下で判定してから書込台帳を引く。過去の成功を返す経路にもこの順序を適用する。既存の権限制御、入力検証、承認待ちが同じ接続・cwd のものかを確かめる `check_pending` は引き続き必要である。[grpc/mod.rs 976–1025](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/mod.rs#L976-L1025) [write_ledger.rs 127–181](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/write_ledger.rs#L127-L181) [grpc/writes.rs 349–372](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/writes.rs#L349-L372)

### backend から各 MCP 接続先へ

| 判定 | プロセス起動・通信 | 接続の ready | 業務読取 | 業務書込み |
| --- | --- | --- | --- | --- |
| 対応する成功応答の3値が期待値と一致 | stdio 子は既に起動済み。HTTP は既存サーバーでセッションを確立中 | `notifications/initialized` が成功したら、この接続を利用可 | 全必須先の照合後、この接続で許可 | 実際の書込先の接続でも成立した場合に許可 |
| 正常な3値のうち通信版・製品名・製品版のどれかが違う | 応答受信後に判明。所有する子を終了、または取得した未保存セッションを閉じる | 不可・不一致 | `tools/call` 送信0件 | 同左 |
| backend の期待値／対象 ID の行がない、または読めない | 該当先は子の起動・HTTP 接続の前で止める | 不可・未確認 | 送信0件 | 送信0件 |
| MCP の `result` や3値の欠落・不正、応答 ID 不整合、HTTP のセッション ID 欠落、起動失敗・通信失敗 | 起動または初期化を試行済みの場合あり。取得済みの子・セッションは後始末する | 不可・未確認 | 送信0件 | 送信0件 |

両 transport で同じ照合を、`McpClient::spawn` の `exchange` 成功直後、`SessionInner::establish` の応答本文・ヘッダー確認直後に入れる。一致する前に `notifications/initialized` を送らず、子やセッション ID を使用可能として保存しない。stdio では `kill_on_drop`、HTTP では `close_unsaved` による DELETE を利用する。HTTP サーバー本体は backend の所有外であり、応答時点で相手が割り当てたセッションまでが後始末の対象になる。ID を受け取れないときは相手側の解放を確認できない。[mcp/client.rs 432–460](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L432-L460) [mcp/http.rs 191–223](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L191-L223) [takt serverHttpTransport.ts 49–67](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/infra/mcp/serverHttpTransport.ts#L49-L67)

`server_id` は期待値を選ぶキーであり、合格は**今回の実接続**に結び付ける。設定の `project.server` と `project.writeServer` の実効値を別々に解決する（後者の省略時は前者）。stdio はサーバー ID・プロジェクト・レーンごとに子が異なる。HTTP の画面・書込みで共有されるセッションと、poller がプロジェクト用に作るセッションも、それぞれの初期化応答を照合する。同じ URL や ID の過去の合格を貸し出さない。backend が終了依頼を送る有効な manager 用 MCP レーンにも適用し、その先の manager の版は検査しない。[config.rs 596–634](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/config.rs#L596-L634) [grpc/resolve.rs 47–82](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/resolve.rs#L47-L82) [mcp/registry.rs 45–58](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/registry.rs#L45-L58) [mcp/registry.rs 266–282](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/registry.rs#L266-L282) [mcp/registry.rs 344–378](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/registry.rs#L344-L378) [poller.rs 646–665](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller.rs#L646-L665) [poller_gh.rs 146–175](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller_gh.rs#L146-L175) [poller_gh.rs 282–292](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller_gh.rs#L282-L292)

backend の業務 ready は**全必須先の一致**を必要とする。各プロジェクトの実効読取先・書込先、自動終了が有効で manager 用 stdio と Local の対象プロジェクトがある場合はその宛先も含める。未使用の設定項目への接続は行わない。照合した実ハンドルを poller・RPC に引き渡すので、HTTP 読取・stdio 書込なら書込子の起動も先行する。後から開く画面用の別レーンも初回利用前に照合する。読取は `Poller::read_cycle_once_inner` と画面 RPC、書込みは `WriteLane::connected_source` から実送信までに適用する。必須先または使用するレーンの失効を検出したら、健全な他プロジェクトも含めて新規業務を閉じる。途中まで集めた値で全体の概要を返すことを避けるためである。[poller_cycle.rs 147–169](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller_cycle.rs#L147-L169) [poller_cycle.rs 230–249](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller_cycle.rs#L230-L249) [grpc/lanes.rs 55–88](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/lanes.rs#L55-L88) [grpc/resolve.rs 293–302](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/resolve.rs#L293-L302) [grpc/writes.rs 110–123](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/writes.rs#L110-L123)

## 失効と送信開始を同じ排他で順序付ける

**共通の同期点は、backend プロセスに一つ置く mutex と、その短い排他区間で行う実 transport への最初の非ブロッキング書込みである。** mutex が保護するのは、現在の `G`、現在の台帳・実効設定、全必須先の確認状態、業務実装への参照と試行ごとの送信状態である。診断用の読み取り専用スナップショットもその更新と同時に公開する。既存のプロジェクト別 `write_gate` は同一レーン内の書込順を保つ。同じレーンを使わない必須先の失効は共通 mutex が扱う。[mcp/client.rs 463–482](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L463-L482) [mcp/http.rs 147–159](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L147-L159) [grpc/resolve.rs 88–102](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/resolve.rs#L88-L102) [poller_cycle.rs 114–129](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/poller_cycle.rs#L114-L129) [mcp/registry.rs 415–437](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/registry.rs#L415-L437) [grpc/lanes.rs 52–86](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/lanes.rs#L52-L86)

| 事象 | 共通 mutex 内で確定すること | 解放してから行うこと |
| --- | --- | --- |
| 業務の受付 | 呼出元の契約・`G`、業務 ready、全必須先、解決対象が現在の設定に属することを確認する。拒否なら台帳照会・登録は0件。照合時点の `G`、対象 ID・プロジェクト・cwd・接続条件・期待版、使う子／HTTP セッションの参照をこの場で固定する。適合した書込だけが同じ区間で `WriteLedger::begin` 相当の照会・予約・再応答可否の決定を行う。 | 新規の試行は受付で固定した参照をそのまま使う。進行中の結果待ち、パラメータの準備、レーンの取得、I/O は外で行う。 |
| 必須先の失効・対象の差替え | 失効した実ハンドルと登録中のハンドルを突き合わせ、現役のものなら `G` を更新し、全体を非 ready にする。新しい接続や設定を業務に見せるより先に公開する。番号は同一プロセス内で再利用しない。 | 旧購読の打ち切り、ハンドルの後始末、新しい設定・接続の照合を行う。すでに送信開始した要求には、可能な範囲で元の応答を受け取らせる。 |
| 送信待ちの試行 | 実際に書く担当が `G`、全必須先の一致、業務 ready、解決した相手と現在の相手、実ハンドル、試行が未送信であることを再確認する。同じ区間で先頭の最大 4 KiB を対象に、下記の非ブロッキング書込みを1回だけ行う。 | 送信開始済みなら同じ要求の残りと応答を処理する。未送信で書込可能待ちなら mutex を返して待ち、次の試行で**全条件**を最初から確認する。 |
| 初期化・古い業務の完了 | 初期化の結果は開始時の `G`・対象・ハンドル・初期化試行がすべて現役で、その世代がまだ確認中の場合だけ採用する。`Ready` を公開できるのは全必須先と業務依存がそろった初期化処理だけ。 | 旧初期化結果は破棄する。旧要求の結果は世代と試行 ID が等しい元の台帳記録にのみ反映し、新しい接続の合格、ready、画面投影を更新しない。 |

初回の準備に失敗した世代は `Blocked` で終了する。復旧処理は新しい `G` を発行して照合する。設定・台帳の変更、子の死亡・再生成、HTTP セッションの失効を観測した経路はすべて、上表の失効処理を通す。`resolve_project` が poller より先に新設定を読んだ場合も、旧世代で解決済みの宛先を使わない。失効通知は元の世代とハンドルに結び付け、遅れて届いた旧セッションの通知で新セッションを失効させることも防ぐ。この順序が扱えるのは backend が検出・公開した失効までである。相手で未観測の故障が先に起きていた場合は応答結果で扱う。

### 実 transport が送信を始める境界

- **stdio** は、JSON をバイト列に変換し、末尾に改行を付けて送信担当のバッファに準備する。対象の子の stdin パイプの書き手で、共通 mutex 内から先頭部分を非ブロッキングで直接書く。`BufWriter::write_all` がユーザー空間で受け取った件数は数えない。現行 `McpProcess::send` のバッファ・flush と応答待ちはここを分ける必要がある。[mcp/client.rs 439–446](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L439-L446) [mcp/client.rs 486–508](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/client.rs#L486-L508)
- **HTTP** は、固定版と同じく業務要求ごとに専用の HTTP/1 接続を張る。受付で固定した MCP セッション、初期化済みのエンドポイントと接続相手、要求の ID を実ソケットの書き手に渡す。TCP の接続と HTTP メッセージの準備は mutex の外でよい。別の接続先へ解決された場合やセッションが変わった場合は、失効を確定して業務バイトを渡さない。HTTP ドライバがこの要求の先頭バイト（ヘッダーも含む）をソケットに書く箇所を上表の同期点にする。ユーザー空間の追加バッファの下で実ソケットへの `try_write` 相当を実行し、別要求とのパイプライン・書込みの合流・ドライバによる自動再送をさせない。現行の `self.client.request(request)` や Future の最初の poll では、まだそのバイトを渡した保証がない。[backend/Cargo.toml 16–21](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/Cargo.toml#L16-L21) [mcp/http.rs 98–108](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L98-L108) [mcp/http.rs 305–330](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L305-L330) [mcp/http.rs 570–578](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L570-L578)

正のバイト数を OS が受け入れた瞬間に、この試行の送信開始を1件と数える。同じ mutex を保持したまま試行に「開始済み」を記録してから解放する。`WouldBlock` など確実に0バイトであれば未送信のまま。キューへの投入、送信許可の発行、別タスクの起床では開始済みにしない。待機を打ち切って「未送信」を返す場合は、同じ mutex で試行を終了させてから返すので、遅れて起きたキューの処理も送れない。呼出元だけのタイムアウトでは、切り離して実行中の書込みを未送信と断定しない。

共通 mutex 内でソケットの書込可能待ち、非同期キューの完了待ち、DB 操作、レーンの取得、再接続、全量の flush、応答受信を行わない。`write_gate` 等を要する側は先に取得し、失効処理はそのレーンの解放を待たずに世代を閉じる。したがって、送信開始が先なら、長い応答待ちの途中でも診断は新世代の非 ready を返す。元の要求の残りのバイトは同じ接続でだけ処理する。接続を失えば次の接続で続きを書いたり、新しい要求として送り直したりせず、下表に従う。

### 書込みの結果、再接続、台帳の寿命

| 送信開始と根拠 | 元の試行と書込台帳 | その後に許す操作 |
| --- | --- | --- |
| 失効が先、または接続・初期化の失敗で業務バイトを一つも渡していない | 送信0件。受付後に予約済みなら `Failed` として待機者に知らせて予約を除く。送信前の世代切れは `FAILED_PRECONDITION`。 | 正しい世代での再照合後、呼出元が明示した新しい要求は同じキーを使える。保留中の旧要求は送らない。 |
| 開始が先で、当該要求と対応する成功・明示的な不受理応答を確認した | 送信1件。成功は元の試行で `Succeeded`、適用されなかったことが確定した拒否は `Failed`。失効後に応答しても送信件数は増えない。 | 元の呼出元に確定した結果を返せる。別の世代・対象の成功として返さず、書込みを自動再送しない。 |
| 開始が先で、部分書込み後の切断、期限切れ、本文破損などで適用の有無が不明 | 送信1件、適用件数は不明。`Unknown` を保持し、結果不明を返す。本文なしの HTTP 404 も未処理の証拠にしない。 | 同じ backend の台帳記録が有効な間、同じキーの書込みを新世代でも再送しない。再接続が成功しても自動再送しない。 |
| HTTP 404 に JSON-RPC `-32002` が付き、当該試行の相手・セッション・応答との対応から「その要求は未処理」と確定できた | 送信開始は1件、業務適用は0件。失効を公開し、その試行は既知の未適用として `Failed` で終える。対応や意味を確かめられない応答は `Unknown`。 | セッションの再確立は許す。第2版では**業務の自動再送はしない**。新世代で全先を照合し、元と同じ操作・論理対象を呼出元が明示的に再要求した場合だけ新たに1回送る。旧送信を含む transport 上の開始は計2件になり得る。 |

ここは固定版の HTTP 実装からの変更を含む。固定版は識別できたセッション失効時に再確立し、未処理と判断した要求を1回再試行する。書込みで素の 404 を受けた場合はその場で再送しない。第2版は、全体の世代が進んだ後に旧呼出元の許可で書かないため、再接続と再要求を分ける。固定した takt は未知のセッションに本文なしの 404 を返し得る。[grpc/lanes.rs 52–86](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/lanes.rs#L52-L86) [mcp/http.rs 515–566](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L515-L566) [mcp/http.rs 816–827](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/mcp/http.rs#L816-L827) [takt serverHttpTransport.ts 41–46](https://github.com/j5ik2o/takt/blob/9416940f1329c3abd8a121e9ac261d0e2800b688/src/infra/mcp/serverHttpTransport.ts#L41-L46) [grpc/failure.rs 131–180](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/failure.rs#L131-L180)

冪等キーの記録には元の `G`、操作・引数、解決した対象、試行を結び付ける。受付で古い `G` を拒否してから、正しい要求だけが既存の台帳を引く。進行中の待機・成功の再応答は元の対象・世代の正当な要求に限る。新世代の正当な要求が旧 `Succeeded` のキーを示した場合も、元の成功を返さず `FAILED_PRECONDITION` とする。記録のある `Unknown` を結果不明のまま返し、進行中の操作も二重に起動しない。既知の未送信・未適用の操作をやり直すときは、同じ論理対象にだけ同じキーを使う。別対象への新しい操作には新しいキーを付ける。世代ごとに空の台帳を作って重複抑止を失うことを避ける。

現行 `WriteLedger` は backend プロセス内のメモリで、確定記録の保持期間は1時間である。キーなしの要求には再要求間の重複抑止がない。再起動または保持期限後は成功・結果不明の記録も消え、再照合した呼出元からの同じキーを新規として受け付け得る。旧 `bootId` の metadata は再起動後も拒否する。過去の操作の適用を確かめず自動再送する約束や、再起動をまたぐ一度限りの適用保証は設けない。[grpc/write_ledger.rs 3–11](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/write_ledger.rs#L3-L11) [grpc/write_ledger.rs 25–35](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/write_ledger.rs#L25-L35) [grpc/write_ledger.rs 86–107](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/write_ledger.rs#L86-L107) [grpc/write_ledger.rs 127–169](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/write_ledger.rs#L127-L169) [grpc/write_ledger.rs 192–205](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/backend/src/grpc/write_ledger.rs#L192-L205)

## 既存の候補・観測を使う場所

| 時点 | 再利用するものと、そこで判定できる範囲 |
| --- | --- |
| checker と inspect の起動前 | 既存の候補は、チェッカーが検査した正規化パスの実体を inspect に引き渡す。先行して検討した追加差分は checker のシェルと隣接する Node 補助の完全コミット・各 blob ID・配置後の SHA-256 を独立な期待値と照合する。隔離記録では一致1件で checker・inspect が各1回、部分取得を含む異常14件で双方0回。daemon は不在条件、inspect は合成 TAKT での観測である。固定した dash の Make は現在も checker と Python を順に実行する構成で、上記3段の差分は保存候補である。ここから再利用するのは「照合した実体を使う」「欠落時は次を起動しない」という判定で、Web や MCP の通信相手の版は別に確認する。[Makefile 45–56](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/Makefile#L45-L56) [takt-check.sh 8–16](https://github.com/j5ik2o/takt-dash/blob/9c4c27087451df7d553e75dda6c0f6ecd9e5b755/scripts/takt-check.sh#L8-L16) |
| Web と backend の配備時 | [#546](https://github.com/j5ik2o/takt-dash/issues/546) の台帳と同一時点の読み戻しを使う。選定 tree、Web の BUILD_ID・配布一式の指紋、backend 実行ファイルの指紋・両側の版表示を突き合わせ、同じ接続・保存投影の `/projects` と `/`、`GetOverview` と `GetRunDetail` を照合する。旧旧・旧新・新旧・新新の模型はすべて起動・HTTP 200。新 Web＋旧 backend では run なし5件が正しく見えても、所属を見分ける1件は一覧が空・詳細が A だった。全条件に合ったのは新新の模型1組。候補 Web の BUILD_ID、旧新の配布一式・実行ファイルの指紋は保存資料で未取得で、実機の組は未確認である。 |
| アプリの利用開始後 | #176 で追加するのは、現在到達した backend と今回確立した MCP 接続に対する版照合、ready の判定、RPC と `tools/call` の受付制御である。配備時の画面/API 読み戻しは機能を確かめ、実行時の照合は相手の差替えを検知する。 |

checker と inspect の用途は、共有 TAKT の対象版・フック復旧・隔離 run 可否の通知待ちを継続する。#546 の採否と実機配備は配備の判断として残す。両者の保存記録を #176 の実装成功または配備承認に数えない。

## 未実行の受入条件

以下は入力に対する合否の基準である。`W` と `B` は登録済みの Web・backend の成果 ID、`R` は一致する API revision、`K` は同一内容の1件の書込キーを表す。`G1` と `G2` は同一 backend の順に異なる世代、`Gf` は失敗時の世代、`Gn` は復旧後の別世代とする。件数は**その行の操作による増分の期待値**で、「送信」は業務 `tools/call` の最初の実バイトの引渡しを数える。診断、TCP 接続、`initialize`、完了通知、後始末、応答受信は送信件数に含めない。

### 成果と接続先

| 行 | 入力・操作 | 期待結果 |
| --- | --- | --- |
| 01 | 同じ Web 配布根を逆順に列挙し、mtime だけを変える。別ケースで通常ファイルの1バイト、実行モード、リンク先をそれぞれ変える。 | 前者の Web 指紋は同じ。後者は各変更で指紋が違い、元の台帳を使った配置は起動前に停止する。外部リンク・読取り失敗なら指紋は未確認。 |
| 02 | Web ID `W` のまま別バイト列の配布物を登録する。別ケースで backend ID `B` を異なる最終実行ファイルまたは異なるプロファイルに再使用する。並行登録も同じ条件とする。 | 役割別の一意キーが競合する。先に確定した対応だけを残し、別指紋・別プロファイルの登録を拒否してその台帳を公開しない。同じ内容・属性の再登録は同じ対応を返す。 |
| 03 | 両者の短縮 SHA を同じにして、release 指定に対し既に起動中の debug 成果へ接続する。画面を開かず正規の判断 POST も送る。次に Web の埋込み ID を欠落させる。 | 同じ debug 成果を配置した時点でも release 用の指紋と異なれば起動前に止める。起動済みの相手では ID または profile 不一致、埋込み ID の欠落は未確認。いずれも Web `/readyz` は 503。POST は 409、backend の書込台帳照会・登録・業務送信はすべて0件。 |
| 04 | 読取先 A は一致させる。別の書込先 B から、要求値と独立に選んだ異なる通信版、製品名、製品版を一項目ずつ返す。stdio と HTTP の双方で、`result: null`・版の欠落、期待台帳の B 行欠落も扱う。 | 各不一致または未確認は全体非 ready。B への完了通知・全先の業務送信は0件。期待行欠落なら B の起動／接続も0回。既存 mock の要求値の echo では通信版不一致を再現できないため、応答値を独立に固定した入力を使う。3値を同じにした別ビルドは宣言一致までで、同一実体・動作の証明として合格にしない。 |
| 05 | 旧 backend が診断に `UNIMPLEMENTED` を返すか、過去の概要を保持する Web の接続先が差し替わる。旧 backend への直経路も切替対象に含める。 | 共有チャネルや以前の HTTP 200 では合格にしない。新 Web は `/readyz` 503、業務データ・SSE の新規配信・書込の転送は0件。配備側が旧経路の業務受付の終了を確認してから新しい組を公開する。 |

### 待受け直後、依存先が故障したとき、復旧したとき

この表では毎回、同じ listener に `CheckCompatibility(role=web, webBuildId=W, expectedBackendBuildId=B, expectedProfile=release, dashApiRevision=R)` を送る。業務の対照は、診断が返した**現世代**と正しい metadata を持つ直接 `GetOverview` と `AnswerInquiry(K)`。照合済みの起動状態を観測する間、診断を繰り返しても DB open・MCP 初期化の呼出し回数は増えない。

| 行 | 起動条件／故障 | 診断 RPC の応答と Web `/readyz` | 業務受付・台帳／送信 | 復旧・次の操作 |
| --- | --- | --- | --- | --- |
| 06 | 正しい台帳。Web を先に起動する順と backend を先に起動する順。 | listener が応答可能になれば業務の準備中にも `OK`、埋込み `B/release/R`、当該 `G`、`ready=false`、現在の段階。Web は 503。 | 準備中の適合要求は `UNAVAILABLE`、書込台帳の照会／新規予約 0／0、送信0。 | 全必須 MCP と DB の準備後に同じ起動試行で `Ready`、照合一致、Web 200。初回概要が読め、明示した書込1件の業務送信は1回。 |
| 07 | 全必須 MCP の初期化が成功した後、SQLite を開けない。 | `OK`、`B/release/R`、組は一致、`Gf / Blocked / ready=false / SQLITE_OPEN_FAILED`。Web は 503。 | 直接読取・書込とも `UNAVAILABLE`。委譲先は空、台帳照会／新規予約 0／0、業務送信0。 | DB の原因解消後、初期化処理が `Gn` で再照合して DB・store を構築する。`Gn` の診断が ready、Web 200。旧 `Gf` は拒否し、新要求だけを通す。 |
| 08 | 必須 MCP `X` の `initialize` 応答が期限切れ。 | `OK`、`B/release/R`、組は一致、`Gf / Blocked / ready=false / MCP_INITIALIZE_TIMEOUT(X)`。Web は 503。 | 直接読取・書込とも `UNAVAILABLE`。DB 準備前、台帳照会／新規予約 0／0、業務送信0。X の初期化は試行済み。 | `Gn` で X の新しい初期化・全先の照合・DB 準備が成功してから ready、Web 200。`Gf` の遅い成功応答だけでは ready にならない。 |

### 失効順、直接呼出し、書込結果

同じ要求を Web 経由と直接 gRPC の双方から**別ケースとして**受け付ける。同じ前後関係は stdio の子と HTTP のセッションの両方に適用する。以下の「予約1」は `K` が未使用だった場合を指す。HTTP クライアントへの 409／503 は、明示的な拒否が backend から Web へ戻った場合の値である。

| 行 | 前後関係を固定する入力 | 受付・台帳・実 transport での期待結果 |
| --- | --- | --- |
| 09 | 受付後、論理上の書込先 X を維持したまま、同じ設定 ID の別実体へ差し替え、送信担当が最初のバイトを渡すより先に失効を確定する。 | 旧要求は `FAILED_PRECONDITION`（Web 409）。予約1、実送信0。`Failed` で予約を除き、古いタスクは新しい宛先へ送れない。再照合後の明示的な新要求だけが同じキーで進める。 |
| 10 | 書込先 X は健全。要求をキューに積んだ後、**別の必須先 Y** を失効させる。先頭書込みを試したが `WouldBlock` のまま Y が失効する順でも確認する。 | いずれも予約1、X への実送信0、`FAILED_PRECONDITION`（Web 409）。全体非 ready。後からキューが空く・書込可能になる・旧 Y の照合が成功する、のいずれでも旧要求は送れない。 |
| 11 | X の最初の非ブロッキング書込みが正の値を返した直後、Y を失効させる。X の成功応答は遅らせる。 | 予約1、開始1、追加送信0。応答待ちの間に失効処理は完了し、診断は新世代・非 ready を返す。対応する成功応答を受けたら元の試行だけを `Succeeded` として返す。新世代の ready や投影は変わらない。 |
| 12 | 11と同じ順で、先頭部分だけを書いた後の切断または応答期限切れ。 | 開始1、結果 `Unknown`、追加送信0。適用件数は未確認。同一プロセス・保持期間内は、再接続して全体が ready になっても同じキーで再送しない。 |
| 13 | 送信前のソケット接続失敗／初期化失敗。別ケースで、既に1回送った HTTP 要求に、対応が確認できる `404 / -32002` が返る場合と本文なしの 404 が返る場合を比べる。 | 接続失敗は開始0の既知未送信。`404 / -32002` は開始1・未処理、本文なしは開始1・結果不明。いずれも自動の追加送信0。確実な未送信／未処理だけが、再照合後に同じ論理対象へ明示的に再要求すれば同じキーで再び送れる。 |
| 14 | 直接 `AnswerInquiry(K)` が `G1` で成功済み。`G2` が既に ready になった後、同一内容・同じ `K`・**旧 `G1` の metadata** で直接再要求する。 | `FAILED_PRECONDITION`。再要求による台帳照会0、予約0、再応答した過去の成功0、実送信0。先の成功記録は元の対象に残る。`G2` の正規 CLI は新しい操作を Web なしで行える。 |
| 15 | 結果不明を記録した backend を再起動する場合と、同一プロセスで1時間の確定記録保持期間が過ぎた場合。 | 再起動前の世代を示す要求は受付拒否。再照合後の現世代・同じ `K` の明示的な要求は、記録が消えていれば新規として扱い得る。以前の適用回数を確定したり自動で再送したりしない。 |

## 設計レビューの指摘との対応

| レビューの論点 | 改訂した箇所 | 受入行 |
| --- | --- | --- |
| 論点1　成果 ID・指紋の範囲と MCP の宣言 | 「配備台帳が指定する組」で信頼元、Web 指紋のバイト列、役割別 ID の登録競合を定義。echo と交渉結果の限界は「現行の backend」と接続先の表に明記した。 | 01〜04 |
| 論点2　失効・再接続と書込み | 「失効と送信開始を同じ排他で順序付ける」で全体停止、別の必須先との競合、実 transport、結果不明、再起動と保持期限を定義した。 | 09〜13、15 |
| 論点3　直接 gRPC の拒否 | 「各組の判定と業務 RPC の受付」で要求ごとの世代照合を台帳照会の前に置き、旧 backend の遮断を配備側の条件にした。 | 03、05、07・08、14 |
| 論点4　障害時の診断 | 「待受けと業務サービスの初期化順」で同じ listener に独立した診断と委譲先が空の業務サービスを登録し、MCP・DB の故障を別状態として返す。 | 06〜08、11 |
