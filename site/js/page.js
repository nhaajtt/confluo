// The controls: cutting networks off, setting your own, the race in real seconds, and the install line.
import { nets, changed, cut, setSpeed } from "./nets.js";
import { lang, say, onLang } from "./lang.js";
import { flow, still } from "./flow.js";

const $ = (id) => document.getElementById(id);
const root = document.documentElement;
const total = $("total"), hint = $("hint"), result = $("result"), size = $("size");
const names = (off) => off.length < 2 ? off.join("") : off.slice(0, -1).join(", ") + say(" and ", " và ") + off.at(-1);

// 95 -> "2 minutes", and so on, in words a person would use.
function long(seconds) {
  const s = Math.round(seconds);
  if (s < 60) return say(`${s} second${s === 1 ? "" : "s"}`, `${s} giây`);
  const m = Math.round(s / 60);
  if (m < 90) return say(`${m} minute${m === 1 ? "" : "s"}`, `${m} phút`);
  const h = (s / 3600).toFixed(1).replace(/\.0$/, "");
  return say(`${h} hours`, `${h.replace(".", ",")} giờ`);
}

let touched = false;
function tell() {
  const on = nets.filter((n) => n.on && n.speed);
  const sum = on.reduce((a, n) => a + n.speed, 0);
  total.textContent = sum;
  // Bandwidth, taken at its word: the headings are as wide as what is coming in.
  root.style.setProperty("--wide", (62 + 42 * Math.min(1, Math.sqrt(sum / 660))).toFixed(1) + "%");
  for (const button of document.querySelectorAll("button[data-net]")) {
    const net = nets[button.dataset.net];
    button.setAttribute("aria-pressed", String(!net.on));
    button.querySelector(".speed").textContent = net.on ? `${net.speed} Mb/s` : say("cut off", "đã ngắt");
  }
  const off = nets.filter((n) => !n.on).map((n) => n.name[lang()]);
  if (touched) {
    hint.textContent = off.length
      ? say(`${names(off)} cut off. The file keeps coming.`, `Đã ngắt ${names(off)}. File vẫn về.`)
      : say("All three are running again.", "Cả ba mạng lại cùng chạy.");
  }
  const gb = +size.value;
  document.querySelector('output[for="size"]').textContent = `${gb} GB`;
  for (const net of nets) document.querySelector(`output[for="tap-${net.id}"]`).textContent = `${net.speed} Mb/s`;
  const best = Math.max(...on.map((n) => n.speed));
  const bits = gb * 8000;
  result.textContent = !sum
    ? say("With nothing running, nothing arrives.", "Không mạng nào chạy thì không gì về.")
    : on.length < 2
      ? say(`${gb} GB arrives in ${long(bits / sum)}.`, `${gb} GB về trong ${long(bits / sum)}.`)
      : say(`${gb} GB arrives in ${long(bits / sum)}. Through the fastest one alone it takes ${long(bits / best)}.`, `${gb} GB về trong ${long(bits / sum)}. Chỉ qua mạng nhanh nhất thì mất ${long(bits / best)}.`);
}
changed(tell);
onLang(tell);

for (const button of document.querySelectorAll("button[data-net]")) {
  button.addEventListener("click", () => {
    touched = true;
    if (!cut(+button.dataset.net)) hint.textContent = say("One has to stay, or nothing arrives.", "Phải còn lại một mạng, không thì chẳng gì về.");
  });
}
const fill = (input) => input.parentElement.style.setProperty("--at", (input.value - input.min) / (input.max - input.min));
for (const input of document.querySelectorAll(".row input")) {
  fill(input);
  input.addEventListener("input", () => {
    fill(input);
    if (input === size) tell(); else setSpeed(+input.dataset.net, +input.value);
  });
}

// What the moving lines report back: how full the file is, which narrow place is on, how much of the photograph shows.
const places = [...document.querySelectorAll(".places li")];
const shares = [...document.querySelectorAll(".share")];
const full = $("full"), photo = document.querySelector("img[data-photo]");
let last = "", lastPlace = -1;
flow(({ scene, place, reveal, file }) => {
  if (scene === 2 && file.data) {
    const now = Math.floor(file.done * 100) + "%";
    if (now !== last) {
      last = now;
      full.textContent = now;
      shares.forEach((el, n) => { el.textContent = Math.round(file.share(n) * 100) + "%"; });
    }
  }
  if (place !== lastPlace) { lastPlace = place; places.forEach((li, i) => li.classList.toggle("now", i === place)); }
  if (scene === 6) photo.style.opacity = reveal >= 1 ? 1 : 0;
});

// The race. Both bars grow at the same rate, one second of bar for one second of your time.
{
  const lanes = [...document.querySelectorAll(".lane")].map((el) => ({ bar: el.querySelector("i"), clock: el.querySelector("output"), time: +el.dataset.time }));
  const slowest = Math.max(...lanes.map((l) => l.time));
  const button = $("again");
  const show = (t) => lanes.forEach((l) => {
    const now = Math.min(t, l.time);
    l.bar.style.transform = `scaleX(${now / slowest})`;
    l.clock.textContent = say(now.toFixed(2), now.toFixed(2).replace(".", ",")) + " s";
  });
  let run = 0, at = slowest;
  const race = () => {
    const mine = ++run, start = performance.now();
    const tick = (now) => {
      if (mine !== run) return;
      at = Math.max(0, (now - start) / 1000);
      show(at);
      if (at < slowest) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  };
  onLang(() => show(at));
  button.addEventListener("click", race);
  if (!still.matches) {
    const seen = new IntersectionObserver(([entry]) => { if (entry.isIntersecting) { seen.disconnect(); race(); } }, { threshold: 0.6 });
    seen.observe(document.querySelector(".lanes"));
  }
}

const film = $("film");
if (!still.matches) {
  // The window lies on the stream and stands up as you reach it.
  const frame = film.closest(".film");
  const stand = () => {
    const r = frame.getBoundingClientRect();
    if (r.top > innerHeight * 1.4 || r.bottom < 0) return;
    const left = Math.min(1, Math.max(0, (r.top - innerHeight * 0.16) / (innerHeight * 0.8)));
    film.style.transform = left ? `perspective(1500px) rotateX(${(left * 52).toFixed(2)}deg) scale(${(1 - left * 0.1).toFixed(3)})` : "none";
  };
  addEventListener("scroll", () => requestAnimationFrame(stand), { passive: true });
  stand();
  new IntersectionObserver(([entry]) => { if (entry.isIntersecting) film.play().catch(() => {}); else film.pause(); }, { threshold: 0.3 }).observe(film);
}

// It plays like a picture that moves; a click holds it still.
film.addEventListener("click", () => { if (film.paused) film.play().catch(() => {}); else film.pause(); });

// This is a Windows program: say so on a Mac or a Linux machine, before anyone pastes the line there.
const agent = navigator.userAgent, phone = /Android|iPhone|iPad/.test(agent) || (/Mac/.test(agent) && navigator.maxTouchPoints > 1);
const other = phone ? "" : /Mac/.test(agent) ? "Mac" : /Win/.test(agent) ? "" : /Linux|X11/.test(agent) ? "Linux" : "";
onLang(() => {
  if (phone) $("how").textContent = say("One command installs it on your Windows PC. 2.6 MB, free, open source.", "Một dòng lệnh là cài xong trên máy Windows. 2,6 MB, miễn phí, mã nguồn mở.");
  else if (other) $("how").textContent = say(`You're on ${other === "Mac" ? "a Mac" : "Linux"}. Confluo runs on Windows 10 and 11: install it there.`, `Bạn đang dùng ${other}. Confluo chạy trên Windows 10 và 11, hãy cài nó ở đó.`);
});

for (const copy of document.querySelectorAll(".copy")) {
  const line = copy.previousElementSibling;
  let copied = 0;
  const label = () => { copy.textContent = copied ? say("Copied", "Đã chép") : say("Copy", "Sao chép"); };
  onLang(label);
  copy.addEventListener("click", async () => {
    try { await navigator.clipboard.writeText(line.textContent); } catch { getSelection().selectAllChildren(line); return; }
    clearTimeout(copied);
    copied = setTimeout(() => { copied = 0; label(); }, 1800);
    label();
  });
}

// On a phone: hand the address over to the computer that will run it.
$("share").addEventListener("click", async () => {
  const url = "https://confluo.nhaajt.com/", shared = $("shared");
  try {
    if (navigator.share) await navigator.share({ title: "Confluo", url });
    else { await navigator.clipboard.writeText(url); shared.textContent = say("Link copied.", "Đã chép link."); }
  } catch (error) {
    if (error.name !== "AbortError") shared.textContent = "confluo.nhaajt.com";
  }
});

// Headings open from narrow to their width, and what follows slides in behind them.
// Nothing is ever hidden, so the page reads the same if this never runs.
if (!still.matches) {
  const open = new IntersectionObserver((entries) => {
    for (const entry of entries) if (entry.isIntersecting) { entry.target.classList.add("open"); open.unobserve(entry.target); }
  }, { rootMargin: "0px 0px -2% 0px" });
  document.querySelectorAll("main h1, main h2, main h3, .head p, .text p, .lane, .shot, tbody tr, .faq details, .install p:not(.giant, footer p), .command").forEach((el) => {
    el.classList.add("shut");
    open.observe(el);
  });
}
