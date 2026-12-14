// Application state. One store, updated by events from the engine.

import { createMemo, createSignal } from "solid-js";
import { createStore, produce, reconcile } from "solid-js/store";
import { api, onEvents, type BridgeInfo, type Interface, type Item, type Route, type Settings } from "./api";

export interface Sample {
  t: number;
  total: number;
  routes: Record<string, number>;
}

const HISTORY = 240; // one minute at four samples a second

export const [items, setItems] = createStore<Item[]>([]);
export const [settings, setSettings] = createSignal<Settings | null>(null);
export const [routes, setRoutes] = createSignal<Route[]>([]);
export const [interfaces, setInterfaces] = createSignal<Interface[]>([]);
export const [bridge, setBridge] = createSignal<BridgeInfo | null>(null);
/// The download that is unfolded.
export const [opened, setOpened] = createSignal<number | null>(null);
/// Bumped whenever a history buffer changes, so canvases know to redraw.
export const [tick, setTick] = createSignal(0);

const history = new Map<number, Sample[]>();
/// What each network carried of a file, kept after it is finished for as long as the window is open.
const carried = new Map<number, Record<string, number>>();

export function carriedBy(id: number): Record<string, number> {
  return carried.get(id) ?? {};
}

export function samples(id: number): Sample[] {
  return history.get(id) ?? [];
}

function record(item: Item) {
  const snap = item.snapshot;
  if (snap?.routes.length) carried.set(item.id, Object.fromEntries(snap.routes.map((r) => [r.id, r.bytes])));
  if (!snap || item.status !== "running") {
    if (item.status !== "running" && item.status !== "paused") history.delete(item.id);
    return;
  }
  let buf = history.get(item.id);
  if (!buf) {
    buf = [];
    history.set(item.id, buf);
  }
  const per: Record<string, number> = {};
  for (const r of snap.routes) per[r.id] = r.rate;
  buf.push({ t: performance.now(), total: snap.rate, routes: per });
  if (buf.length > HISTORY) buf.splice(0, buf.length - HISTORY);
  setTick((n) => n + 1);
}

// Ids are never reused, so an update that arrives after its row was removed is stale.
const gone = new Set<number>();

function upsert(item: Item) {
  if (gone.has(item.id)) return;
  record(item);
  const i = items.findIndex((x) => x.id === item.id);
  if (i < 0) setItems(items.length, item);
  else setItems(i, reconcile(item));
}

async function loadList() {
  // A list read before a removal may arrive after it.
  const list = (await api.list()).filter((i) => !gone.has(i.id));
  for (const item of list) record(item);
  setItems(reconcile(list));
}

export async function refreshNetwork() {
  const [r, i] = await Promise.all([api.routes(), api.interfaces()]);
  setRoutes(r);
  setInterfaces(i);
}

export async function init() {
  await onEvents({
    item: upsert,
    removed: (id) => {
      gone.add(id);
      history.delete(id);
      carried.delete(id);
      setItems(produce((list) => {
        const i = list.findIndex((x) => x.id === id);
        if (i >= 0) list.splice(i, 1);
      }));
      if (opened() === id) setOpened(null);
    },
    settings: (s) => {
      setSettings(s);
      refreshNetwork().catch(() => {});
    },
    resync: () => void loadList(),
  });
  const [s, b] = await Promise.all([api.getSettings(), api.bridge()]);
  setSettings(s);
  setBridge(b);
  await Promise.all([loadList(), refreshNetwork()]);
  // Interfaces come and go; a slow poll keeps the footer honest without events.
  // A poll that fails (the machine is busy waking up, say) keeps the last answer.
  setInterval(() => refreshNetwork().catch(() => {}), 5000);
}

/// A network the window shows: one that is in use, or one that could be.
export interface Net {
  id: string;
  label: string;
  on: boolean;
  /// It can be switched off and on by hand.
  cuttable: boolean;
  /// How fast its cable or radio is, in bits a second; 0 when unknown.
  link: number;
  /// Why it is kept out of automatic mode ("mobile data"), until it is let in.
  metered?: string;
  /// What the setting remembers it by.
  key?: string;
}

export const nets = createMemo<Net[]>(() => {
  const used = routes();
  const ways = interfaces().filter((i) => i.up && i.has_gateway && i.addrs.length > 0);
  // while the system decides the way (one network, or a VPN), there is nothing to switch
  // networks that cost per use are kept out until they are let in
  const kept = (): Net[] =>
    interfaces()
      .filter((i) => i.up && i.has_gateway && i.addrs.length > 0 && i.metered && !used.some((r) => r.id === i.name))
      .map((i) => ({ id: i.name, label: i.label, on: false, cuttable: true, link: i.link_bps, metered: i.metered!, key: i.key }));
  if (settings()?.networks.mode !== "only" && !used.some((r) => r.bound))
    return [...used.map((r) => ({ id: r.id, label: ways.length === 1 ? ways[0]!.label : r.label, on: true, cuttable: false, link: ways.length === 1 ? ways[0]!.link_bps : 0 })), ...kept()].slice(0, 6);
  const out: Net[] = ways.filter((i) => !(i.metered && !used.some((r) => r.id === i.name))).map((i) => ({ id: i.name, label: i.label, on: used.some((r) => r.id === i.name), cuttable: true, link: i.link_bps }));
  for (const r of used) if (!out.some((n) => n.id === r.id)) out.push({ id: r.id, label: r.label, on: true, cuttable: r.bound, link: 0 });
  return [...out, ...kept()].slice(0, 6);
}, [], { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) });

/// What a network is bringing in now, over all downloads.
export function netRate(id: string): { rate: number; links: number; retrying: boolean } {
  let [rate, links, retrying] = [0, 0, false];
  for (const it of items) {
    if (it.status !== "running") continue;
    for (const r of it.snapshot?.routes ?? []) {
      if (r.id !== id) continue;
      rate += r.rate;
      links += r.connections;
      retrying ||= r.health === "retrying";
    }
  }
  return { rate, links, retrying };
}

export function totalRate(): number {
  let sum = 0;
  for (const it of items) if (it.status === "running" && it.snapshot) sum += it.snapshot.rate;
  return sum;
}

export function count(status: Item["status"]): number {
  let n = 0;
  for (const it of items) if (it.status === status) n++;
  return n;
}

// ---- Look and feel, kept in localStorage (applied before first paint by theme-init.js). ----

function stored(key: string, fallback: string): string {
  try {
    return localStorage.getItem(key) ?? fallback;
  } catch {
    return fallback;
  }
}

function store(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* not persisted, still applied */
  }
}

export const [theme, setThemeSignal] = createSignal<"dark" | "light">(
  stored("confluo.theme", "dark") === "light" ? "light" : "dark",
);
export const [reducedMotion, setReducedSignal] = createSignal(stored("confluo.motion", "") === "reduced");

export function setTheme(t: "dark" | "light") {
  document.documentElement.dataset.theme = t;
  store("confluo.theme", t);
  setThemeSignal(t);
  setTick((n) => n + 1);
}

export function setReducedMotion(on: boolean) {
  if (on) document.documentElement.dataset.motion = "reduced";
  else delete document.documentElement.dataset.motion;
  store("confluo.motion", on ? "reduced" : "");
  setReducedSignal(on);
}
