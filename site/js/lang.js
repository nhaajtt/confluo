// Both languages are in the page and CSS shows one of them. This switches, and fills the attributes that need words.
const root = document.documentElement;
const button = document.getElementById("language");
const heard = [];
export const lang = () => (root.lang === "vi" ? "vi" : "en");
export const say = (en, vi) => (lang() === "vi" ? vi : en);
export const onLang = (run) => { heard.push(run); run(); };

function apply() {
  button.textContent = lang() === "vi" ? "English" : "Tiếng Việt";
  button.lang = lang() === "vi" ? "en" : "vi";
  for (const el of document.querySelectorAll("[data-attr]")) el.setAttribute(el.dataset.attr, el.dataset[lang()]);
  for (const run of heard) run();
}
button.addEventListener("click", () => {
  root.lang = lang() === "vi" ? "en" : "vi";
  try { localStorage.setItem("lang", root.lang); } catch {}
  apply();
});
apply();
