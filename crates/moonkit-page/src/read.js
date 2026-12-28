// Reads the page: its text, and the elements that can be used, numbered. The
// elements are kept here, not marked in the page, so nothing on it changes.
(function (secret, snapshot, token, most, longest) {
  "use strict";
  var usable = [
    "a[href]", "button", "input:not([type=hidden])", "select", "textarea", "summary",
    "[contenteditable]:not([contenteditable=false])", "[onclick]", "[tabindex]:not([tabindex^='-'])",
    "[role=button]", "[role=link]", "[role=checkbox]", "[role=radio]", "[role=switch]", "[role=tab]",
    "[role=textbox]", "[role=searchbox]", "[role=combobox]", "[role=option]", "[role=slider]",
    "[role=menuitem]", "[role=menuitemcheckbox]", "[role=menuitemradio]", "[role=treeitem]",
  ].join(",");
  var roles = { a: "link", select: "combobox", textarea: "textbox", summary: "button" };
  var inputs = {
    button: "button", submit: "button", reset: "button", image: "button", checkbox: "checkbox",
    radio: "radio", range: "slider", number: "spinbutton", search: "searchbox", file: "file", color: "color",
  };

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
  var found = [];
  var shadows = [];
  var visit = function (root) {
    root.querySelectorAll("*").forEach(function (element) {
      if (element.matches(usable)) found.push(element);
      // Remembered even when it is not listed, for when the page shows it.
      if (element.type === "password") secret(element);
      if (!element.shadowRoot) return;
      shadows.push(element);
      visit(element.shadowRoot);
    });
  };
  visit(document);

  var shown = function (element) {
    var rect = element.getBoundingClientRect();
    if (rect.width < 1 || rect.height < 1) return null;
    var style = getComputedStyle(element);
    return style.visibility === "visible" && style.display !== "none" && !element.closest("[inert]") ? rect : null;
  };
  var inView = function (rect) {
    return rect.bottom > 0 && rect.right > 0 && rect.top < window.innerHeight && rect.left < window.innerWidth;
  };
  var roleOf = function (element) {
    var role = (element.getAttribute("role") || "").trim().split(/\s+/)[0];
    if (role) return role;
    var tag = element.localName;
    if (tag === "input") return inputs[element.type] || "textbox";
    if (element.isContentEditable) return "textbox";
    return roles[tag] || tag;
  };
  var nameOf = function (element) {
    var by = (element.getAttribute("aria-labelledby") || "").split(/\s+/).map(function (id) {
      var label = id && element.getRootNode().getElementById(id);
      return label ? label.textContent : "";
    }).join(" ");
    var labels = Array.from(element.labels || []).map(function (label) { return label.innerText; }).join(" ");
    var button = element.localName === "input" && inputs[element.type] === "button" ? element.value : "";
    var field = /^(input|select|textarea)$/.test(element.localName) || element.isContentEditable;
    var picture = element.querySelector("img[alt], svg title");
    var names = [
      by, element.getAttribute("aria-label"), labels, button, field ? "" : element.innerText, element.placeholder,
      element.title, element.alt, picture && (picture.alt || picture.textContent), element.getAttribute("name"),
    ];
    for (var index = 0; index < names.length; index += 1) {
      if (names[index] && names[index].trim()) return cut(names[index].trim(), 400);
    }
    return "";
  };
  // innerText leaves out shadow roots, and answers with all the text of an
  // element that is not drawn.
  var drawn = function (element) {
    for (; element; element = element.parentElement || element.getRootNode().host) {
      if (getComputedStyle(element).display !== "contents") return element.getClientRects().length > 0;
    }
    return false;
  };
  var textIn = function (node) {
    if (node.nodeType === 3) {
      var around = node.parentElement || node.getRootNode().host;
      return getComputedStyle(around).visibility === "visible" ? node.data : "";
    }
    if (node.nodeType !== 1 || !drawn(node)) return "";
    if (getComputedStyle(node).display !== "contents") return node.innerText || "";
    return Array.from(node.childNodes).map(textIn).join("\n");
  };
  var text = document.body ? document.body.innerText : "";
  shadows.forEach(function (host) {
    if (text.length > longest || !drawn(host)) return;
    text += "\n" + Array.from(host.shadowRoot.childNodes).map(textIn).join("\n");
  });
  // A secret is never read, only that there is one.
  var valueOf = function (element) {
    var tag = element.localName;
    if (tag === "select") {
      if (secret(element)) return element.value ? "secret" : null;
      return { shown: cut(Array.from(element.selectedOptions).map(function (one) { return one.label; }).join(", "), 400) };
    }
    if (element.isContentEditable) return { shown: cut(element.innerText, 400) };
    if (tag !== "textarea" && !(tag === "input" && !/^(button|checkbox|radio)$/.test(inputs[element.type]))) return null;
    if (!element.value) return null;
    if (secret(element)) return "secret";
    return { shown: cut(element.value, 400) };
  };
  var checkedOf = function (element) {
    if (element.type === "checkbox" || element.type === "radio") return element.checked;
    var said = element.getAttribute("aria-checked") || element.getAttribute("aria-selected");
    return said === "true" ? true : said === "false" ? false : null;
  };

  var all = [];
  found.forEach(function (element, order) {
    var rect = shown(element);
    if (rect) all.push({ element: element, rect: rect, order: order, near: inView(rect) });
  });
  // What is on screen comes first when there is too much, in the page's order.
  var kept = all;
  if (all.length > most) {
    kept = all.slice().sort(function (a, b) { return b.near - a.near || a.order - b.order; }).slice(0, most);
    kept.sort(function (a, b) { return a.order - b.order; });
  }
  window.__moonkitPage = { snapshot: snapshot, token: token, elements: kept.map(function (one) { return one.element; }) };

  var page = document.scrollingElement || document.documentElement;
  return json({
    title: cut(document.title, 1000),
    url: cut(location.href, 8000),
    text: cut(text, longest),
    elements: kept.map(function (one, index) {
      var rect = one.rect;
      return {
        number: index + 1,
        role: roleOf(one.element),
        name: nameOf(one.element),
        value: valueOf(one.element),
        checked: checkedOf(one.element),
        disabled: one.element.matches(":disabled") || one.element.getAttribute("aria-disabled") === "true",
        in_view: one.near,
        rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
      };
    }),
    omitted: all.length - kept.length,
    viewport: { width: window.innerWidth, height: window.innerHeight },
    scroll: { x: window.scrollX, y: window.scrollY },
    size: { width: page.scrollWidth, height: page.scrollHeight },
  });
})
