// Acts on an element `read.js` numbered. It refuses rather than guess: one that
// is gone, hidden, disabled or under something else is left alone.
(function (dom, snapshot, token, number, action, until) {
  "use strict";
  // Half an emoji, left by a cut or by the page, is not text JSON can carry.
  var json = function (value) {
    return JSON.stringify(value, function (_, one) {
      return typeof one === "string" ? one.replace(/[\ud800-\udfff]/gu, "") : one;
    });
  };
  // Says that it cut: what is left can be under the limit it is held to later.
  var cut = function (text, limit) {
    return text.length > limit ? text.slice(0, limit) + "\u2026" : text;
  };
  var refuse = function (why, by) { return json({ refused: { why: why, by: by } }); };
  // A page that was busy gets to this when nobody waits for it any more: the
  // app may have asked again, or stopped.
  // So is asked again after what runs the page's own code.
  var late = function () { return Date.now() > until; };
  if (late()) return refuse("too_late");
  var state = window.__moonkitPage;
  // Another page can guess the snapshot's number, but not its token.
  var element = state && state.snapshot === snapshot && state.token === token ? state.elements[number - 1] : null;
  if (!element || !dom.get(element, "isConnected")) return refuse("stale");

  var holds = function (outer, node) {
    for (; node; node = dom.get(node, "parentNode") || dom.get(node, "host")) if (node === outer) return true;
    return false;
  };
  // Where `rect` shows in the window, and what a click in the middle of that
  // reaches, inside open shadow roots too. Null when none of it shows.
  var spotIn = function (rect) {
    var left = Math.max(0, rect.left);
    var top = Math.max(0, rect.top);
    var width = Math.min(window.innerWidth, rect.right) - left;
    var height = Math.min(window.innerHeight, rect.bottom) - top;
    if (width < 1 || height < 1) return null;
    var x = left + width / 2;
    var y = top + height / 2;
    var reached = dom.call(document, "elementFromPoint", x, y);
    while (reached && dom.get(reached, "shadowRoot")) {
      var inner = dom.get(reached, "shadowRoot").elementFromPoint(x, y);
      if (!inner || inner === reached) break;
      reached = inner;
    }
    // A click on a frame goes to the page in it, whatever the frame is part of.
    var framed = !!reached && /^(iframe|frame|object|embed|fencedframe)$/.test(dom.get(reached, "localName"));
    // A label's click reaches its field.
    var free = !!reached && !framed && [element].concat(Array.from(dom.get(element, "labels") || [])).some(function (one) {
      return holds(one, reached);
    });
    return { rect: { x: left, y: top, width: width, height: height }, x: x, y: y, reached: reached, free: free };
  };
  // The middle of a link that wraps can be on the words around it, so each of
  // its lines is looked at too.
  var look = function () {
    var spots = [dom.call(element, "getBoundingClientRect")].concat(Array.from(dom.call(element, "getClientRects"))).map(spotIn).filter(Boolean);
    return spots.find(function (one) { return one.free; }) || spots[0] || null;
  };
  var inWindow = function (rect) {
    return rect.top >= 0 && rect.left >= 0 && rect.bottom <= window.innerHeight && rect.right <= window.innerWidth;
  };

  var size = dom.call(element, "getBoundingClientRect");
  if (size.width < 1 || size.height < 1 || getComputedStyle(element).visibility !== "visible") return refuse("hidden");
  if (dom.get(element, "checkVisibility") && !dom.call(element, "checkVisibility")) return refuse("hidden");
  if (dom.call(element, "matches", ":disabled") || dom.call(element, "getAttribute", "aria-disabled") === "true") return refuse("disabled");
  var spot = look();
  // In the window it can still be scrolled out of a panel, or be under a
  // header that stays: the middle of both is where it is most likely free.
  if (!spot || !spot.free || !inWindow(size)) {
    dom.call(element, "scrollIntoView", { behavior: "instant", block: "center", inline: "center" });
    spot = look();
  }
  if (!spot) return refuse("hidden");
  if (!spot.free) {
    var by = spot.reached;
    return refuse("covered", by ? dom.get(by, "localName") + " " + cut(String(dom.get(by, "innerText") || "").trim(), 80) : "");
  }
  var done = function () { return json({ done: spot.rect }); };
  var fire = function (Type, name, more) {
    var init = { bubbles: true, cancelable: true, composed: true, view: window };
    return dom.call(element, "dispatchEvent", new Type(name, Object.assign(init, more)));
  };

  if (action.kind === "locate") return done();

  if (action.kind === "click") {
    var down = { clientX: spot.x, clientY: spot.y, button: 0, buttons: 1, detail: 1 };
    var up = Object.assign({}, down, { buttons: 0 });
    var pointer = { pointerId: 1, pointerType: "mouse", isPrimary: true };
    var pressed = fire(PointerEvent, "pointerdown", Object.assign({}, down, pointer));
    if (pressed && fire(MouseEvent, "mousedown", down)) dom.call(element, "focus", { preventScroll: true });
    fire(PointerEvent, "pointerup", Object.assign({}, up, pointer));
    if (pressed) fire(MouseEvent, "mouseup", up);
    if (late()) return refuse("too_late");
    fire(MouseEvent, "click", up);
    return done();
  }

  // A field that cannot read a text empties itself, or takes another value.
  var took = function (type, text, now) {
    if (type === "color") return now.toLowerCase() === text.toLowerCase();
    if (type === "range") return text.trim() !== "" && Number(now) === Number(text);
    return now !== "" || text === "";
  };

  if (action.kind === "fill") {
    var tag = dom.get(element, "localName");
    if (tag === "select") {
      var option = Array.from(element.options).find(function (one) {
        return one.value === action.text || one.label.trim() === action.text.trim();
      });
      if (!option || option.disabled) return refuse("no_option");
      dom.call(element, "focus", { preventScroll: true });
      if (late()) return refuse("too_late");
      // Not by its value, which another option can share.
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "selectedIndex").set.call(element, option.index);
    } else if (tag === "textarea" || (tag === "input" && !/^(button|submit|reset|image|checkbox|radio|file|hidden)$/.test(element.type))) {
      if (element.readOnly) return refuse("not_editable");
      dom.call(element, "focus", { preventScroll: true });
      if (late()) return refuse("too_late");
      // The prototype's own setter: a framework that watches the field's
      // value hears the change as one a person made.
      var proto = tag === "textarea" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      var value = Object.getOwnPropertyDescriptor(proto, "value");
      var before = value.get.call(element);
      value.set.call(element, action.text);
      if (!took(element.type, action.text, value.get.call(element))) {
        value.set.call(element, before);
        return refuse("invalid_value");
      }
    } else if (dom.get(element, "isContentEditable")) {
      dom.call(element, "focus", { preventScroll: true });
      if (late()) return refuse("too_late");
      getSelection().selectAllChildren(element);
      // Deprecated, and still the one way an editor hears as typing.
      dom.call(document, "execCommand", action.text ? "insertText" : "delete", false, action.text);
      return done();
    } else {
      return refuse("not_editable");
    }
    fire(InputEvent, "input", { inputType: "insertReplacementText", data: action.text });
    fire(Event, "change", {});
    return done();
  }

  if (action.kind === "press") {
    dom.call(element, "focus", { preventScroll: true });
    var key = { key: action.key, code: action.key };
    var allowed = fire(KeyboardEvent, "keydown", key);
    if (late()) return refuse("too_late");
    // A script's key press does nothing by itself: Enter is given what it does.
    if (allowed && action.key === "Enter") {
      var name = dom.get(element, "localName");
      var form = dom.get(element, "form");
      if (/^(a|button|summary)$/.test(name)) element.click();
      else if (name === "input" && /^(submit|button|reset|image|file|color)$/.test(element.type)) element.click();
      else if (name === "input" && form) {
        // The form's own first button, which can stand outside it.
        var send = Array.from(dom.call(dom.call(form, "getRootNode"), "querySelectorAll", "button, input")).find(function (one) {
          return one.form === form && /^(submit|image)$/.test(one.type);
        });
        if (!send) dom.call(form, "requestSubmit");
        else if (!send.matches(":disabled")) send.click();
      }
    }
    fire(KeyboardEvent, "keyup", key);
    return done();
  }
  return refuse("stale");
})
