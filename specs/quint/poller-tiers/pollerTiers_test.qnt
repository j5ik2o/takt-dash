// -*- mode: Bluespec; -*-
// 「読みを減らす PR」の筋書きを、設計の案（after）とわざと壊した版でたどる。
// 最初の状態は、要求なし・待ちの明け（時刻 0 で最初の周期を始められる）・書き込みなし・通知なし。
// 1 目盛り = 1 秒、intervalSeconds = 10 秒、要求があるときの実効間隔 = 1 秒、詰まりの後の待ち = 3・6・10 秒。
// 変異の別名は m で始める（pollerTiers.qnt のモジュール名と重ねない）。
module pollerTiers_test {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as after from "./pollerTiers"
  import pollerTiers(TWO_TIERS = false, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mOneTier from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = false, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mNoSlowDeadline from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = false, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mNoWriteForce from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = false,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mStatusSkip from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = false, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mRecordOnFailure from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = false, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mNoBackoff from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = false, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true)
    as mUncappedBackoff from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = false, UPGRADE_ON_GOAL_TASK = true)
    as mWakeCutsBackoff from "./pollerTiers"
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true,
    UPGRADE_ON_GOAL_TASK = false) as mNoUpgrade from "./pollerTiers"

  // 前提の数値：詰まりの後の待ちは 3・6・10・10 秒（上限は intervalSeconds）。
  run stallWaitSequenceTest =
    after::init.expect(after::stallWait(0) == 0 and after::stallWait(1) == 3 and after::stallWait(2) == 6
      and after::stallWait(3) == 10 and after::stallWait(4) == 10)

  // 要求が無い間は、毎周期が全部読み（今と同じ）。周期の間隔は intervalSeconds。
  run noDemandEveryCycleIsFullTest =
    after::init
      .then(after::begin)
      .expect(after::s.kind == after::Full)
      .then(after::tick(5))
      .then(after::finish(false))
      .then(after::tick(5))
      .expect(after::s.now == 10 and after::pollerDue(after::s) == 10)
      .then(after::begin)
      .expect(after::s.kind == after::Full and after::safety)

  // 1 秒の要求がある間は、最初の全部読みの後、intervalSeconds が過ぎるまで速い段だけを読み、過ぎたら全部読む。
  run demandReadsFastUntilTheSlowDeadlineTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .expect(after::s.kind == after::Full)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(9.reps(_ => after::begin.then(after::tick(1)).then(after::finish(false))))
      .expect(after::fired.fastCycles == 9 and after::s.now == 10)
      .then(after::begin)
      .expect(after::s.kind == after::Full and after::safety)

  // 画面からの書き込みの後の周期は、期限の前でも全部読む（承認したゴールがすぐ変わる）。
  run writeForcesFullReadTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::write)
      .then(after::begin)
      .expect(after::s.kind == after::Full and after::s.now == 1 and after::safety)

  // 全部読みの途中で書き込みがあれば、その結果は捨て（read_result_is_stale）、次の周期をまた全部読みにする。
  run writeDuringFullReadDiscardsAndRereadsTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::write)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.lastFullStart == after::NONE and after::fired.discardByWrite == 1)
      .then(after::begin)
      .expect(after::s.kind == after::Full and after::safety)

  // 時間切れの周期の後は、終わりから 3 秒、続けばさらに 6 秒待つ。1 秒の要求があっても縮めない。
  run stallBacksOffTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(5))
      .then(after::finishStalled)
      .then(after::tick(5))
      .expect(after::s.now == 8)
      .then(after::begin)
      .then(after::tick(5))
      .then(after::finishStalled)
      .expect(after::s.backoffUntil == 13 + 6)
      .then(after::tick(5))
      .then(after::tick(5))
      .expect(after::s.now == 19 and after::safety)

  // 3 回続くと待ちは intervalSeconds（10 秒）で止まる。時間切れの無い周期で 0 に戻る。
  run backoffIsCappedAndResetsTest =
    after::init
      .then(after::demandChange)
      .then(after::begin).then(after::tick(5)).then(after::finishStalled).then(after::tick(5))
      .expect(after::s.now == 8)
      .then(after::begin).then(after::tick(5)).then(after::finishStalled).then(after::tick(5)).then(after::tick(5))
      .expect(after::s.now == 19)
      .then(after::begin).then(after::tick(5)).then(after::finishStalled)
      .expect(after::s.backoffUntil - after::s.lastEnd == 10 and after::s.stallCount == 3)
      .then(after::tick(5)).then(after::tick(5))
      .expect(after::s.now == 34)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.stallCount == 0 and after::safety)

  // 詰まりの後の待ちの間に要求が変わっても（画面の開き直し）、待ちを縮めない。
  run demandWakeKeepsTheBackoffTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(5))
      .then(after::finishStalled)
      .then(after::demandChange)
      .then(after::demandChange)
      .then(after::begin)
      .fail()

  // 変異：要求の変化で待ちを捨てると、詰まった takt-mcp をすぐまた読む。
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

  // 変異：詰まりの後も休まず始める（今の run_until_stopped）。
  run noBackoffHammersTest =
    mNoBackoff::init
      .then(mNoBackoff::demandChange)
      .then(mNoBackoff::begin)
      .then(mNoBackoff::tick(5))
      .then(mNoBackoff::finishStalled)
      .then(mNoBackoff::begin)
      .expect(not(mNoBackoff::backoffRespected))

  // 変異：待ちに上限が無いと、3 回目の詰まりの後に intervalSeconds（10 秒）を越えて 12 秒眠る。
  run uncappedBackoffSleepsPastIntervalTest =
    mUncappedBackoff::init
      .then(mUncappedBackoff::demandChange)
      .then(mUncappedBackoff::begin).then(mUncappedBackoff::tick(5)).then(mUncappedBackoff::finishStalled)
      .then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::begin).then(mUncappedBackoff::tick(5)).then(mUncappedBackoff::finishStalled)
      .then(mUncappedBackoff::tick(5)).then(mUncappedBackoff::tick(5))
      .then(mUncappedBackoff::begin).then(mUncappedBackoff::tick(5)).then(mUncappedBackoff::finishStalled)
      .then(mUncappedBackoff::tick(5)).then(mUncappedBackoff::tick(5))
      .expect(mUncappedBackoff::s.now == 34 and mUncappedBackoff::notLate)
      .then(mUncappedBackoff::tick(5))
      .expect(mUncappedBackoff::s.now == 36 and not(mUncappedBackoff::notLate))

  // 通知は、一覧の件数が前に読めた件数と同じなら読まず、増えたら読む。
  run notificationsAreReadOnlyWhenTheCountChangesTest =
    after::init
      .then(after::begin)
      .then(after::finish(false))
      .expect(after::s.readCount == 0)
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::begin)
      .then(after::finish(false))
      .expect(after::fired.notifSkipped == 1)
      .then(after::notify)
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::begin)
      .then(after::finish(false))
      .expect(after::s.shownNotifs == 1 and after::fired.notifSkipped == 1 and after::safety)

  // 通知の読みに失敗した周期は件数を記録せず、次の全部読みで読み直す。
  run failedNotificationReadIsRetriedTest =
    after::init
      .then(after::notify)
      .then(after::begin)
      .then(after::finish(true))
      .expect(after::s.readCount == after::NONE and after::s.shownNotifs == 0)
      .then(after::tick(5))
      .then(after::tick(5))
      .then(after::begin)
      .then(after::finish(false))
      .expect(after::s.shownNotifs == 1 and after::safety)

  // 変異：失敗しても件数を記録すると、次の全部読みで省いて通知を取りこぼす。
  run recordOnFailureMissesNotificationTest =
    mRecordOnFailure::init
      .then(mRecordOnFailure::notify)
      .then(mRecordOnFailure::begin)
      .then(mRecordOnFailure::finish(true))
      .then(mRecordOnFailure::tick(5))
      .then(mRecordOnFailure::tick(5))
      .then(mRecordOnFailure::begin)
      .then(mRecordOnFailure::finish(false))
      .expect(mRecordOnFailure::s.shownNotifs == 0 and not(mRecordOnFailure::notificationsCurrent))

  // 変異：一度読めたら省くと（終端のゴールの省き方をすべてに広げる）、新しい通知を読まない。
  run statusSkipMissesNotificationTest =
    mStatusSkip::init
      .then(mStatusSkip::begin)
      .then(mStatusSkip::finish(false))
      .then(mStatusSkip::notify)
      .then(mStatusSkip::tick(5))
      .then(mStatusSkip::tick(5))
      .then(mStatusSkip::begin)
      .then(mStatusSkip::finish(false))
      .expect(not(mStatusSkip::notificationsCurrent))

  // 変異：毎周期全部読むと、要求がある間もゴールを毎秒読む。
  run oneTierReadsGoalsEveryCycleTest =
    mOneTier::init
      .then(mOneTier::demandChange)
      .then(mOneTier::begin)
      .then(mOneTier::tick(1))
      .then(mOneTier::finish(false))
      .then(mOneTier::begin)
      .expect(mOneTier::s.kind == mOneTier::Full and not(mOneTier::goalsNotOverRead))

  // 変異：書き込みで全部読みにしないと、書いた直後も速い段のまま。
  run noWriteForceStaysFastAfterWriteTest =
    mNoWriteForce::init
      .then(mNoWriteForce::demandChange)
      .then(mNoWriteForce::begin)
      .then(mNoWriteForce::tick(1))
      .then(mNoWriteForce::finish(false))
      .then(mNoWriteForce::write)
      .then(mNoWriteForce::begin)
      .expect(mNoWriteForce::s.kind == mNoWriteForce::Fast and not(mNoWriteForce::noFastWhenFullDue))

  // 変異：遅い段の期限が無いと、要求がある間ゴールを読まない。
  run noSlowDeadlineNeverReadsGoalsTest =
    mNoSlowDeadline::init
      .then(mNoSlowDeadline::demandChange)
      .then(mNoSlowDeadline::begin)
      .then(mNoSlowDeadline::tick(1))
      .then(mNoSlowDeadline::finish(false))
      .then(10.reps(_ => mNoSlowDeadline::begin.then(mNoSlowDeadline::tick(1)).then(mNoSlowDeadline::finish(false))))
      .expect(mNoSlowDeadline::s.lastFullStart == 0 and not(mNoSlowDeadline::noFastWhenFullDue))

  // 速い段で、ゴールに属すタスクの変化（仕上げのタスクの終わりなど）を読んだら、同じ周期でゴールも読んで
  // 採用する（全部読みに上げる）。期限はその周期の開始から数え直す。
  run goalTaskChangeUpgradesTheFastReadTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::taskChange)
      .then(after::begin)
      .expect(after::s.kind == after::Fast and after::s.seenTaskChange)
      .then(after::tick(1))
      .then(after::finish(false))
      .expect(after::s.lastFullStart == 1 and after::fired.upgraded == 1 and after::safety)

  // 変化を読んだ周期が詰まりで終わったら、変化は読まれていないまま残り、次の周期でまた上げる。
  run stalledReadKeepsTheGoalTaskChangeTest =
    after::init
      .then(after::demandChange)
      .then(after::begin)
      .then(after::tick(1))
      .then(after::finish(false))
      .then(after::taskChange)
      .then(after::begin)
      .then(after::tick(5))
      .then(after::finishStalled)
      .expect(after::s.taktTaskChanged)
      .then(after::tick(5))
      .then(after::begin)
      .expect(after::s.seenTaskChange and after::safety)

  // 変異：上げないと、古いゴールと新しいタスクを混ぜて採用する。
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
}
