// The only place that talks to the Rust side.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type Status = "queued" | "running" | "paused" | "completed" | "failed";
export type Phase = "probing" | "downloading" | "retrying" | "waiting_for_network" | "verifying";
export type Verdict =
  | "network"
  | "server_per_connection"
  | "server_refusing"
  | "server_single_stream"
  | "disk"
  | "user_limit";

export interface RouteSnapshot {
  id: string;
  label: string;
  bytes: number;
  rate: number;
  connections: number;
  target: number;
  health: "active" | "idle" | "retrying";
  error: string | null;
}

export interface Snapshot {
  phase: Phase;
  file_name: string;
  size: number | null;
  done: number;
  rate: number;
  eta_secs: number | null;
  connections: number;
  routes: RouteSnapshot[];
  map: number[];
  verdict: Verdict;
  shared_uplink: boolean;
  resumable: boolean;
  sources: number;
  steals: number;
  flush_ms: number;
  notes: string[];
  /** Another link that may be the same file is ready; nothing proves it. */
  other_link: boolean;
  read_by: string | null;
}

export interface Item {
  id: number;
  urls: string[];
  dir: string;
  file_name: string;
  status: Status;
  error: string | null;
  path: string | null;
  size: number | null;
  done: number;
  added_at: number;
  finished_at: number | null;
  snapshot: Snapshot | null;
  kept: string | null;
  proof: { findings: { kind: string; text: string }[] };
}

export type Networks = { mode: "auto" } | { mode: "system" } | { mode: "only"; names: string[] };

export interface Settings {
  download_dir: string;
  max_concurrent: number;
  connections_per_network: number;
  speed_limit: number;
  network_limits: Record<string, number>;
  networks: Networks;
  allow_metered: string[];
  proxy: ProxySettings;
  proof_lookups: boolean;
  post_quantum_only: boolean;
  own_dns: boolean;
  minisign_pins: { host: string; key: string }[];
}

export interface ProxySettings {
  mode: "system" | "off" | "manual";
  url: string;
  sealed_password: string | null;
}

export interface NewDownload {
  urls: string[];
  dir?: string;
  file_name?: string;
  headers?: [string, string][];
  checksum?: string;
  minisign_key?: string;
  paused?: boolean;
}

export interface Interface {
  name: string;
  label: string;
  description: string;
  medium: string;
  up: boolean;
  has_gateway: boolean;
  link_bps: number;
  addrs: string[];
  key: string;
  network: string | null;
  metered: string | null;
}

export interface Route {
  id: string;
  label: string;
  bound: boolean;
}

export interface BridgeInfo {
  port: number | null;
  token: string;
  autostart: boolean;
}

export interface HandNetwork {
  label: string;
  ip: string;
  ticked: boolean;
  /** Why it is not ticked, as a word the window has words for. */
  note: "tunnel" | "virtual" | "public_address" | "public_network" | null;
  /** Windows calls this network public. */
  public: boolean;
}

export interface HandNotice {
  code: "program" | "hidden" | "unlooked";
  claim: string;
  kind: string;
  ending: string;
  /** The same in English. */
  sentence: string;
}

export interface HandView {
  role: "" | "send" | "receive";
  phase: "" | "idle" | "connecting" | "waiting" | "asking" | "running" | "done" | "failed";
  name: string;
  size: number;
  done: number;
  code: string;
  listening: string[];
  /** Names of the listening networks that Windows calls public. */
  warnings: string[];
  from: string | null;
  seconds_left: number;
  lanes: { network: string; bytes: number; alive: boolean }[];
  check: string;
  /** What the name says the file is: picture, document, archive, film, sound, text. */
  claims: string | null;
  notices: HandNotice[];
  free: number | null;
  message: string;
  /** Why a send ended, as a code the window has words for; empty when `message` says it. */
  reason: string;
  saved: boolean;
}

export const api = {
  list: () => invoke<Item[]>("list"),
  add: (n: NewDownload) => invoke<number>("add", { new: n }),
  pause: (id: number) => invoke<void>("pause", { id }),
  otherLink: (id: number) => invoke<void>("other_link", { id }),
  resume: (id: number) => invoke<void>("resume", { id }),
  remove: (id: number, deleteFile: boolean) => invoke<void>("remove", { id, deleteFile }),
  moveTo: (id: number, index: number) => invoke<void>("move_to", { id, index }),
  fetchAgain: (id: number) => invoke<void>("fetch_again", { id }),
  clearCompleted: () => invoke<void>("clear_completed"),
  getSettings: () => invoke<Settings>("get_settings"),
  setSettings: (settings: Settings) => invoke<void>("set_settings", { settings }),
  interfaces: () => invoke<Interface[]>("interfaces"),
  routes: () => invoke<Route[]>("routes"),
  bridge: () => invoke<BridgeInfo>("bridge"),
  setBridgeAutostart: (autostart: boolean) => invoke<void>("set_bridge_autostart", { autostart }),
  reveal: (id: number) => invoke<void>("reveal", { id }),
  handNetworks: () => invoke<HandNetwork[]>("hand_networks"),
  handView: () => invoke<HandView>("hand_view"),
  handSend: (path: string, on: string[]) => invoke<void>("hand_send", { path, on }),
  handReceive: (code: string, on: string[]) => invoke<void>("hand_receive", { code, on }),
  handAnswer: (accept: boolean) => invoke<void>("hand_answer", { accept }),
  handStop: () => invoke<void>("hand_stop"),
  handClear: () => invoke<void>("hand_clear"),
  handReveal: () => invoke<void>("hand_reveal"),
};

export function onHand(handle: (v: HandView) => void): Promise<UnlistenFn> {
  return listen<HandView>("confluo://hand", (e) => handle(e.payload));
}

export function onEvents(handlers: {
  item: (i: Item) => void;
  removed: (id: number) => void;
  settings: (s: Settings) => void;
  resync: () => void;
}): Promise<UnlistenFn[]> {
  return Promise.all([
    listen<Item>("confluo://item", (e) => handlers.item(e.payload)),
    listen<number>("confluo://removed", (e) => handlers.removed(e.payload)),
    listen<Settings>("confluo://settings", (e) => handlers.settings(e.payload)),
    listen("confluo://resync", () => handlers.resync()),
  ]);
}
