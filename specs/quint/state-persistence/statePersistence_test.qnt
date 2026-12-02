module statePersistence_test {
  import statePersistence.* from "./statePersistence"

  // 保存 → 再起動 → 初回読み取り前は復元表示かつ未接続 → 読み取り失敗継続でも保持 → 成功で即時解除。
  run saveRestartFailThenRecoverTest =
    init
      .then(readSuccess)
      .expect(memHasSnapshot and not(restoredFromCache) and conn == ConnConnected and persistedVer == 1)
      .then(restart)
      .expect(memHasSnapshot and restoredFromCache and conn == ConnNone and memVer == 1)
      .then(readFailure)
      .expect(memHasSnapshot and restoredFromCache and conn == ConnDelayed and memVer == 1)
      .then(readFailure)
      .expect(memHasSnapshot and restoredFromCache and conn == ConnUnresponsive and memVer == 1)
      .then(advanceLive)
      .then(readSuccess)
      .expect(memHasSnapshot and not(restoredFromCache) and conn == ConnConnected and memVer == 2 and persistedVer == 2 and safety)

  // 終了依頼確定後の再起動でも finishRequested が保持され、二重依頼されない。
  run finishRequestSurvivesRestartTest =
    init
      .then(readSuccess)
      .then(requestFinish)
      .expect(memFinishRequested and finishRequestCount == 1)
      .then(restart)
      .expect(memFinishRequested and restoredFromCache and conn == ConnNone)
      .then(readSuccess)
      .expect(memFinishRequested and finishRequestCount == 1 and not(restoredFromCache) and safety)

  // 所属切替で旧スナップショットと永続行が削除され、再起動しても旧世代が戻らない。
  run switchHostClearsPersistedTest =
    init
      .then(readSuccess)
      .then(switchHostLive)
      .expect(not(memHasSnapshot) and persistedKind == PersistedEmpty)
      .then(restart)
      .expect(not(memHasSnapshot) and not(restoredFromCache) and safety)

  // 破損データからの再起動は Unread にフォールバックし、次の読み取り成功で回復する。
  run corruptFallbackAndRecoverTest =
    init
      .then(readSuccess)
      .then(corruptPersisted)
      .then(restart)
      .expect(not(memHasSnapshot) and not(restoredFromCache) and conn == ConnNone)
      .then(readSuccess)
      .expect(memHasSnapshot and not(restoredFromCache) and persistedKind == PersistedValid and safety)
}
