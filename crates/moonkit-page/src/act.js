// Acts on an element `read.js` numbered. It refuses rather than guess: one that
// is gone, hidden, disabled or under something else is left alone.
(function (snapshot, number, action) {
  "use strict";
  var refuse = function (why, by) { return JSON.stringify({ refused: { why: why, by: by } }); };
  var state = window.__moonkitPage;
  var element = state && state.snapshot === snapshot ? state.elements[number - 1] : null;
  if (!element || !element.isConnected) return refuse("stale");

  var rectOf = function () { return element.getBoundingClientRect(); };
  var rect = rectOf();
  if (rect.width < 1 || rect.height < 1 || getComputedStyle(element).visibility !== "visible") return refuse("hidden");
  if (element.matches(":disabled") || element.getAttribute("aria-disabled") === "true") return refuse("disabled");
  if (rect.top < 0 || rect.left < 0 || rect.bottom > window.innerHeight || rect.right > window.innerWidth) {
    element.scrollIntoView({ behavior: "instant", block: "center", inline: "center" });
    rect = rectOf();
  }

  var visible = {
    left: Math.max(0, rect.left), top: Math.max(0, rect.top),
    right: Math.min(window.innerWidth, rect.right), bottom: Math.min(window.innerHeight, rect.bottom),
  };
  if (visible.right - visible.left < 1 || visible.bottom - visible.top < 1) return refuse("hidden");
  var x = (visible.left + visible.right) / 2;
  var y = (visible.top + visible.bottom) / 2;
  var done = function () {
    return JSON.stringify({
      done: { x: visible.left, y: visible.top, width: visible.right - visible.left, height: visible.bottom - visible.top },
    });
  };
  // The element a click there reaches, inside open shadow roots too.
  var reached = document.elementFromPoint(x, y);
  while (reached && reached.shadowRoot) {
    var inner = reached.shadowRoot.elementFromPoint(x, y);
    if (!inner || inner === reached) break;
    reached = inner;
  }
  var holds = function (outer, node) {
    for (; node; node = node.parentNode || node.host) if (node === outer) return true;
    return false;
  };
  var free = function () {
    if (!reached) return false;
    if (holds(element, reached)) return true;
    // A label's click reaches its field.
    return Array.from(element.labels || []).some(function (label) { return holds(label, reached); });
  };
  var covered = function () {
    var by = reached ? reached.localName + " " + String(reached.innerText || "").trim().slice(0, 80) : "";
    return refuse("covered", by);
  };
  var fire = function (Type, name, more) {
    var init = { bubbles: true, cancelable: true, composed: true, view: window };
    return element.dispatchEvent(new Type(name, Object.assign(init, more)));
  };

  if (action.kind === "locate") return free() ? done() : covered();

  if (action.kind === "click") {
    if (!free()) return covered();
    var down = { clientX: x, clientY: y, button: 0, buttons: 1, detail: 1 };
    var up = Object.assign({}, down, { buttons: 0 });
    var pointer = { pointerId: 1, pointerType: "mouse", isPrimary: true };
    var pressed = fire(PointerEvent, "pointerdown", Object.assign({}, down, pointer));
    if (pressed && fire(MouseEvent, "mousedown", down)) element.focus({ preventScroll: true });
    fire(PointerEvent, "pointerup", Object.assign({}, up, pointer));
    if (pressed) fire(MouseEvent, "mouseup", up);
    fire(MouseEvent, "click", up);
    return done();
  }

  if (action.kind === "fill") {
    var tag = element.localName;
    if (tag === "select") {
      var option = Array.from(element.options).find(function (one) {
        return one.value === action.text || one.label.trim() === action.text.trim();
      });
      if (!option || option.disabled) return refuse("no_option");
      element.focus({ preventScroll: true });
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(element, option.value);
    } else if (tag === "textarea" || (tag === "input" && !/^(button|submit|reset|image|checkbox|radio|file|hidden)$/.test(element.type))) {
      if (element.readOnly) return refuse("not_editable");
      element.focus({ preventScroll: true });
      // The prototype's own setter: a framework that watches the field's
      // value hears the change as one a person made.
      var proto = tag === "textarea" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(proto, "value").set.call(element, action.text);
    } else if (element.isContentEditable) {
      element.focus({ preventScroll: true });
      getSelection().selectAllChildren(element);
      // Deprecated, and still the one way an editor hears as typing.
      document.execCommand(action.text ? "insertText" : "delete", false, action.text);
      return done();
    } else {
      return refuse("not_editable");
    }
    fire(InputEvent, "input", { inputType: "insertReplacementText", data: action.text });
    fire(Event, "change", {});
    return done();
  }

  if (action.kind === "press") {
    element.focus({ preventScroll: true });
    var key = { key: action.key, code: action.key };
    var allowed = fire(KeyboardEvent, "keydown", key);
    // A script's key press does nothing by itself: Enter is given what it does.
    if (allowed && action.key === "Enter") {
      if (/^(a|button|summary)$/.test(element.localName)) element.click();
      else if (element.localName === "input" && element.form) {
        var send = element.form.querySelector("button:not([type]), [type=submit], [type=image]");
        if (!send) element.form.requestSubmit();
        else if (!send.disabled) send.click();
      }
    }
    fire(KeyboardEvent, "keyup", key);
    return done();
  }
  return refuse("stale");
})
