// What the window can do: the field's links and commands, and the buttons.

import { createSignal } from "solid-js";
import { api, type Item, type Settings } from "./api";
import { parseLinks, parseRate, rate } from "./format";
import { interfaces, items, type Net, nets, refreshNetwork, settings, setTheme, theme } from "./store";

export const [setupOpen, setSetupOpen] = createSignal(false);
export const [message, setMessage] = createSignal<{ text: string; bad: boolean } | null>(null);

let quiet = 0;
export function say(text: string, bad = false) {
  setMessage({ text, bad });
  clearTimeout(quiet);
  // an answer has been read after a while; a problem stays until the next answer
  if (!bad) quiet = window.setTimeout(() => setMessage(null), 9000);
}

const tell = (e: unknown) => say(String(e), true);

export async function addLinks(text: string): Promise<boolean> {
  const groups = parseLinks(text);
  if (!groups.length) return false;
  let added = 0;
  for (const urls of groups) {
    try {
      await api.add({ urls });
      added++;
    } catch (e) {
      tell(e);
    }
  }
  if (added > 1) say(`Added ${added} downloads.`);
  return true;
}

export async function saveSettings(change: Partial<Settings>) {
  const current = settings();
  if (!current) return;
  try {
    await api.setSettings({ ...current, ...change });
  } catch (e) {
    tell(e);
  }
}

export function toggle(item: Item) {
  if (item.status === "running" || item.status === "queued") void api.pause(item.id).catch(tell);
  else if (item.status === "paused" || item.status === "failed") void api.resume(item.id).catch(tell);
}

export function pauseAll() {
  for (const it of items) if (it.status === "running" || it.status === "queued") void api.pause(it.id);
}

export function resumeAll() {
  for (const it of items) if (it.status === "paused" || it.status === "failed") void api.resume(it.id);
}

export async function clearFinished() {
  await api.clearCompleted().catch(tell);
  say("The finished ones are off the list. The files stay where they are.");
}

/// Cuts a network off or lets it back in. The last one stays.
export async function cut(net: Net) {
  if (net.metered && net.key) {
    const rest = (settings()?.allow_metered ?? []).filter((k) => k !== net.key);
    await saveSettings({ allow_metered: [...rest, net.key] });
    return refreshNetwork().catch(() => {});
  }
  const on = nets().filter((n) => n.on && n.cuttable).map((n) => n.id);
  const next = net.on ? on.filter((id) => id !== net.id) : [...on, net.id];
  if (!next.length) return say(`${net.label} is the last one carrying anything, so it stays.`, true);
  const all = interfaces().filter((i) => i.up && i.has_gateway && i.addrs.length > 0);
  await saveSettings({ networks: all.every((i) => next.includes(i.name)) ? { mode: "auto" } : { mode: "only", names: next } });
  await refreshNetwork().catch(() => {});
}

export async function limitNet(id: string, limit: number) {
  const limits = { ...settings()?.network_limits };
  if (limit) limits[id] = limit;
  else delete limits[id];
  await saveSettings({ network_limits: limits });
}

const HELP =
  "Paste links, one a line; a file with mirrors as link | mirror. Or type: pause all, resume all, clear, limit 2m, limit off, light, dark, setup.";

/// Runs what was typed into the field. False when it made no sense, so the text can stay.
export async function run(raw: string): Promise<boolean> {
  const text = raw.trim();
  if (!text) return true;
  if (await addLinks(text)) return true;
  const [cmd, ...rest] = text.toLowerCase().split(/\s+/);
  const arg = rest.join(" ");
  switch (cmd) {
    case "help":
    case "?":
      setMessage({ text: HELP, bad: false });
      clearTimeout(quiet);
      return true;
    case "pause":
      pauseAll();
      return true;
    case "resume":
    case "start":
      resumeAll();
      return true;
    case "clear":
      await clearFinished();
      return true;
    case "limit": {
      const r = parseRate(arg);
      if (r == null) {
        say("Type limit 500k, limit 2m or limit off.", true);
        return false;
      }
      await saveSettings({ speed_limit: r });
      say(r ? `Everything together stays under ${rate(r)}.` : "No speed limit any more.");
      return true;
    }
    case "theme":
    case "light":
    case "dark": {
      const to = cmd === "theme" ? arg : cmd;
      setTheme(to === "light" || to === "dark" ? to : theme() === "dark" ? "light" : "dark");
      return true;
    }
    case "setup":
    case "settings":
      setSetupOpen(true);
      return true;
    default:
      say("That is not a link. Type help to see what else works here.", true);
      return false;
  }
}
