// -*- mode: Bluespec; -*-
// 「読みを減らす PR」の筋書きを、設計の案（after）とわざと壊した版でたどる。
// 最初の状態は、要求なし・時刻 0 で最初の周期を始められる・書き込みなし・通知なし・どのファイルも落ち着いている。
// 1 目盛り = 1 秒、intervalSeconds = 10 秒、要求があるときの実効間隔 = 1 秒、詰まりの後の待ち = 3・6・10 秒、
// 鍵の落ち着き = 2 秒。変異の別名は m で始める（pollerTiers.qnt のモジュール名と重ねない）。
module pollerTiers_test {
  import pollerTiers(MUTANT = "none") as after from "./pollerTiers"
  import pollerTiers(MUTANT = "oneTier") as mOneTier from "./pollerTiers"
  import pollerTiers(MUTANT = "noSlowDeadline") as mNoSlowDeadline from "./pollerTiers"
  import pollerTiers(MUTANT = "noWriteForce") as mNoWriteForce from "./pollerTiers"
  import pollerTiers(MUTANT = "statusSkip") as mStatusSkip from "./pollerTiers"
  import pollerTiers(MUTANT = "recordOnFailure") as mRecordOnFailure from "./pollerTiers"
  import pollerTiers(MUTANT = "noBackoff") as mNoBackoff from "./pollerTiers"
  import pollerTiers(MUTANT = "uncappedBackoff") as mUncappedBackoff from "./pollerTiers"
  import pollerTiers(MUTANT = "noStartCap") as mNoStartCap from "./pollerTiers"
  import pollerTiers(MUTANT = "wakeCutsBackoff") as mWakeCutsBackoff from "./pollerTiers"
  import pollerTiers(MUTANT = "noUpgrade") as mNoUpgrade from "./pollerTiers"
  import pollerTiers(MUTANT = "noGoalsKey") as mNoGoalsKey from "./pollerTiers"
  import pollerTiers(MUTANT = "noSettle") as mNoSettle from "./pollerTiers"
  import pollerTiers(MUTANT = "noContentCompare") as mNoContentCompare from "./pollerTiers"
  import pollerTiers(MUTANT = "recordAtEnd") as mRecordAtEnd from "./pollerTiers"
  import pollerTiers(MUTANT = "skipInFull") as mSkipInFull from "./pollerTiers"
  import pollerTiers(MUTANT = "upgradeResetsDeadline") as mUpgradeResetsDeadline from "./pollerTiers"
  import pollerTiers(MUTANT = "stallDropsTaskChange") as mStallDropsTaskChange from "./pollerTiers"
  import pollerTiers(MUTANT = "staleDropsTaskChange") as mStaleDropsTaskChange from "./pollerTiers"
  import pollerTiers(MUTANT = "noGoalsSettle") as mNoGoalsSettle from "./pollerTiers"
  import pollerTiers(MUTANT = "goalsReupgrade") as mGoalsReupgrade from "./pollerTiers"
  import pollerTiers(MUTANT = "idleWhileBusy") as mIdleWhileBusy from "./pollerTiers"

  // 前提の数値：詰まりの後の待ちは 3・6・10・10 秒（上限は intervalSeconds）。
  run stallWaitSequenceTest =
    after::init.expect(after::stallWait(0) == 0 and after::stallWait(1) == 3 and after::stallWait(2) == 6
      and after::stallWait(3) == 10 and after::stallWait(4) == 10)

  // 要求が無い間は、毎周期が全部読み（今と同じ）で、takt_list_tasks も毎周期読む。周期の間隔は intervalSeconds。
  run noDemandEveryCycleIsFullTest =
    after::init
      .then(after::begin)
      .expect(after::s.kind == after::Full and not(after::s.skipTasks))
      .then(after::tick(5))
      .then(after::finish(false))
      .then(after::tick(5))
      .expect(after::s.now == 10 and after::pollerDue(after::s) == 10)
      .then(after::begin)
      .expect(after::s.kind == after::Full and not(after::s.skipTasks) and after::safety)

  // 1 秒の要求がある間、tasks.yaml も goal.json も変わらなければ、速い段は takt_list_tasks を省き、
  // ゴールも読まない。intervalSeconds が過ぎたら全部読み（takt_list_tasks も読む。逃げ道）。
  run demandSkipsUntilTheDeadlineTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .expect(after::s.kind == after::Full)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(9.reps(_ => after::begin.then(after::tick(1)).then(after::finish(false))))
      .expect(after::fired.fastCycles == 9 and after::fired.statSkip == 9 and after::s.now == 10)
      .then(after::begin)
      .expect(after::s.kind == after::Full and not(after::s.skipTasks) and after::safety)

  // 空の claim（同じ中身の書き直し）は、stat が変わっても中身が同じなので省く（重1）。
  run emptyClaimIsSkippedByContentTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::tasksWrite(false, false))
      .then(after::begin)
      .expect(after::s.skipTasks and after::s.contentSkip)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::fired.contentSkip == 1 and after::safety)

  // 中身を比べない版は、空の claim のたびに takt_list_tasks を読む。
  run noContentCompareRereadsEmptyClaimsTest =
    mNoContentCompare::init
      .then(mNoContentCompare::demandChange)
      .then(mNoContentCompare::begin)
      .then(mNoContentCompare::tick(1))
      .then(mNoContentCompare::finish(false))
      .then(mNoContentCompare::tasksWrite(false, false))
      .then(mNoContentCompare::begin)
      .expect(not(mNoContentCompare::s.skipTasks) and not(mNoContentCompare::tasksNotOverRead))

  // 落ち着く前に取った鍵は stat だけでは信じない。粗い刻みで同じ stat のまま中身が変わっても読む。
  run unsettledKeyIsNotTrustedTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::tasksWrite(true, false))
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.recTasks and not(after::s.recTasksSettled))
      .then(after::tasksWrite(true, true))
      .then(after::begin)
      .expect(not(after::s.skipTasks))
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownTasks == after::s.tasksVer and after::safety)

  // 落ち着きを見ない版は、同じ刻みの上書きを見落として古いタスクを見せる。
  run noSettleMissesSameGrainRewriteTest =
    mNoSettle::init
      .then(mNoSettle::demandChange)
      .then(mNoSettle::begin)
      .then(mNoSettle::tick(1))
      .then(mNoSettle::finish(false))
      .then(mNoSettle::tasksWrite(true, false))
      .then(mNoSettle::begin)
      .then(mNoSettle::tick(1))
      .then(mNoSettle::finish(false))
      .then(mNoSettle::tasksWrite(true, true))
      .then(mNoSettle::begin)
      .expect(mNoSettle::s.skipTasks)
      .then(mNoSettle::tick(1))
      .then(mNoSettle::finish(false))
      .expect(not(mNoSettle::tasksFresh))

  // 読みの途中で tasks.yaml の中身が変わったら鍵を記録せず、次の周期で読む。
  run writeDuringTheReadIsNotRecordedTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tasksWrite(true, false))
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(not(after::s.recTasks) and after::fired.recordDropped == 1)
      .then(after::begin)
      .expect(not(after::s.skipTasks))
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownTasks == 1 and after::safety)

  // 前後を比べずに読みの後の鍵を記録する版は、読んだのより新しい中身を鍵にして、古いタスクを見せ続ける。
  run recordAtEndKeepsStaleTasksTest =
    mRecordAtEnd::init
      .then(mRecordAtEnd::demandChange)
      .then(mRecordAtEnd::begin)
      .then(mRecordAtEnd::tasksWrite(true, false))
      .then(mRecordAtEnd::tick(1))
      .then(mRecordAtEnd::finish(false))
      .then(mRecordAtEnd::begin)
      .expect(mRecordAtEnd::s.skipTasks)
      .then(mRecordAtEnd::tick(1))
      .then(mRecordAtEnd::finish(false))
      .expect(not(mRecordAtEnd::tasksFresh))

  // goal.json だけが変わる（マージ待ち・完了への移り）と、速い段を全部読みに上げ、同じ周期でゴールを見せる（重3）。
  run goalWriteUpgradesTheFastReadTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::goalWrite(false))
      .then(after::begin)
      .expect(after::s.goalsUpgrade and after::s.skipTasks)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownGoals == after::s.goalsVer and after::s.lastFullStart == 0 and after::safety)

  // goal.json の鍵を見ない版は、ゴールだけの変化を次の全部読みまで見せない。
  run noGoalsKeyShowsStaleGoalsTest =
    mNoGoalsKey::init
      .then(mNoGoalsKey::demandChange)
      .then(mNoGoalsKey::begin)
      .then(mNoGoalsKey::tick(1))
      .then(mNoGoalsKey::finish(false))
      .then(mNoGoalsKey::goalWrite(false))
      .then(mNoGoalsKey::begin)
      .then(mNoGoalsKey::tick(1))
      .then(mNoGoalsKey::finish(false))
      .expect(not(mNoGoalsKey::goalsFresh))

  // 鍵に出ない外の欄の変化は、前の全部読みの開始から intervalSeconds の全部読みで見せる。
  run outsideChangeIsShownByTheDeadlineTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::outsideChange)
      .then(9.reps(_ => after::begin.then(after::tick(1)).then(after::finish(false))))
      .then(after::begin)
      .expect(after::s.kind == after::Full and not(after::s.skipTasks))
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownOutside == after::s.outsideVer and after::s.outsideUnshownSince == after::NONE and after::safety)

  // 全部読みでも省く版は、外の欄の変化を intervalSeconds を過ぎても見せない。
  run skipInFullHidesOutsideChangeTest =
    mSkipInFull::init
      .then(mSkipInFull::demandChange)
      .then(mSkipInFull::begin)
      .then(mSkipInFull::tick(1))
      .then(mSkipInFull::finish(false))
      .then(mSkipInFull::outsideChange)
      .then(11.reps(_ => mSkipInFull::begin.then(mSkipInFull::tick(1)).then(mSkipInFull::finish(false))))
      .expect(not(mSkipInFull::outsideBounded))

  // 期限の無い版も同じく見せない。
  run noSlowDeadlineHidesOutsideChangeTest =
    mNoSlowDeadline::init
      .then(mNoSlowDeadline::demandChange)
      .then(mNoSlowDeadline::begin)
      .then(mNoSlowDeadline::tick(1))
      .then(mNoSlowDeadline::finish(false))
      .then(mNoSlowDeadline::outsideChange)
      .then(11.reps(_ => mNoSlowDeadline::begin.then(mNoSlowDeadline::tick(1)).then(mNoSlowDeadline::finish(false))))
      .expect(not(mNoSlowDeadline::outsideBounded))

  // tasks を省いて上げた周期でも期限の起点を進める版は、goal.json が変わり続けると外の欄の変化を見せない。
  run upgradeResetsDeadlineHidesOutsideChangeTest =
    mUpgradeResetsDeadline::init
      .then(mUpgradeResetsDeadline::demandChange)
      .then(mUpgradeResetsDeadline::begin)
      .then(mUpgradeResetsDeadline::tick(1))
      .then(mUpgradeResetsDeadline::finish(false))
      .then(mUpgradeResetsDeadline::outsideChange)
      .then(4.reps(_ => mUpgradeResetsDeadline::begin.then(mUpgradeResetsDeadline::tick(1)).then(mUpgradeResetsDeadline::finish(false))))
      .then(mUpgradeResetsDeadline::goalWrite(false))
      .then(mUpgradeResetsDeadline::begin.then(mUpgradeResetsDeadline::tick(1)).then(mUpgradeResetsDeadline::finish(false)))
      .expect(mUpgradeResetsDeadline::s.lastFullStart == 5)
      .then(6.reps(_ => mUpgradeResetsDeadline::begin.then(mUpgradeResetsDeadline::tick(1)).then(mUpgradeResetsDeadline::finish(false))))
      .expect(not(mUpgradeResetsDeadline::outsideBounded))

  // 画面からの書き込みの後の周期は、期限の前でも全部読みで、書き込みの効き目を見せる。
  run writeForcesFullReadTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::write)
      .then(after::begin)
      .expect(after::s.kind == after::Full)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownWriteEffect == after::s.writeEffect and after::safety)

  run noWriteForceMissesTheWriteTest =
    mNoWriteForce::init
      .then(mNoWriteForce::demandChange)
      .then(mNoWriteForce::begin)
      .then(mNoWriteForce::tick(1))
      .then(mNoWriteForce::finish(false))
      .then(mNoWriteForce::write)
      .then(mNoWriteForce::begin)
      .then(mNoWriteForce::tick(1))
      .then(mNoWriteForce::finish(false))
      .expect(not(mNoWriteForce::writeReflected))

  // 要求がある間に毎周期全部読む版（今の読み方）は、理由の無いゴールの読みをする。
  run oneTierOverReadsGoalsTest =
    mOneTier::init
      .then(mOneTier::demandChange)
      .then(mOneTier::begin)
      .then(mOneTier::tick(1))
      .then(mOneTier::finish(false))
      .then(mOneTier::begin)
      .expect(not(mOneTier::goalsNotOverRead))

  // ゴールに属すタスクの変化を読んだ速い段は、全部読みに上げる。上げない版は古いゴールと混ぜる。
  run goalTaskChangeUpgradesTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::taskChange)
      .then(after::begin)
      .expect(not(after::s.skipTasks) and after::s.seenTaskChange)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::fired.taskUpgrade == 1 and after::safety)

  run noUpgradeMixesTheSnapshotTest =
    mNoUpgrade::init
      .then(mNoUpgrade::demandChange)
      .then(mNoUpgrade::begin)
      .then(mNoUpgrade::tick(1))
      .then(mNoUpgrade::finish(false))
      .then(mNoUpgrade::taskChange)
      .then(mNoUpgrade::begin)
      .then(mNoUpgrade::tick(1))
      .then(mNoUpgrade::finish(false))
      .expect(not(mNoUpgrade::noMixedSnapshot))

  // 通知は goal.json の追記なので、速い段を上げて件数の違う通知を読む。読みに失敗したら件数を記録しない。
  run notificationIsReadAfterTheGoalsKeyChangesTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::notify)
      .then(after::begin)
      .expect(after::s.goalsUpgrade)
      .then(after::tick(1))
      .then(after::finish(true))
      .expect(after::s.shownNotifs == 0 and after::s.readCount == 0)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownNotifs == 1 and after::safety)

  run recordOnFailureMissesNotificationTest =
    mRecordOnFailure::init
      .then(mRecordOnFailure::demandChange)
      .then(mRecordOnFailure::begin)
      .then(mRecordOnFailure::tick(1))
      .then(mRecordOnFailure::finish(false))
      .then(mRecordOnFailure::notify)
      .then(mRecordOnFailure::begin)
      .then(mRecordOnFailure::tick(1))
      .then(mRecordOnFailure::finish(true))
      .then(mRecordOnFailure::begin)
      .then(mRecordOnFailure::tick(1))
      .then(mRecordOnFailure::finish(false))
      .expect(not(mRecordOnFailure::notificationsCurrent))

  run statusSkipMissesNotificationTest =
    mStatusSkip::init
      .then(mStatusSkip::demandChange)
      .then(mStatusSkip::begin)
      .then(mStatusSkip::tick(1))
      .then(mStatusSkip::finish(false))
      .then(mStatusSkip::notify)
      .then(mStatusSkip::begin)
      .then(mStatusSkip::tick(1))
      .then(mStatusSkip::finish(false))
      .expect(not(mStatusSkip::notificationsCurrent))

  // 時間切れの周期の後は、要求があっても前の終わりから 3 秒待つ。要求の変化でも縮めない。
  run stallBacksOffTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(5))
      .then(after::finishStalled)
      .expect(after::pollerDue(after::s) == 8)
      .then(after::demandChange)
      .then(after::demandChange)
      .expect(after::pollerDue(after::s) == 8)
      .then(after::tick(5))
      .expect(after::s.now == 8 and after::safety)

  run noBackoffHammersTest =
    mNoBackoff::init
      .then(mNoBackoff::demandChange)
      .then(mNoBackoff::begin)
      .then(mNoBackoff::tick(5))
      .then(mNoBackoff::finishStalled)
      .then(mNoBackoff::begin)
      .expect(not(mNoBackoff::backoffRespected))

  run wakeCutsBackoffHammersTest =
    mWakeCutsBackoff::init
      .then(mWakeCutsBackoff::demandChange)
      .then(mWakeCutsBackoff::begin)
      .then(mWakeCutsBackoff::tick(5))
      .then(mWakeCutsBackoff::finishStalled)
      .then(mWakeCutsBackoff::demandChange)
      .then(mWakeCutsBackoff::demandChange)
      .then(mWakeCutsBackoff::begin)
      .expect(not(mWakeCutsBackoff::backoffRespected))

  // 要求が無いとき、詰まりの後の待ちは前の開始 + intervalSeconds を越えない（今の本番より遅く始めない。中4）。
  run noDemandBackoffIsCappedByTheIntervalTest =
    after::init
      .then(after::begin)
      .then(after::tick(5))
      .then(after::tick(2))
      .then(after::tick(1))
      .then(after::finishStalled)
      .expect(after::s.now == 8 and after::pollerDue(after::s) == 10)
      .then(after::tick(5))
      .expect(after::s.now == 10 and after::safety)

  run noStartCapStartsLaterThanTodayTest =
    mNoStartCap::init
      .then(mNoStartCap::begin)
      .then(mNoStartCap::tick(5))
      .then(mNoStartCap::tick(2))
      .then(mNoStartCap::tick(1))
      .then(mNoStartCap::finishStalled)
      .expect(mNoStartCap::pollerDue(mNoStartCap::s) == 11)
      .then(mNoStartCap::tick(5))
      .expect(not(mNoStartCap::neverLaterThanToday))

  // 待ちに上限の無い版は、3 回目の詰まりの後に前の終わり + intervalSeconds を越えて待つ。
  run uncappedBackoffSleepsPastTheIntervalTest =
    mUncappedBackoff::init
      .then(mUncappedBackoff::demandChange)
      .then(mUncappedBackoff::begin)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::finishStalled)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::begin)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::finishStalled)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::tick(1))
      .then(mUncappedBackoff::begin)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::finishStalled)
      .expect(mUncappedBackoff::s.stallCount == 3 and mUncappedBackoff::stallWait(3) == 12)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::tick(2))
      .expect(not(mUncappedBackoff::neverLaterThanToday))

  // 時間切れで終わった周期が読んだゴールに属すタスクの変化は記録に戻り、次の速い段でまた上げる（E58）。
  run stalledCycleKeepsTheGoalTaskChangeTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::taskChange)
      .then(after::begin)
      .expect(after::s.seenTaskChange)
      .then(after::tick(5))
      .then(after::finishStalled)
      .expect(after::s.taktTaskChanged)
      .then(after::tick(5))
      .then(after::begin)
      .expect(after::s.seenTaskChange)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::fired.taskUpgrade == 1 and after::safety)

  // 戻さない版は、時間切れの後の速い段でゴールを読まずに新しいタスクを見せる。
  run stallDropsTaskChangeMixesTheSnapshotTest =
    mStallDropsTaskChange::init
      .then(mStallDropsTaskChange::demandChange)
      .then(mStallDropsTaskChange::begin)
      .then(mStallDropsTaskChange::tick(1))
      .then(mStallDropsTaskChange::finish(false))
      .then(mStallDropsTaskChange::taskChange)
      .then(mStallDropsTaskChange::begin)
      .then(mStallDropsTaskChange::tick(5))
      .then(mStallDropsTaskChange::finishStalled)
      .then(mStallDropsTaskChange::tick(5))
      .then(mStallDropsTaskChange::begin)
      .then(mStallDropsTaskChange::tick(1))
      .then(mStallDropsTaskChange::finish(false))
      .expect(not(mStallDropsTaskChange::noMixedSnapshot))

  // 書き込みで捨てた周期の後は、書き込みで全部読みになる（規則 5）ので、記録を落とす版でも混ざらない。
  run staleDropsTaskChangeIsCoveredByTheWriteRuleTest =
    mStaleDropsTaskChange::init
      .then(mStaleDropsTaskChange::demandChange)
      .then(mStaleDropsTaskChange::begin)
      .then(mStaleDropsTaskChange::tick(1))
      .then(mStaleDropsTaskChange::finish(false))
      .then(mStaleDropsTaskChange::taskChange)
      .then(mStaleDropsTaskChange::begin)
      .then(mStaleDropsTaskChange::write)
      .then(mStaleDropsTaskChange::tick(1))
      .then(mStaleDropsTaskChange::finish(false))
      .expect(not(mStaleDropsTaskChange::s.taktTaskChanged))
      .then(mStaleDropsTaskChange::begin)
      .expect(mStaleDropsTaskChange::s.kind == mStaleDropsTaskChange::Full)
      .then(mStaleDropsTaskChange::tick(1))
      .then(mStaleDropsTaskChange::finish(false))
      .expect(mStaleDropsTaskChange::noMixedSnapshot)

  // goal.json を書いた直後に上げた周期の記録は落ち着く前だが、次の速い段は中身が同じなので上げ直さない（軽3）。
  run unsettledGoalsRecordIsComparedByContentTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::goalWrite(false))
      .then(after::begin)
      .expect(after::s.goalsUpgrade)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.recGoals and not(after::s.recGoalsSettled))
      .then(after::begin)
      .expect(not(after::s.goalsUpgrade) and after::s.kind == after::Fast)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::fired.goalsUpgrade == 1 and after::safety)

  // 落ち着く前の記録で必ず上げる版（410592b の版）は、変わっていないゴールを読み直す。
  run goalsReupgradeOverReadsTest =
    mGoalsReupgrade::init
      .then(mGoalsReupgrade::demandChange)
      .then(mGoalsReupgrade::begin)
      .then(mGoalsReupgrade::tick(1))
      .then(mGoalsReupgrade::finish(false))
      .then(mGoalsReupgrade::goalWrite(false))
      .then(mGoalsReupgrade::begin)
      .then(mGoalsReupgrade::tick(1))
      .then(mGoalsReupgrade::finish(false))
      .then(mGoalsReupgrade::begin)
      .expect(mGoalsReupgrade::s.goalsUpgrade and not(mGoalsReupgrade::goalsNotOverRead))

  // 落ち着く前の記録でも stat だけを信じる版は、同じ刻みの上書きを見落として古いゴールを見せる。
  run noGoalsSettleMissesSameGrainGoalWriteTest =
    mNoGoalsSettle::init
      .then(mNoGoalsSettle::demandChange)
      .then(mNoGoalsSettle::begin)
      .then(mNoGoalsSettle::tick(1))
      .then(mNoGoalsSettle::finish(false))
      .then(mNoGoalsSettle::goalWrite(false))
      .then(mNoGoalsSettle::begin)
      .then(mNoGoalsSettle::tick(1))
      .then(mNoGoalsSettle::finish(false))
      .then(mNoGoalsSettle::goalWrite(true))
      .then(mNoGoalsSettle::begin)
      .expect(not(mNoGoalsSettle::s.goalsUpgrade))
      .then(mNoGoalsSettle::tick(1))
      .then(mNoGoalsSettle::finish(false))
      .expect(not(mNoGoalsSettle::goalsFresh))

  // 設計の案は、同じ刻みの上書きの後は中身が違うので上げる。
  run sameGrainGoalWriteUpgradesTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::goalWrite(false))
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::goalWrite(true))
      .then(after::begin)
      .expect(after::s.goalsUpgrade)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.shownGoals == after::s.goalsVer and after::safety)

  // アイドル状態（稼働タスク・判断待ち 0 件）で要求が無ければ IDLE_CONFIG（20 秒）まで待ち、
  // 途中で画面の要求が来たら即座に切り上げて読む。
  run idleWaitExtendsIntervalAndWakesOnDemandTest =
    after::init
      .then(after::idleChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.idleWait and after::pollerDue(after::s) == 20)
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::tick(5))
      .expect(after::s.now == 20 and after::safety)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.idleWait and after::pollerDue(after::s) == 40)
      .then(after::tick(5))
      .then(after::demandChange)
      .expect(after::pollerDue(after::s) == 21)
      .then(after::begin)
      .expect(after::fired.idleWaits == 1 and after::fired.idleWakeByDemand == 1 and after::safety)

  // アイドル中に時間切れが起きた周期の後は idleWait を落とし、通常の間隔（CONFIG）へ戻す。
  run idleClearedOnStallTest =
    after::init
      .then(after::idleChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.idleWait)
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::begin)
      .then(after::tick(5))
      .then(after::finishStalled)
      .expect(not(after::s.idleWait) and after::pollerDue(after::s) == 30 and after::safety)

  // 非アイドル状態でも IDLE_CONFIG で待つ版は neverLaterThanToday に違反する。
  run idleWhileBusyViolatesNeverLaterThanTodayTest =
    mIdleWhileBusy::init
      .then(mIdleWhileBusy::begin)
      .then(mIdleWhileBusy::tick(1))
      .then(mIdleWhileBusy::finish(false))
      .expect(mIdleWhileBusy::s.idleWait and not(mIdleWhileBusy::s.shownIdle))
      .then(mIdleWhileBusy::tick(5))
      .then(mIdleWhileBusy::tick(5))
      .then(mIdleWhileBusy::tick(5))
      .expect(not(mIdleWhileBusy::neverLaterThanToday))
}
