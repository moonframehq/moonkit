// Reads a node by the browser's own properties. The document and a form answer
// first with what is in them by name, so a page with an `<input name=matches>`
// or an `<img name=body>` could hide its text from the scripts or stop them.
(function () {
  "use strict";
  var known = new Map();
  var find = function (node, name) {
    var first = Object.getPrototypeOf(node);
    if (!known.has(first)) known.set(first, Object.create(null));
    var names = known.get(first);
    if (name in names) return names[name];
    var found;
    for (var one = first; one && !found; one = Object.getPrototypeOf(one)) found = Object.getOwnPropertyDescriptor(one, name);
    return (names[name] = found);
  };
  var get = function (node, name) {
    var found = find(node, name);
    return found && (found.get ? found.get.call(node) : found.value);
  };
  var call = function (node, name) {
    return get(node, name).apply(node, Array.prototype.slice.call(arguments, 2));
  };
  return { get: get, call: call };
})()
