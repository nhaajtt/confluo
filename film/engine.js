// A made-up engine for the film: the window is the app's own, the networks and files are not.
// It answers the same calls as src-tauri and sends the same events.
const MB = 1048576;
const copy = (x) => structuredClone(x);
const hear = {};
const emit = (name, payload) => (hear[name] ?? []).forEach((f) => f({ payload: copy(payload) }));

const NETS = [
  { name: "eth0", label: "Ethernet", mb: 58, now: 0, link: 1e9 },
  { name: "wlan0", label: "Wi-Fi", mb: 27, now: 0, link: 866e6 },
  { name: "usb0", label: "Phone", mb: 12, now: 0, link: 300e6 },
];
const SIZES = { "coast-from-above.mov": 1850, "field-recordings.zip": 700 };
const PARTS = 24;

let settings = {
  download_dir: "C:\\Users\\sam\\Downloads",
  max_concurrent: 3,
  connections_per_network: 16,
  speed_limit: 0,
  network_limits: {},
  networks: { mode: "auto" },
};
if (window.__LIGHT) localStorage.setItem("confluo.theme", "light");
else localStorage.removeItem("confluo.theme");

const items = [];
const on = (n) => settings.networks.mode !== "only" || settings.networks.names.includes(n.name);
let seed = 11;
const rnd = () => (seed = (seed * 16807) % 2147483647) / 2147483647;

function make(url) {
  const name = url.split("/").pop();
  return {
    id: items.length + 1,
    urls: [url],
    dir: settings.download_dir,
    file_name: name,
    status: "running",
    error: null,
    path: null,
    size: (SIZES[name] ?? 500) * MB,
    done: 0,
    added_at: Math.floor(Date.now() / 1000),
    finished_at: null,
    snapshot: null,
    live: { age: 0, cells: new Float32Array(256), by: {}, parts: Array.from({ length: PARTS }, (_, i) => ({ at: (i / PARTS) * 256, end: ((i + 1) / PARTS) * 256 })) },
  };
}
const view = ({ live: _, ...it }) => it;

/// Writes the bytes into the parts; a part that is full takes half of the longest one left, as the real engine does.
function write(it, bytes) {
  const { parts, cells } = it.live;
  let left = (bytes / it.size) * 256;
  while (left > 1e-4) {
    const open = parts.filter((p) => p.end - p.at > 1e-3);
    if (!open.length) break;
    const share = left / open.length;
    for (const p of open) {
      let n = Math.min(share * (0.6 + rnd() * 0.8), p.end - p.at, left);
      left -= n;
      while (n > 1e-6) {
        const c = Math.min(255, Math.floor(p.at + 1e-6));
        const d = Math.min(n, c + 1 - p.at);
        if (d <= 1e-6) {
          p.at = c + 1;
          continue;
        }
        cells[c] = Math.min(1, cells[c] + d);
        p.at += d;
        n -= d;
      }
    }
    for (const p of parts) {
      if (p.end - p.at > 1e-3) continue;
      const long = parts.reduce((a, b) => (b.end - b.at > a.end - a.at ? b : a));
      if (long.end - long.at < 3) continue;
      const half = Math.ceil((long.at + long.end) / 2);
      [p.at, p.end, long.end] = [half, long.end, half];
    }
  }
}

let t = 0;
function step(dt) {
  t += dt;
  NETS.forEach((n, i) => {
    const cap = settings.network_limits[n.name];
    const want = on(n) ? Math.min(n.mb * MB * (1 + 0.035 * Math.sin(t * 1.7 + i * 2) + 0.02 * Math.sin(t * 5.1 + i)), cap || Infinity) : 0;
    n.now += (want - n.now) * Math.min(1, dt * (want < n.now ? 6 : 2.4));
  });
  const run = items.filter((i) => i.status === "running");
  for (const it of run) it.live.age += dt;
  const going = run.filter((i) => i.live.age > 0.7);
  const whole = going.reduce((a, i) => a + i.size, 0);
  for (const it of run) {
    const share = going.includes(it) ? it.size / whole : 0;
    const ramp = Math.min(1, Math.max(0, it.live.age - 0.7) / 1.4);
    const routes = NETS.filter(on).map((n) => {
      const rate = n.now * share * ramp;
      it.live.by[n.name] = (it.live.by[n.name] ?? 0) + rate * dt;
      return { id: n.name, label: n.label, bytes: it.live.by[n.name], rate, connections: share ? Math.max(4, Math.round(16 * share)) : 0, target: 16, health: "active", error: null };
    });
    const rate = routes.reduce((a, r) => a + r.rate, 0);
    const bytes = Math.min(rate * dt, it.size - it.done);
    it.done += bytes;
    write(it, bytes);
    if (it.size - it.done < 1) {
      Object.assign(it, { status: "completed", done: it.size, finished_at: Math.floor(Date.now() / 1000), snapshot: null, path: `${it.dir}\\${it.file_name}` });
      emit("confluo://item", view(it));
      continue;
    }
    it.snapshot = {
      phase: share ? "downloading" : "probing",
      file_name: it.file_name,
      size: it.size,
      done: it.done,
      rate,
      eta_secs: rate ? (it.size - it.done) / rate : null,
      connections: routes.reduce((a, r) => a + r.connections, 0),
      routes,
      map: [...it.live.cells].map((x) => Math.round(x * 255)),
      verdict: "network",
      shared_uplink: false,
      resumable: true,
      sources: 1,
      steals: 0,
      flush_ms: 2,
      notes: [],
    };
    emit("confluo://item", view(it));
  }
  if (!run.length) for (const n of NETS) n.now = 0;
}
setInterval(() => step(0.25), 250);

const api = {
  list: () => items.map(view),
  get_settings: () => settings,
  set_settings: ({ settings: s }) => {
    settings = copy(s);
    emit("confluo://settings", settings);
  },
  routes: () => NETS.filter(on).map((n) => ({ id: n.name, label: n.label, bound: true })),
  interfaces: () => NETS.map((n) => ({ name: n.name, label: n.label, description: "", medium: n.label, up: true, has_gateway: true, link_bps: n.link, addrs: ["192.0.2.1"] })),
  bridge: () => ({ port: 47800, token: "sample-code", autostart: true }),
  add: ({ new: n }) => {
    const it = make(n.urls[0]);
    items.push(it);
    emit("confluo://item", view(it));
    return it.id;
  },
  pause: ({ id }) => {
    const it = items.find((x) => x.id === id);
    it.status = "paused";
    emit("confluo://item", view(it));
  },
  resume: ({ id }) => {
    const it = items.find((x) => x.id === id);
    it.status = "running";
    emit("confluo://item", view(it));
  },
};
window.__engine = true;
export const invoke = async (name, args) => copy(api[name]?.(args) ?? null);
export const listen = async (name, f) => {
  (hear[name] ??= []).push(f);
  return () => {};
};
export const getCurrentWindow = () => ({ minimize() {}, toggleMaximize() {}, close() {} });
export const open = async () => null;
