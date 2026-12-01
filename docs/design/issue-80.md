# run 詳細を先に開き、ログをレコード単位で読む

[issue #80](https://github.com/j5ik2o/takt-dash/issues/80) の AC1〜6 は本文の受け入れ条件の順番を指す。2026-11-30 に origin/main の `f547791`、旧設計 `cf1b097`、項目578の11月28日の全件採用記録を照合した。0063765 の独立レビュー（重3件・中4件）を採用した。以下は実装前の設計である。

## どこまで先に進めるか

現行の `RunDetailLoader` は GetRunDetail の後に loadServerState を呼ぶ。ログだけは既に LiveRunLog が独立して更新し、レポート・指示書も RunContentToggle が開いたときだけ読む。#40 の要求間隔を伝える proto、backend の段階読み（#488）とそのテスト修正（#490）は main にある。一方、`app/api/runs/[slug]/` の下にあるのは content と updates だけで、詳細 route・LiveRunDetail・共有 lastRunDetails・レート選択は未導入である。state の再検証による RSC の再取得も残る。#130 の負荷ゲートは未合格であり、PR 1b の実測では L1 の2周が97本/62本、p50 が5.42秒/7.92秒、L3 の takt-mcp が67.4%/52.5%だった。これは #488 前の測定である。段階読みを入れた後にも同条件での合格が必要になる。[#130 の実測](https://github.com/j5ik2o/takt-dash/issues/130) [#40 の設計](issue-40.md)

| 段・前提 | 対象と受け入れ | 後方互換 | 実装段で通すテストと計測 |
|---|---|---|---|
| A1 元帥が秘密の節を再確認した後。#40 の追加変更は不要 | proto・Rust の公開用投影と読み取り、BFF/grpc-client の updates 50秒化・失敗分類・控えの版検査。AC2〜5 の供給契約。新旧でカーソルを分離し、窓を越すと必ず reset | 新フィールドは追加のみ。能力指定のない要求は従来の20行 reset。旧ログ・掃除済み・リモートも読む | proto-gen/check、旧新の wire/toJSON、3経路の伏せ、P3/P4、45/50秒、E12。32 run の保持量、リモート道具回数、初回・空・差分の実バイト数 |
| A2 A1 の後。現行の LiveRunLog と updates BFF を使用 | AC2・3 と AC4 の画面。種類・検索・ステップ・強調・追従。updates 側の AC5 通知まで。現行 loader は詳細を待つため AC1 は B に残す | 旧 backend は lines 表示。フィルターは構造化応答のときだけ有効。RSC 更新でログ状態を作り直さない | 状態変換の例と PBT、閉じ直した詳細・入力・スクロール維持、旧版の空応答・通知。2タブで RSC/updates の回数を別々に数える |
| A3 A2 の後。#40 を待たずにログ単独の完了を判定 | AC2〜4 を合成 run の Chrome で確認。本体・セッションへ追記して再読み込みなしで3秒以内（ローカル）、上を読んでいる間は位置を維持 | 現行 flow-9 の RSC 待ちを保ち、構造化レコードの別シナリオを追加。360/390px、従来の content 遅延取得も通す | 種類別と検索後のスクリーンショットをモックと並べる。初回最大窓の帯域・取得と描画時間、負荷条件は末節。各段で make done |
| B A1〜A3 と #40 PR 2a の詳細 route・復元・控えを前提 | AC1・5、要約表・出どころ・バッジ・戻り先。詳細とログを別部品にする。AC6 で閉じる | 旧 detail の追加値欠落、従来の直リンクと HTTP 404 を維持。flow-9 の待ち先変更は #40 2a が所有し、その後に追記の検査を重ねる | ページ単位の1秒、遅い実通信、404、旧版の控え・日時の復元。2a と 2b の前後で RSC・detail・updates の数を別計測。make done |
| #40 PR 3 との結合 | 2b で router.refresh 廃止後、負荷ゲート合格・選択 UI 導入時に LiveRunDetail と LiveRunLog が同じレートを使う。既定1秒・2/5/10秒・hidden の停止と復帰 | ゲート前の A と B は既存の固定1秒で動く。遠隔のデータ鮮度には後述の下限がある | 選択・再接続・複数タブで #130 を再計測。遠隔の鮮度と選択値に差があるときは取得時刻と下限を明示 |

A1〜A3 は #40 の利用者向け1秒公開を伴わない。B が必要とするのは 2a の取得経路であり、#40 PR 3 全体の合格を B の開始条件にはしない。2a の設計にも #80 の復元項目と通知の共通化を追記する。設計上の見積もりは A1=8、A2=5、A3=3、B=5（旧設計の基準で #362=5）。A3 の合格はログ側 AC2〜4 まで。B で初回通知の AC5、AC1、最終 AC6 を受け入れる。2a〜2b の間は detail 1秒＋updates 1秒に SSE 受信ごとの RSC 読み直しが重なる。経路別の回数/分・p95 を残す。2b 後は RSC 再取得0を確かめる。#130 の再合格は PR 3 の条件である。DB、TAKT の出力形式、CLI の変更はない。

## 要件と要約の初回描画（AC1・5）

`docs/requirements.md` 2.4 のローカル JSONL・worktree 側の保存場所、2.5 のモックと画像3枚、2.6 の信頼範囲、2.7 の鮮度を前提とする。2.5 の #76 決定通り24時間集計を作らず、既存の使用量レコードだけ表示する。実装時に2.4/2.5へセッション由来の推定時刻、直近窓、二段階表示を明記する。#79 のアクティビティは別担当。

1. RSC は layout と共有する要求内キャッシュの loadServerState（GetOverview＝backend の状態ストア）で slug が一致する Run を探す。error が無い今回の GetOverview 成功応答に一致した run は存在確認済みとして、下表・バッジとログの骨組み（role=status、aria-busy）を返す。リモートもここで takt_get_run の完了を待たない。hydrate 後の LiveRunDetail が同じ slug の detail を取得し、LiveRunLog は独立に初回 reset を要求する。受信は slug とマウント世代を検査し、遷移前の遅着応答を捨てる。
2. 完了 run は runs に載らないことがある。未掲載なら、ヘッダ確定前に GetRunDetailRequest に追加する `store_only = 2` を指定する。backend の store.find_run_project は runSlug と task.runSlug/sourceRunSlug の双方を索引として使う。既存の resolve_run_target と同じ存在判定を行い、該当した Run または TaskEntry から project・server・goal・task・開始など確定できた値だけで応答する。ここではファイルも MCP も読まない。省略時は現行の完全な GetRunDetail。store_only の結果は完全な詳細の控えに書かず、未取得の配列は「取得中」とする。旧 backend は指定を無視して完全な詳細を返す。明示的な不在・slug 不一致は notFound()。存在判定をまたぐ loading.tsx/Suspense を置かない（#429）。snapshotLoaded は取得失敗＋控えありでも真になる。error または控えだけなら存在は未確定。接続不能なら後述の公開保証を確認できた控えと取得時刻に通知を重ね、不在が確定するまでは404にしない。既に開いた run が消えた後の detail の404は消失を画面に示し、次の直リンクは HTTP 404 を返す。
3. **AC1 の計測**は概要・プロジェクトでのクリック（直リンクは navigationStart）から要約の値が入った表の初回 paint まで。骨組みだけの時刻は数えない。ローカルと状態に載った遠隔でログ/詳細を別々に保留し、要約 ≤1000 ms、その時点でログの読み込み表示、解放後にレコード表示を検査する。production build・LAN 相当・初回/再訪各10回の全値と最大値を記録する。runs に未掲載・タスクには残る遠隔履歴の直リンクを独立系列に加え、store_only が上流を呼ばず同じ1秒を満たすこと、どちらにも無い slug は HTTP 404 であることを確認する。AC1 の対象は新 Web/BFF＋新 backend の、応答可能な状態ストアに Run または関連タスクがある run（遠隔 MCP 遅延を含む）。GetOverview 自体を遅らせた試験でも計時し、この条件で1秒を超えたら失敗とする。状態ストアが接続不能・期限切れなら AC5 の縮退表示として別記し、1秒達成には数えない。旧 BFF・旧 Web・旧 backend の混在は互換試験であり1秒の対象外。GetOverview は旧来30秒、旧 backend の store_only 無視では完全照会の最大50秒が残る。完全不在の直リンクは HTTP ステータスを、遅い MCP の既知 run は初回 paint を別々に測る。

| 要約項目（値の下に実際の取得元を表示） | 状態ストアによる初回 | 詳細が届いた後 |
|---|---|---|
| サーバー、ゴール、runSlug、要約、右上の run 状態 | Run.serverId → servers.name、goalId → goals.name、runSlug、summary、status | detail の同名項目で補完。解決できない名前は ID |
| 開始と経過、今のステップ、このステップ、最後のログ | Run.startedAt、currentStepName、currentStepNumber/totalSteps、currentStepStartedAt、lastLogAt。steps の末尾から現在地を推定しない | detail.startedAt/currentStep/currentStepExecutionCount/lastLogAt。現在時刻はクライアント時計、formatHms は Asia/Tokyo、経過・「何秒前」は更新時に計算 |
| タスク状態、ワークフロー、反復・フェーズ、モデル | DashboardState に TaskEntry は無い。currentIteration のみ確定。未取得の欄は「取得中」 | detail に TaskEntry.status、step_start の provider/model、phase_start の phaseName、状態由来の位置・総数を追加。workflow・phase は既存 detail。run と task の状態は別表示 |
| 完了ステップ、レポート、指示書 | reports の名前とサイズ、残りは取得中 | チップは detail.stepLogs の完了履歴（状態付き）。reports/instructions は題名だけ。開いた時に限り GetRunContent で上限までの全文を取得 |

GetRunDetailResponse の 26〜31 に task_status、current_model、current_provider、current_phase_name、current_step_number、total_steps を順に追加する。未設定の enum 0・空文字・optional 欠落は「不明」、取得済みの空配列は「なし」。ゼロ回や epoch 日時を補わない。RunDetailContent をクライアント境界に置き、#40 の restoreRunDetail は既存 timestamp と追加6項目を復元する。loader 内 private cache を #40 の last-loaded.ts の lastRunDetails へ統合し、slug と公開保証の版が一致した最終成功のみで初回 loader・詳細 route・LiveRunDetail の表示を揃える。取得失敗時は保証済みの項目だけを残す。

概要とプロジェクトからのリンクにそれぞれ `from=overview` / `from=projects` を付け、戻り先を固定の概要 URL / projectHref(detail.project) に写す。searchParams.from の配列・未知値・欠落は従来の goalId → ゴール、その他 → プロジェクトの順。アンカーは既存の符号化を使う。任意 URL を遷移先にしない。

## レコード API と窓（AC2・4）

**版を要求で交渉する。** GetRunUpdatesRequest の空き番号4に record_version（新 Web は1）、Response の7〜11に records、record_version、oldest_sequence、next_sequence、history_omitted を追加する。BFF も records 用のクエリ指定を明示転送する。既存の epoch・after は組で非負の JS safe integer、next_sequence は「次の要求の after に渡す、今回適用済みの末尾番号」（空窓は0）。source、相対ファイル名、kind、recorded_at、time_approximate、step、iteration、sequence、伏せ済み JSON、truncated を RunLogRecord に持つ。古いデータの日時・step・iteration は optional。

| Web / backend | 応答と適用 |
|---|---|
| 旧 / 新 | 指定なし＝v0。独立した lines の番号・epoch、reset は末尾20、log_tail も20。既存 reset_returns_at_most… テストを保持。新契約のテストを追加。セッション追記だけで旧カーソルを進めない |
| 新 / 旧（旧 BFF を含む） | 応答 version の省略/0 は v0。公開保証版のない lines/logTail は下記の固定要約へ縮退する。存在しない detail フィールドは上表の不明表示。新 BFF は旧 backend の能力を捏造しない |
| 新 / 新 | logsRemoved を最初に適用して停止。v1 は records 欠落＝空。v0 も lines 欠落＝空。追記なしで赤帯を出さない。版が変わった最初の応答は旧位置に対する応答なので、logsRemoved 以外は捨て、位置なし reset を取得してから表示を切り替える。未知版は位置なし v0 を1回だけ要求し、再度未知なら版非対応を表示して自動再要求を止める |

HTTP の record_version は省略/0/1 のみ、epoch/after は両方省略または十進非負 safe integer の対。空、重複（同値も）、符号、小数、上限+1、片側だけ、未知の要求版は400。gRPC でも同じ値域・対を検査して INVALID_ARGUMENT。protobuf の単数フィールドはデコード後には wire 上の重複を区別できないため、重複を拒否する境界はクエリを解釈する BFF、型付き RPC ではデコード済みの1値を検証する。

マウント世代・要求 slug を照合し、logsRemoved、応答版、カーソルの順に見る。位置なし初回の旧 backend は v0 として1回で確定する。モード変更時は古い要求を abort し、新モードの要求世代を進める。v1 の next_sequence=0 は空 reset/空窓の toJSON で省略可、空窓は oldest=1。非空応答の next 欠落、重複番号、差分の穴は適用せず位置なしで取り直す。rows・epoch:after・wire_size の合計・件数・欠落注記を1回の更新で確定する。P3 に v1→v0→v1、空 reset→空差分、未知版2連続、同 slug 再マウント後の遅着と整数境界を含める。生成 TS の toJSON が既定値・空配列を省く形を **実際の BFF JSON** で固定する（通常・空差分・空 reset・logsRemoved・旧フィールドのみ）。failure は detail/updates の専用応答だけに足し、共通 error-response の goals/decisions/content の契約を維持する。proto のフィールド番号再利用、既存型の置換はしない。

**予算の単位。** 窓と初回/差分の応答をともに512 KiB以下、最大200件とする。上限判定は伏せ済みレコードの UTF-8 JSON（BFF の再エスケープ・区切り込み）と protobuf の encoded_len の大きい側。各レコードは envelope 込み16 KiB以内。512 KiB のうち4 KiBを slug・活動・番号・注記などの応答枠として予約し、そこも実際に計測・長さ制限する。残り508 KiBと200件の両方に収まる**最大の連続した末尾**だけを保持する。Web も同じ単位で押し出す。v1 は各行の wire_size を返す（上限計算には自身の桁と区切りも含める）、Web はその合計で判定する。1プロジェクトの v1 32窓ならレコード符号化量は15.875 MiB以内。P個のプロジェクトの上限はその P 倍。v0 集計、ファイル位置、同時読取・遠隔ページの作業領域と RSS のピークを別項目で計測する。v1 は lines と records を二重に送らない。

- 初回・世代違い・未来の after・after < oldest−1 は reset。現在の全窓を返し、表示・カーソルを同時に置換する。途中を落とした場合は history_omitted を立て、「これより古い記録は省略しています」を残す。世代内の継続は after+1…next の全件、該当なしなら next=after。削った末尾番号だけ先へ送ることを禁じる。送信時に予算超過が判明したら、入る連続末尾に共有窓を縮めて **reset**、oldest/next と注記も再計算する。
- 1行に収まらない巨大レコードは、識別・種類・時刻と切詰め注記だけの妥当な JSON にして1番号を与える。読み飛ばした領域・初回の末尾読み・入力の破損は欠落注記に反映する。追記中の未終端行はレコードの確定位置を進めない。次回の入力バッチ用には途中の読取位置と上限付きの保留状態を区別して継ぎ、先頭からの再走査を避ける。巨大/破損行を跨いで捨てた履歴を連続差分として隠さず、境界を切り直して reset する。
- バッファ・ファイル位置は run ごと、タブの受信位置は要求ごと。workflow_start、本体/読取中ファイルの置換・短縮、リモート履歴が旧末尾と接続不能、LRU 再生成・プロセス再起動で fresh epoch。追加ファイルは同じ世代。識別子は再起動にも衝突しにくい起動 nonce と割当番号で JS safe integer に収め、番号の上限前に世代を替える。応答と窓のコピーは run 単位の同じ排他区間で確定する。
- **入場はプロジェクト別・用途別。** 既存 ProjectRunLogs の v0/詳細用 LRU（32件）を維持し、v1 の窓は別の32枠で管理する。v0 と詳細は従来どおり同じ集計を使い、v1 の入場や lease を操作しない。単発の使い捨て読みでは v0 の epoch が毎回変わるため、従来の差分を保てる独立 LRU を選ぶ。コストは両方を読む同一 run の状態・I/O の重複で、#130 と RSS 計測に含める。
- v1 への入場は空きか非保護の最古を選び、読み取り中は要求ごとの参照で保護する。成功した poll（空差分・途中までの成功を含む）は完了時点から60秒の lease を更新する。実装は run ごとの最終成功期限の最大と待ち手の参照数で足りる。失敗・timeout・切断は当該参照だけを外し、既存期限を延長も短縮もしない。最後の参照と期限が共に切れたときだけ LRU 対象。retain による通常の掃除も同じ保護に従い、ログ自体の消失は logsRemoved で通知する。
- 32窓すべて保護中の別 run は v1 のみ RESOURCE_EXHAUSTED／HTTP 429（固定の容量待ち通知と Retry-After）、v0 と GetRunDetail は独立枠で成功する。A1 は同じ試験で32 run を保持→33件目の v0 の初回・追記と詳細成功→v1 のみ容量待ち→別プロジェクトの v1 成功→同じ run の2タブの片方を切断→残るタブの差分と epoch 維持→全参照・期限の終了後に入場成功を調べる。

## 入力と時刻

main の run_log.rs は #162 で本体から provider-events・usage-events・usage-events.phase 等を既に除外している。正規化は (1) 本体/付随、(2) phase1-execution セッション、(3) リモートの3入口とする。ローカルは既存の run_dir/contained_dir の内側に限る。本体の初回は末尾1 MiB、以後はファイルごとの offset と同一性で追う。provider は event_type、usage は #76 の usage_missing/reason と usage.input_tokens/output_tokens/total_tokens（任意の cached_input_tokens/cache_creation_input_tokens/cache_read_input_tokens）を読む。phase ファイルも出どころを分ける。無ければチップは0件。ログの有効化・二重集計をしない。

実機の phase1-execution でディレクトリエントリ20件の basename のみを照合し、20/20が右から「ステップ名-整数-UUID.jsonl」に一致した。ハイフン入り名も右から分解する。整数は同じ run のステップ履歴で反復と対応したときだけ表示する。run_updates_test.rs の a-implement.jsonl / z-plan.jsonl のような別形は中身の明示 step を優先し、確定できなければ「ワークフロー全体」。時刻なしは**読み取った時点**のファイル mtime を記録に固定し「推定」と表示。後で stat し直して過去の時刻を動かさない。

活動件数は従来どおり全対象を集計し、記録用 offset と別管理する。初回は最近の異なる3ステップを優先し各1ファイル（同時刻は相対名順）、各末尾64 KiB・各最大50件を読み、残りを本体等へ。以後は更新ファイルをステップ間で巡回、1回3ファイル×50件で次回は未処理ファイルから再開する。初めて選んだファイルだけ末尾から、再選択は確定 offset から。64 KiB 境界の途中行は直前の改行まで最大1 MiB戻り、超巨大なら改行まで固定サイズで読み捨て注記を残す。破損した内容をエラー文に貼らない。セッションは kind=provider_event の event のみを取り、content_chunk は件数・レコードを水増ししない。

**入力側の予算。** local updates の1バッチ合計は入力1 MiB（本体・付随・セッション・活動集計の合算）、読み取りチャンク64 KiB、同時に解析する1行は1 MiBまで（上限付きストリーミング解析、行とチャンク以外のデコード/投影作業領域は1読取ワーカー2 MiB以内。超過は値を捨て欠落扱い）、列挙するディレクトリエントリは64件まで。3セッションファイル制限も併用する。本体初回の末尾1 MiB は run 全体の最初のバッチの最大値。各入力種別を巡回し、残りは列挙位置・ファイル identity/offset・改行待ちの状態だけを引き継ぐ。活動件数も全対象を複数バッチに分けて集計する。巨大未終端行は上限後に本文を捨て、改行を見たら欠落を明示する。同一世代の history_omitted は初回の読み飛ばし・破損・容量脱落のいずれでも立ち、空差分でも維持する。世代変更時は新世代の入力履歴から設定する。E12 は9 MiB本体のほか、巨大未終端行、多数ファイル同時初回、長時間の追記の3系列で、読んだバイト・列挙数・一時メモリ・ロック保持時間を記録する。spawn_blocking 開始前、各チャンク/ページ境界、共有状態への commit 前に待ち手・期限を再確認する。ブロック中の OS 読取そのものは中断できない。最後の待ち手離脱後は新しいバッチを起動せず、途中の offset を成功位置として公表しない。

<a id="remote-tail"></a>

### 遠隔 v1 の末尾を確定する条件

TAKT 0.77.0 の `loadRunSessionPage` は、各ページを件数と要約の合計12 KiBで切る。最初の1件はこのバイト数を超えても返り得る。A1 は詳細用の全ページ収集と分け、次の手順を共有読取1回の中で行う。

1. 初回は summary の offset=0、limit=50。確認済み窓があるときは、前回確認した上流の末尾 index から同じ limit で要求し、重なりを調べる。index は上流の0始まりの位置であり、タブに返す epoch/sequence とは別に保存する。各応答で runSlug、collection=stepLogs、offset の一致、非負の安全整数 N=totalCount、returnedCount と配列長・limit、各 index の連続・範囲、nextOffset を検査する。空の run は offset=0、N=0、0件、nextOffset=null の組だけで確定する。非空なら最後の index=N−1 かつ nextOffset=null が**その応答の読取時点の末尾**。範囲外の0件も nextOffset=null になる。ページの truncated は「全件を含んだか」の印で、末尾到達の判定には使わない。
2. 1回目で末尾を得られなければ、信頼できる N>0 に対し **offset=N−1、limit=1** を1回だけ要求する。前回位置が範囲外で N=0 に縮んでいた場合は offset=0、limit=1 で空を確かめる。先頭で返った件数を末尾のページ幅に流用しない。2回目も自身の totalCount・index で検証する。増加して対象が途中になった場合、縮小して要求位置が範囲外になった場合は未確認。件数が同じまま再生成されても2回目単独で有効な末尾なら採用できるが、1回目の行をそれに連結しない。
3. 差分は、同じ履歴世代だと確認でき、前回末尾に当たる同一行とその直後から今の末尾までを、一つの応答で欠けずに照合できた場合だけ採用する。0.77.0 の summary に再生成を識別する世代はなく、slug・件数・末尾 index・表示文字列の一致だけでは同一性を証明できない。上流の総数・末尾位置・確かめられた行が前回と同じなら、未確認の中間履歴を追加せず既存窓を保持する。変化があり、差分の根拠が揃わなければ、**末尾を含む単一応答の連続部分だけ**で fresh epoch の reset を返し、以前の履歴との継ぎ目または先頭が欠けることを history_omitted で明示する。初回の全件取得は省略なし、末尾1件のみならそれ以前を省略した reset。短期間に複数件増え、途中を確かめられなかった場合にもカーソルだけを進めない。
4. 末尾1行が12 KiBを超えた場合も、受信上限内で位置と末尾を検証できれば、公開投影後16 KiB以内のレコード（必要なら固定の切詰め注記のみ）を返せる。MCP の64 KiB応答縮約で行の識別に使う値が切れたときは、それを重なりの証拠にしない。配列・index・件数を検証できなければ未確認扱いとする。

**初回の縮退と再試行。** 末尾を確認できず、確認済み窓もないときは「末尾未確認」を出し、カーソルを発行しない。既存窓があれば行・epoch/sequence・最後の成功時刻を保持して同じ通知を重ねる。古い先頭ページを成功扱いしない。1組の呼出は最大2回、各15秒・backend 全体45秒（待機を含む）で打ち切り、同じ組で追いかけ直さない。新 BFF は50秒、旧 updates BFF は30秒。次の組では、妥当な総数が得られた場合は直近の N−1（空は0）を位置のヒントとして1件で再照会し、その応答で改めて末尾を判定する。ヒントは成功カーソルにしない。未確認が続く間は共有再試行間隔を10→20→40→60秒（以降60秒）に延ばし、確定時に通常間隔へ戻す。必要なページ指定・件数を提供しない版は「末尾追跡非対応」と表示し自動再試行を止める。履歴が動き続ける間の最新到達は保証しない。安定した対応版での回復と、未確認の間に行を落としても次の成功で省略を示すことを別々に受け入れる。

**合成 run による確認（TAKT 0.77.0）。** 一時ディレクトリの meta.json と合成した workflow_start/step_complete だけを使い、実パッケージの `loadRunSessionPage` と MCP の `jsonResult` を呼んだ。index は0始まり。下表は応答の観測で、A1 の受け入れに使う動作を右列に記した。

| 入力・変更（2回の呼出の間） | 実関数が返した値 | A1 の判定 |
|---|---|---|
| 短い行120件／先頭50件は短く以降の step を480文字延長した120件 | 先頭はいずれも50件。旧式の offset=70 は短い方が50件（末尾119）、長い方が21件（末尾90）。119を1件指定すると両方とも index=119、next=null | 長短とも末尾1件を確定 |
| 120→122件 | 119を1件取得、N=122、next=120 | 途中。既存窓を保持し、次回のヒントは121 |
| 120→117件／120→0件、別途120件に offset=121 | いずれも0件、next=null。N はそれぞれ117／0／120 | 範囲外。成功カーソルを更新しない |
| 同じ slug・120件のまま全行を別の合成世代に入替 | index=119、next=null、2回目の行は別世代の値。件数・位置は不変 | 2回目の末尾だけで省略付き reset |
| 末尾 step に2万／8万文字を追加 | 要約1行は20,106／80,106バイト。いずれも119番を1件取得。MCP 応答の step は前者20,004文字、後者4,096文字で後者に omissions | サイズ超過を検出し、識別情報を縮約した行から差分を証明しない |

**共有取得と待ち手。** project/run と取得目的をキーに一連の取得を1組だけ走らせる。各待ち手には到着からの45秒と client の残時間、共有作業自体には開始から45秒の予算がある。遅い参加者も共有作業の元の期限を延ばさない。1タブの abort はその待ち手だけを外し、他タブの取得は続く。最後の離脱時は鍵待ちを解除し、進行中の1回を片付けて終了、後続ページも遅着結果のキャッシュ更新も行わない。最後の成功（公開保証版付き）と失敗の分類・時刻は別保存。実行中に全員が離脱した未確定のキャンセルは失敗キャッシュに入れない。確定した成功・失敗とも終了後最低10秒は同じ結果を共有し、失敗時は保証済みの前回表示と通知を返す。時計を進めた2タブ試験で片方の離脱、全員離脱後の追加呼出0、再試行時の単一取得、期限後に遅着した古い結果の不採用を検査する。

<a id="secret-review"></a>
## 秘密の扱いと元帥の再確認

**実装に入る前に元帥が再確認する節。** 判断点は次の7項目と、下の固定例・性質で残る自由文のリスクを受け入れるかである。

1. **公開できる型を Rust に1つ定める。** 本体/付随、セッション、遠隔の各デコーダは未公開型を返す。共通の投影関数だけが PublicRunRecord と公開用ヒントを構築できる。source/kind は列挙値、時刻・番号・件数は型と範囲を検証し、許可したフィールドから envelope を新しく組み立てる。未知イベントには固定ラベル・時刻・sequence のみ。動的キーを含む任意 JSON、未確認の名前やキーそのものをコピーしない。既知のイベントで誤った型の値はその欄を省き、異常値を表示名や拒否理由に流用しない。公開キャッシュ・proto・検索・詳細の「公開用 JSON」はこの型だけから作る。旧 lines/logTail、遠隔 stepLogs、latest_tool、Run/Task から引く要約ヒントも A1 で同じ規則を通す。識別子の許可表は公開してよい固定の名前と固定コードで作り、ログ中の語を自動登録しない。既知の道具名以外は「その他の道具」、ステップ名・ファイルの相対名にも同じ値検査を掛け、未確認の識別子は固定名または番号にする。
2. 名前を小文字化し「_」「-」を除き、authorization/token/secret/password/passwd/cookie/setcookie/apikey/privatekey/credential 等の部分一致・接尾辞で値全体を捨てる。名前と値が分離したヘッダー組・配列の name/value、argv のフラグと次要素、環境変数の組も親単位で判定し、対応を決められない配列や入力オブジェクトは全体を省く。systemPrompt、userInstruction、instruction とその表記違いは全種別で除去し、開始系では task・content・指示の別名も採らない。許可された完了本文だけを v1 に残せる。**usage の例外は** usage オブジェクト直下の input_tokens、output_tokens、total_tokens、cached_input_tokens、cache_creation_input_tokens、cache_read_input_tokens の6項目に限る。妥当な非負の安全整数だけを型付きで先に採り、文字列・負数・未知キーは捨てる。0は実測値、欠落は未取得。文字列512文字、配列50件、深さ8を上限とする。
3. 許可された文字列に対し Bearer、sk-、ghp_/gho_/github_pat_、xox?-、AKIA、JWT、PEM PRIVATE KEY の複数行、URL の authority（空 user、パスワード中・先頭の @ と @@）、引数の --password=値 / --token 値、FOO_TOKEN=値 / export X_SECRET=値を検査する。原文上の範囲を集め重なりを併合し、伏せてから切詰める。閉じない引用・PEM は末尾まで伏せ、切詰め境界をまたぎ完全に判定できない値、非 UTF-8・破損行は本文全体を捨てて固定の欠落理由を返す。
4. 入力・結果・発言・思考・公開用 JSON は初期は閉じ、開いた際だけ mount。エラーの強調と初期 open は維持するが、初期 open の子と1行要約に出せるのは型で確定した分類と固定文（例「ツールがエラーを返しました」）だけ。任意のエラー本文・reason・result・配列は、値の伏せを通っても初期表示には使わない。公開が許された補足は別の閉じた項目で利用者が開く。旧画面で初回から描画される欄は次の互換表に従う。
5. **拒否も入口で型にする。** ローカル拒否・読み取り不能・破損、遠隔 transport/timeout/tool/RPC/parse の原因を公開分類に写す。run_read_failure_status、remote_failure_status、MCP クライアント下層、BFF の例外処理まで固定コード・固定文・件数を渡す。metadata、Status.message/details、tracing のイベント/フィールド、試験失敗の表示にも原文、動的キー、実パスや相対名、要求・応答・原因の Debug/Display を展開しない。事後のログ文字列置換に依存しない。
6. Codex の固定例・生成試験は成功3入口各1本に加え、ローカル拒否と遠隔 transport/tool/parse、失敗後に控えを経て復旧するケースを通す。公開 proto の v0/v1・実 toJSON/BFF・RSC 初回/切断表示・捕捉した tracing（下層も含む）で全合成印の不在を検査し、失敗時も分類名と件数のみ報告する。
7. 未知の自由文には、形の検査後も秘密が残り得る。許可した補足を開く操作と、LAN・Tailscale・SoftEther VPN 内を信頼するという判断がこの残存リスクの境界になる。認証の追加は今回の変更に含めない。

**旧画面・控えの受け入れ（重1）。** ログ用の record_version とは独立に、GetRunDetailResponse の空き32と GetRunUpdatesResponse の12に backend 付与の public_projection_version を追加する。状態からの初回に使う Run にも同じ範囲の保証版を追加し、要約ヒント・レポート表示名を投影する。保証は run の表示用データに限定する。v0 要求にも新 backend が付与する。クライアント申告や応答の見た目から保証を推定しない。

| 組合せ／時点 | 初回・控えに出せるもの |
|---|---|
| 新 backend、旧 Web の RSC 初回 | ローカル v0 の stepLogs.content は従来どおり空文字。v1 用に取得する完了本文を流用しない。既存の遠隔 v0 本文欄は固定の公開要約を返す。旧 lines/logTail は時刻・分類・安全な表示名による1行、latest_tool と要約ヒントも公開用に再構築。旧 Web の pre に出ても許容できる値だけにする |
| 新 Web/BFF、旧 backend（保証版なし/未知） | 自由文・logTail/lines の文字列・名前・step 本文をコピーしない。許可した状態 enum、件数・時刻と固定ラベルから最小表示を作る。v0 の行の存在と順番は保持する。BFF でこの最小表示を作ってから送信し、未保証の detail や JSON を remember しない |
| 新ブラウザ、旧 BFF | 旧 BFF が新フィールドを落とす場合も未保証として表示・再保存を抑止する。旧 backend＋旧 BFF を経た既配信の wire には新しい保証を適用できない。この組合せを A1 の安全な配信構成として運用しない |
| 新 Web、切断時 | slug・完全/部分・取得時刻・既知の保証版を控えに記録。保証版は loader、BFF、lastRunDetails とブラウザ内の view で照合する。欠落・未知・切替前の未保証控えは破棄し、再構成できる固定の最小表示または通知だけ。直近の保証済み完全応答と部分要約は別枠で保持し、失敗で生の旧応答に戻さない |
| 新旧の切替・切り戻し | 旧 Web の既存メモリにある旧応答は新 backend が回収できない。backend を先に更新し、旧 Web/BFF の控えを再起動で失効、既存タブを再読込してから公開保証を宣言する。backend を戻す場合も配信を止めて控え・タブを失効し、新 Web の未保証モードで再開する。旧 Web＋旧 backend は従来の公開経路が復活し、この保証の対象外。保証が必要な状態でその組合せに再開しない |

<a id="report-publication"></a>
**レポートの公開名と明示取得。** 旧 Web は一覧の filename を表示し、その値をそのまま GetRunContent に渡す。ローカル・遠隔とも一覧の各候補を ReportFilename として検証し、**親ディレクトリを含む完全な相対名**が公開許可表の一項目と完全一致した場合だけ、その名前を公開する。初期の公開許可表はレポートのルート直下を指す固定名 `plan.md` の1件とする。許可表にパターンは使わない。他の有効な平坦名や `sub/plan.md` のような入れ子の名前には別名を割り当てる。basename の一致、大文字小文字の畳み込み、パスの切り詰めでは許可しない。形式が不正な候補は一覧から落とし、件数だけを診断に使う。保証済み一覧で、それ以外の有効な相対名には `td-report-<起動ごとの32桁小文字hex>-<項目ごとの32桁小文字hex>.md` を割り当てる。平坦な ASCII 名で、旧 BFF の toReportFilename と gRPC の ReportFilename の両方を通る。予約接頭辞は許可表に登録できない。

**直接 API を使うクライアントの移行。** レポートの元のファイル名を直接指定していたクライアントは、本文を読む前に、同じサーバーで同じプロジェクト・run の検証済み公開一覧を取得してください。一覧から対象のレポートを選び、返された `filename` をそのまま本文取得に指定します。名前が失効した場合は、同じ一覧を取り直し、選び直したレポートの `filename` で再度取得してください。RPC・HTTP の要求形式、本文のバイト上限、指示書の取得方法、旧 Web で一覧からレポートを開く操作は従来どおりです。

- 対応表はプロジェクト・run と検証済み一覧の世代で区切る。同じ有効な一覧では同じ対象に同じ別名を返し、異なる親にある同じ basename には異なる別名を返す。予約接頭辞を持つ実ファイル名は直接公開しない。発行する識別子が既存・失効済みの識別子や実ファイル名と衝突したら登録しない。既に発行した別名の衝突が後で見つかった場合もその名前を失効させ、次の一覧で未使用の別名を発行する。
- 本文要求は同じ run の有効な公開一覧にある完全一致名か、同じ run・一覧の一意な別名だけを解決する。ローカルは解決後も reports 配下の実パス境界を再検証し、遠隔は同じプロジェクト・run の検証済み相対名で report view を要求する。失効・衝突・再起動・別 run・未登録の別名・非公開の元名はすべて固定の不在応答。元名検索へのフォールバックは行わない。保証のない旧一覧には元名や別名を補わず、「一覧を確認できないため取得できません」と表示する。
- 開く前の本文取得は0回。明示的に開くと指定した1件だけ、既存 GetRunContent のバイト上限内で返す。指示書の instructionId と本文取得も従来契約を使う。別名解決後のローカル・遠隔の読み取り失敗は、MCP クライアント下層から Status・BFF・tracing まで原因分類と固定文だけを渡し、元名・親名・入力パスを出さない。
- 合成名を用い、旧 BFF の実関数と現行 Rust の ReportFilename 検証部分で、予約形式の別名と入れ子の相対名が受理され、拡張子なしと親参照が拒否されることを各4例で確認した。旧 BFF 経由の別名往復、失効・別 run・衝突、取得失敗時の診断を含む試験は A1 の実装時に行う。

**固定例はすべて架空の文字列**。下表では A・B・C はそれぞれ独立した長い合成マーカーに置換する。成功条件は入力に含まれる全印（例えば T2 の A/B/C）の不在。引用符、区切り、無害な値・ホストの保持も検査する。[takt #2103](https://github.com/nrslib/takt/pull/2103)

| 固定例 | 入力の形 |
|---|---|
| T1 | `curl https://u:@A@host` |
| T2 | `curl https://u:@A@host;TOKEN=B@C` |
| T3 | `curl "https://u:@A@host;TOKEN=B@C"` |
| T4 | `curl https://u:@A@host,TOKEN=B@C` |
| T5 | `https://alice:@A;token=B@host` |
| URL の境界 | `https://u:A@B@host`、`https://u:@@host`、`redis://:A@host` |
| 閉じない引用 | `--password="A B`、`export X_SECRET='A B` に改行と合成の続きを付け、末尾の断片も検査 |
| キーと値が重なる例 | 入れ子の x-Api_Key に Bearer 値、tool_result の配列に --token A と FOO_TOKEN=B、複数行の合成 PEM |

キー側への印、name/value と引数配列、開始時 task、相対名、改行・切詰め境界、非 UTF-8、破損行と拒否理由にも合成印を置く。usage 6数値の保存、同名の文字列の除去、通常レポートおよび別名による取得成功と元名の非公開、未知エラーの初期 open が固定要約のみであることを正負両側から確かめる。

P4 は形ごとの生成器を**必ず**走らせる（固定 seed、形ごと最低100件、種別別生成数を報告）。大小文字・改行・引用・Unicode・複合・長大な値を変え、全印の不在、合法 JSON、バイト上限、べき等、無害な対照入力の保存を確認する。ローカル実秘密、環境変数一覧、実プロセスの引数は試験入力にも報告にも使わない。固定例の引数形や環境変数形は文字列として処理する。

## ログの表示（AC2〜4）

describeRecord は body の json.type、session の **json.event.type と json.event.data**（実際のセッションイベントで data が無い形式は event 自身）、provider の json.event_type と data、usage の固定種別を読む。分類と文は `docs/taktdash.html` の KIND/describe を次表で固定する。非構造のリモート履歴は既知の完了ステップの範囲だけ写す。文字列・数値は型を確認し、欠けた値を取得済みとして見せない。

| 種類 | 通常分類と1行に載せる情報 | エラー強調・初期の開閉 |
|---|---|---|
| workflow_start / workflow_complete / workflow_abort | ステップ。名前と開始、反復数と完了、中止と固定の理由分類 | abort は橙 |
| workflow_call_start / workflow_call_complete | ステップ。親 step と子 workflow、終了 status | complete が completed 以外なら橙 |
| step_start / step_complete | ステップ。persona、反復、provider/model、終了状態と一致ルール番号・方法 | 完了で error 有りまたは status=error は橙。本文・エラー補足は閉 |
| phase_start / phase_complete / phase_judge_stage | ステップ。番号と名前（実行/レポート/判定）、結果、判定 stage/method | 完了の error 有り・status=error、判定の status=error は橙。応答等の補足は閉 |
| companion_review_round / companion_call / companion_review_skipped / companion_queue_coalesced | ステップ。レビュー／呼び出し／レビュー省略／待ち行列統合のラベル | モックの describe の default 文と閉じた公開用 JSON |
| interactive_start / interactive_end | ステップ。対話の開始／終了ラベル | 同上 |
| init / text / thinking / result / context_compacted | 発言・思考。開始時の provider/model、発言あり、思考中、応答の成否、文脈の圧縮（default 文） | result.success=false は橙。発言・思考・結果は閉 |
| tool_use / tool_result / tool_output | ツール。名前、結果の成否、出力あり。対象は安全な相対ファイル名等だけ | isError=true の tool_result は橙、固定のエラー要約だけ初期 open。入力・通常結果・出力は閉 |
| permission_asked / permission_summary | ツール。権限の確認／一覧ラベル | default 文。閉 |
| error / assistant_error / rate_limit | エラー。固定ラベルと分類別の固定文、または利用制限の状態 | 前二者は橙で固定要約を open。rate_limit は分類は常にエラー、橙は rejected のとき。公開用 JSON は常に閉 |
| usage | トークン。入力・出力・合計、usage_missing=true は理由と「記録なし」 | 未取得を0に換算しない |
| その他 | ステップ。「不明な種類」「この種類のレコードは表示の対象外です」 | 検索対象。閉 |

エラー条件が成立した行は分類をエラーに上書きし二重計上しない。画面の配列は時刻順（同時刻は sequence、時刻不明は末尾で番号順）、連続する同じ step の先頭に見出しを置き、別 step をまたいで時系列を組み替えない。出どころは公開可能な相対名または固定の種別名と世代内番号、推定時刻を明示し、番号をファイルの絶対行番号とは呼ばない。

受信順の窓に対して「すべて」と5分類の件数を数え、NFKC・小文字で種別、ステップ、公開名、要約と公開用 JSON を検索する。窓の外・切詰め部分は対象外と表示。検索入力を遅延処理し、行の key・describe の memo は run ごとの `epoch:sequence`。同じ行を閉じ直した後の更新で自動的に開き直さない。時刻が過去の新着は該当時刻に挿入する。「新着 N 件」は同一世代の受信 sequence の増分のうちフィルターに合う件数（再送・reset は加算しない）。末尾24px以内では表示末尾に追従する。上にいる間は先頭可視行の epoch:sequence と画面内の縦位置を保存して復元する。押し出しや検索で消えたら旧表示順で次の生存行、なければ直前、両方なければ結果の先頭へ移る。reset は新窓の先頭（追従中なら末尾）、0件は空表示。「新着」操作で末尾へ復帰する。条件が空なら「条件に合うレコードはありません」。取得失敗と絞り込み結果0件を区別する。

## 取得失敗の分類（AC5）

A1 が新 BFF の getRunUpdates に50秒を指定し、専用経路で分類付き応答を復元する。旧 BFF＋新 backend は従来30秒で打ち切ると45秒の分類が届かず旧通知に縮退する。新 BFF＋旧 backend は50秒で待ち、上流印なしの失敗は旧分類。混在試験では GetRunDetail と updates の期限を別々に確認する。

main の GetRunDetail には backend 45秒・Web 50秒がある。GetRunUpdates は Web の既定30秒で、remote_run_updates は fallback のエラーを run_read_failure_status(local) に戻す。このため未掲載＋輸送失敗が404になる。A1 で updates の全 handler（解決・鍵待ち・初期化・ページ追従を含む）にも同じ総上限と Web deadline を適用する。remote_failure_status を両 RPC が使い、失敗が起きた段階で固定の metadata を付ける。HTTP/stdio とも、upstream の開始を待つ段階を含めて計時する。各道具の15秒期限と #391 の中断後の stdio レーンの契約を保つ。[期限の仕様](../../specs/quint/run-detail-deadline/README.md)

| 発生元 | gRPC・BFF の判別 | loader・ログ・LiveRunDetail の通知 |
|---|---|---|
| 遠隔呼び出しの期限・その鍵待ち/遠隔段の総予算 | DEADLINE_EXCEEDED ＋ upstream-slow。包まれた timeout も原因型で分類 | 「takt-mcp からの取得に時間がかかっています」 |
| 遠隔輸送・起動・HTTP、JSON-RPC エラー、道具の失敗、応答解析・ページ上限 | UNAVAILABLE ＋ upstream-failed（応答形式不正も上流から取得失敗）。明示された run 不在だけ別処理 | 「takt-mcp から取得できませんでした」 |
| backend に未接続／backend 自体の遅延・ローカル段の予算 | 上流印のない UNAVAILABLE / DEADLINE_EXCEEDED | 現行の「backend に接続できません」／「backend が応答しません」。印が無い旧版もこの扱い |
| 正常に不在を確定／ログの掃除／不正なカーソル | NOT_FOUND ／ 成功＋logsRemoved ／ INVALID_ARGUMENT | 404 ／ 「ログは残っていません」・取得停止 ／ 入力エラー |

BFF は上流遅延504、上流失敗503と専用 failure を返し、gRPC の素の details を公開しない。ローカルの対応表に無いだけで上流失敗を不在と判定しない。上流が構造化した不在を返せない場合は、確定したローカルの存在索引（resolve_run_target）で対象外と分かるときだけ404にする。不明は取得失敗とする。失敗中は同じ slug・既知の公開保証版の最後の成功、なければ初回の安全な状態由来要約を残す。ログのカーソルを進めず再試行、成功時に通知解除。通信例外・壊れた JSON・容量待ちも前の行を残し、取得中・空・消失と区別する。

## 受け入れに使う試験と計測

- **A1** は旧版/新版両方向の実シリアライズと BFF 読み戻し、P4 と3経路の固定例、破損/非 UTF-8・部分行・巨大行・ローテーション・掃除済み・未来カーソル・窓ちょうどの境界を通す。E12 は9 MiB の合成本体で初回読取り ≤末尾1 MiB、道具呼出0、ローカル詳細1秒未満を測る。P3 は2タブの独立カーソル、重複なし、同世代で reset 以外は after+1…next の**完全一致**、reset は応答窓と完全一致、応答と保持のバイト上限を任意の追記・再試行列で調べる。
- **A2/A3** は表の全種別と未知 JSON で1行要約300文字以内、種類の合計・検索の恒等/部分集合・組み合わせ、安定した見出し、閉じ直しと追従、表示中のタブ間独立性を確認する。未マウントの pre、HTML エスケープ、絞り込み0件、モバイル幅を DOM と Chrome 両方で見る。末尾に追従中の A と上にいる B へ同じ追記を与える。
- **B** は GetOverview に同じ slug の Run を置き、実際の BFF・gRPC と遅延する合成 takt-mcp をつないだ e2e を1本通す。期限だけ短縮注入し上流待ちを発生させ、要約の残存、slow の文、復旧を確認。別ケースで transport/tool/parse、backend ポート不通、確定不在の HTTP ステータス、控えなし・ありと旧版の通知を比較する。RSC と route の両方を通す。AC1 のページ計測は短縮 deadline に依存させない。
- **負荷**は #130 と同じ対象・ビルドで、要求なし→1秒1タブ→1秒3タブの各10分を2周。各周で L1（周期 p50≤1.5秒、p95≤3秒、300本以上）、L2（1/3タブ間の呼出率差≤10%、周期重複なし）、L3（takt-mcp≤0.5コア、backend≤0.1コア）、L4（詳細系エンドポイント別、10秒ごと60本、全応答200、1タブ/基準の p95 比≤1.5）を判定し、L5（SSE bytes/接続/秒）は記録する。ルート未導入の段はその列を未導入と記載。#40 PR 3 の公開判定は全周合格を条件とする。
- 上記に同じ合成 run を使ったローカル・遠隔両系列を加え、A1 の最大窓初回1回以上の実転送 bytes・所要・bytes/s、空差分・追記1件・窓から脱落後、32枠と全枠保護時の RSS・回数を記録する。RSC/詳細/updates の呼出数、実際の takt_get_run **ページ数**と同時数、CPU と描画時間をタブ数ごとに採る。2a の二重読みは 2b 後に RSC=0 を確認する。ログ以外の読みを含む L4 回帰は同じ条件で基準と比較し、遠隔の実測が外れれば共有取得間隔を延長して再測定する。報告するのは件数・時間・サイズ・分位だけ。
- A1 のプロトコル検査、A2 の UI 単体、A3/B の e2e に加え、各実装段で `make done` を通す。動作・帯域・本番 L1〜L5 は実装後の受け入れであり、今回の Quint の結果を代用しない。

カーソルの変異、全 action の到達、実装との対応、検査の限界と再実行手順は [Quint の検査記録](../../specs/quint/run-record-window/README.md) にある。

## 11月28日の採否記録との対応

| 採用した指摘 | 実装時に確認できる差分 |
|---|---|
| 空配列の JSON 省略、版ずれ、旧版の reset、共通失敗応答の影響 | version の明示、logsRemoved 優先、欠落は空。旧20行の試験を残し、混在2方向と toJSON の例を A1/A2 に追加 |
| 200件×16 KiB の矛盾、予算での欠落、32枠の過大保持・LRU | バイト優先の連続末尾、oldest/next/reset/注記、閲覧期限、P3 と2タブの Quint |
| 状態に無い項目・詳細先行・#429、完了チップ、時刻・控え | 初回は Run、完了 run は store_only。stepLogs と出どころ表、ブラウザ時計と共有控え、ページ単位の AC1 |
| リモート失敗が404、総上限なし、upstream-failed の対象が狭い | 遠隔の失敗型を両 RPC で共用。総上限45秒・Web 50秒、遅延 e2e、#391 期限モデルにページ追従例 |
| セッション名、mtime、先頭境界、件数の位置と記録の位置、窓の偏り | 名前だけ20件を確認。右からの分解と不明時の扱い、推定時刻固定、初回64 KiB・次回 offset・ステップ別巡回 |
| モックの全種別、エラー開閉、全文、検索と再描画 | KIND/describe 対応表、上限までの本文、epoch:sequence のキーとメモ化、開いた子のみ描画、遅延検索・閉じ直しの試験 |
| JST、from の配列、#162、#76 | Asia/Tokyo、戻り先の許可値、本体の除外済み suffix、usage_missing と任意の usage 欄 |
| 秘密の7項目と追加4条件 | [実装前の再確認](#secret-review)。Rust の3入口、値の複合境界、Codex の合成例・生成件数、信頼するネットワーク範囲 |
| #40 との重なり、サイズ、負荷、E12 | A1→A2→A3→B、2a/2b/3 との責任分担。flow-9・復元と控えの置き場所、9 MiB の末尾1 MiB、初回帯域・遠隔のページ取得・#130 の合格線 |
| Quint の (a)〜(d)、CI 登録 | [カーソルの検査記録](../../specs/quint/run-record-window/README.md)、deadline の追加インスタンス、ci-specs.json・quint-ci.md |


## 0063765 の独立レビューで変えた契約

| 採用 | 変更と合格判定 |
|---|---|
| 重1・重2 | [公開型と旧画面・控え](#secret-review)。旧 RSC 初回の空本文、保証されない控えの破棄、動的なキー・名前・拒否から下層診断まで、usage の数値6件、エラーの固定要約を wire と画面でそれぞれ確認する。元帥の再確認はこの差分を含む |
| 重3 | プロジェクトごとに v1 を独立32枠とし、33件目の v0/詳細成功と v1 容量待ちを同時に確認する |
| 中1 | 新旧 BFF の30/50秒、共有取得の45秒と各待ち手の離脱、安定した履歴の末尾1件を最大2呼出で確定する条件と未確認時の保持を分ける |
| 中2 | 版切替時の初回破棄、件数・予算・カーソルの一括適用、時刻順と新着数、アンカー消失、入力のバッチ上限とキャンセルを検査する |
| 中3 | A3 は AC2〜4、B は AC1・5・最終6。直リンクの404、遅い MCP、状態ストアの失敗を別系列で測る。#130 は #40 PR 3 の条件 |
| 中4 | [窓の検査](../../specs/quint/run-record-window/README.md)で送信列と Web 適用後の列、実際の lease と成功した閲覧者を独立に比較。[期限の検査](../../specs/quint/run-detail-deadline/README.md)には action ごとの witness を残した |
