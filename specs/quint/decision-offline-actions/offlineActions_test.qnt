// -*- mode: Bluespec; -*-
// offlineActions.qnt の筋書きテスト。issue #307 と #308 の筋書きを修正前と修正後の遷移でたどる。
module offlineActions_test {
  import offlineActions(GUARD = false, FOCUS_GUARD = false, CONFIRM_REPORT = false) as before from "./offlineActions"
  import offlineActions(GUARD = true, FOCUS_GUARD = true, CONFIRM_REPORT = true) as after from "./offlineActions"
  import offlineActions(GUARD = true, FOCUS_GUARD = false, CONFIRM_REPORT = true) as unguarded from "./offlineActions"
  import offlineActions(GUARD = true, FOCUS_GUARD = true, CONFIRM_REPORT = false) as noConfirm from "./offlineActions"

  // 修正前。切断中でも、最後に読めた判断待ちから確認を開いて確定でき、書き込みが送られる。
  // 切断中に開いたことも、書き込みより先に noOpenWhileDisconnected を破る（issue #451）。
  run sendWhileDisconnectedBeforeFixTest =
    before::initWith(before::Merge)
      .then(before::disconnect)
      .then(before::open)
      .then(all {
        assert(not(before::noOpenWhileDisconnected)),
        before::confirm,
      })
      .then(all {
        assert(not(before::noSendWhileDisconnected)),
        before::settle,
      })

  // 修正後。切断中はトリガーを押せない。
  run triggerLockedWhileDisconnectedTest =
    after::init
      .then(after::disconnect)
      .then(all {
        assert(not(after::triggerEnabled)),
        after::open,
      })
      .fail()

  // 修正後。確認を開いたあとで切れたら、確定は押せず、やめるは押せる。確定にあった
  // フォーカスは見出しへ移る。
  run confirmLockedAfterOpenTest =
    after::init
      .then(after::open)
      .then(after::focusInDialog)
      .then(all {
        assert(after::DIALOG_FOCUS.contains(after::focus)),
        after::disconnect,
      })
      .then(all {
        assert(not(after::confirmEnabled)),
        assert(after::cancelEnabled),
        assert(after::focus != after::Confirm),
        after::cancel,
      })
      .then(all {
        assert(after::pendingRestore),
        assert(after::focus == after::Body),
        after::reconnect,
      })
      .then(all {
        assert(after::triggerEnabled),
        assert(after::focus == after::Trigger),
        assert(not(after::pendingRestore)),
        assert(after::sent == List()),
        after::open,
      })

  // 修正後。再接続すれば、確定して書き込みを送れる。
  run sendAfterReconnectTest =
    after::init
      .then(after::disconnect)
      .then(after::reconnect)
      .then(after::open)
      .then(after::confirm)
      .then(all {
        assert(after::sent == List({ connected: true, open: 1 })),
        assert(after::safety),
        after::settle,
      })

  // 修正後。送信中に切れたら、結果が返ってもトリガーは押せず、再接続でフォーカスが戻る。
  run settleWhileDisconnectedTest =
    after::init
      .then(after::open)
      .then(after::confirm)
      .then(after::disconnect)
      .then(after::settle)
      .then(all {
        assert(not(after::dialog)),
        assert(after::pendingRestore),
        after::reconnect,
      })
      .then(all {
        assert(after::focus == after::Trigger),
        after::disconnect,
      })

  // 修正後。マージの確認のリンクにあるフォーカスは、切断しても動かさない。リンクはマージの確認に
  // だけある。
  run linkFocusKeptOnDisconnectTest =
    after::initWith(after::Merge)
      .then(after::open)
      .then(after::focusInDialogTo(after::Link))
      .then(after::disconnect)
      .then(all {
        assert(after::focus == after::Link),
        assert(after::safety),
        after::cancel,
      })

  // 作業の依頼の確認にはリンクが無い（対象の行はプロジェクト名だけ）。リンクへは移れない。
  run reportDialogHasNoLinkTest =
    after::initWith(after::Report)
      .then(after::open)
      .then(all {
        assert(not(after::hasLink)),
        after::focusInDialogTo(after::Link),
      })
      .fail()

  // 修正後。ダイアログの外で、フォーカスのあるトリガーが切断で無効になったら、body へ外す。
  run triggerFocusDroppedOnDisconnectTest =
    after::init
      .then(after::focusTrigger)
      .then(after::disconnect)
      .then(all {
        assert(after::focus == after::Body),
        assert(not(after::pendingRestore)),
        after::reconnect,
      })

  // 修正後。切断中に閉じ、別の判断待ちへフォーカスを移してから再接続しても、フォーカスを奪わない。
  run restoreDoesNotOverwriteElsewhereTest =
    after::init
      .then(after::open)
      .then(after::disconnect)
      .then(after::cancel)
      .then(after::focusElsewhere)
      .then(after::reconnect)
      .then(all {
        assert(after::focus == after::Elsewhere),
        assert(not(after::pendingRestore)),
        assert(after::noFocusOverwrite),
        after::disconnect,
      })

  // 無条件に戻すと仮定すると、同じ筋書きでフォーカスを奪う。
  run unguardedRestoreOverwritesElsewhereTest =
    unguarded::init
      .then(unguarded::open)
      .then(unguarded::disconnect)
      .then(unguarded::cancel)
      .then(unguarded::focusElsewhere)
      .then(unguarded::reconnect)
      .then(all {
        assert(unguarded::focus == unguarded::Trigger),
        assert(not(unguarded::noFocusOverwrite)),
        unguarded::disconnect,
      })

  // 修正後。送信中は「やめる」も Escape も取り消せない。
  run cancelLockedWhileBusyTest =
    after::init
      .then(after::open)
      .then(after::confirm)
      .then(all {
        assert(not(after::cancelEnabled)),
        after::cancel,
      })
      .fail()

  // issue #308 の前（main 54b10a6）。作業の依頼の2択は、押すと確認を開かずにすぐ送る。
  // 確定を1回も押していないのに書き込みが出る。
  run reportSendsWithoutConfirmBeforeFixTest =
    noConfirm::initWith(noConfirm::Report)
      .then(noConfirm::pressReport)
      .then(all {
        assert(noConfirm::sent == List({ connected: true, open: 0 })),
        assert(noConfirm::confirms == 0),
        assert(not(noConfirm::sendOnlyOnConfirm)),
        assert(noConfirm::noSendWhileDisconnected),
        noConfirm::settle,
      })

  // issue #308 の前でも、マージは確認を開く。破れるのは作業の依頼だけ。
  run mergeStillConfirmsBeforeFixTest =
    noConfirm::initWith(noConfirm::Merge)
      .then(noConfirm::pressReport)
      .fail()

  // 修正後。作業の依頼の2択は、すぐには送らず確認を開く。
  run reportOpensDialogAfterFixTest =
    after::initWith(after::Report)
      .then(all {
        assert(after::opensDialog),
        after::pressReport,
      })
      .fail()

  // 修正後。作業の依頼の確認をやめれば送らず、押したボタンへフォーカスが戻る。
  run reportCancelSendsNothingTest =
    after::initWith(after::Report)
      .then(after::open)
      .then(after::cancel)
      .then(all {
        assert(after::sent == List()),
        assert(after::focus == after::Trigger),
        assert(after::safety),
        after::open,
      })

  // 修正後。作業の依頼の確定は1回だけ送り、送信中は確定をもう一度押せない。
  run reportConfirmSendsOnceTest =
    after::initWith(after::Report)
      .then(after::open)
      .then(after::confirm)
      .then(all {
        assert(after::sent == List({ connected: true, open: 1 })),
        assert(after::confirms == 1),
        assert(after::safety),
        after::confirm,
      })
      .fail()

  // 修正後。結果が返って閉じた後に開き直せば、もう一度送れる。送った2回は別の開きから出ていて、
  // 1回の開きにつき高々1回（oneSendPerOpen）を破らない。条件が強すぎないことを見る（issue #450）。
  run reopenAfterSettleSendsAgainTest =
    after::initWith(after::Report)
      .then(after::open)
      .then(after::confirm)
      .then(after::settle)
      .then(after::open)
      .then(after::confirm)
      .then(all {
        assert(after::sent == List({ connected: true, open: 1 }, { connected: true, open: 2 })),
        assert(after::opens == 2),
        assert(after::oneSendPerOpen),
        assert(after::safety),
        after::settle,
      })

  // 修正後。やめて開き直してから確定しても、送るのは2回目の開きからの1回だけで、その開きでは
  // 確定をもう一度押せない。sent.length() <= opens の形の条件なら、2回目の開きで2回送っても
  // 通ってしまう筋書き（issue #450）。
  run cancelThenReopenSendsOnceTest =
    after::initWith(after::Merge)
      .then(after::open)
      .then(after::cancel)
      .then(after::open)
      .then(after::confirm)
      .then(all {
        assert(after::sent == List({ connected: true, open: 2 })),
        assert(after::safety),
        after::confirm,
      })
      .fail()

  // 修正後。作業の依頼の確認を開いたまま切れたら確定できず、再接続すれば確定できる。
  run reportConfirmLockedWhileDisconnectedTest =
    after::initWith(after::Report)
      .then(after::open)
      .then(after::disconnect)
      .then(all {
        assert(not(after::confirmEnabled)),
        assert(after::cancelEnabled),
        after::reconnect,
      })
      .then(after::confirm)
      .then(all {
        assert(after::sent == List({ connected: true, open: 1 })),
        assert(after::safety),
        after::settle,
      })

  // 修正後。送信中でないときに結果は返らない（settle は送った書き込みにだけ起きる）。
  // ダイアログが閉じた場面。送信中のガードを外した settle は、閉じていれば何も変えない等価な変異で、
  // どの不変条件でも捕まらない。この筋書きが捕まえる（issue #451 の M22）。
  run settleNeedsBusyWhenClosedTest =
    after::init
      .then(all {
        assert(not(after::busy)),
        assert(not(after::dialog)),
        after::settle,
      })
      .fail()

  // 修正後。上と同じく、ダイアログが開いていて送信中でない場面。送信中のガードを外した settle は、
  // ここでは同じ状態の cancel と同じ遷移になる（issue #451 の M22）。
  run settleNeedsBusyWhenOpenTest =
    after::init
      .then(after::open)
      .then(all {
        assert(not(after::busy)),
        assert(after::dialog),
        after::settle,
      })
      .fail()

  // ゴール登録の確認にはリンクが無い（buildConfirmDialogs の details はプロジェクトと登録案の行で、href が無い）。
  // リンクの点では作業の依頼と同じ形（issue #451）。
  run registrationDialogHasNoLinkTest =
    after::initWith(after::Registration)
      .then(after::open)
      .then(all {
        assert(not(after::hasLink)),
        after::focusInDialogTo(after::Link),
      })
      .fail()

  // issue #308 の前（main 54b10a6）でも、ゴール登録は確認を開く。確認を開く点ではマージと同じ形。
  run registrationStillConfirmsBeforeFixTest =
    noConfirm::initWith(noConfirm::Registration)
      .then(all {
        assert(noConfirm::opensDialog),
        noConfirm::pressReport,
      })
      .fail()
}
