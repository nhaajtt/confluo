// The networks, at the left edge of the window, where their lines begin.

import { createSignal, Index, Show } from "solid-js";
import { cut, limitNet } from "./actions";
import { rate } from "./format";
import { count, type Net, netRate, nets, settings, totalRate } from "./store";

// The slider goes from 64 KiB/s to 256 MiB/s in even steps of doubling; its end means no limit.
const LOW = 16;
const HIGH = 28;
const TOP = 100;
const toLimit = (v: number) => (v >= TOP ? 0 : Math.round(2 ** (LOW + ((HIGH - LOW) * v) / TOP)));
const toSlider = (limit: number) => (limit ? Math.max(0, Math.min(TOP - 1, ((Math.log2(limit) - LOW) / (HIGH - LOW)) * TOP)) : TOP);

/// How far a limit squeezes the lines of a network: 1 is not at all.
export function openness(id: string): number {
  const limit = settings()?.network_limits[id] ?? 0;
  return limit ? Math.max(0.12, toSlider(limit) / TOP) : 1;
}

function Band(props: { net: Net }) {
  const now = () => netRate(props.net.id);
  const share = () => (totalRate() > 1 ? now().rate / totalRate() : 0);
  const limit = () => settings()?.network_limits[props.net.id] ?? 0;
  const [dragged, setDragged] = createSignal<number | null>(null);
  const shown = () => (dragged() == null ? limit() : toLimit(dragged()!));
  // the name is as wide as the network is strong, and narrow once it is cut
  const wide = () => (!props.net.on ? 62 : count("running") && totalRate() > 1 ? 74 + Math.round(8 * Math.min(1, share() * 1.5)) * 6.375 : 104);
  const says = () => {
    if (props.net.metered) return `Metered (${props.net.metered}), kept out`;
    if (!props.net.on) return "Cut off";
    if (now().retrying) return "Not answering, trying again";
    if (now().links) return `${rate(now().rate)} over ${now().links} ${now().links === 1 ? "connection" : "connections"}`;
    if (count("running")) return "Waiting";
    const { link } = props.net;
    return link >= 1e9 ? `${+(link / 1e9).toFixed(1)} Gbit/s link` : link ? `${Math.round(link / 1e6)} Mbit/s link` : "Ready";
  };
  return (
    <li class="net" classList={{ off: !props.net.on, limited: !!shown() || dragged() != null, bad: now().retrying }} data-net={props.net.id}>
      <div class="words">
        <Show when={props.net.cuttable} fallback={<b style={{ "font-stretch": `${wide()}%` }}>{props.net.label}</b>}>
          <button
            class="name"
            role="switch"
            aria-checked={props.net.on}
            aria-label={props.net.label}
            title={props.net.metered ? `Let ${props.net.label} in although it is metered` : props.net.on ? `Cut ${props.net.label} off` : `Let ${props.net.label} back in`}
            onClick={() => void cut(props.net)}
          >
            <b style={{ "font-stretch": `${wide()}%` }}>{props.net.label}</b>
          </button>
        </Show>
        <span class="says">{says()}</span>
      </div>
      <Show when={props.net.on}>
        <label class="valve">
          <input
            type="range"
            min="0"
            max={TOP}
            step="1"
            value={toSlider(limit())}
            aria-label={`Speed limit for ${props.net.label}`}
            aria-valuetext={shown() ? rate(shown()) : "no limit"}
            onInput={(e) => setDragged(e.currentTarget.valueAsNumber)}
            onChange={(e) => {
              const to = toLimit(e.currentTarget.valueAsNumber);
              void limitNet(props.net.id, to).then(() => setDragged(null));
            }}
          />
          <span>{shown() ? `at most ${rate(shown())}` : "no limit"}</span>
        </label>
      </Show>
    </li>
  );
}

export function Networks() {
  return (
    <ul class="nets" aria-label="Networks">
      <Index each={nets()} fallback={<li class="net off"><b style={{ "font-stretch": "62%" }}>No network</b><span class="says">Downloads go on when one is back</span></li>}>
        {(net) => <Band net={net()} />}
      </Index>
    </ul>
  );
}
