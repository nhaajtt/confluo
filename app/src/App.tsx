import { getCurrentWindow } from "@tauri-apps/api/window";
import { createEffect, createMemo, createSignal, onCleanup, onMount, Show } from "solid-js";
import { addLinks, message, pauseAll, resumeAll, run, setSetupOpen, setupOpen } from "./actions";
import { Files } from "./files";
import { handBusy, HandOver, handOpen, setHandOpen, watchHand } from "./handover";
import { t } from "./handtext";
import { parseLinks, percent, split } from "./format";
import { type FileStrip, Lines, type Scene } from "./lines";
import mark from "./mark.png";
import { Networks, openness } from "./nets";
import { Setup } from "./setup";
import { carriedBy, count, items, netRate, nets, opened, reducedMotion, settings, theme, tick, totalRate } from "./store";

function WindowButtons() {
  const win = getCurrentWindow();
  return (
    <div class="window">
      <button aria-label="Minimize" onClick={() => void win.minimize()}>
        <svg viewBox="0 0 12 12"><path d="M1.5 6h9" /></svg>
      </button>
      <button aria-label="Maximize" onClick={() => void win.toggleMaximize()}>
        <svg viewBox="0 0 12 12"><path d="M2 2h8v8H2z" /></svg>
      </button>
      <button class="close" aria-label="Close" onClick={() => void win.close()}>
        <svg viewBox="0 0 12 12"><path d="M2 2l8 8M10 2l-8 8" /></svg>
      </button>
    </div>
  );
}

function Field() {
  let input!: HTMLInputElement;
  const keys = (e: KeyboardEvent) => {
    const typing = e.target instanceof HTMLInputElement && e.target.type === "text";
    if ((e.key === "/" && !typing) || (e.key.toLowerCase() === "l" && e.ctrlKey)) {
      e.preventDefault();
      input.focus();
    }
  };
  // a link can be pasted anywhere in the window
  const paste = (e: ClipboardEvent) => {
    const text = e.clipboardData?.getData("text") ?? "";
    const here = e.target === input;
    if ((e.target instanceof HTMLInputElement && !here) || !parseLinks(text).length || (here && input.value.trim())) return;
    e.preventDefault();
    void addLinks(text);
  };
  const drop = (e: DragEvent) => {
    const text = e.dataTransfer?.getData("text/uri-list") || e.dataTransfer?.getData("text") || "";
    if (!parseLinks(text).length) return;
    e.preventDefault();
    void addLinks(text);
  };
  const over = (e: DragEvent) => e.preventDefault();
  onMount(() => {
    input.focus();
    window.addEventListener("keydown", keys);
    window.addEventListener("paste", paste);
    window.addEventListener("dragover", over);
    window.addEventListener("drop", drop);
    onCleanup(() => {
      window.removeEventListener("keydown", keys);
      window.removeEventListener("paste", paste);
      window.removeEventListener("dragover", over);
      window.removeEventListener("drop", drop);
    });
  });
  return (
    <form
      class="field"
      onSubmit={(e) => {
        e.preventDefault();
        const text = input.value;
        void run(text).then((fine) => {
          if (fine && input.value === text) input.value = "";
        });
      }}
    >
      <input ref={input} type="text" autocomplete="off" spellcheck={false} placeholder="Paste a link" aria-label="Paste a link, or type help" aria-describedby="answer" />
      <output id="answer" classList={{ bad: message()?.bad }} aria-live="polite">
        {message()?.text ?? (items.length ? "" : "Any file on the web. Confluo brings it in over every network this computer has, all at once.")}
      </output>
    </form>
  );
}

function Total() {
  const waiting = () => count("queued");
  const stopped = () => count("paused") + count("failed");
  const going = () => count("running");
  const speed = () => split(totalRate());
  const word = () => (count("paused") || waiting() ? "Paused" : stopped() ? "Stopped" : items.length ? "All here" : nets().length ? "Ready" : "Offline");
  const under = () => {
    const parts = [going() && `${going()} downloading`, waiting() && `${waiting()} waiting`, count("paused") && `${count("paused")} paused`, count("failed") && `${count("failed")} did not work`].filter(Boolean);
    const cap = settings()?.speed_limit;
    return parts.join(", ") + (cap && going() ? `, held under ${split(cap).join(" ")}` : "");
  };
  return (
    <div class="total">
      <p class="amount" classList={{ word: !going() }} aria-live="off">
        <Show when={going()} fallback={word()}>
          {speed()[0]}
          <small>{speed()[1]}</small>
        </Show>
      </p>
      <p class="under">
        <span>{under()}</span>
        <Show when={going() || waiting()}>
          <button onClick={pauseAll}>Pause all</button>
        </Show>
        <Show when={!going() && !waiting() && stopped()}>
          <button onClick={resumeAll}>Resume all</button>
        </Show>
      </p>
    </div>
  );
}

export default function App() {
  let root!: HTMLDivElement;
  let canvas!: HTMLCanvasElement;
  const [live, setLive] = createSignal(true);
  const empty = createMemo(() => items.length === 0);

  /// Reads where things are in the window, so the lines begin and end at the real words and strips.
  const scene = (): Scene | null => {
    const box = (q: string) => root.querySelector(q)?.getBoundingClientRect();
    const [side, field, view] = [box(".nets"), box(".field input"), box(".files")];
    if (!side || !field || !view) return null;
    const total = totalRate();
    const ids = nets();
    const files: FileStrip[] = [];
    for (const el of root.querySelectorAll<HTMLElement>("[data-strip]")) {
      const r = el.getBoundingClientRect();
      if (r.top > view.bottom + 40) break;
      if (r.bottom < view.top - 40) continue;
      const it = items.find((x) => String(x.id) === el.dataset.strip);
      if (!it) continue;
      const by = carriedBy(it.id);
      const sum = ids.reduce((n, net) => n + (by[net.id] ?? 0), 0);
      files.push({
        id: it.id,
        x: r.x,
        y: r.y,
        w: r.width,
        h: r.height,
        map: it.snapshot?.map ?? null,
        part: (percent(it) ?? 0) / 100,
        done: it.status === "completed",
        running: it.status === "running",
        share: it.status === "running" && total > 1 ? (it.snapshot?.rate ?? 0) / total : 0,
        mix: ids.map((net, i) => (sum > 0 ? (by[net.id] ?? 0) / sum : i ? 0 : 1)),
      });
    }
    const flowing = total > 1;
    const left = view.left;
    return {
      nets: ids.map((net) => {
        const el = root.querySelector(`[data-net="${CSS.escape(net.id)}"]`);
        const r = el?.getBoundingClientRect();
        const words = el?.querySelector(".words")?.getBoundingClientRect();
        const valve = el?.matches(".limited, :hover, :focus-within") ? el.querySelector(".valve span")?.getBoundingClientRect() : undefined;
        const { rate } = netRate(net.id);
        return { top: r?.top ?? side.top, height: r?.height ?? side.height, share: flowing ? rate / total : 0, rate, open: openness(net.id), on: net.on, label: { x: words?.x ?? 0, y: words?.y ?? 0, w: Math.max(words?.right ?? 0, valve?.right ?? 0) - (words?.x ?? 0), h: Math.max(words?.bottom ?? 0, valve?.bottom ?? 0) - (words?.y ?? 0) } };
      }),
      files,
      field: { x: field.x, y: field.bottom, w: field.width },
      view: { x: view.x, y: view.y, w: view.width, h: view.height },
      join: [side.right - side.width * 0.35, side.right + (left - side.right) * 0.42, side.right + (left - side.right) * 0.6, left],
      rope: side.top + side.height * 0.5,
      flowing,
    };
  };

  onMount(() => {
    let unwatch: (() => void) | undefined;
    void watchHand().then((un) => (unwatch = un));
    onCleanup(() => unwatch?.());
    let lines: Lines;
    try {
      lines = new Lines(canvas, scene);
    } catch {
      // without WebGL the strips fill as plain bars
      setLive(false);
      return;
    }
    createEffect(() => {
      lines.still = reducedMotion() || matchMedia("(prefers-reduced-motion: reduce)").matches;
      theme();
      lines.colours();
    });
    createEffect(() => {
      tick();
      nets();
      opened();
      settings();
      items.map((i) => i.status);
      lines.wake();
    });
    const wake = () => lines.wake();
    const move = (e: PointerEvent) => lines.point_(e.clientX, e.clientY, e.clientX < (root.querySelector(".files")?.getBoundingClientRect().left ?? 0));
    const leave = () => lines.point_(-999, -999, false);
    const seen = new ResizeObserver(wake);
    seen.observe(root);
    root.querySelector(".files")?.addEventListener("scroll", wake, { passive: true });
    window.addEventListener("pointermove", move, { passive: true });
    document.documentElement.addEventListener("pointerleave", leave);
    onCleanup(() => {
      lines.stop();
      seen.disconnect();
      window.removeEventListener("pointermove", move);
      document.documentElement.removeEventListener("pointerleave", leave);
    });
  });

  return (
    <div class="app" classList={{ empty: empty(), plain: !live() }} ref={root}>
      <canvas class="lines" ref={canvas} aria-hidden="true" />
      <header data-tauri-drag-region>
        <h1 data-tauri-drag-region>
          <img src={mark} alt="" draggable={false} />
          Confluo
        </h1>
        <button class="open-setup" classList={{ busy: handBusy() }} aria-haspopup="dialog" onClick={() => setHandOpen(true)}>
          {t("open")}
        </button>
        <button class="open-setup" aria-haspopup="dialog" onClick={() => setSetupOpen(true)}>
          Setup
        </button>
        <WindowButtons />
      </header>
      <aside>
        <Networks />
        <Total />
      </aside>
      <main>
        <Field />
        <Files />
      </main>
      <Show when={handOpen()}>
        <HandOver />
      </Show>
      <Show when={setupOpen() && settings()}>
        <Setup />
      </Show>
    </div>
  );
}
