// Everything that is set once: where files go, which networks, the browser, the look.

import { createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { open as pickFolder } from "@tauri-apps/plugin-dialog";
import { saveSettings, say, setSetupOpen } from "./actions";
import { api, type Networks } from "./api";
import { parseRate, rate } from "./format";
import { bridge, interfaces, reducedMotion, refreshNetwork, setBridge, setReducedMotion, settings, setTheme, theme } from "./store";
import { version } from "../package.json";

const FOCUSABLE = "button:not([disabled]), input:not([disabled]), select, a[href], [tabindex]:not([tabindex='-1'])";

// Arrow keys move between the options of a radio group, as screen reader users expect.
function radioKeys(e: KeyboardEvent) {
  const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
  if (!step) return;
  const radios = [...(e.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[role="radio"]')];
  const at = radios.indexOf(document.activeElement as HTMLElement);
  if (at < 0) return;
  e.preventDefault();
  const next = radios[(at + step + radios.length) % radios.length];
  next?.focus();
  next?.click();
}

function Toggle(props: { on: boolean; label: string; onChange: (on: boolean) => void }) {
  return (
    <button class="switch" role="switch" aria-checked={props.on} onClick={() => props.onChange(!props.on)}>
      <span>{props.label}</span>
      <i aria-hidden="true" />
    </button>
  );
}

function Count(props: { label: string; max: number; value: number; onChange: (n: number) => void }) {
  const set = (n: number) => props.onChange(Math.max(1, Math.min(props.max, n || 1)));
  return (
    <div class="set" role="group" aria-label={props.label}>
      <span>{props.label}</span>
      <span class="count">
        <button aria-label="Fewer" disabled={props.value <= 1} onClick={() => set(props.value - 1)}>
          −
        </button>
        <input type="text" inputmode="numeric" aria-label={props.label} value={props.value} onChange={(e) => set(parseInt(e.currentTarget.value, 10))} />
        <button aria-label="More" disabled={props.value >= props.max} onClick={() => set(props.value + 1)}>
          +
        </button>
      </span>
    </div>
  );
}

export function Setup() {
  let panel!: HTMLDivElement;
  const s = () => settings()!;
  const mode = () => s().networks.mode;
  const [bad, setBad] = createSignal(false);
  const [pinSite, setPinSite] = createSignal("");
  const [pinKey, setPinKey] = createSignal("");
  const addPin = async () => {
    const host = pinSite().trim().toLowerCase();
    const key = pinKey().trim();
    if (!host || !key) return;
    const others = s().minisign_pins.filter((p) => p.host !== host);
    await saveSettings({ minisign_pins: [...others, { host, key }] });
    // The program keeps only a valid key for a plain host name.
    if (s().minisign_pins.some((p) => p.host === host && p.key === key)) {
      setPinSite("");
      setPinKey("");
      say(`Signature key kept for ${host}.`);
    } else say("That is not a minisign public key for a site name.");
  };
  const chosen = () => (s().networks.mode === "only" ? (s().networks as { names: string[] }).names : []);
  const usable = createMemo(() => interfaces().filter((i) => i.up && i.addrs.length > 0));
  const setNetworks = (n: Networks) => void saveSettings({ networks: n }).then(refreshNetwork);
  const toggleNet = (name: string) => {
    const set = new Set(chosen());
    if (set.has(name)) set.delete(name);
    else set.add(name);
    setNetworks({ mode: "only", names: [...set] });
  };
  const close = () => setSetupOpen(false);
  // Focus goes back where it was (the Setup button, usually) when the panel closes.
  const opener = document.activeElement as HTMLElement | null;
  onCleanup(() => opener?.focus());
  // A modal dialog keeps Tab inside itself.
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Escape") return close();
    if (e.key !== "Tab") return;
    const all = [...panel.querySelectorAll<HTMLElement>(FOCUSABLE)];
    const [first, last] = [all[0], all[all.length - 1]];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last?.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first?.focus();
    }
  };
  onMount(() => {
    panel.querySelector<HTMLElement>("button")?.focus();
    void refreshNetwork();
    void api.bridge().then(setBridge);
  });
  return (
    <div class="scrim" onClick={(e) => e.target === e.currentTarget && close()}>
      <div class="setup" ref={panel} role="dialog" aria-modal="true" aria-label="Setup" onKeyDown={keys}>
        <div class="line">
          <h2>Setup</h2>
          <button onClick={close}>Done</button>
        </div>

        <section>
          <h3>Downloads</h3>
          <div class="set">
            <span>
              Save to
              <small title={s().download_dir}>{s().download_dir}</small>
            </span>
            <button
              onClick={async () => {
                const dir = await pickFolder({ directory: true, defaultPath: s().download_dir });
                if (typeof dir === "string") await saveSettings({ download_dir: dir });
              }}
            >
              Change
            </button>
          </div>
          <Count label="Files at the same time" max={16} value={s().max_concurrent} onChange={(n) => void saveSettings({ max_concurrent: n })} />
          <Count label="Connections per network, at most" max={64} value={s().connections_per_network} onChange={(n) => void saveSettings({ connections_per_network: n })} />
          <label class="set">
            <span>
              Speed limit for everything
              <small classList={{ bad: bad() }}>{bad() ? "Use a value like 500k or 2m" : "For example 500k or 2m; empty for none"}</small>
            </span>
            <input
              type="text"
              placeholder="none"
              value={s().speed_limit ? rate(s().speed_limit).replace("/s", "") : ""}
              onChange={(e) => {
                const r = e.currentTarget.value.trim() ? parseRate(e.currentTarget.value.replace(/\s/g, "")) : 0;
                setBad(r == null);
                if (r != null) void saveSettings({ speed_limit: r });
              }}
            />
          </label>
        </section>

        <section>
          <h3>Networks</h3>
          <div class="choice" role="radiogroup" aria-label="Which networks to use" onKeyDown={radioKeys}>
            <button role="radio" aria-checked={mode() === "auto"} onClick={() => setNetworks({ mode: "auto" })}>
              All of them
            </button>
            <button role="radio" aria-checked={mode() === "only"} onClick={() => setNetworks({ mode: "only", names: chosen() })}>
              The ones I pick
            </button>
            <button role="radio" aria-checked={mode() === "system"} onClick={() => setNetworks({ mode: "system" })}>
              Let the system decide
            </button>
          </div>
          <p>
            <Show when={mode() === "auto"}>Every network with its own way out is used. With a single network, or while a VPN is on, the system decides, so nothing goes around the VPN.</Show>
            <Show when={mode() === "system"}>One network at a time, the one the system prefers.</Show>
            <Show when={mode() === "only"}>Only these are used, directly, even while a VPN is on.</Show>
          </p>
          <Show when={mode() === "only"}>
            <For each={usable()}>{(i) => <Toggle on={chosen().includes(i.name)} label={i.has_gateway ? i.label : `${i.label}, no way out`} onChange={() => toggleNet(i.name)} />}</For>
          </Show>
          <For each={interfaces().filter((i) => i.up && i.has_gateway && i.metered)}>
            {(i) => (
              <Toggle
                on={s().allow_metered.includes(i.network ?? i.key)}
                label={`Use ${i.label} although it is metered (${i.metered})`}
                onChange={(on) => {
                  const key = i.network ?? i.key;
                  const rest = s().allow_metered.filter((k) => k !== key);
                  void saveSettings({ allow_metered: on ? [...rest, key] : rest }).then(refreshNetwork);
                }}
              />
            )}
          </For>
        </section>

        <section>
          <h3>Proxy</h3>
          <div class="choice" role="radiogroup" aria-label="Proxy" onKeyDown={radioKeys}>
            <button role="radio" aria-checked={s().proxy.mode === "system"} onClick={() => void saveSettings({ proxy: { ...s().proxy, mode: "system" } })}>
              Like the system
            </button>
            <button role="radio" aria-checked={s().proxy.mode === "off"} onClick={() => void saveSettings({ proxy: { ...s().proxy, mode: "off" } })}>
              None
            </button>
            <button role="radio" aria-checked={s().proxy.mode === "manual"} onClick={() => void saveSettings({ proxy: { ...s().proxy, mode: "manual" } })}>
              This one
            </button>
          </div>
          <Show when={s().proxy.mode === "manual"}>
            <label class="set">
              <span>
                Proxy address
                <small>For example proxy.example:3128</small>
              </span>
              <input class="wide" type="text" aria-label="Proxy address" placeholder="host:port" value={s().proxy.url} onChange={(e) => void saveSettings({ proxy: { ...s().proxy, url: e.currentTarget.value.trim() } })} />
            </label>
            <p>A password typed after the name (name:password@host) is kept sealed for this user, never in plain text.</p>
          </Show>
        </section>

        <section>
          <h3>Proof</h3>
          <Toggle
            on={s().proof_lookups}
            label="Look for published hashes and signatures"
            onChange={(on) => void saveSettings({ proof_lookups: on })}
          />
          <p>When on, a finished file is compared with a checksum list beside it on the same site, or with the index of GitHub, Hugging Face, PyPI or npm for links to them. Nothing of your link, login or cookies is sent.</p>
          <Toggle
            on={s().post_quantum_only}
            label="Only post-quantum connections"
            onChange={(on) => void saveSettings({ post_quantum_only: on })}
          />
          <p>When on, a connection whose key exchange is not post-quantum is refused before anything is sent over it. Sites that do not offer one, and links that are not encrypted, will not download.</p>
          <Toggle
            on={s().own_dns}
            label="Ask each network's own DNS servers"
            onChange={(on) => void saveSettings({ own_dns: on })}
          />
          <p>When two or more networks are in use, the name of a site is asked of Windows through the network a connection leaves through, so each network finds its own nearest server. Your DNS settings (encrypted DNS, a VPN's resolver, company rules) still apply, because Windows does the asking. Any answer that looks wrong, or is slow, goes to the system as before. Off, every name goes to the system only.</p>
        </section>

        <section>
          <h3>Signature keys</h3>
          <p>A minisign public key kept for a site: a signature file beside a download from that site (the file's address plus .minisig) is checked with it, and the sentence under the file says so. Without a key, a signature found beside a file is not looked at.</p>
          <For each={s().minisign_pins}>
            {(p) => (
              <div class="set">
                <span>
                  {p.host}
                  <small class="code">{p.key}</small>
                </span>
                <button aria-label={`Forget the key for ${p.host}`} onClick={() => void saveSettings({ minisign_pins: s().minisign_pins.filter((q) => q.host !== p.host) })}>
                  Forget
                </button>
              </div>
            )}
          </For>
          <label class="set">
            <span>Site</span>
            <input class="wide" type="text" aria-label="Site for the signature key" placeholder="downloads.example.org" value={pinSite()} onInput={(e) => setPinSite(e.currentTarget.value)} />
          </label>
          <label class="set">
            <span>Key</span>
            <input class="wide" type="text" aria-label="Minisign public key" placeholder="RWQ..." value={pinKey()} onInput={(e) => setPinKey(e.currentTarget.value)} />
          </label>
          <div class="set">
            <span />
            <button onClick={() => void addPin()}>Keep this key</button>
          </div>
        </section>

        <section>
          <h3>Browser</h3>
          <Show when={bridge()} keyed>
            {(b) => (
              <>
                <Show when={b.port} fallback={<p>The link to the browser is off for now: another program uses its port. Confluo keeps trying and connects by itself when it is free.</p>}>
                  <div class="set">
                    <span>
                      Pairing code for the extension
                      <small class="code">{b.token}</small>
                    </span>
                    <button onClick={() => navigator.clipboard.writeText(b.token).then(() => say("Pairing code copied."))}>Copy</button>
                  </div>
                </Show>
                <Toggle
                  on={b.autostart}
                  label="Start links from the browser right away"
                  onChange={(on) => void api.setBridgeAutostart(on).then(() => api.bridge().then(setBridge))}
                />
              </>
            )}
          </Show>
        </section>

        <section>
          <h3>Look</h3>
          <div class="choice" role="radiogroup" aria-label="Theme" onKeyDown={radioKeys}>
            <button role="radio" aria-checked={theme() === "dark"} onClick={() => setTheme("dark")}>
              Dark
            </button>
            <button role="radio" aria-checked={theme() === "light"} onClick={() => setTheme("light")}>
              Light
            </button>
          </div>
          <Toggle on={reducedMotion()} label="Hold the lines still" onChange={setReducedMotion} />
        </section>
        <p class="version">Confluo {version}</p>
      </div>
    </div>
  );
}
