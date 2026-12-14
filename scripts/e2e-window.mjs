// The real window, end to end, over its debugging port, with its own state folder:
// add a download, pause it, resume it, kill the program in the middle, start it again,
// let it finish, compare every byte with what the server serves.
//
//   node scripts/e2e-window.mjs <app.exe> <confluo-testsrv.exe> <work-folder>
//
// The work folder holds the app's state, the web view's profile and the downloaded
// file; nothing of an installed Confluo is read or touched. The browser link uses a
// port of its own (CONFLUO_BRIDGE_PORTS), the page is reached on 127.0.0.1 only.
import { spawn, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const [appExe, srvExe, work] = process.argv.slice(2);
if (!appExe || !srvExe || !work) throw new Error("usage: e2e-window.mjs <app.exe> <testsrv.exe> <work-folder>");
const SRV = "127.0.0.1:8731", DEBUG = 9471, BRIDGE = "47893";
const SIZE = 192 * 1048576;
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
for (const d of ["state", "files", "profile"]) fs.mkdirSync(path.join(work, d), { recursive: true });
const state = path.resolve(work, "state"), files = path.resolve(work, "files");
for (const f of fs.readdirSync(state)) fs.rmSync(path.join(state, f), { force: true, recursive: true });
for (const f of fs.readdirSync(files)) fs.rmSync(path.join(files, f), { force: true, recursive: true });

const started = [];
const stop = (p) => { try { execFileSync("taskkill", ["/PID", String(p.pid), "/T", "/F"], { stdio: "ignore" }); } catch {} };
let failed = false;
const check = (ok, what) => { console.log(ok ? "ok  " : "FAIL", what); if (!ok) failed = true; };

const srv = spawn(srvExe, ["--bind", SRV, "--size", String(SIZE), "--seed", "9", "--rate-conn", "700k"], { stdio: "ignore" });
started.push(srv);

function launch() {
  const app = spawn(appExe, [], {
    stdio: "ignore",
    env: {
      ...process.env,
      CONFLUO_STATE_DIR: state,
      CONFLUO_BRIDGE_PORTS: BRIDGE,
      WEBVIEW2_USER_DATA_FOLDER: path.resolve(work, "profile"),
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${DEBUG} --remote-debugging-address=127.0.0.1 --remote-allow-origins=http://127.0.0.1:${DEBUG}`,
    },
  });
  started.push(app);
  return app;
}

async function page() {
  for (let i = 0; i < 100; i++) {
    const list = await fetch(`http://127.0.0.1:${DEBUG}/json`).then((r) => r.json()).catch(() => []);
    const t = list.find((x) => x.type === "page" && !x.url.startsWith("devtools:") && x.url !== "about:blank");
    if (process.env.E2E_DEBUG) console.log("targets", JSON.stringify(list.map((x) => [x.type, x.url, x.title])));
    if (t) {
      const ws = new WebSocket(t.webSocketDebuggerUrl);
      await new Promise((r, j) => { ws.onopen = r; ws.onerror = j; });
      let id = 0; const pending = new Map();
      ws.onmessage = (m) => { const d = JSON.parse(m.data); pending.get(d.id)?.(d); pending.delete(d.id); };
      const js = (expression) => new Promise((r) => { pending.set(++id, r); ws.send(JSON.stringify({ id, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true } })); }).then((d) => d.result?.result?.value);
      for (let k = 0; k < 100 && !(await js('!!document.querySelector("#root")?.children.length')); k++) await wait(100);
      return { js, close: () => ws.close() };
    }
    await wait(200);
  }
  throw new Error("the window did not open its debugging port");
}
const invoke = (p, cmd, args) => p.js(`window.__TAURI_INTERNALS__.invoke(${JSON.stringify(cmd)}, ${JSON.stringify(args ?? {})}).then((v) => JSON.stringify(v ?? null))`).then((v) => JSON.parse(v));
const items = (p) => invoke(p, "list");
const until = async (what, f, ms = 60000) => { const end = Date.now() + ms; for (;;) { const v = await f(); if (v) return v; if (Date.now() > end) throw new Error("timed out: " + what); await wait(250); } };
const clickButton = (p, text) => p.js(`(() => { const b = [...document.querySelectorAll("button")].find((x) => x.textContent.trim() === ${JSON.stringify(text)}); if (!b) return false; b.click(); return true; })()`);

try {
  await wait(1000);
  let app = launch();
  let p = await page();
  const title = await p.js("document.title");
  check(title === "Confluo", `the window opened with its own state folder (title ${JSON.stringify(title)})`);
  // Never drive a window that is not ours (another program may hold a debugging port).
  if (title !== "Confluo") throw new Error("the debugging port answered for a different window; nothing was sent to it");

  // Add through the real command, as the field and the browser link do.
  await invoke(p, "add", { new: { urls: [`http://${SRV}/file`], dir: files, file_name: "e2e.bin" } });
  await until("the file shows in the window", () => p.js('!!document.querySelector(".file")'));
  const moving = await until("bytes arrive", async () => (await items(p))[0]?.done > 4 * 1048576 && (await items(p))[0]);
  check(moving.status === "running", `download running (${(moving.done / 1048576).toFixed(1)} MiB)`);

  // Pause and resume with the window's own buttons.
  check(await clickButton(p, "Pause"), "the Pause button exists");
  await until("paused", async () => (await items(p))[0]?.status === "paused");
  const at = (await items(p))[0].done;
  await wait(1500);
  check((await items(p))[0].done - at < 2 * 1048576, "nothing is fetched while paused");
  check(await clickButton(p, "Resume"), "the Resume button exists");
  await until("running again", async () => (await items(p))[0]?.status === "running");

  // The networks: on a PC with one network its band cannot be switched off.
  const cuttable = await p.js('document.querySelectorAll(".net button[role=switch]").length');
  console.log(cuttable ? `cut: ${cuttable} switchable network(s)` : "cut: not applicable here (one network, its band is not switchable)");

  // Kill the program in the middle, no goodbye.
  await until("more bytes", async () => (await items(p))[0]?.done > 24 * 1048576);
  const before = (await items(p))[0].done;
  p.close(); stop(app); await wait(1500);
  const part = fs.readdirSync(files).filter((f) => f.startsWith("e2e.bin"));
  check(part.some((f) => f.endsWith(".confluo")), `killed at ${(before / 1048576).toFixed(0)} MiB, the part file is on disk: ${part.join(", ")}`);

  // Start it again on the same state: the list is back, the progress is kept.
  app = launch(); p = await page();
  const back = await until("the list is back", async () => (await items(p))[0]);
  check(back.file_name === "e2e.bin" && back.done > 0, `after the restart: ${back.status}, ${(back.done / 1048576).toFixed(0)} MiB kept`);
  if (back.status !== "running" && back.status !== "completed") await invoke(p, "resume", { id: back.id });
  const done = await until("finished", async () => (await items(p))[0]?.status === "completed" && (await items(p))[0], 300000);
  check(done.size === SIZE, "completed at the full size");

  // Every byte against what the server serves.
  const want = createHash("sha256");
  const res = await fetch(`http://${SRV}/file`);
  for await (const chunk of res.body) want.update(chunk);
  const got = createHash("sha256").update(fs.readFileSync(path.join(files, "e2e.bin"))).digest("hex");
  check(got === want.digest("hex"), `file equals the server's bytes (sha256 ${got.slice(0, 16)}...)`);
  check(!fs.readdirSync(files).some((f) => f.endsWith(".confluo") || f.endsWith("-journal")), "no part or journal file is left");
  p.close();
} catch (e) {
  console.log("FAIL", e.message); failed = true;
} finally {
  for (const p of started) stop(p);
}
process.exit(failed ? 1 : 0);
