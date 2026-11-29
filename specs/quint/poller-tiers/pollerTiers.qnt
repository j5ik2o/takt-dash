// -*- mode: Bluespec; -*-
// issue #40 の「読みを減らす PR」：poller の 2 段の読み（全部読みと速い段）、通知の差分読み、
// takt-mcp が詰まった周期の後の待ち。設計は docs/design/issue-40.md の「読みを減らす PR」の節。
//
// 1 プロジェクトの poller を表す。周期は 1 つずつ（重ならない）で、所要は任意（tick で進める）。
// 周期の種類は始めに決める：
// - 全部読み（Full）：今の読み方。ゴールの一覧と通知も読む。
// - 速い段（Fast）：タスク・判断待ち・run・登録案だけを読み、ゴールと通知は前の全部読みの値を使う。
//
// 定数（fixed はすべて true。変異は 1 つだけ false にする。README の表）
// - TWO_TIERS: 要求がある間は、全部読みが要らない周期を速い段にする（false：毎周期全部読む。今の読み方）
// - SLOW_DEADLINE: 前の全部読みの開始から intervalSeconds が過ぎたら全部読む
// - WRITE_FORCES_FULL: 前の全部読みの後に画面からの書き込みがあれば全部読む
// - COUNT_DIFF: 通知は、一覧の通知の件数が前に読めた件数と違うときだけ読む（false：一度読めたら読まない）
// - RECORD_ONLY_ON_SUCCESS: 通知を読めたときだけ件数を記録する（false：失敗しても記録する）
// - STALL_BACKOFF: 時間切れのあった周期の後は、その周期の終わりから待つ
// - BACKOFF_CAPPED: その待ちは intervalSeconds を超えない
// - BACKOFF_SURVIVES_WAKE: 要求の変化で poller が起きても、詰まりの後の待ちを縮めない
// - UPGRADE_ON_GOAL_TASK: 速い段で読んだタスクのうち、ゴールに属すタスクが前回から変わっていたら、
//   同じ周期でゴールと通知も読む（全部読みに上げる。古いゴールと新しいタスクを混ぜて採用しない）
module pollerTiers {
  const TWO_TIERS: bool
  const SLOW_DEADLINE: bool
  const WRITE_FORCES_FULL: bool
  const COUNT_DIFF: bool
  const RECORD_ONLY_ON_SUCCESS: bool
  const STALL_BACKOFF: bool
  const BACKOFF_CAPPED: bool
  const BACKOFF_SURVIVES_WAKE: bool
  const UPGRADE_ON_GOAL_TASK: bool

  // 1 目盛り = 1 秒（本番の数を縮めた値。README の「モデルの範囲」）。
  pure val CONFIG = 10       // intervalSeconds（遅い段の間隔）
  pure val FAST = 1          // 要求があるときの実効間隔（effective）
  pure val STALL_BASE = 3    // 詰まりの後の待ちの最初の値
  pure val TIMEOUT = 3       // 道具 1 回の時間切れ（READ_TIMEOUT_SECONDS）
  pure val MAX_TIME = 80
  pure val MAX_WRITES = 3
  pure val MAX_NOTIFS = 3
  pure val MAX_TASK_CHANGES = 3
  pure val MAX_STALLS = 5
  pure val NONE = -1
  pure val TICKS = Set(1, 2, 5)

  type Kind = Fast | Full
  type Phase = Idle | Reading

  type State = {
    now: int,
    demand: bool,             // 期限前の要求があるか（RefreshDemand::effective が FAST を返すか）
    demandChangedAt: int,     // 要求が最後に変わった時刻（poller はここで待ちを計算し直す）
    phase: Phase,
    kind: Kind,               // 読み中の周期の種類
    cycleStart: int,
    lastStart: int,           // 最後に始めた周期の開始
    lastEnd: int,             // 最後に終えた周期の終わり
    stallCount: int,          // 時間切れのあった周期が続いた数（poller が待ちに使う）
    backoffUntil: int,        // 詰まりの後、これより前に始めない（設計の式で求めた値。記録）
    lastFullStart: int,       // 最後に採用した全部読みの開始（NONE：まだ無い）
    fullWriteSeq: int,        // その全部読みの開始時の書き込みの通し番号
    writeSeq: int,            // 画面からの書き込みの通し番号（registry.write_sequence）
    startWriteSeq: int,       // 読み中の周期の開始時の通し番号
    taktNotifs: int,          // takt のゴールの通知の件数（追記だけ）
    listedNotifs: int,        // 読み中の全部読みが一覧で見た通知の件数（notificationCount）
    readCount: int,           // 通知を読めたと記録した件数（NONE：記録なし）
    shownNotifs: int,         // backend が持つ通知の件数
    taktTaskChanged: bool,    // 採用した snapshot の後に、takt でゴールに属すタスクが変わった
    seenTaskChange: bool,     // 読み中の周期がその変化を読んだ
    // 記録（不変条件のため。本番には無い）
    fastWhileDue: bool,       // 全部読みが要るのに速い段を始めた
    fullWhileNotDue: bool,    // 全部読みが要らないのに全部読みを始めた
    startedInBackoff: bool,   // 詰まりの後の待ちの間に周期を始めた
    missedNotifs: bool,       // 通知を読めなかったわけでもないのに、一覧の件数に届かないまま全部読みを終えた
    mixedAdopted: bool,       // ゴールに属すタスクの変化を読んだのに、ゴールを読まずに採用した
  }

  type Fired = {
    begin: int, finishFast: int, finishFull: int, finishStalled: int, discardByWrite: int,
    demandOn: int, demandOff: int, write: int, notify: int, tick: int,
    fastCycles: int, fullByDeadline: int, fullByWrite: int, notifSkipped: int, notifReadFailed: int,
    notifReread: int, waitedAfterStall: int, cappedWait: int, taskChange: int, upgraded: int,
  }

  var s: State
  var fired: Fired

  pure def max2(a: int, b: int): int = if (a > b) a else b
  pure def min2(a: int, b: int): int = if (a < b) a else b
  pure def pow2(n: int): int = 2 ^ n

  pure def eff(st: State): int = if (st.demand) FAST else CONFIG

  // 設計の詰まりの後の待ち：連続 n 回目の後は min(intervalSeconds, STALL_BASE × 2^(n-1))。
  pure def stallWait(n: int): int = if (n == 0) 0 else min2(CONFIG, STALL_BASE * pow2(n - 1))
  // poller が使う待ち（変異で式が変わる）。
  pure def pollerStallWait(n: int): int =
    if (n == 0 or not(STALL_BACKOFF)) 0
    else if (BACKOFF_CAPPED) min2(CONFIG, STALL_BASE * pow2(n - 1))
    else STALL_BASE * pow2(n - 1)

  // poller が次の周期を始める時刻：前の開始 + 実効間隔と、詰まりの後の待ちの遅いほう。
  pure def pollerDue(st: State): int = max2(st.lastStart + eff(st), st.lastEnd + pollerStallWait(st.stallCount))

  // 設計で全部読みが要る周期か（不変条件はこちらを使う）。
  pure def fullDue(st: State): bool =
    st.lastFullStart == NONE or not(st.demand) or st.now >= st.lastFullStart + CONFIG or st.writeSeq != st.fullWriteSeq
  // poller が全部読みを選ぶか（変異で条件が抜ける）。
  pure def pollerChoosesFull(st: State): bool =
    not(TWO_TIERS) or st.lastFullStart == NONE or not(st.demand)
      or (SLOW_DEADLINE and st.now >= st.lastFullStart + CONFIG)
      or (WRITE_FORCES_FULL and st.writeSeq != st.fullWriteSeq)

  val emptyFired: Fired = {
    begin: 0, finishFast: 0, finishFull: 0, finishStalled: 0, discardByWrite: 0,
    demandOn: 0, demandOff: 0, write: 0, notify: 0, tick: 0,
    fastCycles: 0, fullByDeadline: 0, fullByWrite: 0, notifSkipped: 0, notifReadFailed: 0,
    notifReread: 0, waitedAfterStall: 0, cappedWait: 0, taskChange: 0, upgraded: 0,
  }

  action init = all {
    s' = {
      now: 0, demand: false, demandChangedAt: 0, phase: Idle, kind: Full, cycleStart: 0, lastStart: -CONFIG, lastEnd: 0,
      stallCount: 0, backoffUntil: 0, lastFullStart: NONE, fullWriteSeq: 0, writeSeq: 0, startWriteSeq: 0,
      taktNotifs: 0, listedNotifs: 0, readCount: NONE, shownNotifs: 0, taktTaskChanged: false, seenTaskChange: false,
      fastWhileDue: false, fullWhileNotDue: false, startedInBackoff: false, missedNotifs: false, mixedAdopted: false,
    },
    fired' = emptyFired,
  }

  // 周期を始める（run_until_stopped の待ちが明けた）。種類はここで決める（read_scope）。
  action begin: bool = {
    val full = pollerChoosesFull(s)
    val dueFull = fullDue(s)
    all {
      s.phase == Idle,
      s.now >= pollerDue(s),
      s' = { ...s,
        phase: Reading,
        kind: if (full) Full else Fast,
        cycleStart: s.now,
        lastStart: s.now,
        startWriteSeq: s.writeSeq,
        listedNotifs: s.taktNotifs,
        seenTaskChange: s.taktTaskChanged,
        taktTaskChanged: false,
        fastWhileDue: s.fastWhileDue or (not(full) and dueFull),
        fullWhileNotDue: s.fullWhileNotDue or (full and not(dueFull)),
        startedInBackoff: s.startedInBackoff or s.now < s.backoffUntil,
      },
      fired' = { ...fired,
        begin: fired.begin + 1,
        fastCycles: fired.fastCycles + (if (full) 0 else 1),
        fullByDeadline: fired.fullByDeadline
          + (if (full and s.demand and s.lastFullStart != NONE and s.now >= s.lastFullStart + CONFIG
                 and s.writeSeq == s.fullWriteSeq) 1 else 0),
        fullByWrite: fired.fullByWrite
          + (if (full and s.demand and s.lastFullStart != NONE and s.now < s.lastFullStart + CONFIG
                 and s.writeSeq != s.fullWriteSeq) 1 else 0),
        waitedAfterStall: fired.waitedAfterStall + (if (s.stallCount > 0 and s.now > s.lastStart + eff(s)) 1 else 0),
        cappedWait: fired.cappedWait + (if (stallWait(s.stallCount) == CONFIG) 1 else 0),
      },
    }
  }

  // 時間切れの無い周期を終える。通知の読みは失敗しうる（notifFails。補助の読みは前回値へ縮退する）。
  // 読み中に書き込みがあれば、結果を捨てる（read_result_is_stale）。
  action finish(notifFails: bool): bool = {
    val stale = s.writeSeq != s.startWriteSeq
    val upgrade = s.kind == Fast and s.seenTaskChange and UPGRADE_ON_GOAL_TASK
    val isFull = s.kind == Full or upgrade
    val skip = if (COUNT_DIFF) s.readCount == s.listedNotifs else s.readCount != NONE
    val read = isFull and not(stale) and not(skip)
    val ok = read and not(notifFails)
    val shown = if (ok) s.listedNotifs else s.shownNotifs
    val recorded =
      if (ok) s.listedNotifs
      else if (read and not(RECORD_ONLY_ON_SUCCESS)) s.listedNotifs
      else s.readCount
    all {
      s.phase == Reading,
      not(notifFails) or isFull,
      s' = { ...s,
        phase: Idle,
        lastEnd: s.now,
        stallCount: 0,
        backoffUntil: s.now,
        lastFullStart: if (isFull and not(stale)) s.cycleStart else s.lastFullStart,
        fullWriteSeq: if (isFull and not(stale)) s.startWriteSeq else s.fullWriteSeq,
        readCount: if (stale) s.readCount else recorded,
        shownNotifs: if (stale) s.shownNotifs else shown,
        missedNotifs: s.missedNotifs or (isFull and not(stale) and not(read and notifFails) and shown < s.listedNotifs),
        taktTaskChanged: s.taktTaskChanged or (stale and s.seenTaskChange),
        seenTaskChange: false,
        mixedAdopted: s.mixedAdopted or (not(stale) and not(isFull) and s.seenTaskChange),
      },
      fired' = { ...fired,
        finishFast: fired.finishFast + (if (isFull) 0 else 1),
        finishFull: fired.finishFull + (if (isFull) 1 else 0),
        discardByWrite: fired.discardByWrite + (if (stale) 1 else 0),
        notifSkipped: fired.notifSkipped + (if (isFull and not(stale) and skip) 1 else 0),
        notifReadFailed: fired.notifReadFailed + (if (read and notifFails) 1 else 0),
        notifReread: fired.notifReread + (if (ok and s.readCount != NONE) 1 else 0),
        upgraded: fired.upgraded + (if (upgrade and not(stale)) 1 else 0),
      },
    }
  }

  // 時間切れのあった周期を終える（takt-mcp の詰まり）。読みは採用しない（プロジェクトの失敗）。
  action finishStalled: bool = {
    val n = min2(s.stallCount + 1, MAX_STALLS)
    all {
      s.phase == Reading,
      s.now - s.cycleStart >= TIMEOUT,
      s' = { ...s,
        phase: Idle,
        lastEnd: s.now,
        stallCount: n,
        backoffUntil: s.now + stallWait(n),
        taktTaskChanged: s.taktTaskChanged or s.seenTaskChange,
        seenTaskChange: false,
      },
      fired' = { ...fired, finishStalled: fired.finishStalled + 1 },
    }
  }

  // 画面の要求が現れる・消える（RefreshDemand の通知。poller は待ちを計算し直す）。
  action demandChange: bool = all {
    s' = { ...s,
      demand: not(s.demand),
      demandChangedAt: s.now,
      stallCount: if (BACKOFF_SURVIVES_WAKE) s.stallCount else 0,
    },
    fired' = { ...fired,
      demandOn: fired.demandOn + (if (s.demand) 0 else 1),
      demandOff: fired.demandOff + (if (s.demand) 1 else 0),
    },
  }

  // 画面からの書き込み（判断待ちの回答・マージの承認など）が成功する。
  action write: bool = all {
    s.writeSeq < MAX_WRITES,
    s' = { ...s, writeSeq: s.writeSeq + 1 },
    fired' = { ...fired, write: fired.write + 1 },
  }

  // takt がゴールに通知を足す（追記だけ。消さない・書き換えない）。
  action notify: bool = all {
    s.taktNotifs < MAX_NOTIFS,
    s' = { ...s, taktNotifs: s.taktNotifs + 1 },
    fired' = { ...fired, notify: fired.notify + 1 },
  }

  // takt でゴールに属すタスクが変わる（追加・削除・状態の変化。仕上げのタスクの終わりを含む）。
  action taskChange: bool = all {
    fired.taskChange < MAX_TASK_CHANGES,
    s' = { ...s, taktTaskChanged: true },
    fired' = { ...fired, taskChange: fired.taskChange + 1 },
  }

  // 時計を進める。待ちの間は poller の期限を越えない（sleep_until）。読み中はいくらでも進む（所要は任意）。
  action tick(d: int): bool = {
    val target = if (s.phase == Idle) min2(s.now + d, pollerDue(s)) else s.now + d
    all {
      target > s.now,
      target <= MAX_TIME,
      s' = { ...s, now: target },
      fired' = { ...fired, tick: fired.tick + 1 },
    }
  }

  action step = {
    nondet d = TICKS.oneOf()
    nondet fails = Set(true, false).oneOf()
    any {
      begin,
      finish(fails),
      finishStalled,
      demandChange,
      write,
      notify,
      taskChange,
      tick(d),
    }
  }

  // ===== 不変条件 =====

  // 1. 全部読みが要るのに速い段を始めない（遅い段は遅れない。書き込みの後と要求の無いときは全部読む）。
  val noFastWhenFullDue: bool = not(s.fastWhileDue)

  // 2. 要求がある間は、全部読みが要らない周期でゴールを読まない（ゴールの読みは intervalSeconds に 1 回まで。
  //    書き込みの後を除く）。1 段に戻すと違反する。
  val goalsNotOverRead: bool = not(s.fullWhileNotDue)

  // 3. 通知の読みに失敗した周期を除き、全部読みを終えた時点で、一覧が示した件数の通知を持つ（差分読みで取りこぼさない）。
  val notificationsCurrent: bool = not(s.missedNotifs)

  // 4. 時間切れのあった周期の後は、設計の待ち（min(intervalSeconds, STALL_BASE × 2^(n-1))）が過ぎるまで次の周期を始めない。
  val backoffRespected: bool = not(s.startedInBackoff)

  // 5. poller は遅れない：待ちの間の時刻は、前の開始 + 実効間隔、詰まりの後の待ちの明け、要求が最後に変わった
  //    時刻のいちばん遅いものを越えない。詰まりの後の待ちも intervalSeconds を超えない。
  val notLate: bool =
    s.phase == Idle implies s.now <= max2(max2(s.lastStart + eff(s), s.backoffUntil), s.demandChangedAt)

  // 6. ゴールに属すタスクの変化を読んだ周期は、ゴールも読んでから採用する（古いゴールの状態と新しいタスクから
  //    「人のマージ待ちになりました」などを作らない）。
  val noMixedSnapshot: bool = not(s.mixedAdopted)

  val safety: bool = all {
    noMixedSnapshot,
    noFastWhenFullDue,
    goalsNotOverRead,
    notificationsCurrent,
    backoffRespected,
    notLate,
  }

  // ===== 到達（witness。反例が出れば到達した） =====

  val firedBegin: bool = fired.begin > 0
  val firedFinishFast: bool = fired.finishFast > 0
  val firedFinishFull: bool = fired.finishFull > 0
  val firedFinishStalled: bool = fired.finishStalled > 0
  val firedDemandOn: bool = fired.demandOn > 0
  val firedDemandOff: bool = fired.demandOff > 0
  val firedWrite: bool = fired.write > 0
  val firedNotify: bool = fired.notify > 0
  val firedTick: bool = fired.tick > 0
  val firedTaskChange: bool = fired.taskChange > 0
  val witnessUpgraded: bool = fired.upgraded > 0
  val witnessFastCycles: bool = fired.fastCycles >= 3
  val witnessFullByDeadline: bool = fired.fullByDeadline > 0
  val witnessFullByWrite: bool = fired.fullByWrite > 0
  val witnessDiscardByWrite: bool = fired.discardByWrite > 0
  val witnessNotifSkipped: bool = fired.notifSkipped > 0
  val witnessNotifReadFailed: bool = fired.notifReadFailed > 0
  val witnessNotifReread: bool = fired.notifReread > 0
  val witnessWaitedAfterStall: bool = fired.waitedAfterStall > 0
  val witnessCappedWait: bool = fired.cappedWait > 0
}

module fixed {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 毎周期全部読む（今の読み方）。
module oneTier {
  import pollerTiers(TWO_TIERS = false, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 要求がある間は、ずっと速い段だけを読む（ゴールの一覧が古いまま）。
module noSlowDeadline {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = false, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 書き込みの後も速い段のまま（承認したゴールが intervalSeconds の間「マージ待ち」に残る）。
module noWriteForce {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = false, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 通知を、件数ではなく「一度読めたか」で省く（ゴールの状態が変わらないと新しい通知を読まない）。
module statusSkip {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = false,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 通知の読みに失敗しても件数を記録する（次から読まない）。
module recordOnFailure {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = false, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 詰まりの後も、休まず次の周期を始める（今の run_until_stopped）。
module noBackoff {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = false, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 詰まりの後の待ちに上限が無い（intervalSeconds を超えて待つ）。
module uncappedBackoff {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = false, BACKOFF_SURVIVES_WAKE = true, UPGRADE_ON_GOAL_TASK = true).*
}

// 要求の変化で起きると、詰まりの後の待ちを捨てる（画面の開き直しが詰まった takt-mcp をまた叩く）。
module wakeCutsBackoff {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = false, UPGRADE_ON_GOAL_TASK = true).*
}

// ゴールに属すタスクが変わっても速い段のまま採用する（古いゴールと新しいタスクが混ざる）。
module noUpgrade {
  import pollerTiers(TWO_TIERS = true, SLOW_DEADLINE = true, WRITE_FORCES_FULL = true, COUNT_DIFF = true,
    RECORD_ONLY_ON_SUCCESS = true, STALL_BACKOFF = true, BACKOFF_CAPPED = true, BACKOFF_SURVIVES_WAKE = true,
    UPGRADE_ON_GOAL_TASK = false).*
}
