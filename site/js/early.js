// Picks the language before the first paint: the address, then the last choice, then the browser.
(function () {
  var asked = new URLSearchParams(location.search).get("lang");
  var saved = null;
  try { saved = localStorage.getItem("lang"); } catch (e) {}
  document.documentElement.lang = (asked || saved || navigator.language || "en").slice(0, 2).toLowerCase() === "vi" ? "vi" : "en";
})();
