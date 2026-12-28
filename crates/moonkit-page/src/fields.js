// What the page says of a field, and whether what it holds is a secret, for the
// scripts that read fields.
(function () {
  "use strict";
  // Without the field's own words: a list in its label would add every option.
  var around = function (node, field) {
    if (node === field) return "";
    if (node.nodeType === 3) return node.data;
    if (node.nodeType !== 1) return "";
    if (!node.contains(field)) return node.innerText || "";
    return Array.from(node.childNodes).map(function (one) { return around(one, field); }).join(" ");
  };
  // By the elements `aria-labelledby` names.
  var named = function (element) {
    return (element.getAttribute("aria-labelledby") || "").split(/\s+/).map(function (id) {
      var label = id && element.getRootNode().getElementById(id);
      return label ? label.textContent : "";
    }).join(" ");
  };
  // By its `label` elements.
  var labelled = function (element) {
    return Array.from(element.labels || []).map(function (label) {
      return element.localName === "select" ? around(label, element) : label.innerText;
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
  return { named: named, labelled: labelled, secret: secret };
})()
