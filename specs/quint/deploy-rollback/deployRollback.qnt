// -*- mode: Bluespec; -*-
// 本番の反映と、前の版への戻しのモデル（takt-dash #302）。
// main の先端は push で進み、各コミットの CI（takt-dash required CI）は後から緑か赤に決まる。
// 反映は、候補を選ぶ → 別ディレクトリで build する → 反映の前の確認 → 止めて DB を退避する → current を
// 切り替えて起こす → 反映の後の確認、の順に進む。後の確認に落ちたら、current を前の版へ戻し、DB を
// 退避から戻して起こし、もう一度確かめる。それにも落ちたら止まって人へ渡す（Halted）。
// 各 action は状態ファイルに書いた段から再開できる手順の1つに当たる。手順の途中で落ちても、
// 次の起動は同じ段の action をやり直す（どの action も持続する変数だけを読む）。
// 修正前（FIXED = false）は issue の前提の自動デプロイ：CI を見ずに main の先端を選び、動いている
// ディレクトリでそのまま build し（前の版は残らない）、反映の前の確認も DB の退避もせず、後の確認に
// 落ちても報告だけで戻さない。確認は今の prod-check のとおり「展開先が origin/main を含む」も求める。
// 修正後（FIXED = true）は設計書 docs/design/issue-302.md の案である。
module deployRollback {
  // true のとき設計の案で動く。
  const FIXED: bool

  // 版。0 は最初から本番で動いていて、確認済みの版。1〜3 は main に後から入るコミット。
  pure val VERSIONS: Set[int] = 0.to(3)
  pure val MAX_TIP: int = 3
  // 止まっていて、どの版も動いていないことを表す。
  pure val NONE: int = -1
  pure val MAX_ENV_FLIPS: int = 2

  type Ci = Pending | Green | Red
  type Phase = Idle | Building | Built | Ready | Stopped | Verifying | RollingBack | RollbackVerifying | Halted

  // main の先端の版。
  var tip: int
  // 版ごとの takt-dash required CI の結果。
  var ci: int -> Ci
  // 版ごとに、本番で prod-check に合格するか（版そのものの性質。反映するまで分からない）。
  var healthy: int -> bool
  // 版によらない環境（takt-mcp・ネットワーク）が健全か。
  var envOk: bool
  // いまの確認の窓の間に、環境が崩れたことがある。
  var envDipped: bool
  // 環境が変わった回数（跡が環境の揺れだけで埋まらないよう、MAX_ENV_FLIPS までに絞る）。
  var envFlips: int

  var phase: Phase
  // 反映しようとしている版。
  var cand: int
  // current のリンクの向き先。
  var current: int
  // 戻し先（切り替えの直前の current）。
  var previous: int
  // launchd のジョブで動いている版（NONE は止まっている）。
  var serving: int
  // 置き場にある版のディレクトリ。
  var releases: Set[int]
  // 本番で prod-check に合格した版。
  var verified: Set[int]
  // 後の確認に落ちて戻した版。次からは選ばない。
  var rejected: Set[int]
  // DB を最後に書いた版（スキーマの版）。版 v は、v 以下の版が書いた DB だけを読める。
  var db: int
  // 切り替えの前に退避した DB の版（NONE は退避なし）。
  var backup: int
  // 観測用：版も環境も健全なのに、後の確認で落として戻した。
  var falseReject: bool
  // 観測用：戻しの数と、反映の前の確認で止めた数。
  var rollbacks: int
  var aborts: int

  pure def max2(a: int, b: int): int = if (a > b) a else b

  // 選べる版：先端までにあり、いまより新しく、戻したことがなく、CI が緑。
  def eligible: Set[int] =
    VERSIONS.filter(c => c <= tip and c > current and not(rejected.contains(c)) and ci.get(c) == Green)

  // 後の確認（prod-check）の合否。修正前は今の prod-check の「main の展開」も求める。
  def checkPasses(v: int): bool =
    healthy.get(v) and envOk and (FIXED or v == tip)

  // ---- 環境と main ----

  // main に新しいコミットが入る。CI はまだ流れている。
  action pushMain(h: bool): bool = all {
    tip < MAX_TIP,
    tip' = tip + 1,
    envFlips' = envFlips,
    ci' = ci.set(tip + 1, Pending),
    healthy' = healthy.set(tip + 1, h),
    envOk' = envOk, envDipped' = envDipped,
    phase' = phase, cand' = cand, current' = current, previous' = previous, serving' = serving,
    releases' = releases, verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // CI が終わる。結果は後から変わらない（再実行は最新の結果を見る設計で、モデルでは1回に畳む）。
  action ciFinish(c: int, ok: bool): bool = all {
    c <= tip,
    ci.get(c) == Pending,
    ci' = ci.set(c, if (ok) Green else Red),
    envFlips' = envFlips,
    tip' = tip, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    phase' = phase, cand' = cand, current' = current, previous' = previous, serving' = serving,
    releases' = releases, verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // 環境が崩れる、または直る。
  action envChange: bool = all {
    envFlips < MAX_ENV_FLIPS,
    envFlips' = envFlips + 1,
    envOk' = not(envOk),
    envDipped' = (envDipped or (envOk and phase == Verifying)),
    tip' = tip, ci' = ci, healthy' = healthy,
    phase' = phase, cand' = cand, current' = current, previous' = previous, serving' = serving,
    releases' = releases, verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // ---- 反映の手順 ----

  // 候補を選ぶ。修正後は選べる版のうち最も新しいもの、修正前は CI を見ずに main の先端。
  action pickCandidate: bool = all {
    phase == Idle,
    if (FIXED) eligible != Set() else tip != current,
    val c = if (FIXED) eligible.fold(NONE, (a, b) => max2(a, b)) else tip
    all {
    phase' = Building,
    cand' = c,
    // 修正前は動いているディレクトリでそのまま build するので、前の版は残らない。
    releases' = if (FIXED) releases.union(Set(c)) else Set(c),
    current' = if (FIXED) current else c,
    },
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped, envFlips' = envFlips,
    previous' = previous, serving' = serving, verified' = verified, rejected' = rejected,
    db' = db, backup' = backup, falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // build が通る。
  action buildOk: bool = all {
    phase == Building,
    phase' = Built,
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, current' = current, previous' = previous, serving' = serving,
    releases' = releases, verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // build が落ちる。修正後は候補のディレクトリを捨て、動いている版には触らない。
  action buildFail: bool = all {
    phase == Building,
    FIXED,
    phase' = Idle,
    releases' = releases.exclude(Set(cand)),
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, current' = current, previous' = previous, serving' = serving,
    verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // 反映の前の確認。いまの版で prod-check を流し、落ちたら反映をやめる（候補は捨て、次の起動で選び直す）。
  // 修正前は確かめずに進む。
  action preflight: bool = all {
    phase == Built,
    val ok = not(FIXED) or (healthy.get(current) and envOk)
    all {
      phase' = if (ok) Ready else Idle,
      releases' = if (ok) releases else releases.exclude(Set(cand)),
      aborts' = if (ok) aborts else aborts + 1,
    },
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, current' = current, previous' = previous, serving' = serving,
    verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks,
  }

  // backend と Web のジョブを止め、止まったあとの DB を退避する。修正前は退避しない。
  action stopAndBackup: bool = all {
    phase == Ready,
    phase' = Stopped,
    serving' = NONE,
    backup' = if (FIXED) db else NONE,
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, current' = current, previous' = previous,
    releases' = releases, verified' = verified, rejected' = rejected, db' = db,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // current を候補へ付け替えて起こす。新しい版は起動のときに DB を自分の版まで進める。
  action switchOver: bool = all {
    phase == Stopped,
    phase' = Verifying,
    previous' = if (FIXED) current else previous,
    current' = cand,
    serving' = cand,
    db' = max2(db, cand),
    envDipped' = not(envOk),
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk,
    cand' = cand, releases' = releases, verified' = verified, rejected' = rejected, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  // 後の確認の期限で合否を決める（期限までの「確認できず」の再試行は、何も変えない手順として畳む）。
  // 修正後は落ちたら戻しへ進み、修正前は報告だけで止まる。
  action verify: bool = all {
    phase == Verifying,
    val pass = checkPasses(cand)
    all {
      phase' = if (pass) Idle else if (FIXED) RollingBack else Idle,
      verified' = if (pass) verified.union(Set(cand)) else verified,
      rejected' = if (pass or not(FIXED)) rejected else rejected.union(Set(cand)),
      // 合格したら、current と戻し先だけを残して古い版のディレクトリを片づける。
      releases' = if (pass) releases.filter(v => v == cand or v == previous) else releases,
      falseReject' = (falseReject or (not(pass) and healthy.get(cand) and not(envDipped) and envOk)),
    },
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, current' = current, previous' = previous, serving' = serving,
    db' = db, backup' = backup, rollbacks' = rollbacks, aborts' = aborts,
  }

  // 戻す：ジョブを止め、current を戻し先へ付け替え、DB を退避から戻して起こす。
  action rollback: bool = all {
    phase == RollingBack,
    releases.contains(previous),
    phase' = RollbackVerifying,
    current' = previous,
    serving' = previous,
    db' = backup,
    rollbacks' = rollbacks + 1,
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, previous' = previous, releases' = releases, verified' = verified, rejected' = rejected,
    backup' = backup, falseReject' = falseReject, aborts' = aborts,
  }

  // 戻したあとの確認。落ちたら止まって人へ渡す。
  action rollbackCheck: bool = all {
    phase == RollbackVerifying,
    phase' = if (healthy.get(current) and envOk) Idle else Halted,
    envFlips' = envFlips,
    tip' = tip, ci' = ci, healthy' = healthy, envOk' = envOk, envDipped' = envDipped,
    cand' = cand, current' = current, previous' = previous, serving' = serving,
    releases' = releases, verified' = verified, rejected' = rejected, db' = db, backup' = backup,
    falseReject' = falseReject, rollbacks' = rollbacks, aborts' = aborts,
  }

  action init: bool = all {
    tip' = 0,
    ci' = VERSIONS.mapBy(v => if (v == 0) Green else Pending),
    healthy' = VERSIONS.mapBy(v => v == 0),
    envOk' = true,
    envDipped' = false,
    envFlips' = 0,
    phase' = Idle,
    cand' = 0,
    current' = 0,
    previous' = 0,
    serving' = 0,
    releases' = Set(0),
    verified' = Set(0),
    rejected' = Set(),
    db' = 0,
    backup' = NONE,
    falseReject' = false,
    rollbacks' = 0,
    aborts' = 0,
  }

  action step: bool = {
    nondet h = Set(true, false).oneOf()
    nondet c = VERSIONS.oneOf()
    nondet ok = Set(true, false).oneOf()
    any {
      pushMain(h), ciFinish(c, ok), envChange,
      pickCandidate, buildOk, buildFail, preflight, stopAndBackup, switchOver, verify, rollback, rollbackCheck,
    }
  }

  // ---- 不変条件 ----

  // current が指すのは、最初の版か、CI が緑の版だけ（確認の窓の間も含む）。
  val onlyGreenDeployed: bool = current == 0 or ci.get(current) == Green

  // 落ち着いた段（Idle）では、current は確認済みの版を指し、その版が動いている。
  val settledVerified: bool = phase == Idle implies (verified.contains(current) and serving == current)

  // 確認していない版が動くのは、切り替えてから戻しを終えるまでの窓（後の確認と、落ちたあとの戻し待ち）だけ。
  val unverifiedOnlyInWindow: bool =
    (serving != NONE and not(verified.contains(serving))) implies Set(Verifying, RollingBack).contains(phase)

  // 切り替えから戻しの確認までは、戻し先のディレクトリが残っていて、戻し先は確認済みの版である。
  val previousKept: bool =
    Set(Verifying, RollingBack, RollbackVerifying).contains(phase)
      implies (releases.contains(previous) and verified.contains(previous))

  // current の向き先のディレクトリは常にある。
  val currentKept: bool = releases.contains(current)

  // 動いている版は、DB を読める（DB を書いた版が、動いている版より新しくない）。
  val dbReadable: bool = serving != NONE implies db <= serving

  // 戻したあとは、current は戻し先を指す。
  val rollbackReturnsPrevious: bool =
    Set(RollbackVerifying, Halted).contains(phase) implies current == previous

  // 戻した版は、もう一度選ばない。
  val noRedeployRejected: bool =
    Set(Building, Built, Ready, Stopped, Verifying).contains(phase) implies not(rejected.contains(cand))

  // 版も環境も健全なのに、後の確認で落とさない。
  val noFalseReject: bool = not(falseReject)

  val safety: bool =
    onlyGreenDeployed and settledVerified and unverifiedOnlyInWindow and previousKept and currentKept
      and dbReadable and rollbackReturnsPrevious and noRedeployRejected and noFalseReject

  // ---- 到達条件（witness） ----

  // 新しい版へ反映して確認を通った。
  val deployedNew: bool = phase == Idle and current > 0
  // 後の確認に落ち、戻して確認を通った。
  val rolledBack: bool = phase == Idle and rollbacks > 0
  // 戻したあとの確認にも落ち、人へ渡した。
  val halted: bool = phase == Halted
  // 反映の前の確認で止めた。
  val abortedByPreflight: bool = aborts > 0
  // 赤い CI のコミットを飛ばして、それより新しい緑の版を確認の窓に入れた。
  val skippedRed: bool = phase == Verifying and VERSIONS.exists(v => v < cand and v > previous and ci.get(v) == Red)
  // main の先端がまだ CI 中のまま、それより古い緑の版を確かめて通した。
  val passedBehindTip: bool = phase == Idle and current > 0 and current < tip and ci.get(tip) == Pending
}

// 修正前：issue の前提の自動デプロイ。
module current {
  import deployRollback(FIXED = false).*
}

// 修正後：設計書の案。
module fixed {
  import deployRollback(FIXED = true).*
}
