// -*- mode: Bluespec; -*-
// TAKT の Caccia（CodeRabbit の指摘への対応）の反復のモデル（takt-dash #336）。
// 1つの PR について、CodeRabbit のレビュー → 対応のワークフロー → commit と push → 次のレビュー、を
// 回数の上限 MAX_ROUNDS まで繰り返す。指摘はスレッド ID ではなく指紋（path と正規化した本文）で表す。
// CodeRabbit は push のたびに、同じ指摘を新しいスレッド ID で出し直すことがある。
// 修正前（FIXED = false）は TAKT 46a13f26 の src/features/caccia/index.ts の振る舞い：前の周と同じ指摘かを
// 照らし合わせず、上限まで回る。修正後（FIXED = true）は設計書の案：push のあとのレビューで、前の周の指紋が
// 1つも消えていなければ「停滞」として止める（一部でも消えていれば続ける）。
module cacciaStall {
  // true のとき停滞の判定を入れる。
  const FIXED: bool
  // caccia.max_iterations。
  const MAX_ROUNDS: int

  // 指摘の指紋の候補。
  pure val FINDINGS: Set[int] = Set(1, 2, 3)

  type Phase = Reviewing | Fixing | Stopped
  type Outcome = InProgress | Success | Limit | Stalled | Failed

  var phase: Phase
  var outcome: Outcome
  // push した周の数。
  var round: int
  // いまのレビューの未解決の指摘の指紋。
  var threads: Set[int]
  // 直前の周で対応して push した指摘の指紋（最初の周の前は空）。
  var prev: Set[int]
  // 観測用：一部の指摘が消え、一部が残ったまま次の周へ進んだことがある。
  var partialProgress: bool

  // push のあとのレビューで、前の周の指紋が1つも消えていない。
  pure def stalled(r: int, p: Set[int], n: Set[int]): bool =
    r >= 1 and p.subseteq(n)

  // レビューの結果から、次の段と終わり方を決める（runCacciaWithDependencies の周の終わり）。
  pure def afterReview(fixed: bool, r: int, p: Set[int], n: Set[int]): (Phase, Outcome) =
    if (n == Set()) (Stopped, Success)
    else if (fixed and stalled(r, p, n)) (Stopped, Stalled)
    else if (r >= MAX_ROUNDS) (Stopped, Limit)
    else (Fixing, InProgress)

  // CodeRabbit のレビューを読む（最初のレビューと push のあとのレビュー）。
  action review(n: Set[int]): bool = all {
    phase == Reviewing,
    val decided = afterReview(FIXED, round, prev, n)
    all {
      phase' = decided._1,
      outcome' = decided._2,
      threads' = n,
      prev' = prev,
      round' = round,
      partialProgress' = (partialProgress
        or (decided._1 == Fixing and round >= 1 and prev.intersect(n) != Set() and not(prev.subseteq(n)))),
    },
  }

  // ワークフローが有効な指摘に対応し、新しいコミットを push してスレッドを解決する。
  action fixAndPush: bool = all {
    phase == Fixing and outcome == InProgress,
    phase' = Reviewing,
    outcome' = outcome,
    round' = round + 1,
    prev' = threads,
    threads' = threads,
    partialProgress' = partialProgress,
  }

  // ワークフローがどの指摘も無効と判断し、コミットせずにスレッドを解決する。同じ head は
  // レビュー済みなので、次の取得で未解決の指摘は無く、成功で終わる。
  action dismissAll: bool = all {
    phase == Fixing,
    phase' = Stopped,
    outcome' = Success,
    round' = round,
    prev' = prev,
    threads' = Set(),
    partialProgress' = partialProgress,
  }

  // 有効な指摘があるのに新しいコミットが無い。スレッドを残して失敗で終わる（今もある停止）。
  action validButNoCommit: bool = all {
    phase == Fixing,
    phase' = Stopped,
    outcome' = Failed,
    round' = round,
    prev' = prev,
    threads' = threads,
    partialProgress' = partialProgress,
  }

  action init: bool = all {
    phase' = Reviewing,
    outcome' = InProgress,
    round' = 0,
    threads' = Set(),
    prev' = Set(),
    partialProgress' = false,
  }

  action step: bool = {
    nondet n = FINDINGS.powerset().oneOf()
    any { review(n), fixAndPush, dismissAll, validButNoCommit }
  }

  // ---- 不変条件 ----

  // 前の周の指摘が1つも消えていないのに、次の周の対応を始めない。
  // 判定の関数（stalled・afterReview）は呼ばずに書くが、式はモデル自身の prev の上で同じ条件を
  // 言い直しているだけである。prev の持ち越しの誤り（fixAndPush の prev' の誤り）は、この不変条件では
  // 捕まえられず、筋書きテストと W 変異（W02）で捕まえる。
  val noRoundOnRepeatedFindings: bool =
    not(phase == Fixing and round >= 1 and prev.subseteq(threads))

  // 停滞で止めるのは、前の周の指摘がすべて残っているときだけ（一部が消えたら止めない）。
  val stallOnlyOnRepeat: bool =
    outcome == Stalled implies (round >= 1 and prev.subseteq(threads) and threads != Set())

  // 周の数は上限を超えない。
  val boundedRounds: bool = round <= MAX_ROUNDS

  // 成功は、未解決の指摘が無いときだけ。
  val successMeansClear: bool = outcome == Success implies threads == Set()

  // 上限で止まるのは、上限の周まで回ったときだけ。
  val limitOnlyAtMax: bool = outcome == Limit implies round == MAX_ROUNDS

  // 上限の周でも、前の周の指摘がすべて残っていれば limit ではなく停滞で止める（停滞を上限より先に判定する）。
  val stallBeforeLimit: bool =
    outcome == Limit implies not(round >= 1 and prev.subseteq(threads))

  val safety: bool =
    noRoundOnRepeatedFindings and stallOnlyOnRepeat and boundedRounds and successMeansClear and limitOnlyAtMax
      and stallBeforeLimit

  // ---- 到達条件（witness） ----

  val stalledStop: bool = outcome == Stalled
  val limitStop: bool = outcome == Limit
  val successStop: bool = outcome == Success and round >= 1
  val failedStop: bool = outcome == Failed
  // 一部の指摘が消えた周は停滞とみなさず、次の周へ進む。
  val partialProgressContinues: bool = partialProgress
  // 指摘が変わり続けたまま上限に届く（停滞の判定が上限を置き換えない）。
  val limitWithChangingFindings: bool = outcome == Limit and not(prev.subseteq(threads))
  // 上限の周のレビューで前の周の指摘がすべて残り、limit ではなく停滞で止まった。
  val stalledAtLimitRound: bool = outcome == Stalled and round == MAX_ROUNDS
}

// 修正前：同じ指摘のまま上限（既定の 3）まで回る。
module current {
  import cacciaStall(FIXED = false, MAX_ROUNDS = 3).*
}

// 修正後：前の周の指摘がすべて残れば止める。
module fixed {
  import cacciaStall(FIXED = true, MAX_ROUNDS = 3).*
}
