// -*- mode: Bluespec; -*-
module currentTest {
  import runTargetExclusion(FIXED = false, CONCURRENCY = 1).* from "./runTargetExclusion"

  pure def run3(e1: Entry, c1: str, t1: str, e2: Entry, c2: str, t2: str): int -> Run =
    Map(
      1 -> { entry: e1, checkout: c1, target: t1, status: Pending, storeFailed: false },
      2 -> { entry: e2, checkout: c2, target: t2, status: Pending, storeFailed: false },
      3 -> { entry: Queue, checkout: "B", target: "pr43", status: Done, storeFailed: false },
    )

  // concurrency: 1 でも、直接の --pipeline はキューの run と同じ PR で重なる。
  run pipelineOverlapsQueueTest =
    initWith(run3(Queue, "A", "pr42", Pipeline, "A", "pr42"))
      .then(start(1)).then(start(2))
      .expect(not(noOverlapViaPipeline) and not(noTargetOverlap))

  // 別のチェックアウトのキューは、実行のロックが別なので同じ PR で重なる。
  run secondCheckoutOverlapsTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(start(1)).then(start(2))
      .expect(not(noOverlapAcrossCheckouts))

  // concurrency: 1 のあいだ、同じチェックアウトのキューは2つ目を取り出さない。
  run concurrencyOneSerializesOneCheckoutTest =
    initWith(run3(Queue, "A", "pr42", Queue, "A", "pr43"))
      .then(start(1))
      .expect(not(canStart(FIXED, runs, targetLock, 2)))
      .then(finish(1)).then(start(2))
      .expect(noTargetOverlap)

  // concurrency: 1 でも、親が死んで子の git が push を続けている間に、同じチェックアウトの次の run が
  // 始まりうる（実行のロックは親の PID だけで取り戻す）。
  run orphanOverlapsInOneCheckoutTest =
    initWith(run3(Queue, "A", "pr42", Queue, "A", "pr42"))
      .then(start(1)).then(crash(1)).then(start(2))
      .expect(not(noOverlapInOneCheckout) and noLiveOverlapInOneCheckout)
}

module currentConcurrentTest {
  import runTargetExclusion(FIXED = false, CONCURRENCY = 2).* from "./runTargetExclusion"

  // concurrency を 2 にすると、同じチェックアウトのキューでも同じ PR の2件が同時に動く。
  run sameCheckoutOverlapsTest =
    initWith(Map(
      1 -> { entry: Queue, checkout: "A", target: "pr42", status: Pending, storeFailed: false },
      2 -> { entry: Queue, checkout: "A", target: "pr42", status: Pending, storeFailed: false },
      3 -> { entry: Queue, checkout: "B", target: "pr43", status: Done, storeFailed: false },
    ))
      .then(start(1)).then(start(2))
      .expect(not(noOverlapInOneCheckout))
}

module fixedTest {
  import runTargetExclusion(FIXED = true, CONCURRENCY = 2).* from "./runTargetExclusion"

  pure def run3(e1: Entry, c1: str, t1: str, e2: Entry, c2: str, t2: str): int -> Run =
    Map(
      1 -> { entry: e1, checkout: c1, target: t1, status: Pending, storeFailed: false },
      2 -> { entry: e2, checkout: c2, target: t2, status: Pending, storeFailed: false },
      3 -> { entry: Queue, checkout: "B", target: "pr43", status: Done, storeFailed: false },
    )

  // --pipeline は、別のチェックアウトの run が持つ同じ PR のロックで拒否される。
  run pipelineRefusedTest =
    initWith(run3(Queue, "A", "pr42", Pipeline, "B", "pr42"))
      .then(claim(1)).then(markRunning(1))
      .expect(not(canStart(FIXED, runs, targetLock, 2)))
      .then(refusePipeline(2))
      .expect(pipelineRefused and safety)

  // 別のチェックアウトのキューは、同じ PR のロックが空くまで待ち、空いたら動く。
  run secondCheckoutWaitsTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1))
      .expect(not(canStart(FIXED, runs, targetLock, 2)))
      .expect(queueWaitsForTarget and safety)
      .then(finish(1)).then(claim(2)).then(markRunning(2))
      .expect(safety)

  // 親が死んでも、子が残るあいだは (a) で取り戻さない。子が終わってから取り戻し、別の run が取れる。
  run crashRecoveryTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1)).then(crash(1))
      .expect(orphansBlockRecovery and not(holderDead(runs, targetLock, "pr42")) and safety)
      .expect(not(canStart(FIXED, runs, targetLock, 2)))
      .then(reapOrphans(1)).then(recover("pr42")).then(claim(2)).then(markRunning(2))
      .expect(reacquiredAfterCrash and safety)

  // 持ち主が生きているロックは取り戻せない。
  run noRecoverWhileAliveTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1))
      .expect(lockHolderValid and not(holderDead(runs, targetLock, "pr42"))
        and not(staleRecoverable(runs, targetLock, lockState, "pr42")))

  // 別々の PR なら、同じチェックアウトのキューで同時に動ける（concurrency: 2）。
  run twoTargetsInOneCheckoutTest =
    initWith(run3(Queue, "A", "pr42", Queue, "A", "pr43"))
      .then(claim(1)).then(markRunning(1)).then(claim(2)).then(markRunning(2))
      .expect(twoTargetsInOneCheckout and safety)

  // 取り出しの途中（ロックを取り、タスクはまだ pending、記録は starting）の持ち主は、(b) で取り戻さない。
  run startingOwnerNotStaleTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1))
      .expect(claimInProgressBlocksOthers and safety)
      .expect(not(staleRecoverable(runs, targetLock, lockState, "pr42")) and not(canStart(FIXED, runs, targetLock, 2)))
      .then(markRunning(1))
      .expect(safety)

  // takt list の force-fail はストアだけを failed にし、プロセスは止めない。(b) はストアを読まないので奪わない。
  run forceFailDoesNotReleaseTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1)).then(forceFail(1))
      .expect(forceFailedHolderKept and safety)
      .expect(not(staleRecoverable(runs, targetLock, lockState, "pr42")) and not(canStart(FIXED, runs, targetLock, 2)))

  // 消し忘れのロック（記録は finished）は、(b) で読み、確かめ直して消してから別の run が取れる。
  run leakedLockRecoveredTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1)).then(finishLeaked(1))
      .expect(not(canStart(FIXED, runs, targetLock, 2)) and safety)
      .then(readStale("pr42")).then(commitStale("pr42")).then(claim(2)).then(markRunning(2))
      .expect(staleLockRecovered and safety)

  // (b) が読んだあと、消す前に持ち主が替わったら消さない（確かめ直し）。
  run staleReadRecheckTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1)).then(finishLeaked(1))
      .then(readStale("pr42"))
      .then(crashLeaked(1)).then(recover("pr42")).then(claim(2))
      .expect(staleReadOutdated and safety)
      .expect(not(canCommitStale(runs, targetLock, lockState, staleSeen, "pr42")))
      .then(markRunning(2))
      .expect(safety)

  // 取り出しを途中でやめたら、その場でロックを返し、別の run が取れる。
  run abandonClaimReleasesTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(abandonClaim(1))
      .then(claim(2)).then(markRunning(2))
      .expect(claimAbandonedReleased and safety)

  // 消し忘れたあとプロセスが死んだロックは、(a) でも取り戻せる。
  run leakedThenCrashedRecoveredTest =
    initWith(run3(Queue, "A", "pr42", Queue, "B", "pr42"))
      .then(claim(1)).then(markRunning(1)).then(finishLeaked(1)).then(crashLeaked(1))
      .then(recover("pr42")).then(claim(2)).then(markRunning(2))
      .expect(leakedThenCrashedRecovered and safety)

  // --pipeline も、終わりの印を書いて消し忘れたら (b) で取り戻せる（ストアを読まないので入口を問わない）。
  run pipelineLeakRecoveredTest =
    initWith(run3(Pipeline, "A", "pr42", Queue, "B", "pr42"))
      .then(start(1)).then(finishLeaked(1))
      .then(readStale("pr42")).then(commitStale("pr42")).then(claim(2)).then(markRunning(2))
      .expect(staleLockRecovered and safety)

  // 持ち主の親が死んで子が残る間に来た --pipeline は、待たずに拒否される（子が終わるまで取り戻さない）。
  run pipelineRefusedWhileOrphanedTest =
    initWith(run3(Queue, "A", "pr42", Pipeline, "B", "pr42"))
      .then(claim(1)).then(markRunning(1)).then(crash(1))
      .expect(orphansBlockRecovery and not(holderDead(runs, targetLock, "pr42")))
      .then(refusePipeline(2))
      .expect(pipelineRefused and safety)
}
