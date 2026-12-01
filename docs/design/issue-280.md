# #280 概要カードに workflow の主経路と現在の手当てを表示する

概要のステップ欄を読む人が知りたいのは、完了までのどの段階にいて、いま何をしているかである。変更用 workflow で検査から修正へ移ったときは「4 段階中 3 つ目」のまま、現在名を `machine_gate` から `fix_machine_gate_fmt` に切り替える。分母と輪の所属は定義から一度決め、到達・回数・結果は同じ run の記録を重ねて表示する。[オーナー起票と下調べ](https://github.com/j5ik2o/takt-dash/issues/280)

## 現行 main で読める値

基点は 2026-11-30 の upstream main `f547791`（#490）。dispatch `ctx_ede708311b42` の調査と issue コメントをもとに、今回の境界に関係する入力を確認した。過去のローカル実装 `13633d9` は参照資料であり、ここで使える API は現行 main のものとする。

ローカルの TAKT 0.77.0 の `getTaktWorkflow`（`src/features/mcp/workflowOperations.ts` の配布版）に、この worktree を cwd、workflow を `taktdash-change`、limit を 5 として渡した。応答の `content[0].text` 内の JSON は `initialStep=mark_in_progress`、`totalCount=11`、3 ページの `nextOffset` は 5、10、null だった。以下は先頭ページから順に集めた結果。規則番号は各 step 内で 0 始まりである。[対象の定義](../../.takt/workflows/taktdash-change.yaml)

| step と kind | 実際の rules の next（定義順） |
| --- | --- |
| mark_in_progress（system） | develop |
| develop（workflow_call） | machine_gate、ABORT |
| machine_gate（system） | fix_machine_gate_fmt、fix_machine_gate_clippy、fix_machine_gate_test、fix_machine_gate_typecheck、fix_machine_gate_lint、fix_machine_gate_proto_check、aislop_gate、ABORT |
| aislop_gate（system） | COMPLETE、fix_aislop_gate |
| 上記6種類の fix_machine_gate と fix_aislop_gate（いずれも agent） | 各 step とも machine_gate、ABORT |

現行の `fetch_workflow_steps` はページを追い、名前だけを保存する。`enrich_step_progress` が返す番号は定義順の位置で、現在名が欠けると履歴も参照する。`toRunView` は `Run.currentStepName/currentStepNumber/totalSteps/currentIteration` を渡し、概要の `positionText` とバーは 1 始まりの番号・総数・反復を使う。反復は run 全体の実行番号で、個別の到達回数には使えない。`elapsedSeconds` は最後のログからの経過である。[MCP の読み取り](../../backend/src/mcp/tools/mod.rs)・[Run の契約](../../proto/taktdash.proto)・[RunView](../../frontend/web/src/state/run-view.ts)・[概要のステップ欄](../../frontend/web/src/components/overview-content.tsx)

## 純粋な変換の入出力

後続の赤テストが直接呼ぶ候補は、新規の `frontend/web/src/state/workflow-progress.ts` に置く次の2関数。定義と実行記録を別引数にすると、同じ定義を使う複数の run が互いの位置や回数を引き継がずに済む。どちらも通信、現在時刻の取得、前回表示の参照を行わない。

| 関数 | 入力 | 出力 |
| --- | --- | --- |
| `classifyWorkflow(graph)` | 定義ID・版、単一階層と完全性の検証結果、定義順のノード（ID、表示名、kind）、開始ID、各規則の元の番号と行き先 | 定義ID・版を引き継いだ主経路、採用した辺、枝の組と所属ID、その他。構造を確定できない場合は線なしの定義順一覧と理由 |
| `projectCard(layout, evidence)` | 上の結果、カードが対象とする run・呼出箇所、既存の現在名・run 状態、出所を識別できる実行記録のスナップショット | 順序付き区画、状態・回数、現在の段階と正式名、枝の要約、終端、文字による説明。構造不明なら段階と分母を省き、照合不能なら現在名と run 状態のみ |

**投影前の照合。** カードは対象の run ID（サーバー・プロジェクト内で識別）と呼出箇所IDを渡す。記録には、供給側が確認した run ID、実行時の定義ID・版、親からの呼出箇所ID列（最上位は空列）を付ける。定義の版は規則順も識別する。対象 run、呼出箇所、layout の定義ID・版のすべてが既知で一致した記録だけを使う。双方で値が欠けていても一致とは扱わない。親子の同名、別 run の同じ版、同名定義の改訂を区別する。照合できないスナップショットでは、カード自身の現在名と run 状態を残し、段階・分母・回数・辺の通過を出さない。構造だけが縮退しても同一性を確認できた場合は、線なしの一覧に一意に対応する状態・回数を載せられる。

**入力をそろえる条件。** 後続の読み取り側は `steps[].name/kind/rules` と `initialStep` を正規化する。各 step の規則番号は元の配列位置で一意とする。名前は同じ階層で一意の場合だけ ID にできる。ページは offset と returnedCount の連続、totalCount と開始点の一致、末尾までの収集件数を確認する。nextOffset が前進しない場合は打ち切る。通常のページ分割でも truncated は真になる。一方、omissions が必要な名前・規則・next に及ぶ場合や省略範囲を特定できない場合は、件数が一致しても線なしにする。

ページ間で開始点と11件の名前が一致しても、途中で規則だけが書き換わることがある。ページが同一版に属する根拠を得るまでは、継ぎ合わせた定義を不完全とする。供給候補は、対象 run の `workflow-bundle/manifest.json` とハッシュを検証し、manifest が指す定義オブジェクトのハッシュも検証して、対象の階層から直接作ったグラフである。現在の MCP 応答に manifest の版を後付けするだけでは照合できない。旧 run、遠隔 MCP を含む各経路でこの資料を取得できるかは、A1 後の供給側で確かめる。

**単一階層の確認。** TAKT は parallel の親と子を同じ配列に展開する。名前がすべて異なり、各行に kind と rules があっても親子の境界は分からない。線を許すのは、検証済み定義の親子情報などから、投影するノードと辺がすべて選んだ階層に属すると確かめた場合だけとする。平坦化された親子混在、または階層不明なら定義順の線なし一覧にする。workflow_call 自体は親の1ノードとし、子の内部や loop judge の同名記録を結び付けない。子の展開は issue の第3段階で扱う。

## 主経路を選び、残りを所属ごとにまとめる

1. 開始点から有向辺を幅優先でたどる。キューには各ノードを初めて見つけたときだけ入れ、到達元と規則番号を保存する。隣接辺を規則番号の昇順に調べ、最初に COMPLETE に届いた経路を逆にたどる。各辺の長さは1。同着なら経路上の規則番号列が辞書順で先のものを採る。ABORT は探索の終点として打ち切る。開始 step 自身は数え、開始記号と両終端は数えない。自己ループ、重複辺、閉路があっても探索は有限である。
2. 主経路上のノードを取り除き、開始点から到達できた残りのノード間の辺を無向に見て連結成分に分ける。この到達集合には、最短経路発見後の枝もすべて含める。各成分へ入る主経路ノードの集合と、成分から出る主経路ノードまたは COMPLETE の集合を、元の**有向辺**から求める。ABORT は集計から外す。入口と出口が各1個で、全メンバーから成分内を経てその出口に届く場合に組を確定する。内部の閉路は同じ成分内に収まる。同じ組を持つ成分を併合し、メンバーは定義順に並べる。
3. 出口が分かれ元なら輪、以前の段階なら「〈戻り先〉へ戻る」、先の段階または COMPLETE なら「〈行き先〉へ合流」と記す。いずれの枝も、枝の中にいる間の現在位置は分かれ元の段階とする。前方の主経路ノードに到達して初めてその段階へ移る。COMPLETE に合流したら完了を示し、現在位置は外す。終端用の段階は増やさない。主経路間の直接辺と自己ループは別に保持する。ABORT への線は省き、中止した run の終端に ABORT と記す。
4. 入口・出口が複数、出口がない、または開始点から到達不能なノードは「そのほかの step」に置く。開始点の欠落、重複ID、予約終端との衝突、不完全な定義、COMPLETE に到達できない場合は全体を線なしにする。到達可能な step 内で規則番号が重複する場合や、未知の next、returnValue を持つ未対応の規則形（next の併記を含む）、または意味を確定できない kind がある場合も同じ。別番号の規則が同じ行き先を指すのは有効で、両方の番号を保つ。階層と辺の完全性を確認でき、未知形が開始点から到達不能な孤立点 U に限られるなら、主経路を保ち U だけを「そのほか」に置く。

変更用定義で選ばれるのは `mark_in_progress → develop → machine_gate → aislop_gate → COMPLETE`。machine_gate の規則6を採る。枝は `(machine_gate, machine_gate)` の6種類と `(aislop_gate, machine_gate)` の1種類に分かれる。名前の `fix_` は分類に使わない。名前の省略は所属確定後の表示だけに使い、説明には正式名を残す。

## どの記録でカードを塗るか

| 実行の事実 | 投影に使える条件 |
| --- | --- |
| 現在位置・run の結果 | 同じ呼出階層と特定できる現在 ID と run 状態を使う。終了後の最終位置を実行中にしない。失敗・中止を特定のノードに付けるにはその停止位置も必要。接続状態やログの無音から失敗を推定しない。 |
| 到達回数 | meta の `stepExecutions[]` は `identity, workflow, step, count` を持つ。同じ実行時点の同一 run・版・呼出箇所の全件を確認し、対象 step の identity を照合して、該当する開始がない場合だけ0とする。部分取得や照合不能なら未知。遠隔の `currentStepExecutionCount=0` は開始未照合の可能性があるため未知とする。正数は現在パス末尾の identity まで一致したとき、その末尾にだけ使う。 |
| 直近の到達と結果 | 各 step の直近の実行を識別する番号または開始記録と、それに対応する終了結果を渡す。1回目完了後に2回目が始まった場合、1回目の完了を2回目の結果にしない。直近の到達しか分からない場合は「到達済み・結果不明」、現在実行中と分かる場合は「実行中」。 |
| 確定した遷移 | `step_complete.matchedRuleIndex` は選択した規則の候補を示す。コマンドゲートが失敗して同じ step を再実行すると、選択した next には進まない。供給側が同じ実行の規則・出発点・到着点を実際の遷移と照合できたものだけを、確定した辺・通過回数として渡す。規則番号だけ、同名 step の連続、欠落を含むログの前後からは通過や自己ループを認定しない。 |
| 今回の差し戻し | 確定した辺の通過回数は `transitions.passages` に載せる。通常の前進はここまで。`arrivalTransition` を渡すのは、同じ run・版・呼出箇所で確認した差し戻しが今回の到達を生み、その到着 step ID と `toExecution` が現在の step ID・実行番号に一致するときだけ。過去の戻り、進む向きが不明な辺、ゲート失敗による再実行には付けない。 |

カードには主経路の step 数だけ等幅の区画を置く。先頭から現在位置まで一律に完了扱いする塗り方は、分岐で飛ばした step を誤表示する。各区画の状態を個別に投影し、横に現在名・位置・回数を文章で置く。輪の実行中は分かれ元に現在の印を置くが、回数は各 step 固有のままとする。「4 段階中 3 つ目、fix_machine_gate_test 実行中、修正 2 回（fmt 1、test 1）」なら、3 は分かれ元の位置、2 は6種類の開始回数の合計である。複数 step を経る枝では「枝の step 実行 計 N 回」とし、周回数とは呼ばない。全員の回数が揃わなければ合計を省く。「そのほか」にいる場合は名前と状態だけを示す。

同じ段階の修正往復では、どの更新でも所属段階が一定になる。別の段階への差し戻しは、`aislop_gate → fix_aislop_gate → machine_gate` なら 4、4、3 と実際の位置を示す。3へ戻るときは、根拠のある差し戻しを文字で添える。最大到達位置を保存して現在位置として表示する必要はない。

状態は「✓ 完了」「▶ 実行中」「○ 未到達」「— 通らなかった」「× 失敗」「■ 中止」で読める形にし、7番目の複数回到達はこれらに「3回」または実行中の「3回目」を重ねる。最終結果が確定した停止位置の失敗・中止を優先し、次に現在の実行中、確認できた完了を示す。終了済みで回数0なら「通らなかった」、実行中の run で0なら「未到達」。到達だけ判明して結果がなければ「到達済み・結果不明」、到達も不明なら「記録なし」。実行中の経過を載せる場合は同じ step の開始時刻と入力として渡す表示時刻が要る。通過が確認できた線は実線、完全な履歴で未通過と分かる線は点線、証拠が不足する場合は線に通過状態を付けない。

概要では区画内の名前を省き、読み上げ用に区画順の正式名・状態・回数を提供する。現在名と段階を表す文は画面にも残す。既定では輪を閉じ、カードから既存の詳細リンクへ進める。区画列は CSS でセル幅に合わせて順に折り返し、長い識別子も折り返す。色・アニメーション・ツールチップだけに情報を置かない。動きを付ける場合は reduced motion で止める。縮退時は定義順の線なし区画と「経路不明」、分かる状態・回数だけを出す。定義自体がない旧応答は現在名など既存の文字情報だけで読める。

## 実装に先立つ赤テストと統合の境界

| issue の受け入れ条件 | 最初に失敗させる例と期待値 | 確認する段階 |
| --- | --- | --- |
| 2 主経路 | 上表の11 step と直線 plan → coding → review → supervise がそれぞれ正しい4 ID を返す。短い経路を規則の後ろに置いても短い方。同長の菱形では規則順を交換すると選択も反転。自己辺を先頭に追加しても経路は同じ。 | 純粋関数 |
| 3 輪 | 6 + 1 の所属と戻り先を完全一致で検査。二段の枝と内部閉路、別の入口を加えた共有枝、出口のない閉路、孤立点で所属の重複・脱落がない。 | 純粋関数 |
| 4、5 状態・回数 | 同じ step で count=3、iteration=17 の実行中と完了で「3回目」「3回」。停止結果、明示の0、未知、同名の子の回数を別々に入力し、文字・記号・正式名を照合する。 | 投影を先行、後続で DOM と実データ供給 |
| 6 進行 | gate → fmt → gate → test の4枚で位置がすべて 3/4、現在名だけが切り替わる。別段階へ戻る3枚は上記の 4/4、4/4、3/4。全く同じ入力の再投影、別 run の直後の投影も同じ結果。 | 純粋関数 |
| 8 縮退 | COMPLETE なし、ABORT のみ、壊れた参照、開始不明、重複名、rules の一部欠落では線0・分母なし。正常な主経路に戻り先が複数の枝を足した場合は枝だけ「そのほか」。空の旧応答でも例外なし。 | 純粋関数、後続で旧応答のカード |
| 7、9 幅と依存 | 1100px と 1920px で長名・多数区画・線なしを実際の概要行に置く。文と詳細リンクが隠れず、ページとステップ欄の scrollWidth が clientWidth を超えず、折り返し前後で読み順・説明が同じ。CSS と既存部品で描き、依存追加なし。 | カード接続後の画面試験と差分確認 |
| 1、10 データ供給・最終検証 | 複数ページを読む実応答から開始・kind・規則番号と next が概要用の契約まで届くこと、旧応答と遠隔で証拠が欠けることを別ケースにする。統合後に make done、aislop check、make e2e。 | A1 後の供給・統合 |

固定版 `32a5261` の独立レビュー（`ctx_a37562357d52`）で挙がった反例を、次の赤テストにする。左列は供給側が検証した事実も含む入力、右列は観察できる出力である。

| 入力 | 期待する結果 |
| --- | --- |
| P1・同一性。現在名は A。規則順だけ違う版、版不明、同版の別 run、同名の別呼出箇所を個別に渡す | いずれも現在名 A と対象 run の状態が読め、位置・回数・通過線は出ない。すべて一致した対照例だけに段階が出る。 |
| P1・遷移。A が B を選んでもコマンドゲートが失敗して A を再実行。以前には B → A を1回通過 | A → B の通過も A → A の戻りも加算しない。過去の B → A は1回のまま。今回の到達に対応する確定遷移 B → A を別に渡したときだけ「B から戻った」が出る。 |
| P1・回数。遠隔末尾の0、別の末尾の正数、同じ末尾の3、全件確認済みで対象IDの開始なし | 順に「回数不明」「回数不明」「3回（実行中は3回目）」「0回」。1回目完了・2回目到達で2回目の結果が欠ける場合、完了の印は出ない。 |
| P1・定義の完全性。親子を区別できない parallel、omissions の範囲不明、step 総数が合っても rules 配列だけ切詰め、nextOffset が同じ、到達可能な returnValue 規則 | いずれも主経路の線0・段階なし。単一階層と同一版の全ページを確認した通常の分割応答は、途中ページの truncated だけで縮退させない。 |
| P2・経路。A の規則0が COMPLETE、規則1が X、X → A。別に孤立 U | 主経路は A の1段階、X は (A, A) の輪、U は「そのほか」。探索が最短経路を見つけても枝を失わない。A の2規則に同じ番号を与えた例は線なし。 |
| A → COMPLETE、A → X、X → A、X → T、T → T | X は A に戻れるが、T は戻れない。X と T は同じ無向連結成分に属するので、両方を「そのほか」に置き、輪は0件とする。 |
| A の規則0と規則1がともに B を指し、B → COMPLETE | 主経路には規則0を採用する。規則1も同じ A → B の別の辺として保持し、採用した規則番号と区別できることを検査する。 |
| P2・合流。主経路 A → B → COMPLETE に A → X → B を追加。別例では B → Y → COMPLETE を追加 | X 実行中は A の 1/2、B 到達時は 2/2。Y 実行中は B の 2/2、終了時は「完了」で現在位置なし。 |

純粋関数の小さな有向グラフでは、単純経路の全列挙を独立した期待値として最短長と同着順を比べる。主経路・輪・その他が全 ID を一度ずつ含むこと、入力を変更しないことも検査する。

カード部品は公開済みの名前だけを使った固定入力で DOM を検査できる。正常・線なし・照合不能・定義のない旧応答の各例で、現在名、状態、詳細リンクの文言と従来の `/runs/{符号化したslug}` が保たれることを確認する。正常例では区画数、表示順、各区画の読み上げ名と状態、輪の回数を照合する。線なしでは存在しない辺や分母がなく、照合不能では現在名と run 状態以外の進行表示がないことを DOM でも確かめる。概要行との統合時にはゴール・モデル・最終ログの経過・無音警告・詳細へのキーボード操作も通す。既存の幅40%・反復の期待値は、新しい区画とその説明に置き換える。[概要行の既存テスト](../../frontend/web/test/pages/pages.test.ts)

純粋関数と、その出力を描くカード部品はそれぞれ独立して試験できる。いずれも1枚のスナップショットから描き直し、前回の状態を保持しないため、この範囲に Quint の状態遷移モデルは要らない。後続で差分ログから通過回数を保持する場合だけ、状態を「run・定義版・呼出箇所・記録の世代と位置・辺別回数」に限ってモデル化する。追記、重複配信、欠落、世代更新、run 切替を入力とし、重複加算なし、他 run への持ち越しなし、欠落区間は未知を性質とする。A1 のログ窓・カーソルは A1 が扱う。

今回の成果物はこの独立した設計書1本。次は main 上の新規ファイルだけで純粋関数の赤と実装を切り出せる。カードへの接続は、A1 が定める公開可能な識別子・進行の根拠に合わせ、概要に必要な値を一括で渡せるようになってから行う。各カードが run 詳細やログを個別に取りに行く構成は採らない。遠隔では現行の MCP で判別できる値までを表示し、欠けた証拠は未知とする。SSH による生ログ読み取りの復活は前提にしない。

TAKT 0.77.0 の MCP ページだけでは、開始点と件数が揃っても実行時の定義と同じ版だと証明できない。検証済みの run bundle と AC1 の MCP → proto の供給経路をどう結び付けるかは #80 A1 後に決める。照合できなかった証拠は供給側で未知として扱い、純粋関数に確定値として渡さない。

A1 と重なる `proto/taktdash.proto` と生成物、`backend/src/{grpc,mcp}/`、run_log・run_progress、詳細の BFF・grpc-client・run-detail-content は後続の統合で扱う。その段でローカルと遠隔それぞれで実行時の版・単一階層・確定遷移をどこまで証明できるかを確認する。ページ数・読み取り時間を現行の名前取得と比較し、旧クライアント用の位置・総数の意味を保ったまま概要用の入力を追加する。run 詳細の図、ノードからログへの移動、輪の展開・通った戻りの弧、子 workflow の表示はこのカード設計の実装単位から外れる。[#80](https://github.com/j5ik2o/takt-dash/issues/80)

## AC1 の供給契約 ― カードが実行時の定義を使える条件

backend は `takt_get_workflow` から開始 step・kind・規則番号・next を読み、定義情報として proto に載せる。カードに線を描く条件は、その run が使った版と呼出箇所を特定できることである。前節で後続としていた照合方法をここで定め、#80 A1 後に wire と実データの接続を残す。接続先は実装 `8071b8b` の `WorkflowGraph`、`CardTargetInput`、`CardSnapshotInput` とし、`classifyWorkflow`・`projectCard`・カード部品の契約を引き継ぐ。

### TAKT 0.77.0 の保存時と読取時の差

一時ディレクトリに A、B の2 step を作り、配布版の `prepareWorkflowExecutionBundle`・`publishWorkflowExecutionBundle` で合成 run に保存した。A の規則は順に B、ABORT、B の規則は COMPLETE。保存後、作業中の定義の A の規則順だけを逆にした。以下は同じ一時ディレクトリでの観測である。

| 読み取り | 返った値 |
| --- | --- |
| 保存済み bundle を `tryLoadWorkflowExecutionBundleMetadata` で再読 | manifest の形式番号は1、root の定義オブジェクトは1個。検証した manifest の canonical JSON の SHA-256 が保存値と一致し、A の規則は B、ABORT の順だった。 |
| `getTaktWorkflow` を limit=1 で読み、先頭ページと次ページの間に編集 | 開始 A、総数2、nextOffset は1、null と連続した。編集後に先頭ページを再読すると A の規則は ABORT、B の順だった。応答に実行時の版や run ID はなかった。 |
| 合成 run の定義オブジェクト末尾に空白を加えて再読／別の bundle 未作成の run を読む | いずれも metadata 読取は undefined。どちらからも検証済みグラフを作れない。 |

通常の TAKT 実行は `beginRun` の後、対象の `activeRun.runPaths` に bundle を保存し、そこから読み直した rootWorkflow を起動に使う（TAKT の `workflowExecution.ts`）。この調査では保存・読取の実関数を呼び、step 自体は実行していない。metadata 読取は manifest と定義オブジェクトを検証する。プロンプト等のリソース本文まで照合したという意味は持たない。

### 供給側で確定する値

1. **MCP の定義情報。** AC1 用の値は `initialStep` と定義順の `steps[{name, kind, rules[{ruleIndex, next}]}]`。番号は各 step の配列位置で、同一宛先の2規則も別に送る。公開用の投影には未対応の規則形・不完全・階層不明を表せる区分を持たせる。returnValue などを落として通常の next に見せない。ページの前進・収集件数・省略箇所を検査し、欠落は空配列に変換しない。0.77.0 の取得結果の出所は「取得時の定義」、実行版は未指定とする。全ページを取得しても、この値だけからカード用 `WorkflowGraph.version` を作らない。
2. **ローカルの実行版。** 二つの入力を照合する。一つは対象 run の保存先から取得し、TAKT の metadata 読取と同じ方法で整合性を検証した bundle。もう一つは実行時に採取した「サーバー・プロジェクト・対象 run・使用した manifest のダイジェスト」の対応記録である。サーバー・プロジェクト・run の3値が一致し、記録にあるダイジェストが今回検証した canonical manifest の SHA-256 と一致したときだけ、`manifest.root.nodeId` を最上位の `definitionId`、その SHA-256 を `version` として渡す。形式番号1は版の識別子に使わない。初回は最上位（`callPath=[]`）だけを供給する。
3. **照合と wire への投影。** MCP の定義情報と、検証済み rootWorkflow から作った実行時の定義情報を、開始点・階層・ノードの順序と ID／kind・各規則の順序と行き先まで比較する。一致すれば共通の内容を使用できるが、階層は bundle、実行版は手順2の照合結果から決める。不一致、ページ欠落、MCP 読取不能でも、手順2の照合が成立すればその値だけで run のグラフを組み立てる。新しい MCP の規則で古い run の一部を上書きしない。proto 上は「取得時の定義情報」と「対象 run の検証済み定義への任意の参照」を区別する。内容を共有する場合も、取得時の情報だけを指す参照を実行版として解決しない。公開するのは識別子・版・表示用の構造と検証区分までとし、manifest 全文、パス、リソース、規則の条件文は含めない。
4. **既存の関数への引き渡し。** 確認できた階層のノードと規則から `WorkflowGraph` を作り、元の階層情報と項目の検証結果で `singleLevel`・`complete` を決める。カードと記録の `runId` はサーバー・プロジェクト・run の組を衝突なく表す同じ ID、`callPath` は確認できた親からの順序列とする。版を照合した同じ run の記録だけに `snapshot.definitionId/version` を与え、確認できた現在 ID・回数・結果・遷移だけを入れる。bundle は静的な定義の証拠で、開始回数や辺の通過を証明しない。現在位置・回数・遷移の採否は「どの記録でカードを塗るか」に従う。
5. **旧 run・遠隔・旧応答。** 実行版の参照がない、検証に失敗した、呼出箇所が不明、または実行記録が別 run の場合は `projectCard(null, {card})` 相当とする。現在名・run 状態・詳細リンクが残り、区画・線・分母・回数は出ない。未知の版を空文字、呼出箇所の欠落を空列、未取得の回数を0として復元しない。版と記録の同一性が確定し、構造だけが未対応なら、既存の fallback が定義順の区画を線なしで返す。

**対応記録の採取元。** TAKT 0.77.0 の `src/features/tasks/execute/workflowExecution.ts:256–312` では、`beginRun` で対象を決定し、その `activeRun.runPaths` に保存した bundle を読み、同じ `executionBundle.rootWorkflow` を起動準備に渡す。この時点で、対象 run と実際に使用するインメモリの manifest から対応を採取できる。サーバー・プロジェクトはその実行元の識別子と照合する。確認できたのはこの採取箇所までで、既存の run ごとにこの組が永続化・公開されているという根拠はない。`workflowExecutionBundle.ts:1064–1075,1111–1115` のハッシュ検査は読取時の内容を検証する。旧 run には後から bundle を保存する経路もある（`src/features/workflowAuthoring/attachExecutionBundle.ts:389`）。そのため、初回ポーリングで見つけた bundle、同名の別世代、再開元の対応記録から対象 run の開始時の記録を補わない。実行時の対応を取得できない場合は、ローカルでも現在名と状態だけに縮退する。

### 先に書く赤テストと接続の順序

| 固定入力 | 成功条件 |
| --- | --- |
| 上記の合成 bundle と編集後の MCP 全ページ。合成した実行時の対応記録はこの bundle と一致し、同じ run の最上位で B を実行中 | AC1 の取得時データには A の規則0＝ABORT、1＝B が残る。run の採用辺は保存時の A の規則0＝B、現在位置は 2/2。辺を通った記録がなければ実線にしない。 |
| 上と同じ実行時の対応記録があり、 MCP を取得できない／保存時と同じ MCP ページだけを返す | どちらでも検証済み bundle と照合済み記録から得るカードは同じ。逆に bundle のない遠隔では、同じ MCP 値を全件取得しても段階なし・線0。 |
| manifest ハッシュ不一致、定義オブジェクト破損、旧 run に bundle なし、または版・呼出箇所・run の不一致 | すべて対象カードの現在名と状態だけ。別 run が同じ manifest ハッシュでも記録を転用しない。遠隔の currentStepExecutionCount=0 も0回にしない。 |
| MCP の件数は一致するが規則だけ省略、parallel 親子が平坦、または同じ宛先に異なる規則番号 | 省略や親子混在を単一階層の完全なグラフに昇格させない。正常な同一宛先の2規則は番号を保つ。 |
| 現在の R に対し、整合性検査に通る bundle を用意する。① 実行時の対応 (R, H1) と版 H1 が一致、② 同名・同 step の別世代 H2 に bundle 一式を差し替え、③ H1 の対応は再開元 R0 にしかない、④ R の実行時の対応なし | サーバー・プロジェクト・呼出箇所を固定すると①だけが実行版 H1 を得る。②はダイジェスト、③は run が不一致。④は比較不能。②〜④はいずれも現在名と状態だけで線0。 |
| 主経路 A → B、規則による戻り B → A を持つ同一版。① 確定した通常前進 A → B で B の1回目に到達、② 確定した差し戻し B → A で A の2回目に到達、③ その後 A が B を選んだがゲートに失敗して A を再実行 | ①は passages に A → B を1回だけ載せ、arrivalTransition は省略し、戻りの表示も出さない。②は passages に B → A を1回加え、arrivalTransition にその辺と toExecution=2 を渡し「B から戻った」と出す。③はどちらの辺も加算せず arrivalTransition は省略する。過去の B → A は1回のままで、今回の再実行には戻りの表示が付かない。 |
| wire の追加値が全欠落した旧応答、版なしの MCP 定義だけの新応答、検証済み参照を持つ新応答 | 実際の encode/decode と Web の復元を通し、前二者は文字のみ、後者だけが照合後に段階を出す。既存の位置・総数と詳細リンクも旧クライアントで読める。 |
| 他の根拠は同じ検証済み R・H1。① カードと記録で最上位を確認（どちらも callPath=[]）、② 記録側だけ呼出箇所が欠落（未指定）、③ カード側だけ欠落 | encode/decode → BFF JSON → Web 復元後も①は両方が既知の空列で段階を出す。②③は欠落した側だけ未指定で、段階なし・線0。両側欠落も一致とは扱わない。wire は最上位を明示する区分または有無を保つ入れ物を持ち、空と欠落が同じになる repeated 単独や既定値 [] への変換を避ける。 |

A1 前の単体試験には、同じ形の二世代 H1/H2 と対象・再開元の対応記録、前進・差し戻し・ゲート失敗の記録、呼出箇所が既知の空列／未指定の入力を用意する。供給側が渡す版・passages・arrivalTransition・callPath とカードの文字を組で確かめる。A1 後の統合条件は、実行時の対応を採取・取得できる経路を実証し、取得不能な経路で縮退すること、上記の呼出箇所の有無を実際の proto と BFF を往復しても保てること、実概要への一括供給と run ログの読み取りで同じ判定になることである。

### 同じ到達を指す遷移観測の扱い

独立確認 `ctx_2c4e56b255e5` は、固定試験 `6fcec24` を直接の親とする製品 `8547f6e` で102件の通過を報告した。固定試験は設計 `e99a904` の前進・差し戻し・ゲート失敗を個別に扱う。一方、`workflow-card-input.ts` の `deriveTransitions` は観測1件ごとに加算し、現在の到達に一致する戻りが1件見つかれば採用する。そのため、合成した B の2回目に A → B と C → B が競合すると「C から戻った」と表示し、同じ確定観測を再送すると2回と数える。以降はこの2例に対する供給契約である。

**何を一つの到達とみなせるか。** 対象 run（サーバー・プロジェクト・run）、実行世代、照合済み定義版、確認済み呼出箇所、到着 step ID、その step の実行番号を一組にする。実行世代は、その呼出箇所で実行番号が再使用されないと供給元が確認した範囲を表す。同じ定義版の再開前後でも実行番号の連続性が不明なら、版のダイジェストを世代の代用にはできない。初回の対象は確認済みの最上位だけとする。各観測の出発 step ID・出発実行番号・規則番号と、確定した到着 step ID・到着実行番号を保持する。実行番号は照合済みの正の整数に限り、欠落や0を初回に読み替えない。配列の順序や取得時刻は到達の識別に使わない。

TAKT 0.77.0 の `src/core/workflow/run/step-executions.ts` では、identity は親の呼出箇所と対象 workflow・step から作り、同じ箇所の再実行を同じ項目に集計する。`src/shared/utils/types.ts` の `NdjsonStepStart` と `NdjsonStepComplete` は iteration と任意の stack を持つが、一対の出発・到着を結ぶ共通の遷移 ID は定義していない。`takt_get_run` の末尾の executionCount も最新ログ内の同一呼出箇所で数えた開始回数である。これらから世代をまたぐ一意性、再送の有無、B の2回目を生んだ辺までは証明できない。製品の `RuntimeRecordsInput` にも世代の項目はない。単体の合成例では、一つの世代に属し番号が一意であることを入力条件にできる。実データでその条件を満たす採取元は未判定とし、証明できない観測からは回数も今回の戻りも確定しない。

**集計は全候補の照合後に行う。**

1. 同一範囲の、保存時の規則と実際の行き先を照合できた通過観測を、上記の到達の組でまとめる。組の中で出発 step・出発実行番号・規則番号まで同じなら再送として1件にする。到着実行番号が違う同じ辺の通過は各1件と数える。選択した規則だけの記録やゲート失敗は通過候補に入れない。
2. 一つの到達に異なる確定候補が残れば、その到達の由来は未判定とする。前進と戻りの両方を先に比較し、競合した到達からはどの辺にも加算せず、`arrivalTransition` を省く。順序を逆にしても結果は同じ。候補が一つで、今回の到達と世代・呼出箇所・番号まで一致した差し戻しだけが「戻った」の根拠になる。
3. 競合や識別不能な観測がある履歴は `transitions.complete=false` とする。影響する辺の正確な通過回数は `passages` に載せない。既存の投影では回数も線種も未指定になり、未通過の0回・点線と区別できる。同じ辺の別の到達で1回通った証拠があっても、その1回を不明な総数の代わりに表示しない。影響しない辺の確認済み通過、別に照合できた現在位置・step の開始回数・結果は引き続き渡す。過去の競合を理由に、別の一意な現在到達の判定まで取り消さない。

| 独立試験の入力（同じ版・世代・最上位で主経路は A → B → C） | 供給値と表示の期待 |
| --- | --- |
| 現在 B の2回目。A → B の前進だけ／C → B の差し戻しだけ | それぞれ該当辺を1回。前者は戻りなし、後者だけが `arrivalTransition.toExecution=2` と「C から戻った」を持つ。 |
| 同じ C の実行から B の2回目に戻った確定観測を2件渡す | 1件のときと回数・線種・戻りの説明が同一。再送だけで履歴の完全性を下げない。同じ辺でも別の出発・到着実行の組なら計2回。 |
| B の2回目に A → B と C → B の両方。他に B の1回目から C の1回目への確定通過が1件 | A → B、C → B は回数・線種とも未指定。「戻った」は出ず、B の現在位置は残る。B → C は1回の実線。入力を逆順にし、一方を再送しても結果は同じ。 |
| B の2回目の競合は過去にあり、現在は別の一意な C → B による B の3回目 | 今回は「C から戻った」と表示する。C → B の総数は過去の競合が残るため未指定。 |
| 同じ B・番号2でも、再開元の世代や別の呼出箇所の記録が混在 | 別範囲と照合できたものは対象から除く。世代・呼出箇所が判別できず対象の回数に影響し得る場合は、その回数と今回の由来を未判定にする。 |

この対照は同じスナップショットを入力に使う供給関数と投影の独立試験として先行できる。履歴を前回の画面表示から累積する状態は持たない。

## A1（#491）合流後の接続設計 ― 実 run 採取・proto/BFF・概要/詳細接続

基点は [PR #491](https://github.com/j5ik2o/takt-dash/pull/491)（`#80` A1）合流後の `origin/main`（`685b6d2`）。A1 は `Run`（field 19）・`GetRunDetailResponse`（field 32）・`GetRunUpdatesResponse`（field 12）に `public_projection_version = 1` を導入し、未確認の step 名を `assemble_runs` と `fill_from_run_log` で `None` とし、`toPublicState`・`toPublicDetail`・`degradeUnguaranteedState` で未保証応答を最小表示へ縮退させる境界を確立した。[A1 設計](./issue-80.md)・[公開射影](../../frontend/web/src/grpc/public-projection.ts)・[状態復元](../../frontend/web/src/state/restore-state.ts)

以降の接続実装はこの公開境界の上に載せる。純粋関数（`classifyWorkflow`・`projectCard`・`prepareWorkflowCardInput`）とカード部品（`WorkflowProgressCard`）の契約はそのまま引き継ぐ。

### 実 run の証拠採取と scope 欠落防止

| 採取項目 | A1 後の一次根拠（`685b6d2`） | 採用条件と縮退 |
| --- | --- | --- |
| 定義版（bundle と実行時対応） | `backend/src/run_log/mod.rs` の `RunLogReader::resolve` と `contained_path` が許可ルート内の `run_dir` を解決する。 | `contained_path` で `workflow-bundle/manifest.json` と参照先の定義オブジェクトを読み、canonical JSON の SHA-256 と定義オブジェクトの SHA-256 を検証する。`runtime_binding`（run 開始時の `(server_id, project, run_slug, manifest_digest)` 対応記録）は TAKT 側に既存 run ごとの永続化根拠がない現段階では省略し安全縮退とする。したがって**本段階（PR #492）の受け入れ範囲は、検証済み bundle・proto/BFF・概要/詳細接続の単体・結合試験と、実 run での安全縮退表示（進行図非表示・既存表示維持）まで**とし、TAKT 側の対応記録永続化と実 run での進行図表示は別 issue で後続拡張する。再開元 `source_run_slug` や初回ポーリングで見つけた bundle からの補完は行わない。`NotListed`・`Unreadable`（遠隔 `takt_get_run` 経路）や `Missing` では未確定とし縮退する。 |
| 実行世代と到達観測 | `backend/src/run_progress/progress.rs` の `RunProgress` が `workflow_start` で世代を区切り、`BodyLogRead` が `skipped_head`・`restarted`・`skipped_after_start` を検出する。`GetOverview`（Poller）は `InitialRead::Start`、`GetRunDetail` は `InitialRead::Tail(1 MiB - 1)` を使う。 | 同一 `workflow_start` 世代内で先頭欠落・ファイル置換・破損行がなく、出発と到着の実行番号を一意に照合できた範囲だけを単一の `executionGeneration` として渡す。1 MiB 超の run では `GetOverview`（先頭読み）と `GetRunDetail`（末尾読み）で `skipped_head` と `history.complete` が乖離し得るが、詳細側で全量再読込は行わず（A1 の 1 MiB 入力上限と 2 秒応答を維持）、`skipped_head == true` の経路では `history.complete = false` として未確認の辺を線種・回数とも未指定へ安全に縮退させる。TAKT 0.77.0 本体ログ単独で出発・到着の対応を証明できない区間も確定通過にせず `history.complete = false` とする。 |
| `scope` 欠落防止 | `frontend/web/src/state/workflow-card-input.ts` の `scopeStatus` は現在 `observation.scope === undefined` を `"in"` と扱っている。 | 実 run 接続では `observation.scope` 自体が欠落した観測を `"in"` に昇格させず `"uncertain"` とする。対象と一致する `executionGeneration` と `callPath` の双方を持つ観測だけを確定通過・差し戻しの候補にし、欠落した観測は関係する辺を未確定（回数・線種とも未指定）にして `transitions.complete = false` とする。 |
| 公開できる識別子（A1 整合・案 A 裁定） | A1 は未確認の step 名を公開しない（`docs/design/issue-80.md` 101 行）。 | 未検証の `fetched_definition` は wire（`Run` field 20・`GetRunDetailResponse` field 33）に一切載せず、**bundle 検証済み step 名のみ**を公開する。未検証のログ文字列、規則の `condition` 文、manifest 全文、ファイルパス、リソース本文は proto へ載せない。 |

### 共有 proto / backend / BFF の受け渡し契約

概要（`GetOverview`・`WatchState`）と run 詳細（`GetRunDetail`）は同じ公開メッセージ `WorkflowProgressPayload` を共有する。既存の `Run.current_step_number`（15）・`total_steps`（16）・`current_iteration`（17）・`current_step_name`（18）と `GetRunDetailResponse.current_step`（12）〜`current_step_execution_count`（15）の番号と意味は変更せず、旧クライアントと LAN/VPN 構成との互換性を保つ。

- `Run` に `optional WorkflowProgressPayload workflow_progress = 20;` を追加する。
- `GetRunDetailResponse` に `optional WorkflowProgressPayload workflow_progress = 33;` を追加する。
- **サイズ上限と縮退（案 A 裁定）**: `history.observations` は 1 スナップショットあたり **最大 256 件**（`MAX_WORKFLOW_OBSERVATIONS = 256`）、`observations` 部の見積もりバイト上限 **32 KiB**（`WorkflowProgressPayload` 全体の符号化上限 **64 KiB**）を定める。件数またはバイト上限を超過した場合は超過分を打ち切り、`history.complete = false` を立てて安全に縮退させる（未確認の辺は線種・回数とも未指定とする）。
- **空列と欠落の区別**: proto3 の裸の `repeated string` は空列 `[]` と未指定が wire 上で同一になるため使わない。`message WorkflowCallPath { repeated string segments = 1; }` を `optional WorkflowCallPath` として定義し、メッセージ存在＋空 `segments` を「既知の最上位 `[]`」、メッセージ欠落を「未指定 `undefined`」として encode/decode → `toJSON`（`ts-proto 2.20.0` では空 repeated 省略により `{}` vs `undefined`）→ BFF SSE/JSON → `restoreDashboardState` / RSC の全経路で保持する。

| メッセージ / フィールド | 型・optional 指定と公開範囲 |
| --- | --- |
| `WorkflowProgressPayload` | `optional WorkflowVerifiedBundle verified_bundle = 1`、`optional WorkflowRuntimeBinding runtime_binding = 2`、`optional WorkflowCallPath target_call_path = 3`、`optional WorkflowRuntimeSnapshot runtime_snapshot = 4`。未検証 `fetched_definition` は載せない。 |
| `WorkflowVerifiedBundle` | `string server_id = 1`、`string project = 2`、`string run_slug = 3`、`string manifest_digest = 4`、`bool manifest_verified = 5`、`bool definitions_verified = 6`、`uint32 format_version = 7`、`string root_definition_id = 8`、`optional string start_id = 9`、`bool single_level = 10`、`bool complete = 11`、`repeated WorkflowNode nodes = 12`。 |
| `WorkflowNode` / `WorkflowNodeRule` | `WorkflowNode { string id = 1; string name = 2; string kind = 3; repeated WorkflowNodeRule rules = 4; }`、`WorkflowNodeRule { uint32 rule_index = 1; optional string next = 2; optional string return_value = 3; }`（`condition` は含めない）。 |
| `WorkflowRuntimeBinding` | `string server_id = 1`、`string project = 2`、`string run_slug = 3`、`string manifest_digest = 4`。`verified_bundle` と 4 値が一致したときだけ実行版を採用する。TAKT 側に永続化根拠がない現段階では省略し安全縮退とする。 |
| `WorkflowRuntimeSnapshot` | `string server_id = 1`、`string project = 2`、`string run_slug = 3`、`optional string manifest_digest = 4`、`optional string execution_generation = 5`、`optional WorkflowCallPath call_path = 6`、`optional WorkflowCurrentStep current = 7`、`optional string stop_step_id = 8`、`optional WorkflowStepCounts counts = 9`、`optional WorkflowRemoteCurrentCount remote_current_count = 10`、`map<string, WorkflowStepEvidence> steps = 11`、`optional WorkflowTransitionHistory history = 12`。 |
| ネスト実行証拠型 | `WorkflowCurrentStep { string step_id = 1; optional uint32 execution = 2; }`、`WorkflowStepCounts { bool complete = 1; map<string, uint32> by_step_id = 2; }`、`WorkflowRemoteCurrentCount { string step_id = 1; uint32 count = 2; }`、`WorkflowStepEvidence { uint32 latest_execution = 1; optional WorkflowStepResult result = 2; }`、`WorkflowStepResult { uint32 execution = 1; WorkflowStepOutcome outcome = 2; }`（enum `UNSPECIFIED=0 / COMPLETED=1 / FAILED=2 / ABORTED=3`）。 |
| 遷移履歴・観測型 | `WorkflowTransitionHistory { bool complete = 1; repeated WorkflowTransitionObservation observations = 2; }`、`WorkflowTransitionObservation { string from = 1; uint32 rule_index = 2; uint32 from_execution = 3; optional WorkflowTransitionResult result = 4; optional WorkflowTransitionScope scope = 5; }`、`WorkflowTransitionResult { WorkflowTransitionResultKind kind = 1; string step_id = 2; uint32 execution = 3; }`（enum `UNSPECIFIED=0 / TRAVERSED=1 / GATE_FAILED=2`）、`WorkflowTransitionScope { optional string execution_generation = 1; optional WorkflowCallPath call_path = 2; }`。 |

**A1 公開射影保証との結合（案 A 裁定）。** 追加フィールドはすべて後方互換の `optional` とし、`public_projection_version = 1` を据え置く。`public_projection_version != 1` の応答では、`toPublicRun`（`frontend/web/src/grpc/public-projection.ts`）、`toPublicDetail`（同）、`degradeUnguaranteedState`（`frontend/web/src/state/restore-state.ts`）のすべてで `workflowProgress` を `undefined` へ落とす。BFF（`frontend/web/app/api/state/route.ts`）は `toPublicState` を通してから `DashboardState.toJSON` を送るため、未保証の進行図はブラウザへ配信されない。`RunDetailLoader` は既存どおり `publicProjectionVersion === 1` の詳細だけを控えに残す。

### 概要カードと run 詳細画面への進行図接続

wire から投影への変換は 1 か所にまとめ、概要と詳細で同じ判定（`prepareWorkflowCardInput` → `classifyWorkflow` → `projectCard`）を通す。`publicProjectionVersion !== 1` または `workflowProgress === undefined` では常に文字縮退を返す。

- **概要画面（`frontend/web/src/components/overview-content.tsx`）**: `td.run-step` で、検証済みの投影に区画がある（`sections.length > 0`）ときは従来の 1 本バーに代えて進行図（説明文・枝要約・接続線 `data-workflow-edge`・区画 `<ol>`）を描画する。`td.run-project` にある既存の `run の詳細を見る` リンク（`/runs/{符号化したslug}`）と重複するリンクは描かず、ゴール・モデル・最終ログ経過・無音警告は維持する。旧応答・遠隔・未保証応答では区画・接続線・分母を出さず文字情報だけを表示する。
- **run 詳細画面（`frontend/web/src/components/run-detail-content.tsx`）**: 要約セクション直下に「ワークフローの進行」セクション（`aria-labelledby="h-workflow-progress"`）を置き、概要と同一の投影結果（説明文・枝要約・接続線・区画一覧）を自己リンクなしで描画する。未保証詳細や進行データ未添付の旧詳細では区画・線を出さず最小表示に保つ。初回描画で `GetRunContent` などの追加 RPC は呼ばない。

### A1 後の接続を固定する赤テスト（red）

frontend（`frontend/web/test/state/workflow-progress-connection.test.ts`）と backend（`backend/tests/workflow_progress_connection_test.rs`）に以下の契約を固定する。接続の本番実装前はすべて表明失敗（red）となる。

| 対象境界 | 固定する契約 |
| --- | --- |
| 実 run 採取・`scope` 欠落防止（frontend） | `TransitionObservation.scope` が欠落した観測は `"in"` にせず未確定とし、該当辺の回数・線種を未指定、`arrivalTransition` を `undefined`、`transitions.complete = false` とする。 |
| `observations` 上限超過縮退（frontend） | `observations` が件数上限（256 件）またはバイト上限（32 KiB）を超過した場合、`history.complete = false` で安全に縮退させる。 |
| proto / BFF / 復元・`callPath`・案 A（frontend） | `Run`（field 20）と `GetRunDetailResponse`（field 33）の `workflowProgress` が encode/decode → `toJSON`（`{}` vs `undefined`）→ `restoreDashboardState` を往復し、未検証 `fetchedDefinition` を wire に載せない。 |
| A1 公開射影境界（frontend） | `publicProjectionVersion != 1` の `Run` と `GetRunDetailResponse` は `toPublicState`・`degradeUnguaranteedState`・`toPublicDetail` で `workflowProgress` を除去する。 |
| 概要・run 詳細画面（frontend） | 検証済み `workflowProgress` で段階・区画 `<ol>`・接続線 `data-workflow-edge` を描画し（概要は単一リンク、詳細は自己リンクなし）、未添付・未保証では区画と線を出さない。 |
| `run_log` 境界・SHA-256 検証（backend 群 1） | `contained_path` 境界外パスや manifest/定義オブジェクトの SHA-256 不一致を拒否して安全縮退し、検証済み bundle のみ採用する。 |
| 検証済み bundle のみ公開（backend 群 2） | 未検証の MCP `fetched_definition` を wire へ載せず、検証済み bundle の step 名のみ公開する。 |
| `run_progress` 世代・欠落・上限縮退（backend 群 3） | `workflow_start` 世代切替および `skipped_head`・`restarted`・`observations` 上限超過時に `history.complete = false` で縮退する。 |
| `grpc` 変換・非公開項目非露出・`runtime_binding` 縮退（backend 群 4） | `assemble_runs` / `GetRunDetail` で `condition`・生パス・manifest 全文・リソース本文を露出せず、`runtime_binding` 不在時は安全縮退する。 |
