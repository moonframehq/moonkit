// Whether what a field holds is a secret, for the scripts that read fields.
// It is the best that can be told: a page can name a field as it likes.
(function (element) {
  "use strict";
  // Kept over the page's life: a button that shows a password makes its field
  // a plain one.
  var seen = window.__moonkitSecrets;
  if (!(seen instanceof WeakSet)) window.__moonkitSecrets = seen = new WeakSet();
  if (element.type === "password") seen.add(element);
  if (seen.has(element)) return true;
  var said = ["name", "id", "autocomplete", "aria-label", "placeholder", "title"].map(function (name) {
    return element.getAttribute(name) || "";
  }).concat(Array.from(element.labels || []).map(function (label) { return label.innerText; }));
  (element.getAttribute("aria-labelledby") || "").split(/\s+/).forEach(function (id) {
    var label = id && element.getRootNode().getElementById(id);
    if (label) said.push(label.textContent);
  });
  // `cardNumber`, `card-number` and "Card number" are the same words.
  var words = said.join(" | ").replace(/([a-z])([A-Z])/g, "$1 $2").toLowerCase().replace(/[^a-z0-9|]+/g, " ");
  return new RegExp([
    "pass ?(word|code|phrase)", "\\b(pwd|passwd|pin|otp|totp|2fa|mfa|ssn)\\b",
    "card ?(number|num|no)\\b", "\\bcc ?(number|num|no|csc|cvc|cvv|exp\\w*)\\b", "\\b(cvc|cvv|csc)2?\\b",
    "(security|verification|one ?time|recovery|backup) ?(code|key|phrase)",
    "(csrf|xsrf)", "\\b(secret|token)\\b", "(api|private|access) ?key",
  ].join("|")).test(words);
})
