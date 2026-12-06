// -*- mode: Bluespec; -*-
module currentTest {
  import cacciaStall(FIXED = false, MAX_ROUNDS = 3).* from "./cacciaStall"

  // 同じ指摘が push のたびに出直すと、上限の 3 周まで回って limit で終わる（fixture と同じ筋書き）。
  run sameFindingRunsToLimitTest =
    init.then(review(Set(1)))
      .then(fixAndPush).then(review(Set(1)))
      .expect(phase == Fixing and not(noRoundOnRepeatedFindings))
      .then(fixAndPush).then(review(Set(1)))
      .then(fixAndPush).then(review(Set(1)))
      .expect(outcome == Limit and round == 3)
}

module fixedTest {
  import cacciaStall(FIXED = true, MAX_ROUNDS = 3).* from "./cacciaStall"

  // 同じ指摘が push のあとも残れば、1 周で停滞として止まる。
  run sameFindingStallsTest =
    init.then(review(Set(1)))
      .then(fixAndPush).then(review(Set(1)))
      .expect(outcome == Stalled and round == 1 and safety)

  // 前の周の指摘がすべて残り、新しい指摘が足されたときも、何も直っていないので止まる。
  run newFindingsOnTopStillStallTest =
    init.then(review(Set(1)))
      .then(fixAndPush).then(review(Set(1, 2)))
      .expect(outcome == Stalled and safety)

  // 一部の指摘が消えた周は止めずに次の周へ進み、残りが次も残れば止まる。
  run partialProgressContinuesTest =
    init.then(review(Set(1, 2)))
      .then(fixAndPush).then(review(Set(2)))
      .expect(phase == Fixing and partialProgressContinues and safety)
      .then(fixAndPush).then(review(Set(2)))
      .expect(outcome == Stalled and round == 2 and safety)

  // 指摘が周ごとに変わり続ければ、停滞の判定は効かず、上限で止まる。
  run changingFindingsReachLimitTest =
    init.then(review(Set(1)))
      .then(fixAndPush).then(review(Set(2)))
      .then(fixAndPush).then(review(Set(3)))
      .then(fixAndPush).then(review(Set(1)))
      .expect(outcome == Limit and limitWithChangingFindings and safety)

  // 最初のレビューに指摘が無ければ、そのまま成功で終わる。
  run noFindingsSucceedsTest =
    init.then(review(Set()))
      .expect(outcome == Success and round == 0 and safety)

  // どの指摘も無効なら、コミットせずに成功で終わる。
  run dismissAllSucceedsTest =
    init.then(review(Set(1))).then(dismissAll)
      .expect(outcome == Success and safety)

  // 有効な指摘があるのにコミットが無ければ、スレッドを残して失敗で終わる。
  run validButNoCommitFailsTest =
    init.then(review(Set(1))).then(validButNoCommit)
      .expect(outcome == Failed and threads == Set(1) and safety)

  // 上限の周のレビューで前の周の指摘がすべて残っていれば、limit ではなく停滞で止まる（停滞を先に判定する）。
  run stallAtLimitRoundTest =
    init.then(review(Set(1)))
      .then(fixAndPush).then(review(Set(2)))
      .then(fixAndPush).then(review(Set(3)))
      .then(fixAndPush).then(review(Set(3)))
      .expect(outcome == Stalled and round == 3 and stalledAtLimitRound and safety)
}
