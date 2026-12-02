// issue #181: backend 状態永続化・再起動復元・鮮度解除・所属分離・終了依頼非復活のモデル。
//
// 設計: docs/design/issue-181.md §4・§6。
// 1 プロジェクトの状態スロット・SQLite 永続行・再起動・読み取り成否・書き込み割り込み・
// 出来事記録失敗・終了依頼確定・所属変更・破損データフォールバックをモデル化する。
module statePersistence {
  // 接続状態（None / Delayed / Unresponsive / Connected）。
  type ConnState = ConnNone | ConnDelayed | ConnUnresponsive | ConnConnected

  // プロジェクトの所属世代（Local / Remote）。
  type HostGen = HostLocal | HostRemote

  // SQLite 永続行の状態（空 / 正常保存 / 破損・未知版）。
  type PersistedKind = PersistedEmpty | PersistedValid | PersistedCorrupt

  // メモリ上のプロジェクト状態（StateStore）。
  var memHasSnapshot: bool
  var memVer: int
  var memHost: HostGen
  var restoredFromCache: bool
  var conn: ConnState
  var memFinishRequested: bool
  var finishRequestCount: int

  // 現在の設定上の所属と、上流の最新バージョン。
  var currentHost: HostGen
  var liveVer: int

  // SQLite の永続状態。
  var persistedKind: PersistedKind
  var persistedVer: int
  var persistedHost: HostGen
  var persistedFinishRequested: bool

  // 直前の正常永続バージョン（非破壊性の検証用ゴースト変数）。
  var expectedPersistedVer: int
  // 破損または設定リセット直後の起動かどうかの検証用ゴースト変数。
  var lastActionWasCorruptRestart: bool
  var lastActionWasReadSuccess: bool

  // 到達確認用フラグ。
  var witnessedRestored: bool
  var witnessedClearedAfterRestart: bool
  var witnessedCorruptRecovered: bool

  action init = all {
    memHasSnapshot' = false,
    memVer' = 0,
    memHost' = HostLocal,
    restoredFromCache' = false,
    conn' = ConnNone,
    memFinishRequested' = false,
    finishRequestCount' = 0,
    currentHost' = HostLocal,
    liveVer' = 1,
    persistedKind' = PersistedEmpty,
    persistedVer' = 0,
    persistedHost' = HostLocal,
    persistedFinishRequested' = false,
    expectedPersistedVer' = 0,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = false,
    witnessedRestored' = false,
    witnessedClearedAfterRestart' = false,
    witnessedCorruptRecovered' = false,
  }

  // 上流の状態が進む（例: 新しいゴール/タスク変化）。
  action advanceLive = all {
    liveVer < 6,
    liveVer' = liveVer + 1,
    memHasSnapshot' = memHasSnapshot,
    memVer' = memVer,
    memHost' = memHost,
    restoredFromCache' = restoredFromCache,
    conn' = conn,
    memFinishRequested' = memFinishRequested,
    finishRequestCount' = finishRequestCount,
    currentHost' = currentHost,
    persistedKind' = persistedKind,
    persistedVer' = persistedVer,
    persistedHost' = persistedHost,
    persistedFinishRequested' = persistedFinishRequested,
    expectedPersistedVer' = expectedPersistedVer,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = false,
    witnessedRestored' = witnessedRestored,
    witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
    witnessedCorruptRecovered' = witnessedCorruptRecovered,
  }

  // 読み取り成功かつ出来事記録成功：メモリ更新・復元解除・SQLite 原子的 UPSERT。
  action readSuccess = all {
    memHasSnapshot' = true,
    memVer' = liveVer,
    memHost' = currentHost,
    restoredFromCache' = false, // clear-on-read-success
    conn' = ConnConnected,
    memFinishRequested' = memFinishRequested,
    finishRequestCount' = finishRequestCount,
    currentHost' = currentHost,
    liveVer' = liveVer,
    persistedKind' = PersistedValid,
    persistedVer' = liveVer,
    persistedHost' = currentHost,
    persistedFinishRequested' = memFinishRequested,
    expectedPersistedVer' = liveVer,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = true,
    witnessedRestored' = witnessedRestored,
    witnessedClearedAfterRestart' = (witnessedClearedAfterRestart or restoredFromCache),
    witnessedCorruptRecovered' = (witnessedCorruptRecovered or (persistedKind == PersistedCorrupt)),
  }

  // 読み取り失敗：接続状態のみ進め、メモリ snapshot・restoredFromCache・SQLite は非破壊。
  action readFailure = all {
    conn' = if (conn == ConnUnresponsive) ConnUnresponsive
      else if (conn == ConnDelayed) ConnUnresponsive
      else ConnDelayed,
    memHasSnapshot' = memHasSnapshot,
    memVer' = memVer,
    memHost' = memHost,
    restoredFromCache' = restoredFromCache,
    memFinishRequested' = memFinishRequested,
    finishRequestCount' = finishRequestCount,
    currentHost' = currentHost,
    liveVer' = liveVer,
    persistedKind' = persistedKind, // keep-persisted-on-failure
    persistedVer' = persistedVer,
    persistedHost' = persistedHost,
    persistedFinishRequested' = persistedFinishRequested,
    expectedPersistedVer' = expectedPersistedVer,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = false,
    witnessedRestored' = witnessedRestored,
    witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
    witnessedCorruptRecovered' = witnessedCorruptRecovered,
  }

  // 書き込み割り込み破棄または出来事記録失敗：メモリも SQLite も一切変更しない。
  action staleOrEventRecordFail = all {
    memHasSnapshot' = memHasSnapshot,
    memVer' = memVer,
    memHost' = memHost,
    restoredFromCache' = restoredFromCache,
    conn' = conn,
    memFinishRequested' = memFinishRequested,
    finishRequestCount' = finishRequestCount,
    currentHost' = currentHost,
    liveVer' = liveVer,
    persistedKind' = persistedKind, // keep-persisted-on-failure
    persistedVer' = persistedVer,
    persistedHost' = persistedHost,
    persistedFinishRequested' = persistedFinishRequested,
    expectedPersistedVer' = expectedPersistedVer,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = false,
    witnessedRestored' = witnessedRestored,
    witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
    witnessedCorruptRecovered' = witnessedCorruptRecovered,
  }

  // 終了依頼（FinishRequest::Requested）の確定：未依頼かつ Live 接続中のみ投函し、SQLite へ反映。
  action requestFinish = all {
    memHasSnapshot,
    not(restoredFromCache),
    conn == ConnConnected,
    not(memFinishRequested),
    memFinishRequested' = true,
    finishRequestCount' = finishRequestCount + 1,
    persistedKind' = PersistedValid,
    persistedVer' = memVer,
    persistedHost' = currentHost,
    persistedFinishRequested' = true,
    expectedPersistedVer' = memVer,
    memHasSnapshot' = memHasSnapshot,
    memVer' = memVer,
    memHost' = memHost,
    restoredFromCache' = restoredFromCache,
    conn' = conn,
    currentHost' = currentHost,
    liveVer' = liveVer,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = false,
    witnessedRestored' = witnessedRestored,
    witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
    witnessedCorruptRecovered' = witnessedCorruptRecovered,
  }

  // 稼働中の所属切替（Local <-> Remote）：メモリを Unread へ戻し、SQLite の旧世代行を削除する。
  action switchHostLive =
    val nextHost = if (currentHost == HostLocal) HostRemote else HostLocal
    all {
      currentHost' = nextHost,
      memHasSnapshot' = false,
      memVer' = 0,
      memHost' = nextHost,
      restoredFromCache' = false,
      conn' = ConnNone,
      memFinishRequested' = false,
      finishRequestCount' = 0,
      liveVer' = liveVer,
      persistedKind' = PersistedEmpty,
      persistedVer' = 0,
      persistedHost' = persistedHost,
      persistedFinishRequested' = false,
      expectedPersistedVer' = 0,
      lastActionWasCorruptRestart' = false,
      lastActionWasReadSuccess' = false,
      witnessedRestored' = witnessedRestored,
      witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
      witnessedCorruptRecovered' = witnessedCorruptRecovered,
    }

  // 外部要因による SQLite 行の破損・スキーマ不一致を模擬する。
  action corruptPersisted = all {
    persistedKind == PersistedValid,
    persistedKind' = PersistedCorrupt,
    expectedPersistedVer' = 0,
    memHasSnapshot' = memHasSnapshot,
    memVer' = memVer,
    memHost' = memHost,
    restoredFromCache' = restoredFromCache,
    conn' = conn,
    memFinishRequested' = memFinishRequested,
    finishRequestCount' = finishRequestCount,
    currentHost' = currentHost,
    liveVer' = liveVer,
    persistedVer' = persistedVer,
    persistedHost' = persistedHost,
    persistedFinishRequested' = persistedFinishRequested,
    lastActionWasCorruptRestart' = false,
    lastActionWasReadSuccess' = false,
    witnessedRestored' = witnessedRestored,
    witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
    witnessedCorruptRecovered' = witnessedCorruptRecovered,
  }

  // backend 再起動：SQLite の有効かつ所属一致の行のみ復元する（conn = ConnNone, restoredFromCache = true）。
  // 破損・空・所属不一致なら起動を落とさず Unread へフォールバックする。
  action restart =
    val canRestore = persistedKind == PersistedValid and persistedHost == currentHost
    all {
      memHasSnapshot' = canRestore,
      memVer' = if (canRestore) persistedVer else 0,
      memHost' = currentHost,
      restoredFromCache' = canRestore,
      conn' = ConnNone, // disconnected-on-restart
      memFinishRequested' = if (canRestore) persistedFinishRequested else false,
      finishRequestCount' = if (canRestore) finishRequestCount else 0,
      currentHost' = currentHost,
      liveVer' = liveVer,
      persistedKind' = if (canRestore) PersistedValid else persistedKind,
      persistedVer' = persistedVer,
      persistedHost' = persistedHost,
      persistedFinishRequested' = persistedFinishRequested,
      expectedPersistedVer' = if (canRestore) expectedPersistedVer else 0,
      lastActionWasCorruptRestart' = (persistedKind == PersistedCorrupt),
      lastActionWasReadSuccess' = false,
      witnessedRestored' = (witnessedRestored or canRestore),
      witnessedClearedAfterRestart' = witnessedClearedAfterRestart,
      witnessedCorruptRecovered' = witnessedCorruptRecovered,
    }

  action step = any {
    advanceLive,
    readSuccess,
    readFailure,
    staleOrEventRecordFail,
    requestFinish,
    switchHostLive,
    corruptPersisted,
    restart,
  }

  // 不変条件 1: 非破壊性（破損していない正常保存行は、読み取り失敗や割り込み破棄で劣化・消失しない）。
  val nonDestructive =
    (expectedPersistedVer > 0) implies (persistedKind == PersistedValid and persistedVer >= expectedPersistedVer)

  // 不変条件 2: 復元鮮度の正確性（復元表示中は必ず未接続であり、スナップショットが存在する）。
  val restoredFreshness =
    restoredFromCache implies (memHasSnapshot and conn != ConnConnected)

  // 不変条件 3: 即時解除（読み取り成功直後は必ず復元表示が解除され、メモリと永続が最新一致する）。
  val immediateClear =
    lastActionWasReadSuccess implies (not(restoredFromCache) and conn == ConnConnected and memVer == liveVer and persistedVer == liveVer)

  // 不変条件 4: 終了依頼の非復活・二重依頼防止（1 所属世代内で終了依頼は最大 1 回、復元後も保持される）。
  val terminationNoGhost =
    finishRequestCount <= 1 and ((persistedKind == PersistedValid and persistedFinishRequested and persistedHost == currentHost) implies memFinishRequested)

  // 不変条件 5: 所属分離（メモリおよび正常永続行は常に現行所属に一致する）。
  val hostIsolation =
    (memHasSnapshot implies memHost == currentHost)
    and ((persistedKind == PersistedValid) implies persistedHost == currentHost)

  // 不変条件 6: 破損耐性（破損データからの再起動は必ず Unread へフォールバックする）。
  val corruptFallback =
    lastActionWasCorruptRestart implies (not(memHasSnapshot) and not(restoredFromCache) and conn == ConnNone)

  val safety =
    nonDestructive
    and restoredFreshness
    and immediateClear
    and terminationNoGhost
    and hostIsolation
    and corruptFallback

  val restoredWitness = witnessedRestored
  val clearedAfterRestartWitness = witnessedClearedAfterRestart
  val corruptRecoveredWitness = witnessedCorruptRecovered
}

module fixed {
  import statePersistence.*
}
