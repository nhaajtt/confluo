// Films the app's window frame by frame in headless Chrome, with a made-up engine behind it (engine.js).
// Time only moves when a frame is asked for (clock.js), so the film is smooth on any computer.
//
//   node film/record.mjs film        site/media/current.mp4 and its poster, docs/demo.gif
//   node film/record.mjs pictures    site/pictures and docs, still pictures of the window
//   FILM_AT=3,8.5 node film/record.mjs film     only pictures of those seconds, in film/frames
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..");
const app = join(root, "app");
const from = (p) => import(pathToFileURL(join(app, "node_modules", p)));
const { createServer } = await from("vite/dist/node/index.js");
const { default: solid } = await from("vite-plugin-solid/dist/esm/index.mjs");

const [W, H, SCALE, FPS] = [1240, 800, 1.5, 60];
const work = mkdtempSync(join(tmpdir(), "confluo-film-"));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const engine = join(here, "engine.js");
const server = await createServer({
  configFile: false,
  root: app,
  logLevel: "error",
  cacheDir: join(app, "node_modules", ".vite-film"),
  plugins: [solid()],
  resolve: { alias: ["api/core", "api/event", "api/window", "plugin-dialog"].map((n) => ({ find: `@tauri-apps/${n}`, replacement: engine })) },
  server: { host: "127.0.0.1", port: 0, hmr: false, fs: { allow: [root] } },
});
await server.listen();

const chrome = [process.env.CHROME, "C:/Program Files/Google/Chrome/Application/chrome.exe", "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "/usr/bin/google-chrome"].find((p) => p && existsSync(p));
if (!chrome) throw new Error("Chrome was not found; set CHROME to its path");
const PORT = 9378;
const browser = spawn(chrome, ["--headless=new", `--remote-debugging-port=${PORT}`, "--remote-debugging-address=127.0.0.1", "--hide-scrollbars", "--ignore-gpu-blocklist", `--user-data-dir=${join(work, "profile")}`, "about:blank"], { stdio: "ignore" });
let target;
for (let i = 0; i < 60 && !target; i++) {
  await sleep(200);
  target = await fetch(`http://127.0.0.1:${PORT}/json/list`).then((r) => r.json()).then((l) => l.find((t) => t.type === "page")).catch(() => null);
}
if (!target) throw new Error("Chrome did not start");
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((r) => ws.addEventListener("open", r));
let id = 0;
const waiting = new Map();
ws.addEventListener("message", (e) => {
  const m = JSON.parse(e.data);
  if (m.method === "Runtime.exceptionThrown") console.error(m.params.exceptionDetails.exception?.description ?? m.params.exceptionDetails.text);
  waiting.get(m.id)?.(m);
  waiting.delete(m.id);
});
const send = (method, params = {}) =>
  new Promise((res, rej) => {
    waiting.set(++id, (m) => (m.error ? rej(new Error(`${method}: ${m.error.message}`)) : res(m.result)));
    ws.send(JSON.stringify({ id, method, params }));
  });
const js = async (expression) => {
  const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
  return r.result.value;
};
const shot = async (quality, clip) => Buffer.from((await send("Page.captureScreenshot", { format: "jpeg", quality, ...(clip ? { clip: { ...clip, scale: 1 } } : {}) })).data, "base64");

await send("Runtime.enable");
await send("Page.enable");
await send("Emulation.setFocusEmulationEnabled", { enabled: true });
await send("Emulation.setDeviceMetricsOverride", { width: W, height: H, deviceScaleFactor: SCALE, mobile: false });
const clock = readFileSync(join(here, "clock.js"), "utf8");
let script;
async function start(light) {
  if (script) await send("Page.removeScriptToEvaluateOnNewDocument", { identifier: script });
  script = (await send("Page.addScriptToEvaluateOnNewDocument", { source: `window.__LIGHT=${!!light};${clock}` })).identifier;
  for (let load = 0; load < 2; load++) {
    // twice, so the look the engine chose is the one the page starts with
    await send("Page.navigate", { url: `http://127.0.0.1:${server.httpServer.address().port}/` });
    for (let i = 0; i < 400; i++) {
      if (await js('!!window.__engine && !!document.querySelector(".net")').catch(() => false)) break;
      await js("window.__tick?.(16).then(() => 0)").catch(() => 0);
      await sleep(40);
    }
  }
  await js("document.fonts.ready.then(() => 0)");
}

// --- the hand
let [mx, my] = [760, 640];
async function at(x, y, down) {
  [mx, my] = [x, y];
  await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y, ...(down ? { button: "left", buttons: 1 } : {}) });
  await js(`(()=>{const h=document.querySelector('#hand');if(h)h.style.transform='translate(${x - 3}px,${y - 2}px)'})()`);
}
const showHand = () =>
  js(`document.body.insertAdjacentHTML('beforeend','<svg id="hand" width="25" height="30" viewBox="0 0 25 30" style="position:fixed;left:0;top:0;z-index:99;pointer-events:none"><path d="M3 2v21l5.2-4.6 3.5 8 3.7-1.6-3.5-7.8h7.1z" fill="#fff" stroke="#0c0d0e" stroke-width="1.6" stroke-linejoin="round"/></svg>');0`);

// --- time
const only = process.env.FILM_AT?.split(",").map(Number);
let n = 0;
let filming = true;
async function frame() {
  await js(`__tick(${1000 / FPS}).then(() => 0)`);
  if (!filming) return;
  const now = n / FPS;
  if (!only) writeFileSync(join(work, `${String(n).padStart(5, "0")}.jpg`), await shot(95));
  else if (only.some((t) => Math.abs(t - now) < 0.5 / FPS)) writeFileSync(join(here, "frames", `${now.toFixed(1)}.jpg`), await shot(80));
  n++;
}
const hold = async (s) => {
  for (let i = 0; i < Math.round(s * FPS); i++) await frame();
};
const ease = (t) => (t < 0.5 ? 4 * t ** 3 : 1 - (-2 * t + 2) ** 3 / 2);
async function move(x, y, s = 0.75, down = false) {
  const [a, b, steps] = [mx, my, Math.round(s * FPS)];
  for (let i = 1; i <= steps; i++) {
    const e = ease(i / steps);
    await at(a + (x - a) * e, b + (y - b) * e, down);
    await frame();
  }
}
const button = (type) => send("Input.dispatchMouseEvent", { type, x: mx, y: my, button: "left", clickCount: 1 });
async function click() {
  await button("mousePressed");
  await hold(0.07);
  await button("mouseReleased");
}
const box = (code) => js(`(()=>{const r=(${code}).getBoundingClientRect();return [r.x,r.y,r.width,r.height]})()`);
async function go(code, s, part = 0.5) {
  const [x, y, w, h] = await box(code);
  await move(x + Math.min(w * part, 90), y + h / 2, s);
  await hold(0.12);
  await click();
}
async function paste(text) {
  await send("Input.insertText", { text });
  await hold(0.75);
  for (const type of ["keyDown", "keyUp"]) await send("Input.dispatchKeyEvent", { type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, ...(type === "keyDown" ? { text: "\r" } : {}) });
}
const net = (i) => `document.querySelectorAll('.net .name')[${i}]`;
const LINKS = ["https://files.example.org/coast-from-above.mov", "https://files.example.org/field-recordings.zip"];
const ff = (...args) => {
  const r = spawnSync("ffmpeg", ["-v", "error", "-y", ...args], { stdio: "inherit" });
  if (r.status !== 0) throw new Error(`ffmpeg failed: ${args.join(" ")}`);
};

if (process.argv[2] === "film") {
  await start(false);
  await showHand();
  await at(mx, my);
  if (only) mkdirSync(join(here, "frames"), { recursive: true });
  filming = false;
  await hold(1);
  filming = true;
  await hold(0.7);
  // one link: three networks start to pull
  await go("document.querySelector('.field input')", 0.8, 0.2);
  await hold(0.2);
  await paste(LINKS[0]);
  await move(700, 610, 0.9);
  await hold(1.6);
  // a second one shares the current
  await go("document.querySelector('.field input')", 0.8, 0.2);
  await paste(LINKS[1]);
  await move(400, 470, 0.9);
  await hold(1.4);
  // Wi-Fi is cut off in the middle of it, then let back in
  await go(net(1), 0.8);
  await hold(0.2);
  await move(330, 560, 0.6);
  await hold(1.8);
  await go(net(1), 0.6);
  await move(400, 560, 0.6);
  await hold(1);
  // what is inside one file
  await go("document.querySelectorAll('.what')[0]", 0.8);
  await move(1010, 560, 0.8);
  await hold(1.8);
  await go("document.querySelectorAll('.what')[0]", 0.7);
  await move(760, 650, 0.8);
  // the fast one is held back
  const [x, y, w, h] = await (async () => {
    const [a, b] = await box(net(0));
    await move(a + 60, b + 20, 0.7);
    await hold(0.3);
    return box("document.querySelectorAll('.net')[0].querySelector('.valve input')");
  })();
  await move(x + w - 5, y + h / 2, 0.4);
  await button("mousePressed");
  await move(x + w * 0.62, y + h / 2, 0.9, true);
  await button("mouseReleased");
  await hold(2);
  await button("mousePressed");
  await move(x + w - 2, y + h / 2, 0.6, true);
  await button("mouseReleased");
  await move(420, 640, 0.8);
  // and both arrive
  for (let i = 0; i < 16 * FPS && !(await js("document.querySelectorAll('.completed').length===2")); i++) await frame();
  await hold(2.2);
  console.log(`${(n / FPS).toFixed(1)} s`);
} else {
  filming = false;
  const pictures = join(root, "site", "pictures");
  const docs = join(root, "docs");
  const keep = async (name, clip) => {
    const f = join(work, `${name}.jpg`);
    writeFileSync(f, await shot(97, clip));
    return f;
  };
  for (const light of [false, true]) {
    await start(light);
    await hold(0.6);
    for (const url of LINKS) {
      await js("document.querySelector('.field input').focus()");
      await paste(url);
      await hold(0.4);
    }
    await at(620, 700);
    await hold(5.5);
    const whole = await keep(light ? "light" : "dark");
    ff("-i", whole, "-vf", "scale=1240:-1:flags=lanczos", "-frames:v", "1", join(docs, light ? "app-light.png" : "app-dark.png"));
    if (light) {
      ff("-i", whole, "-c:v", "libwebp", "-quality", "86", join(pictures, "window-light.webp"));
      continue;
    }
    await js("document.querySelectorAll('.what')[0].click()");
    await hold(4);
    const [x, y, w] = await box("document.querySelector('.file')");
    const near = await keep("near", { x: x - 24, y: y - 14, width: w + 48, height: 515 });
    ff("-i", near, "-c:v", "libwebp", "-quality", "88", join(pictures, "one-file.webp"));
    ff("-i", near, "-frames:v", "1", join(docs, "one-file.png"));
  }
}
ws.close();
browser.kill();
await server.close();

if (process.argv[2] === "film" && !only) {
  const input = ["-framerate", String(FPS), "-i", join(work, "%05d.jpg")];
  const media = join(root, "site", "media");
  ff(...input, "-vf", "scale=1550:-2:flags=lanczos:in_range=pc:out_range=tv:in_color_matrix=bt601:out_color_matrix=bt709,format=yuv420p", "-c:v", "libx264", "-preset", "veryslow", "-crf", "29", "-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709", "-movflags", "+faststart", join(media, "current.mp4"));
  ff("-i", join(work, `${String(Math.round(15.2 * FPS)).padStart(5, "0")}.jpg`), "-vf", "scale=1550:-2:flags=lanczos", "-q:v", "4", join(media, "current.jpg"));
  ff("-t", "14", ...input, "-vf", "fps=8,scale=680:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=64:stats_mode=diff[p];[b][p]paletteuse=dither=none:diff_mode=rectangle", join(root, "docs", "demo.gif"));
}
await sleep(500);
rmSync(work, { recursive: true, force: true, maxRetries: 5 });
process.exit(0);
