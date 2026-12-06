// -*- mode: Bluespec; -*-
// TAKT の run 間の排他のモデル（takt-dash #336）。3つの run が、2つのチェックアウトのどちらかから、
// キュー（takt run・takt watch の取り出し）か直接の --pipeline で、2つの PR のどちらかを対象に動く。
// 修正前（FIXED = false）は TAKT 46a13f26 の振る舞い：排他はチェックアウトごとの実行のロック
// （.takt/execution.lock）だけで、キューの取り出しは CONCURRENCY 件まで、--pipeline はロックを通らない。
// 修正後（FIXED = true）は設計書の案：対象（PR の head ブランチ）ごとのロックを、チェックアウトの外の
// 共有の場所に置き、キューの取り出しと --pipeline の両方が取る。キューの取り出しは、ロックを取ってから
// （持ち主の記録は starting、タスクはまだ pending）タスクを running にし、記録を running に書き換える。
// 取り戻すのは、(a) 持ち主のプロセスが死んだとき、(b) 記録が running の持ち主のタスクがもう running で
// ないとき（返し忘れ）。starting の持ち主は (b) で取り戻さない。
module runTargetExclusion {
  // true のとき対象のロックを使う。
  const FIXED: bool
  // 1つのチェックアウトのキューが同時に動かせる run の数（.takt/config.yaml の concurrency）。
  const CONCURRENCY: int

  pure val SLOTS: Set[int] = Set(1, 2, 3)
  pure val CHECKOUTS: Set[str] = Set("A", "B")
  // PR 番号と head ブランチは、ロックの鍵では1つ（head ブランチ）に畳む。
  pure val TARGETS: Set[str] = Set("pr42", "pr43")
  // 対象のロックが空いていることを表す持ち主。
  pure val FREE: int = 0

  type Entry = Queue | Pipeline
  // Claiming は、キューの取り出しが対象のロックを取ったが、タスクストアではまだ pending の間。
  type Status = Pending | Claiming | Running | Done | Crashed | Refused
  // 対象のロックの持ち主の記録の状態。
  type OwnerState = Starting | Holding
  type Run = { entry: Entry, checkout: str, target: str, status: Status }

  var runs: int -> Run
  // 対象ごとのロックの持ち主（FREE は空き）。修正前は使わない。
  var targetLock: str -> int
  // 対象のロックの持ち主の記録の状態（空きのときは意味を持たない）。
  var lockState: str -> OwnerState
  // 観測用：持ち主が死んだあと (a) で取り戻したロックの対象（(b) の取り戻しは含めない）。
  var recoveredTargets: Set[str]
  // 観測用：取り戻したロックを、別の run が取り直したか。
  var reacquired: bool
  // 観測用：返し忘れのロックを (b) で取り戻したか。
  var staleRecovered: bool
  // 観測用：返し忘れたあとプロセスが死んだ run。
  var leakedDead: Set[int]
  // 観測用：取り出しを途中でやめてロックを返したか。
  var claimAbandoned: bool

  pure def running(r: Run): bool = r.status == Running

  // ロックを持って動いているか、取り出しの途中である。
  pure def active(r: Run): bool = r.status == Running or r.status == Claiming

  pure def queueRunning(rs: int -> Run, c: str): int =
    SLOTS.filter(s => rs.get(s).entry == Queue and rs.get(s).checkout == c and active(rs.get(s))).size()

  // 実行のロック（チェックアウトごと）と取り出しの上限が許すか。--pipeline はどちらも通らない。
  pure def projectAllows(rs: int -> Run, s: int): bool =
    val r = rs.get(s)
    r.entry == Pipeline or queueRunning(rs, r.checkout) < CONCURRENCY

  // 対象のロックが許すか。修正前は常に許す。
  pure def targetAllows(fixed: bool, lock: str -> int, t: str): bool =
    not(fixed) or lock.get(t) == FREE

  pure def canStart(fixed: bool, rs: int -> Run, lock: str -> int, s: int): bool =
    rs.get(s).status == Pending and projectAllows(rs, s) and targetAllows(fixed, lock, rs.get(s).target)

  pure def holderAlive(rs: int -> Run, lock: str -> int, t: str): bool =
    lock.get(t) != FREE and active(rs.get(lock.get(t)))

  pure def holderDead(rs: int -> Run, lock: str -> int, t: str): bool =
    lock.get(t) != FREE and rs.get(lock.get(t)).status == Crashed

  pure def withStatus(rs: int -> Run, s: int, st: Status): int -> Run =
    rs.set(s, { ...rs.get(s), status: st })

  // 終わった run がロックを返す。持ち主でなければ何もしない。
  pure def releaseBy(lock: str -> int, t: str, s: int): str -> int =
    if (lock.get(t) == s) lock.set(t, FREE) else lock

  // 返し忘れたロックを (b) で取り戻せるか：持ち主がキューのタスクで、記録が running なのに、
  // そのタスクがストアでもう running でない。--pipeline はタスクストアを持たないので (b) の外。
  pure def staleRecoverable(rs: int -> Run, lock: str -> int, st: str -> OwnerState, t: str): bool =
    lock.get(t) != FREE and rs.get(lock.get(t)).entry == Queue
      and st.get(t) == Holding and not(running(rs.get(lock.get(t))))
      and rs.get(lock.get(t)).status != Crashed

  // run を始める。修正前はキューの取り出しも --pipeline もこれで始まる。修正後は --pipeline だけで、
  // 対象のロックを取る（--pipeline は1つのプロセスなので、取ったときから持ち主の記録は running）。
  action start(s: int): bool = all {
    canStart(FIXED, runs, targetLock, s),
    not(FIXED and runs.get(s).entry == Queue),
    val t = runs.get(s).target
    all {
      runs' = withStatus(runs, s, Running),
      targetLock' = if (FIXED) targetLock.set(t, s) else targetLock,
      lockState' = if (FIXED) lockState.set(t, Holding) else lockState,
      reacquired' = (reacquired or recoveredTargets.contains(t)),
      recoveredTargets' = recoveredTargets,
      staleRecovered' = staleRecovered,
      claimAbandoned' = claimAbandoned,
      leakedDead' = leakedDead,
    },
  }

  // 修正後のキューの取り出し（1）：対象のロックを取る。持ち主の記録は starting、タスクはまだ pending。
  action claim(s: int): bool = all {
    FIXED,
    runs.get(s).entry == Queue,
    canStart(FIXED, runs, targetLock, s),
    val t = runs.get(s).target
    all {
      runs' = withStatus(runs, s, Claiming),
      targetLock' = targetLock.set(t, s),
      lockState' = lockState.set(t, Starting),
      reacquired' = (reacquired or recoveredTargets.contains(t)),
      recoveredTargets' = recoveredTargets,
      staleRecovered' = staleRecovered,
      claimAbandoned' = claimAbandoned,
      leakedDead' = leakedDead,
    },
  }

  // 修正後のキューの取り出し（2）：ストアでタスクを running にし、持ち主の記録を running に書き換える。
  action markRunning(s: int): bool = all {
    runs.get(s).status == Claiming,
    runs' = withStatus(runs, s, Running),
    targetLock' = targetLock,
    lockState' = lockState.set(runs.get(s).target, Holding),
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  // 修正後のキューの取り出しを途中でやめる（候補を running にしない）。その場でロックを返す。
  action abandonClaim(s: int): bool = all {
    runs.get(s).status == Claiming,
    runs' = withStatus(runs, s, Pending),
    targetLock' = releaseBy(targetLock, runs.get(s).target, s),  // 取り出しをやめたら返す
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = true,
    leakedDead' = leakedDead,
  }

  // 修正後の --pipeline は、生きている run が対象のロックを持っていれば拒否して終わる。
  action refusePipeline(s: int): bool = all {
    FIXED,
    runs.get(s).status == Pending,
    runs.get(s).entry == Pipeline,
    holderAlive(runs, targetLock, runs.get(s).target),
    runs' = withStatus(runs, s, Refused),
    targetLock' = targetLock,
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  action finish(s: int): bool = all {
    running(runs.get(s)),
    runs' = withStatus(runs, s, Done),
    targetLock' = releaseBy(targetLock, runs.get(s).target, s),  // 実行が終わったら返す
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  // キューのタスクの実行は終わったが、ロックを返し忘れる（プロセスは生きている）。修正後だけ意味を持つ。
  // --pipeline は1回の呼び出しが1つのプロセスなので、終われば exit で返すか、返す前に死ぬ（crash）。
  action finishLeaked(s: int): bool = all {
    FIXED,
    runs.get(s).entry == Queue,  // --pipeline は返し忘れない
    running(runs.get(s)),
    runs' = withStatus(runs, s, Done),
    targetLock' = targetLock,
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  // run のプロセスが死ぬ（取り出しの途中でも）。ロックは持ち主の記録を残したまま残る。
  action crash(s: int): bool = all {
    active(runs.get(s)),
    runs' = withStatus(runs, s, Crashed),
    targetLock' = targetLock,
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  // 返し忘れたロックを持つ実行のプロセスが、そのあと死ぬ。記録は running のまま残り、(a) で取り戻せる。
  action crashLeaked(s: int): bool = all {
    runs.get(s).status == Done,
    targetLock.get(runs.get(s).target) == s,
    runs' = withStatus(runs, s, Crashed),
    targetLock' = targetLock,
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead.union(Set(s)),
  }

  // (a) 持ち主のプロセスが死んでいるロックを取り戻す（PID と起動時刻で確かめる。記録の状態は問わない）。
  action recover(t: str): bool = all {
    FIXED,
    holderDead(runs, targetLock, t),
    targetLock' = targetLock.set(t, FREE),
    lockState' = lockState,
    recoveredTargets' = recoveredTargets.union(Set(t)),
    runs' = runs,
    reacquired' = reacquired,
    staleRecovered' = staleRecovered,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  // (b) 返し忘れのロックを取り戻す。記録が running の持ち主だけで、starting の持ち主は取り戻さない。
  action recoverStale(t: str): bool = all {
    FIXED,
    staleRecoverable(runs, targetLock, lockState, t),
    targetLock' = targetLock.set(t, FREE),
    lockState' = lockState,
    recoveredTargets' = recoveredTargets,
    runs' = runs,
    reacquired' = reacquired,
    staleRecovered' = true,
    claimAbandoned' = claimAbandoned,
    leakedDead' = leakedDead,
  }

  pure val RUN_CONFIGS: Set[Run] =
    tuples(Set(Queue, Pipeline), CHECKOUTS, TARGETS)
      .map(((e, c, t)) => { entry: e, checkout: c, target: t, status: Pending })

  // 3つの run の入口・チェックアウト・対象を決めて始める（筋書きテストからも使う）。
  action initWith(rs: int -> Run): bool = all {
    runs' = rs,
    targetLock' = TARGETS.mapBy(_ => FREE),
    lockState' = TARGETS.mapBy(_ => Starting),
    recoveredTargets' = Set(),
    reacquired' = false,
    staleRecovered' = false,
    claimAbandoned' = false,
    leakedDead' = Set(),
  }

  action init: bool = {
    nondet rs = SLOTS.setOfMaps(RUN_CONFIGS).oneOf()
    initWith(rs)
  }

  action step: bool = {
    nondet s = SLOTS.oneOf()
    nondet t = TARGETS.oneOf()
    any {
      start(s), claim(s), markRunning(s), abandonClaim(s), refusePipeline(s),
      finish(s), finishLeaked(s), crash(s), crashLeaked(s), recover(t), recoverStale(t),
    }
  }

  // ---- 不変条件 ----

  pure def overlapping(rs: int -> Run, s1: int, s2: int): bool =
    s1 != s2 and running(rs.get(s1)) and running(rs.get(s2)) and rs.get(s1).target == rs.get(s2).target

  // 同じ対象を、生きている2つの run が同時に操作しない。
  val noTargetOverlap: bool =
    SLOTS.forall(s1 => SLOTS.forall(s2 => not(overlapping(runs, s1, s2))))

  // 経路ごとの重なり（修正前の反例を経路別に見るため）。
  val noOverlapViaPipeline: bool =
    SLOTS.forall(s1 => SLOTS.forall(s2 =>
      not(overlapping(runs, s1, s2) and runs.get(s1).entry == Pipeline)))
  val noOverlapAcrossCheckouts: bool =
    SLOTS.forall(s1 => SLOTS.forall(s2 =>
      not(overlapping(runs, s1, s2) and runs.get(s1).entry == Queue and runs.get(s2).entry == Queue
        and runs.get(s1).checkout != runs.get(s2).checkout)))
  val noOverlapInOneCheckout: bool =
    SLOTS.forall(s1 => SLOTS.forall(s2 =>
      not(overlapping(runs, s1, s2) and runs.get(s1).entry == Queue and runs.get(s2).entry == Queue
        and runs.get(s1).checkout == runs.get(s2).checkout)))

  // 修正後は、動いているか取り出しの途中の run は、自分の対象のロックを持つ。
  val runningHoldsLock: bool =
    not(FIXED) or SLOTS.forall(s => active(runs.get(s)) implies targetLock.get(runs.get(s).target) == s)

  // ロックの持ち主は、その対象の run で、動いているか、取り出しの途中か、死んで取り戻し待ちか、
  // 返し忘れて (b) の取り戻し待ち（記録が running のまま終わった）である。
  val lockHolderValid: bool =
    TARGETS.forall(t => targetLock.get(t) != FREE implies {
      val r = runs.get(targetLock.get(t))
      r.target == t and (active(r) or r.status == Crashed
        or (r.status == Done and r.entry == Queue and lockState.get(t) == Holding))
    })

  // 持ち主の記録の状態は、持ち主の run と合っている（取り出しの途中は starting、動いていれば running）。
  val ownerStateMatches: bool =
    TARGETS.forall(t => targetLock.get(t) != FREE implies {
      val r = runs.get(targetLock.get(t))
      (r.status == Claiming implies lockState.get(t) == Starting) and (r.status == Running implies lockState.get(t) == Holding)
    })

  val safety: bool = noTargetOverlap and runningHoldsLock and lockHolderValid and ownerStateMatches

  // ---- 到達条件（witness） ----

  // 別々の対象の run が同時に動く（ロックが粗すぎない）。
  val twoTargetsConcurrently: bool =
    SLOTS.exists(s1 => SLOTS.exists(s2 =>
      s1 != s2 and running(runs.get(s1)) and running(runs.get(s2)) and runs.get(s1).target != runs.get(s2).target))

  // 同じチェックアウトのキューで、別々の対象の run が同時に動く（concurrency を上げられる）。
  val twoTargetsInOneCheckout: bool =
    SLOTS.exists(s1 => SLOTS.exists(s2 =>
      s1 != s2 and running(runs.get(s1)) and running(runs.get(s2)) and runs.get(s1).target != runs.get(s2).target
        and runs.get(s1).entry == Queue and runs.get(s2).entry == Queue
        and runs.get(s1).checkout == runs.get(s2).checkout))

  // 持ち主が死んだロックを取り戻し、別の run が同じ対象で動き出した。
  val reacquiredAfterCrash: bool = reacquired

  // 返し忘れたあとプロセスが死んだロックを、(a) で取り戻した。
  val leakedThenCrashedRecovered: bool =
    SLOTS.exists(s => leakedDead.contains(s) and targetLock.get(runs.get(s).target) != s)

  // 返し忘れのロックを (b) で取り戻した。
  val staleLockRecovered: bool = staleRecovered

  // 取り出しを途中でやめ、ロックを返した。
  val claimAbandonedReleased: bool = claimAbandoned

  // 取り出しの途中の持ち主がいて、同じ対象の別の run が待っている（(b) で奪ってはいけない状態）。
  val claimInProgressBlocksOthers: bool =
    SLOTS.exists(s1 => SLOTS.exists(s2 =>
      s1 != s2 and runs.get(s1).status == Claiming and runs.get(s2).status == Pending
        and runs.get(s1).target == runs.get(s2).target))

  // --pipeline が対象のロックで拒否された。
  val pipelineRefused: bool = SLOTS.exists(s => runs.get(s).status == Refused)

  // キューの run が、取り出しの上限ではなく対象のロックだけで待たされている。
  val queueWaitsForTarget: bool =
    SLOTS.exists(s => {
      val r = runs.get(s)
      r.status == Pending and r.entry == Queue and projectAllows(runs, s) and holderAlive(runs, targetLock, r.target)
    })
}

// 修正前：takt-dash の設定（concurrency: 1）でも、--pipeline と別のチェックアウトで重なる。
module current {
  import runTargetExclusion(FIXED = false, CONCURRENCY = 1).*
}

// 修正前：concurrency を 2 にすると、同じチェックアウトのキューでも重なる。
module currentConcurrent {
  import runTargetExclusion(FIXED = false, CONCURRENCY = 2).*
}

// 修正後：対象のロックがあれば concurrency を 2 に戻しても重ならない。
module fixed {
  import runTargetExclusion(FIXED = true, CONCURRENCY = 2).*
}
