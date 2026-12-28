// What shows of an element, what the page says of a field, and whether what it
// holds is a secret, for the scripts that read them.
(function () {
  "use strict";
  var drawn = function (element) {
    for (; element; element = element.parentElement || element.getRootNode().host) {
      if (getComputedStyle(element).display !== "contents") return element.getClientRects().length > 0;
    }
    return false;
  };
  // What shows of a node, but for `without` in it. innerText answers with all
  // the text of an element that is not drawn.
  var textIn = function (node, without) {
    if (node === without) return "";
    if (node.nodeType === 3) {
      var around = node.parentElement || node.getRootNode().host;
      return getComputedStyle(around).visibility === "visible" ? node.data : "";
    }
    if (node.nodeType !== 1 || !drawn(node)) return "";
    var whole = getComputedStyle(node).display !== "contents" && !(without && node.contains(without));
    if (whole) return node.innerText || "";
    return Array.from(node.childNodes).map(function (one) { return textIn(one, without); }).join("\n");
  };
  // By the elements `aria-labelledby` names.
  var named = function (element) {
    return (element.getAttribute("aria-labelledby") || "").split(/\s+/).map(function (id) {
      var label = id && element.getRootNode().getElementById(id);
      return label ? label.textContent : "";
    }).join(" ");
  };
  // By its `label` elements. A list in its label would add every option.
  var labelled = function (element) {
    return Array.from(element.labels || []).map(function (label) {
      return element.localName === "select" && label.contains(element) ? textIn(label, element) : label.innerText;
    }).join(" ");
  };
  // It is the best that can be told: a page can name a field as it likes.
  var secret = function (element) {
    // Kept over the page's life: a button that shows a password makes its field
    // a plain one.
    var seen = window.__moonkitSecrets;
    if (!(seen instanceof WeakSet)) window.__moonkitSecrets = seen = new WeakSet();
    if (element.type === "password") seen.add(element);
    if (seen.has(element)) return true;
    var said = ["name", "id", "autocomplete", "aria-label", "placeholder", "title"].map(function (name) {
      return element.getAttribute(name) || "";
    }).concat(named(element), labelled(element));
    // `cardNumber`, `card-number` and "Card number" are the same words.
    var words = said.join(" | ").replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase().replace(/[^a-z0-9|]+/g, " ");
    return new RegExp([
      "pass ?(word|code|phrase)", "\\b(pwd|passwd|pin|otp|totp|2fa|mfa|ssn)\\b",
      "card ?(number|num|no)\\b", "\\bcc ?(number|num|no|csc|cvc|cvv|exp\\w*)\\b", "\\b(cvc|cvv|csc)2?\\b",
      "(security|verification|one ?time|recovery|backup) ?(code|key|phrase)",
      "(csrf|xsrf)", "\\b(secret|token)\\b", "(api|private|access) ?key",
    ].join("|")).test(words);
  };
  return { drawn: drawn, textIn: textIn, named: named, labelled: labelled, secret: secret };
})()
