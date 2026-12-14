// The last minute of one download: a line for every quarter second, stacked by network.

import { createEffect, createSignal, onCleanup, onMount } from "solid-js";
import { rate } from "./format";
import { type Sample, samples, theme, tick } from "./store";

const SPAN_MS = 60_000;

/// The next round value above `v`, so the scale doesn't creep.
function niceCeil(v: number): number {
  let unit = 1;
  while (v / unit >= 1024) unit *= 1024;
  for (const step of [1, 2, 3, 5, 8, 10, 15, 20, 30, 50, 80, 100, 150, 200, 300, 500, 800, 1024]) if (v / unit <= step) return step * unit;
  return 1024 * unit;
}

export function Minute(props: { id: number; nets: string[] }) {
  let el!: HTMLCanvasElement;
  let pointer: number | null = null;
  let frame = 0;
  const [over, setOver] = createSignal<{ at: Sample; ago: number } | null>(null);
  const [top, setTop] = createSignal(0);

  const draw = () => {
    frame = 0;
    const { clientWidth: w, clientHeight: h } = el;
    if (!w) return;
    const ratio = Math.min(devicePixelRatio || 1, 2);
    if (el.width !== Math.round(w * ratio) || el.height !== Math.round(h * ratio)) {
      el.width = Math.round(w * ratio);
      el.height = Math.round(h * ratio);
    }
    const ctx = el.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    ctx.clearRect(0, 0, w, h);
    const look = getComputedStyle(document.documentElement);
    const inks = [1, 2, 3, 4, 5, 6].map((i) => look.getPropertyValue(`--net-${i}`));
    const data = samples(props.id);
    const now = data.at(-1)?.t ?? 0;
    const peak = niceCeil(Math.max(1024, ...data.map((s) => s.total)) * 1.04);
    setTop(data.length > 1 ? peak : 0);
    const step = w / 240;
    let near: Sample | null = null;
    for (const s of data) {
      const x = w - ((now - s.t) / SPAN_MS) * w - step;
      if (x < -step) continue;
      if (pointer != null && Math.abs(x - pointer) <= step) near = s;
      let y = h;
      ctx.globalAlpha = pointer == null || near === s ? 1 : 0.45;
      props.nets.forEach((id, i) => {
        const tall = ((s.routes[id] ?? 0) / peak) * h;
        ctx.fillStyle = inks[i % 6]!;
        ctx.fillRect(x, y - tall, Math.max(1, step * 0.56), tall);
        y -= tall;
      });
    }
    ctx.globalAlpha = 1;
    setOver(near ? { at: near, ago: (now - near.t) / 1000 } : null);
  };
  const again = () => {
    if (!frame) frame = requestAnimationFrame(draw);
  };
  createEffect(() => {
    tick();
    theme();
    again();
  });
  onMount(() => {
    const seen = new ResizeObserver(again);
    seen.observe(el);
    onCleanup(() => {
      seen.disconnect();
      cancelAnimationFrame(frame);
    });
  });
  return (
    <figure class="minute">
      <canvas
        ref={el}
        role="img"
        aria-label="Speed over the last minute, by network"
        onPointerMove={(e) => {
          pointer = e.offsetX;
          again();
        }}
        onPointerLeave={() => {
          pointer = null;
          again();
        }}
      />
      <figcaption>
        <span>{over() ? `${rate(over()!.at.total)}, ${Math.round(over()!.ago)} s ago` : "The last minute"}</span>
        <span>{top() ? `up to ${rate(top())}` : ""}</span>
      </figcaption>
    </figure>
  );
}
