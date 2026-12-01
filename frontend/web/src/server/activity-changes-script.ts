// アクティビティ文書の専用通知クライアント（#79 A1）。
//
// LAN の http:// でも使える crypto.getRandomValues で画面識別子を作り、接続・再接続の
// たびに attempt を増やす。再接続先は専用通知に限定し、pagehide ではハンドラーを外して
// EventSource を閉じる。通知を受けたら短時間まとめて現在の URL を文書として取り直し、
// フィルターフォームの未適用の選択とフォーカスを差し替え後のフォームへ引き継ぐ。
export const ACTIVITY_CHANGES_SCRIPT = `(() => {
  var timer = 0;
  var sequence = 0;
  var attempt = 0;
  var source = null;
  var retryTimer = 0;
  var screen = (function () {
    var bytes = new Uint8Array(16);
    crypto.getRandomValues(bytes);
    var out = "";
    for (var i = 0; i < bytes.length; i++) {
      out += bytes[i].toString(16).padStart(2, "0");
    }
    return out;
  })();
  var controlKey = function (control) {
    var kind = control.type === "checkbox" || control.type === "radio" ? control.value : "";
    return control.name + "\\n" + kind;
  };
  var revalidate = function () {
    var ticket = ++sequence;
    fetch(location.href, { headers: { Accept: "text/html" } })
      .then(function (response) { return response.ok ? response.text() : null; })
      .then(function (html) {
        if (html === null || ticket !== sequence) { return; }
        var next = new DOMParser().parseFromString(html, "text/html");
        replaceBody(next);
      })
      .catch(function () { return undefined; });
  };
  var replaceBody = function (next) {
    var form = document.querySelector("form.activity-filter");
    var saved = [];
    var focusKey = null;
    if (form !== null) {
      var controls = form.querySelectorAll("input, select, textarea");
      for (var i = 0; i < controls.length; i++) {
        var control = controls[i];
        if (control.name === "") { continue; }
        saved.push({ key: controlKey(control), checked: control.checked, value: control.value });
        if (document.activeElement === control) { focusKey = controlKey(control); }
      }
    }
    var scrollY = window.scrollY;
    document.body.replaceWith(document.adoptNode(next.body));
    var nextForm = document.querySelector("form.activity-filter");
    if (nextForm !== null) {
      var nextControls = nextForm.querySelectorAll("input, select, textarea");
      for (var j = 0; j < nextControls.length; j++) {
        var nextControl = nextControls[j];
        for (var k = 0; k < saved.length; k++) {
          if (saved[k].key !== controlKey(nextControl)) { continue; }
          if (nextControl.type === "checkbox" || nextControl.type === "radio") {
            nextControl.checked = saved[k].checked;
          } else {
            nextControl.value = saved[k].value;
          }
          if (focusKey === saved[k].key) { nextControl.focus(); }
          break;
        }
      }
    }
    window.scrollTo(0, scrollY);
  };
  var closeSource = function () {
    if (source !== null) {
      source.close();
      source = null;
    }
  };
  var connect = function () {
    closeSource();
    attempt += 1;
    var opened = new EventSource(
      "/api/activity/changes/v1?screen=" + screen + "&attempt=" + attempt,
    );
    source = opened;
    opened.addEventListener("message", function (event) {
      var value;
      try { value = JSON.parse(event.data); } catch (error) { return; }
      if (value === null || typeof value !== "object" || Array.isArray(value)) { return; }
      var keys = Object.keys(value);
      if (keys.length !== 2 || value.v !== 1 || value.type !== "activity-changed") { return; }
      window.clearTimeout(timer);
      timer = window.setTimeout(revalidate, 1000);
    });
    opened.addEventListener("error", function () {
      if (source !== opened) { return; }
      closeSource();
      window.clearTimeout(retryTimer);
      retryTimer = window.setTimeout(connect, 1000);
    });
  };
  var stop = function () {
    window.clearTimeout(timer);
    window.clearTimeout(retryTimer);
    closeSource();
  };
  window.addEventListener("pagehide", stop);
  connect();
})();`;
