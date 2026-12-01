// -*- mode: Bluespec; -*-
// issue #40 の「読みを減らす PR」：poller の 2 段の読み（全部読みと速い段）、tasks.yaml の鍵で
// takt_list_tasks を省く読み、goal.json の鍵で全部読みに上げる読み、通知の差分読み、takt-mcp が詰まった
// 周期の後の待ち。設計は docs/design/issue-40.md の「読みを減らす PR」の節。
//
// 1 プロジェクトの poller を表す。状態は 3 つに分ける。
// - takt の実の状態（world）：tasks.yaml の中身と stat、goal.json の中身と stat、どちらの鍵にも出ない
//   tasks.yaml の外の欄（currentStep・PR の状態など）、通知の件数、画面からの書き込みの効き目。
// - backend が見せている状態（view）：採用した snapshot が持つ各版。
// - backend の判断に使う記録（keys）：記録した鍵、前の全部読みの開始、書き込みの通し番号、詰まりの数。
// 不変条件は world と view を比べる（判断の式そのものとは別の変数で書く）。読みは周期の始めの world を
// 写す（周期の途中の変化は次の周期で読む）。
//
// 変異は MUTANT の名前で 1 つだけ入れる（"none" が設計の案）。README の表。
module pollerTiers {
  const MUTANT: str

  pure def on(name: str): bool = MUTANT != name

  // 1 目盛り = 1 秒（本番の数を縮めた値。README の「モデルの範囲」）。
  pure val CONFIG = 10       // intervalSeconds（遅い段の間隔）
  pure val IDLE_CONFIG = 20  // idleIntervalSeconds（アイドル時の間隔）
  pure val FAST = 1          // 要求があるときの実効間隔（effective）
  pure val STALL_BASE = 3    // 詰まりの後の待ちの最初の値
  pure val TIMEOUT = 3       // 道具 1 回の時間切れ（READ_TIMEOUT_SECONDS）
  pure val SETTLE = 2        // 鍵が落ち着いたとみなす、書き込みから鍵を取るまでの最短の間
  pure val GRAIN = 2         // 粗い刻みのファイルシステムの mtime の刻み（同じ刻みの上書きは stat が変わらない）
  pure val MAX_TIME = 80
  pure val MAX_WORLD = 4     // world を変える遷移それぞれの回数の上限
  pure val MAX_STALLS = 5
  pure val NONE = -100
  pure val TICKS = Set(1, 2, 5)

  type Kind = Fast | Full
  type Phase = Idle | Reading

  type State = {
    now: int,
    demand: bool,             // 期限前の要求があるか（RefreshDemand::effective が FAST を返すか）
    demandChangedAt: int,
    phase: Phase,
    kind: Kind,               // 読み中の周期の、始めに決めた種類
    goalsUpgrade: bool,       // 速い段を goal.json の鍵で全部読みに上げた
    skipTasks: bool,          // takt_list_tasks を省いた
    contentSkip: bool,        // 省いたうち、stat は違ったが中身が同じだった
    cycleStart: int,
    lastStart: int,
    lastEnd: int,
    lastStalled: bool,        // 最後に終えた周期が時間切れだった
    stallCount: int,
    lastFullStart: int,       // 記録：takt_list_tasks を読んで採用した全部読みの開始（期限の起点）
    fullWriteSeq: int,        // 記録：ゴールを読んで採用した周期の始めの書き込みの通し番号
    writeSeq: int,
    startWriteSeq: int,
    // ---- world（takt） ----
    tasksVer: int,            // tasks.yaml の中身の版
    tasksStat: int,           // tasks.yaml の stat の版（同じ中身の書き直しでも進む）
    tasksWriteAt: int,
    goalsVer: int,            // goal.json の中身の版（通知の追記を含む）
    goalsStat: int,
    goalsWriteAt: int,
    outsideVer: int,          // tasks.yaml の外から来る欄の版（takt_list_tasks を読めば得る）
    writeEffect: int,         // 画面からの書き込みの効き目の版（ゴールを読めば得る）
    lastWriteAt: int,
    taktNotifs: int,          // ゴールの通知の件数（追記だけ）
    taktTaskChanged: bool,    // 記録（keys）：最後に tasks を読んだ周期の後に、ゴールに属すタスクが変わった
    goalTaskVer: int,         // world：ゴールに属すタスクの版（taskChange で進む）
    worldIdle: bool,          // world：稼働タスク・判断待ちがすべて 0 件のアイドル状態か
    // ---- 周期の始めに写した world ----
    sTasksVer: int, sTasksStat: int, sTasksSettled: bool,
    sGoalsVer: int, sGoalsStat: int, sGoalsSettled: bool,
    sOutsideVer: int, sWriteEffect: int, listedNotifs: int, seenTaskChange: bool, sGoalTaskVer: int,
    sIdle: bool,
    // ---- view（採用した snapshot） ----
    shownTasks: int, shownGoals: int, shownOutside: int, shownWriteEffect: int, shownNotifs: int,
    shownGoalTaskVer: int,    // 見せているタスクが含むゴールに属すタスクの版
    goalsBasisVer: int,       // 見せているゴールを読んだ周期の始めの、ゴールに属すタスクの版
    shownIdle: bool,          // 採用した snapshot がアイドル状態か
    readCount: int,           // 通知を読めたと記録した件数（NONE：記録なし）
    lastGoalsReadStart: int,  // ゴールを読んで採用した最後の周期の開始
    outsideUnshownSince: int, // 見せていない外の欄の変化のうち、いちばん早いものの時刻（NONE：無い）
    goalsChangedSinceRead: bool, // ゴールを読んで採用した後に goal.json が変わった
    // ---- keys（記録した鍵） ----
    idleWait: bool,           // 次の待機で IDLE_CONFIG を使うか（poller の判断）
    recTasks: bool, recTasksStat: int, recTasksContent: int, recTasksSettled: bool,
    recGoals: bool, recGoalsStat: int, recGoalsSettled: bool,
    recGoalsContent: int,     // 記録した goal.json の中身（落ち着く前の記録は、次の周期に中身で比べる）
    // ---- 記録（不変条件のため。本番には無い） ----
    staleTasksAdopted: bool,  // 周期の始めの tasks.yaml の中身と違うタスクを採用した
    staleGoalsAdopted: bool,  // 周期の始めの goal.json の中身と違うゴールを採用した
    mixedAdopted: bool,       // 見せているタスクが、見せているゴールを読んだ時より新しいゴールに属すタスクの変化を含む
    missedNotifs: bool,
    outsideOverdue: bool,     // 外の欄の変化から intervalSeconds 以上たってから、tasks を読まない周期を始めた
    writeMissed: bool,        // 書き込みの後に始めた周期が、書き込みの効き目を見せずに採用された
    hammered: bool,           // 時間切れの周期の後、待たずに次の周期を始めた
    lateStart: bool,          // 今の本番（要求なしは前の開始 + intervalSeconds）より遅く始めた
    quietGoalsRead: bool,     // 要求がある間、ゴールを読む理由が無いのにゴールを読んだ
    quietTasksRead: bool,     // 要求がある間、tasks.yaml の中身が見せているものと同じなのに takt_list_tasks を読んだ
  }

  type Fired = {
    begin: int, finishFast: int, finishFull: int, finishStalled: int, discardByWrite: int,
    demandOn: int, demandOff: int, write: int, notify: int, goalWrite: int, tasksWrite: int,
    sameContentRewrite: int, sameGrainRewrite: int, sameGrainGoalWrite: int, outsideChange: int, taskChange: int, idleChange: int, tick: int,
    fastCycles: int, statSkip: int, contentSkip: int, goalsUpgrade: int, taskUpgrade: int,
    fullByDeadline: int, fullByWrite: int, notifSkipped: int, notifReadFailed: int, notifReread: int,
    waitedAfterStall: int, cappedWait: int, recordDropped: int, outsideShown: int,
    idleWaits: int, idleWakeByDemand: int,
  }

  var s: State
  var fired: Fired

  pure def max2(a: int, b: int): int = if (a > b) a else b
  pure def min2(a: int, b: int): int = if (a < b) a else b
  pure def pow2(n: int): int = 2 ^ n

  pure def baseInterval(st: State): int = if (st.idleWait) IDLE_CONFIG else CONFIG

  pure def eff(st: State): int = if (st.demand) FAST else baseInterval(st)

  // poller が使う詰まりの後の待ち：連続 n 回目の後は min(intervalSeconds, STALL_BASE × 2^(n-1))。
  pure def stallWait(n: int): int =
    if (n == 0 or not(on("noBackoff"))) 0
    else if (on("uncappedBackoff")) min2(CONFIG, STALL_BASE * pow2(n - 1))
    else STALL_BASE * pow2(n - 1)

  // poller が次の周期を始める時刻：max(前の開始 + 実効間隔, 前の終わり + 待ち)。要求が無いときは、待ちを
  // 前の開始 + baseInterval で頭打ちにする（アイドル時は IDLE_CONFIG、通常は CONFIG。所要が長い周期の後はすぐ始める）。
  pure def pollerDue(st: State): int = {
    val stalled = st.lastEnd + stallWait(st.stallCount)
    val capped = if (not(st.demand) and on("noStartCap")) min2(stalled, st.lastStart + baseInterval(st)) else stalled
    max2(st.lastStart + eff(st), capped)
  }

  // poller が始めに全部読みを選ぶか（read_scope）。
  pure def choosesFull(st: State): bool =
    not(on("oneTier")) or st.lastFullStart == NONE or not(st.demand)
      or (on("noSlowDeadline") and st.now >= st.lastFullStart + CONFIG)
      or (on("noWriteForce") and st.writeSeq != st.fullWriteSeq)

  pure def settledAt(t: int, writeAt: int): bool = t - writeAt >= SETTLE

  val emptyFired: Fired = {
    begin: 0, finishFast: 0, finishFull: 0, finishStalled: 0, discardByWrite: 0,
    demandOn: 0, demandOff: 0, write: 0, notify: 0, goalWrite: 0, tasksWrite: 0,
    sameContentRewrite: 0, sameGrainRewrite: 0, sameGrainGoalWrite: 0, outsideChange: 0, taskChange: 0, idleChange: 0, tick: 0,
    fastCycles: 0, statSkip: 0, contentSkip: 0, goalsUpgrade: 0, taskUpgrade: 0,
    fullByDeadline: 0, fullByWrite: 0, notifSkipped: 0, notifReadFailed: 0, notifReread: 0,
    waitedAfterStall: 0, cappedWait: 0, recordDropped: 0, outsideShown: 0,
    idleWaits: 0, idleWakeByDemand: 0,
  }

  action init = all {
    s' = {
      now: 0, demand: false, demandChangedAt: 0, phase: Idle, kind: Full, goalsUpgrade: false, skipTasks: false,
      contentSkip: false, cycleStart: 0, lastStart: -CONFIG, lastEnd: 0, lastStalled: false, stallCount: 0,
      lastFullStart: NONE, fullWriteSeq: 0, writeSeq: 0, startWriteSeq: 0,
      tasksVer: 0, tasksStat: 0, tasksWriteAt: -CONFIG, goalsVer: 0, goalsStat: 0, goalsWriteAt: -CONFIG,
      outsideVer: 0, writeEffect: 0, lastWriteAt: NONE, taktNotifs: 0, taktTaskChanged: false, goalTaskVer: 0,
      worldIdle: false,
      sTasksVer: 0, sTasksStat: 0, sTasksSettled: true, sGoalsVer: 0, sGoalsStat: 0, sGoalsSettled: true,
      sOutsideVer: 0, sWriteEffect: 0, listedNotifs: 0, seenTaskChange: false, sGoalTaskVer: 0, sIdle: false,
      shownTasks: NONE, shownGoals: NONE, shownOutside: NONE, shownWriteEffect: NONE, shownNotifs: 0, readCount: NONE,
      shownGoalTaskVer: 0, goalsBasisVer: 0, shownIdle: false,
      lastGoalsReadStart: NONE, outsideUnshownSince: NONE, goalsChangedSinceRead: false,
      idleWait: false,
      recTasks: false, recTasksStat: 0, recTasksContent: 0, recTasksSettled: false,
      recGoals: false, recGoalsStat: 0, recGoalsSettled: false, recGoalsContent: 0,
      staleTasksAdopted: false, staleGoalsAdopted: false, mixedAdopted: false, missedNotifs: false,
      outsideOverdue: false, writeMissed: false, hammered: false, lateStart: false,
      quietGoalsRead: false, quietTasksRead: false,
    },
    fired' = emptyFired,
  }

  // 周期を始める（run_until_stopped の待ちが明けた）。種類・上げるか・省くかはここで決める。
  action begin: bool = {
    val full = choosesFull(s)
    // goal.json の鍵：落ち着いた記録と今の stat が同じでなければ、速い段を全部読みに上げる。
    // 落ち着いた記録は stat だけで、落ち着く前の記録は stat と中身で比べる（変異 noGoalsSettle は落ち着く前も
    // stat だけを信じる。変異 goalsReupgrade は落ち着く前の記録では必ず上げる。410592b の版の振る舞い）。
    val goalsStatSame = s.recGoals and s.recGoalsStat == s.goalsStat
    val goalsSame =
      if (not(on("noGoalsSettle"))) goalsStatSame
      else if (not(on("goalsReupgrade"))) goalsStatSame and s.recGoalsSettled
      else goalsStatSame and (s.recGoalsSettled or s.recGoalsContent == s.goalsVer)
    val upgradeGoals = not(full) and on("noGoalsKey") and not(goalsSame)
    // tasks.yaml の鍵：stat が落ち着いた記録と同じか、中身が記録と同じなら省く。省くのは速い段だけ。
    val statSame = s.recTasks and (s.recTasksSettled or not(on("noSettle"))) and s.recTasksStat == s.tasksStat
    val contentSame = on("noContentCompare") and s.recTasks and s.recTasksContent == s.tasksVer
    val mayskip = not(full) or not(on("skipInFull"))
    val skip = mayskip and (statSame or contentSame)
    val readsGoals = full or upgradeGoals
    val goalsNeeded =
      s.lastFullStart == NONE or not(s.demand) or s.now >= s.lastFullStart + CONFIG or s.writeSeq != s.fullWriteSeq
        or s.goalsChangedSinceRead or s.lastGoalsReadStart == NONE or not(s.recGoals)
    all {
      s.phase == Idle,
      s.now >= pollerDue(s),
      s' = { ...s,
        phase: Reading,
        kind: if (full) Full else Fast,
        goalsUpgrade: upgradeGoals,
        skipTasks: skip,
        contentSkip: skip and not(statSame),
        cycleStart: s.now,
        lastStart: s.now,
        startWriteSeq: s.writeSeq,
        sTasksVer: s.tasksVer, sTasksStat: s.tasksStat, sTasksSettled: settledAt(s.now, s.tasksWriteAt),
        sGoalsVer: s.goalsVer, sGoalsStat: s.goalsStat, sGoalsSettled: settledAt(s.now, s.goalsWriteAt),
        sOutsideVer: s.outsideVer, sWriteEffect: s.writeEffect, listedNotifs: s.taktNotifs, sGoalTaskVer: s.goalTaskVer,
        sIdle: s.worldIdle,
        seenTaskChange: not(skip) and s.taktTaskChanged,
        taktTaskChanged: s.taktTaskChanged and skip,
        outsideOverdue: s.outsideOverdue
          or (skip and s.outsideUnshownSince != NONE and s.now >= s.outsideUnshownSince + CONFIG),
        hammered: s.hammered or (s.lastStalled and s.now < min2(s.lastEnd + STALL_BASE, s.lastStart + CONFIG)),
        quietGoalsRead: s.quietGoalsRead or (s.demand and readsGoals and not(goalsNeeded)),
        quietTasksRead: s.quietTasksRead
          or (s.demand and not(full) and not(skip) and s.recTasks and s.shownTasks == s.tasksVer),
      },
      fired' = { ...fired,
        begin: fired.begin + 1,
        fastCycles: fired.fastCycles + (if (full) 0 else 1),
        statSkip: fired.statSkip + (if (skip and statSame) 1 else 0),
        contentSkip: fired.contentSkip + (if (skip and not(statSame)) 1 else 0),
        goalsUpgrade: fired.goalsUpgrade + (if (upgradeGoals) 1 else 0),
        fullByDeadline: fired.fullByDeadline
          + (if (full and s.demand and s.lastFullStart != NONE and s.now >= s.lastFullStart + CONFIG
                 and s.writeSeq == s.fullWriteSeq) 1 else 0),
        fullByWrite: fired.fullByWrite
          + (if (full and s.demand and s.lastFullStart != NONE and s.now < s.lastFullStart + CONFIG
                 and s.writeSeq != s.fullWriteSeq) 1 else 0),
        waitedAfterStall: fired.waitedAfterStall + (if (s.lastStalled and s.now > s.lastStart + eff(s)) 1 else 0),
        cappedWait: fired.cappedWait + (if (stallWait(s.stallCount) == CONFIG) 1 else 0),
        idleWaits: fired.idleWaits + (if (not(s.demand) and s.idleWait and s.now >= s.lastStart + IDLE_CONFIG) 1 else 0),
        idleWakeByDemand: fired.idleWakeByDemand + (if (s.demand and s.idleWait and s.now < s.lastStart + IDLE_CONFIG) 1 else 0),
      },
    }
  }

  // 時間切れの無い周期を終える。通知の読みは失敗しうる（notifFails。補助の読みは前回値へ縮退する）。
  // 読み中に書き込みがあれば、結果を捨てる（read_result_is_stale）。
  action finish(notifFails: bool): bool = {
    val stale = s.writeSeq != s.startWriteSeq
    val readsTasks = not(s.skipTasks)
    val taskUpgrade = s.kind == Fast and not(s.goalsUpgrade) and s.seenTaskChange and on("noUpgrade")
    val readsGoals = s.kind == Full or s.goalsUpgrade or taskUpgrade
    val skipNotifs = if (on("statusSkip")) s.readCount == s.listedNotifs else s.readCount != NONE
    val readNotifs = readsGoals and not(skipNotifs)
    val ok = readNotifs and not(notifFails)
    val shownNotifs = if (ok) s.listedNotifs else s.shownNotifs
    val readCount =
      if (ok) s.listedNotifs
      else if (readNotifs and not(on("recordOnFailure"))) s.listedNotifs
      else s.readCount
    val shownTasks = if (readsTasks) s.sTasksVer else s.shownTasks
    val shownGoals = if (readsGoals) s.sGoalsVer else s.shownGoals
    val shownOutside = if (readsTasks) s.sOutsideVer else s.shownOutside
    val shownWrite = if (readsGoals) s.sWriteEffect else s.shownWriteEffect
    val shownGoalTask = if (readsTasks) s.sGoalTaskVer else s.shownGoalTaskVer
    val goalsBasis = if (readsGoals) s.sGoalTaskVer else s.goalsBasisVer
    // 鍵の記録：読みの前と後の中身が同じときだけ、後の stat と、読んだ中身を記録する（変異 recordAtEnd は
    // 前後を比べず、読みの後の stat と中身を記録する）。中身が同じで stat だけ違うとき（空の claim）は記録する。
    val tasksStable = s.tasksVer == s.sTasksVer
    val goalsStable = s.goalsStat == s.sGoalsStat and s.goalsVer == s.sGoalsVer
    val recTasks = if (not(readsTasks)) s.recTasks else (tasksStable or not(on("recordAtEnd")))
    val recTasksStat =
      if (not(readsTasks)) (if (s.contentSkip) s.sTasksStat else s.recTasksStat) else s.tasksStat
    val recTasksContent =
      if (not(readsTasks)) s.recTasksContent else (if (on("recordAtEnd")) s.sTasksVer else s.tasksVer)
    val recTasksSettled =
      if (not(readsTasks)) (if (s.contentSkip) s.sTasksSettled else s.recTasksSettled)
      else settledAt(s.now, s.tasksWriteAt)
    // 期限の起点を進めるのは、takt_list_tasks を読んだ全部読みだけ（変異 upgradeResetsDeadline は、
    // tasks を省いて上げた周期でも進める）。
    val resetsDeadline = readsGoals and (readsTasks or not(on("upgradeResetsDeadline")))
    all {
      s.phase == Reading,
      not(notifFails) or readsGoals,
      s' = { ...s,
        phase: Idle,
        lastEnd: s.now,
        lastStalled: false,
        stallCount: 0,
        lastFullStart: if (not(stale) and resetsDeadline) s.cycleStart else s.lastFullStart,
        fullWriteSeq: if (not(stale) and readsGoals) s.startWriteSeq else s.fullWriteSeq,
        readCount: if (stale) s.readCount else readCount,
        shownNotifs: if (stale) s.shownNotifs else shownNotifs,
        shownTasks: if (stale) s.shownTasks else shownTasks,
        shownGoals: if (stale) s.shownGoals else shownGoals,
        shownOutside: if (stale) s.shownOutside else shownOutside,
        shownWriteEffect: if (stale) s.shownWriteEffect else shownWrite,
        shownGoalTaskVer: if (stale) s.shownGoalTaskVer else shownGoalTask,
        goalsBasisVer: if (stale) s.goalsBasisVer else goalsBasis,
        shownIdle: if (stale) s.shownIdle else s.sIdle,
        idleWait: if (stale) false else (if (on("idleWhileBusy")) s.sIdle else true),
        lastGoalsReadStart: if (not(stale) and readsGoals) s.cycleStart else s.lastGoalsReadStart,
        goalsChangedSinceRead: if (not(stale) and readsGoals) not(goalsStable) else s.goalsChangedSinceRead,
        outsideUnshownSince:
          if (stale or not(readsTasks)) s.outsideUnshownSince
          else if (s.outsideVer == s.sOutsideVer) NONE
          else s.cycleStart,
        recTasks: if (stale) s.recTasks else recTasks,
        recTasksStat: if (stale) s.recTasksStat else recTasksStat,
        recTasksContent: if (stale) s.recTasksContent else recTasksContent,
        recTasksSettled: if (stale) s.recTasksSettled else recTasksSettled,
        // 通知の読みが縮退した周期は goal.json の鍵を記録しない（次の速い段でまた上げて読み直す）。
        recGoals: if (stale or not(readsGoals)) s.recGoals else goalsStable and not(readNotifs and notifFails),
        recGoalsStat: if (stale or not(readsGoals)) s.recGoalsStat else s.sGoalsStat,
        // ゴールを読まずに採用した速い段は、記録の落ち着きを周期の始めの時刻で決め直す（記録と中身が同じだった）。
        recGoalsSettled: if (stale) s.recGoalsSettled else if (readsGoals) s.sGoalsSettled else s.recGoalsSettled or s.sGoalsSettled,
        recGoalsContent: if (stale or not(readsGoals)) s.recGoalsContent else s.sGoalsVer,
        // 捨てた周期は、読んだゴールに属すタスクの変化を記録に戻す（次の速い段でまた上げる。変異 staleDropsTaskChange は戻さない）。
        taktTaskChanged: s.taktTaskChanged or (stale and s.seenTaskChange and on("staleDropsTaskChange")),
        seenTaskChange: false,
        staleTasksAdopted: s.staleTasksAdopted or (not(stale) and shownTasks != s.sTasksVer),
        staleGoalsAdopted: s.staleGoalsAdopted or (not(stale) and shownGoals != s.sGoalsVer),
        mixedAdopted: s.mixedAdopted or (not(stale) and shownGoalTask > goalsBasis),
        missedNotifs: s.missedNotifs or (readsGoals and not(stale) and not(readNotifs and notifFails) and shownNotifs < s.listedNotifs),
        writeMissed: s.writeMissed
          or (not(stale) and s.lastWriteAt != NONE and s.cycleStart >= s.lastWriteAt and shownWrite != s.sWriteEffect),
      },
      fired' = { ...fired,
        finishFast: fired.finishFast + (if (readsGoals) 0 else 1),
        finishFull: fired.finishFull + (if (readsGoals) 1 else 0),
        discardByWrite: fired.discardByWrite + (if (stale) 1 else 0),
        taskUpgrade: fired.taskUpgrade + (if (taskUpgrade and not(stale)) 1 else 0),
        notifSkipped: fired.notifSkipped + (if (readsGoals and not(stale) and skipNotifs) 1 else 0),
        notifReadFailed: fired.notifReadFailed + (if (readNotifs and notifFails) 1 else 0),
        notifReread: fired.notifReread + (if (ok and s.readCount != NONE) 1 else 0),
        recordDropped: fired.recordDropped + (if (not(stale) and readsTasks and not(tasksStable)) 1 else 0),
        outsideShown: fired.outsideShown + (if (not(stale) and readsTasks and s.outsideUnshownSince != NONE) 1 else 0),
      },
    }
  }

  // 時間切れのあった周期を終える（takt-mcp の詰まり）。読みは採用しない（プロジェクトの失敗）。
  // 省いた周期の補助の読みの時間切れは、その周期に takt_list_tasks を読み、それも時間切れならここに来る。
  action finishStalled: bool = {
    val n = min2(s.stallCount + 1, MAX_STALLS)
    all {
      s.phase == Reading,
      s.now - s.cycleStart >= TIMEOUT,
      s' = { ...s,
        phase: Idle,
        lastEnd: s.now,
        lastStalled: true,
        stallCount: n,
        idleWait: false,
        // 時間切れの周期も、読んだゴールに属すタスクの変化を記録に戻す（変異 stallDropsTaskChange は戻さない）。
        taktTaskChanged: s.taktTaskChanged or (s.seenTaskChange and on("stallDropsTaskChange")),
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
      stallCount: if (on("wakeCutsBackoff")) s.stallCount else 0,
    },
    fired' = { ...fired,
      demandOn: fired.demandOn + (if (s.demand) 0 else 1),
      demandOff: fired.demandOff + (if (s.demand) 1 else 0),
    },
  }

  // 画面からの書き込み（判断待ちの回答・マージの承認など）が成功する。効き目はゴールを読めば見える。
  action write: bool = all {
    s.writeSeq < MAX_WORLD,
    s' = { ...s, writeSeq: s.writeSeq + 1, writeEffect: s.writeEffect + 1, lastWriteAt: s.now },
    fired' = { ...fired, write: fired.write + 1 },
  }

  // takt がゴールに通知を足す（goal.json の追記。件数が増える）。
  action notify: bool = all {
    fired.notify < MAX_WORLD,
    s' = { ...s, taktNotifs: s.taktNotifs + 1, goalsVer: s.goalsVer + 1, goalsStat: s.goalsStat + 1,
      goalsWriteAt: s.now, goalsChangedSinceRead: true },
    fired' = { ...fired, notify: fired.notify + 1 },
  }

  // takt がゴールの状態だけを変える（completeGoal・checkGoalCompletion など。tasks.yaml は変えない）。
  // sameGrain：粗い刻みのファイルシステムで、前の書き込みから刻みの中に同じ inode へ上書きする（stat が変わらない。
  // takt は rename で書くので起きないが、エディタなどの上書きを表す）。
  action goalWrite(sameGrain: bool): bool = all {
    fired.goalWrite < MAX_WORLD,
    not(sameGrain) or s.now - s.goalsWriteAt < GRAIN,
    s' = { ...s, goalsVer: s.goalsVer + 1, goalsStat: s.goalsStat + (if (sameGrain) 0 else 1),
      goalsWriteAt: if (sameGrain) s.goalsWriteAt else s.now, goalsChangedSinceRead: true },
    fired' = { ...fired, goalWrite: fired.goalWrite + 1, sameGrainGoalWrite: fired.sameGrainGoalWrite + (if (sameGrain) 1 else 0) },
  }

  // takt が tasks.yaml を書く。changes：中身が変わる（false は空の claim の書き直し）。sameGrain：粗い刻みの
  // ファイルシステムで、同じ刻みの中に同じ inode へ同じ大きさで上書きする（stat が変わらない）。
  action tasksWrite(changes: bool, sameGrain: bool): bool = all {
    fired.tasksWrite < MAX_WORLD,
    not(sameGrain) or (changes and s.now - s.tasksWriteAt < GRAIN),
    s' = { ...s,
      tasksVer: s.tasksVer + (if (changes) 1 else 0),
      tasksStat: s.tasksStat + (if (sameGrain) 0 else 1),
      tasksWriteAt: if (sameGrain) s.tasksWriteAt else s.now,
    },
    fired' = { ...fired,
      tasksWrite: fired.tasksWrite + 1,
      sameContentRewrite: fired.sameContentRewrite + (if (changes) 0 else 1),
      sameGrainRewrite: fired.sameGrainRewrite + (if (sameGrain) 1 else 0),
    },
  }

  // tasks.yaml の外の欄（run の meta.json の currentStep、git のゴールの統合の状態など）が変わる。
  action outsideChange: bool = all {
    fired.outsideChange < MAX_WORLD,
    s' = { ...s,
      outsideVer: s.outsideVer + 1,
      outsideUnshownSince: if (s.outsideUnshownSince == NONE) s.now else s.outsideUnshownSince,
    },
    fired' = { ...fired, outsideChange: fired.outsideChange + 1 },
  }

  // takt でゴールに属すタスクが変わる（tasks.yaml の中身が変わる。仕上げのタスクの終わりを含む）。
  action taskChange: bool = all {
    fired.taskChange < MAX_WORLD,
    s' = { ...s, tasksVer: s.tasksVer + 1, tasksStat: s.tasksStat + 1, tasksWriteAt: s.now, taktTaskChanged: true,
      goalTaskVer: s.goalTaskVer + 1 },
    fired' = { ...fired, taskChange: fired.taskChange + 1 },
  }

  // takt で稼働タスク・判断待ちの有無が切り替わる（すべて 0 件ならアイドル、1 件以上なら非アイドル）。
  action idleChange: bool = all {
    fired.idleChange < 2,
    s' = { ...s, worldIdle: not(s.worldIdle) },
    fired' = { ...fired, idleChange: fired.idleChange + 1 },
  }

  // 時計を進める。待ちの間は poller の期限を越えない（sleep_until）。読み中はいくらでも進む（所要は任意）。
  action tick(d: int): bool = {
    val target = if (s.phase == Idle) min2(s.now + d, pollerDue(s)) else s.now + d
    val allowedEff = if (s.demand) FAST else if (s.shownIdle and s.stallCount == 0) IDLE_CONFIG else CONFIG
    val bound = max2(max2(s.lastStart + allowedEff, s.lastEnd + (if (s.demand and s.stallCount > 0) CONFIG else 0)),
      s.demandChangedAt)
    val late = s.phase == Idle and target > bound
    all {
      target > s.now,
      target <= MAX_TIME,
      s' = { ...s, now: target, lateStart: s.lateStart or late },
      fired' = { ...fired, tick: fired.tick + 1 },
    }
  }

  action step = {
    nondet d = TICKS.oneOf()
    nondet fails = Set(true, false).oneOf()
    nondet changes = Set(true, false).oneOf()
    nondet sameGrain = Set(true, false).oneOf()
    any {
      begin,
      finish(fails),
      finishStalled,
      demandChange,
      write,
      notify,
      goalWrite(sameGrain),
      tasksWrite(changes, sameGrain),
      outsideChange,
      taskChange,
      idleChange,
      tick(d),
    }
  }

  // ===== 不変条件（world と view を比べる） =====

  // 1. 採用したタスクは、周期の始めの tasks.yaml の中身と同じ（鍵で省いても古いタスクを見せない）。
  val tasksFresh: bool = not(s.staleTasksAdopted)

  // 2. 採用したゴールは、周期の始めの goal.json の中身と同じ（ゴールだけの変化も同じ周期で見せる）。
  val goalsFresh: bool = not(s.staleGoalsAdopted)

  // 3. 見せているタスクが含むゴールに属すタスクの変化は、見せているゴールを読んだ時より新しくない（古いゴールと
  //    新しいタスクを混ぜて採用しない。時間切れや書き込みで捨てた周期の後も、次の周期で上げる）。
  val noMixedSnapshot: bool = not(s.mixedAdopted)

  // 4. 通知の読みに失敗した周期を除き、ゴールを読んだ周期は、一覧が示した件数の通知を持つ。
  val notificationsCurrent: bool = not(s.missedNotifs)

  // 5. 逃げ道：鍵に出ない外の欄の変化から intervalSeconds 以上たってから、takt_list_tasks を読まない周期を始めない。
  val outsideBounded: bool = not(s.outsideOverdue)

  // 6. 画面からの書き込みの後に始めた周期は、その効き目を見せてから採用する。
  val writeReflected: bool = not(s.writeMissed)

  // 7. 時間切れの周期の後は、min(STALL_BASE, 前の開始 + intervalSeconds まで) は次の周期を始めない。
  val backoffRespected: bool = not(s.hammered)

  // 8. 今の本番より遅く始めない：待ちの間の時刻は、前の開始 + 実効間隔、前の終わり（要求があって詰まった後は
  //    前の終わり + intervalSeconds）、要求が最後に変わった時刻のいちばん遅いものを越えない。
  val neverLaterThanToday: bool = not(s.lateStart)

  // 9. 要求がある間、ゴールを読む理由（期限・書き込み・goal.json の変化・初回・鍵の記録が無い）が無いのにゴールを読まない（落ち着く前の
  //    記録でも、中身が同じなら上げ直さない）。
  val goalsNotOverRead: bool = not(s.quietGoalsRead)

  // 10. 要求がある間、tasks.yaml の中身が見せているものと同じなら、速い段で takt_list_tasks を読まない（空の claim）。
  val tasksNotOverRead: bool = not(s.quietTasksRead)

  val safety: bool = all {
    tasksFresh, goalsFresh, noMixedSnapshot, notificationsCurrent, outsideBounded,
    writeReflected, backoffRespected, neverLaterThanToday, goalsNotOverRead, tasksNotOverRead,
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
  val firedGoalWrite: bool = fired.goalWrite > 0
  val firedTasksWrite: bool = fired.tasksWrite > 0
  val firedOutsideChange: bool = fired.outsideChange > 0
  val firedTaskChange: bool = fired.taskChange > 0
  val firedIdleChange: bool = fired.idleChange > 0
  val firedTick: bool = fired.tick > 0
  val witnessFastCycles: bool = fired.fastCycles >= 3
  val witnessStatSkip: bool = fired.statSkip > 0
  val witnessContentSkip: bool = fired.contentSkip > 0
  val witnessSameContentRewrite: bool = fired.sameContentRewrite > 0
  val witnessSameGrainRewrite: bool = fired.sameGrainRewrite > 0
  val witnessSameGrainGoalWrite: bool = fired.sameGrainGoalWrite > 0
  val witnessGoalsUpgrade: bool = fired.goalsUpgrade > 0
  val witnessTaskUpgrade: bool = fired.taskUpgrade > 0
  val witnessFullByDeadline: bool = fired.fullByDeadline > 0
  val witnessFullByWrite: bool = fired.fullByWrite > 0
  val witnessDiscardByWrite: bool = fired.discardByWrite > 0
  val witnessNotifSkipped: bool = fired.notifSkipped > 0
  val witnessNotifReadFailed: bool = fired.notifReadFailed > 0
  val witnessNotifReread: bool = fired.notifReread > 0
  val witnessWaitedAfterStall: bool = fired.waitedAfterStall > 0
  val witnessCappedWait: bool = fired.cappedWait > 0
  val witnessRecordDropped: bool = fired.recordDropped > 0
  val witnessOutsideShown: bool = fired.outsideShown > 0
  val witnessIdleWait: bool = fired.idleWaits > 0
  val witnessIdleWakeByDemand: bool = fired.idleWakeByDemand > 0
}

module fixed { import pollerTiers(MUTANT = "none").* }
module oneTier { import pollerTiers(MUTANT = "oneTier").* }
module noSlowDeadline { import pollerTiers(MUTANT = "noSlowDeadline").* }
module noWriteForce { import pollerTiers(MUTANT = "noWriteForce").* }
module statusSkip { import pollerTiers(MUTANT = "statusSkip").* }
module recordOnFailure { import pollerTiers(MUTANT = "recordOnFailure").* }
module noBackoff { import pollerTiers(MUTANT = "noBackoff").* }
module uncappedBackoff { import pollerTiers(MUTANT = "uncappedBackoff").* }
module noStartCap { import pollerTiers(MUTANT = "noStartCap").* }
module wakeCutsBackoff { import pollerTiers(MUTANT = "wakeCutsBackoff").* }
module noUpgrade { import pollerTiers(MUTANT = "noUpgrade").* }
module noGoalsKey { import pollerTiers(MUTANT = "noGoalsKey").* }
module noSettle { import pollerTiers(MUTANT = "noSettle").* }
module noContentCompare { import pollerTiers(MUTANT = "noContentCompare").* }
module recordAtEnd { import pollerTiers(MUTANT = "recordAtEnd").* }
module skipInFull { import pollerTiers(MUTANT = "skipInFull").* }
module upgradeResetsDeadline { import pollerTiers(MUTANT = "upgradeResetsDeadline").* }
module stallDropsTaskChange { import pollerTiers(MUTANT = "stallDropsTaskChange").* }
module staleDropsTaskChange { import pollerTiers(MUTANT = "staleDropsTaskChange").* }
module noGoalsSettle { import pollerTiers(MUTANT = "noGoalsSettle").* }
module goalsReupgrade { import pollerTiers(MUTANT = "goalsReupgrade").* }
module idleWhileBusy { import pollerTiers(MUTANT = "idleWhileBusy").* }
