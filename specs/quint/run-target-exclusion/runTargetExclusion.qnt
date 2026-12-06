// -*- mode: Bluespec; -*-
// TAKT の run 間の排他のモデル（takt-dash #336）。3つの run が、2つのチェックアウトのどちらかから、
// キュー（takt run・takt watch の取り出し）か直接の --pipeline で、2つの PR のどちらかを対象に動く。
// 修正前（FIXED = false）は TAKT 46a13f26 の振る舞い：排他はチェックアウトごとの実行のロック
// （.takt/execution.lock）だけで、キューの取り出しは CONCURRENCY 件まで、--pipeline はロックを通らない。
// 修正後（FIXED = true）は設計書の案：対象（PR の head ブランチ）ごとのロックを、チェックアウトの外の
// 共有の場所に置き、キューの取り出しと --pipeline の両方が取る。持ち主が死んだロックは取り戻せる。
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
  type Status = Pending | Running | Done | Crashed | Refused
  type Run = { entry: Entry, checkout: str, target: str, status: Status }

  var runs: int -> Run
  // 対象ごとのロックの持ち主（FREE は空き）。修正前は使わない。
  var targetLock: str -> int
  // 観測用：持ち主が死んだあと取り戻したロックの対象。
  var recoveredTargets: Set[str]
  // 観測用：取り戻したロックを、別の run が取り直したか。
  var reacquired: bool

  pure def running(r: Run): bool = r.status == Running

  pure def queueRunning(rs: int -> Run, c: str): int =
    SLOTS.filter(s => rs.get(s).entry == Queue and rs.get(s).checkout == c and running(rs.get(s))).size()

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
    lock.get(t) != FREE and running(rs.get(lock.get(t)))

  pure def holderDead(rs: int -> Run, lock: str -> int, t: str): bool =
    lock.get(t) != FREE and rs.get(lock.get(t)).status == Crashed

  pure def withStatus(rs: int -> Run, s: int, st: Status): int -> Run =
    rs.set(s, { ...rs.get(s), status: st })

  // 終わった run がロックを返す。持ち主でなければ何もしない。
  pure def releaseBy(lock: str -> int, t: str, s: int): str -> int =
    if (lock.get(t) == s) lock.set(t, FREE) else lock

  // run を始める（キューの取り出しか --pipeline の開始）。修正後は対象のロックを取る。
  action start(s: int): bool = all {
    canStart(FIXED, runs, targetLock, s),
    val t = runs.get(s).target
    all {
      runs' = withStatus(runs, s, Running),
      targetLock' = if (FIXED) targetLock.set(t, s) else targetLock,
      reacquired' = (reacquired or recoveredTargets.contains(t)),
      recoveredTargets' = recoveredTargets,
    },
  }

  // 修正後の --pipeline は、生きている run が対象のロックを持っていれば拒否して終わる。
  action refusePipeline(s: int): bool = all {
    FIXED,
    runs.get(s).status == Pending,
    runs.get(s).entry == Pipeline,
    holderAlive(runs, targetLock, runs.get(s).target),
    runs' = withStatus(runs, s, Refused),
    targetLock' = targetLock,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
  }

  action finish(s: int): bool = all {
    running(runs.get(s)),
    runs' = withStatus(runs, s, Done),
    targetLock' = releaseBy(targetLock, runs.get(s).target, s),
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
  }

  // run のプロセスが死ぬ。ロックは持ち主の記録を残したまま残る。
  action crash(s: int): bool = all {
    running(runs.get(s)),
    runs' = withStatus(runs, s, Crashed),
    targetLock' = targetLock,
    recoveredTargets' = recoveredTargets,
    reacquired' = reacquired,
  }

  // 持ち主のプロセスが死んでいるロックを取り戻す（PID と起動時刻で確かめる）。
  action recover(t: str): bool = all {
    FIXED,
    holderDead(runs, targetLock, t),
    targetLock' = targetLock.set(t, FREE),
    recoveredTargets' = recoveredTargets.union(Set(t)),
    runs' = runs,
    reacquired' = reacquired,
  }

  pure val RUN_CONFIGS: Set[Run] =
    tuples(Set(Queue, Pipeline), CHECKOUTS, TARGETS)
      .map(((e, c, t)) => { entry: e, checkout: c, target: t, status: Pending })

  // 3つの run の入口・チェックアウト・対象を決めて始める（筋書きテストからも使う）。
  action initWith(rs: int -> Run): bool = all {
    runs' = rs,
    targetLock' = TARGETS.mapBy(_ => FREE),
    recoveredTargets' = Set(),
    reacquired' = false,
  }

  action init: bool = {
    nondet rs = SLOTS.setOfMaps(RUN_CONFIGS).oneOf()
    initWith(rs)
  }

  action step: bool = {
    nondet s = SLOTS.oneOf()
    nondet t = TARGETS.oneOf()
    any { start(s), refusePipeline(s), finish(s), crash(s), recover(t) }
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

  // 修正後は、生きている run は自分の対象のロックを持つ。
  val runningHoldsLock: bool =
    not(FIXED) or SLOTS.forall(s => running(runs.get(s)) implies targetLock.get(runs.get(s).target) == s)

  // ロックの持ち主は、その対象の run で、まだ動いているか、死んで取り戻し待ちである。
  val lockHolderValid: bool =
    TARGETS.forall(t => targetLock.get(t) != FREE implies {
      val r = runs.get(targetLock.get(t))
      r.target == t and (r.status == Running or r.status == Crashed)
    })

  val safety: bool = noTargetOverlap and runningHoldsLock and lockHolderValid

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
