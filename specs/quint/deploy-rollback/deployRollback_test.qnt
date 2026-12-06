// -*- mode: Bluespec; -*-
module currentTest {
  import deployRollback(FIXED = false).* from "./deployRollback"

  // CI がまだ流れている先端を選び、動いているディレクトリで build する。前の版は残らない。
  run pendingTipDeployedTest =
    init.then(pushMain(false))
      .then(pickCandidate)
      .expect(not(onlyGreenDeployed) and not(releases.contains(0)))

  // 後の確認に落ちても報告だけで戻さず、確認していない版のまま落ち着く。
  run failedCheckStaysTest =
    init.then(pushMain(false)).then(ciFinish(1, true))
      .then(pickCandidate).then(buildOk).then(preflight).then(stopAndBackup).then(switchOver)
      .then(verify)
      .expect(phase == Idle and current == 1 and not(settledVerified))
}

module fixedTest {
  import deployRollback(FIXED = true).* from "./deployRollback"

  // 緑の版を反映し、後の確認に通ると、その版が確認済みとして落ち着く。前の版のディレクトリは残る。
  run greenDeployedTest =
    init.then(pushMain(true)).then(ciFinish(1, true))
      .then(pickCandidate).then(buildOk).then(preflight).then(stopAndBackup).then(switchOver)
      .expect(phase == Verifying and previous == 0 and releases == Set(0, 1) and safety)
      .then(verify)
      .expect(phase == Idle and current == 1 and verified.contains(1) and releases == Set(0, 1) and safety)

  // CI が終わっていない版と赤い版は選べない。
  run pendingAndRedNotSelectableTest =
    init.then(pushMain(true))
      .expect(eligible == Set())
      .then(ciFinish(1, false))
      .expect(eligible == Set())
      .then(pickCandidate).fail()

  // 赤い版を飛ばし、それより新しい緑の版を選ぶ。
  run skipRedTest =
    init.then(pushMain(true)).then(ciFinish(1, false))
      .then(pushMain(true)).then(ciFinish(2, true))
      .then(pickCandidate).then(buildOk).then(preflight).then(stopAndBackup).then(switchOver)
      .expect(skippedRed and safety)

  // 先端がまだ CI 中でも、それより古い緑の版は後の確認で落ちない（prod-check は反映した版を基準にする）。
  run behindTipPassesTest =
    init.then(pushMain(true)).then(ciFinish(1, true)).then(pushMain(true))
      .then(pickCandidate).then(buildOk).then(preflight).then(stopAndBackup).then(switchOver)
      .then(verify)
      .expect(passedBehindTip and safety)

  // 後の確認に落ちたら、前の版へ戻し、DB も退避から戻して、確かめて落ち着く。戻した版は次から選ばない。
  run rollbackTest =
    init.then(pushMain(false)).then(ciFinish(1, true))
      .then(pickCandidate).then(buildOk).then(preflight).then(stopAndBackup).then(switchOver)
      .expect(db == 1 and backup == 0)
      .then(verify)
      .expect(phase == RollingBack and rejected.contains(1) and safety)
      .then(rollback)
      .expect(current == 0 and serving == 0 and db == 0 and safety)
      .then(rollbackCheck)
      .expect(rolledBack and safety and eligible == Set())

  // 戻したあとの確認にも落ちたら（ここでは環境が崩れたまま）、止まって人へ渡す。
  run haltTest =
    init.then(pushMain(true)).then(ciFinish(1, true))
      .then(pickCandidate).then(buildOk).then(preflight).then(stopAndBackup).then(switchOver)
      .then(envChange)
      .then(verify)
      .then(rollback)
      .then(rollbackCheck)
      .expect(halted and current == 0 and safety)

  // 反映の前の確認で環境が崩れていれば、ジョブに触らずにやめ、候補のディレクトリを捨てる。
  run preflightAbortTest =
    init.then(pushMain(true)).then(ciFinish(1, true))
      .then(pickCandidate).then(buildOk).then(envChange)
      .then(preflight)
      .expect(phase == Idle and abortedByPreflight and serving == 0 and releases == Set(0) and safety)

  // build が落ちたら、動いている版に触らずに候補のディレクトリを捨てる。
  run buildFailTest =
    init.then(pushMain(true)).then(ciFinish(1, true))
      .then(pickCandidate).then(buildFail)
      .expect(phase == Idle and serving == 0 and releases == Set(0) and safety)
}
