// The downloads. Every file is a strip that the lines behind the page weave as its parts arrive.

import { createMemo, createSignal, For, Show } from "solid-js";
import { clearFinished, say, toggle } from "./actions";
import { api, type Item } from "./api";
import { Minute } from "./chart";
import { bytes, clock, duration, host, percent, rate, VERDICTS } from "./format";
import { carriedBy, items, nets, opened, setOpened } from "./store";

const PHASES: Record<string, string> = {
  probing: "Asking the server",
  retrying: "Trying again",
  waiting_for_network: "Waiting for a network",
  verifying: "Checking the file",
};

const REFUSED: Record<string, string> = {
  "401": "The server wants you to sign in first (401)",
  "403": "The server does not allow this download (403)",
  "404": "The server has no file at this link (404)",
  "410": "The file is gone from the server (410)",
};

const name = (it: Item) => it.file_name || host(it.urls[0]);

function facts(it: Item): string {
  const s = it.snapshot;
  const size = it.size != null ? `${bytes(it.done)} of ${bytes(it.size)}` : bytes(it.done);
  switch (it.status) {
    case "running": {
      if (s && s.phase !== "downloading") return `${PHASES[s.phase] ?? s.phase}, ${size}`;
      const left = s?.eta_secs != null ? `, ${duration(s.eta_secs)} left` : "";
      return `${size} at ${rate(s?.rate)}${left}`;
    }
    case "queued":
      return it.size != null ? `Waiting its turn, ${bytes(it.size)}` : "Waiting its turn";
    case "paused":
      return `Paused at ${size}`;
    case "failed":
      if (it.kept) return `It does not match its checksum. Kept as ${it.kept.split(/[\\/]/).pop()}`;
      return REFUSED[/answered (\d+)/.exec(it.error ?? "")?.[1] ?? ""] ?? it.error ?? "It did not work";
    case "completed":
      return `${bytes(it.size ?? it.done)}${it.finished_at ? `, finished ${clock(it.finished_at)}` : ""}`;
  }
}

function More(props: { it: Item }) {
  const snap = () => props.it.snapshot;
  const label = (id: string, or: string) => nets().find((x) => x.id === id)?.label ?? or;
  const routes = () => {
    const now = snap()?.routes;
    if (now?.length) return now.map((r) => ({ id: r.id, label: label(r.id, r.label), bytes: r.bytes, rate: r.rate, links: r.connections, error: r.health === "retrying" ? (r.error ?? "not answering") : "" }));
    return Object.entries(carriedBy(props.it.id)).map(([id, n]) => ({ id, label: label(id, id), bytes: n, rate: 0, links: 0, error: "" }));
  };
  const running = () => props.it.status === "running";
  return (
    <div class="more">
      <Show when={running() && snap()}>
        <p class="verdict">
          {VERDICTS[snap()!.verdict]}.
          <Show when={snap()!.shared_uplink}> These networks go through the same router, so together they are no faster than one.</Show>
          <Show when={!snap()!.resumable}> This server cannot resume: after an interruption the file starts again.</Show>
          <For each={snap()!.notes}>{(n) => <> {n}.</>}</For>
          <Show when={snap()!.read_by}> A certificate added to this PC lets {snap()!.read_by} read this connection.</Show>
        </p>
      </Show>
      <Show when={running()}>
        <Minute id={props.it.id} nets={nets().map((n) => n.id)} />
      </Show>
      <Show when={routes().some((r) => r.bytes > 0 || r.error)}>
        <ul class="shares">
          <For each={routes()}>
            {(r) => (
              <li>
                <b>{r.label}</b>
                <span>
                  {bytes(r.bytes)} brought in
                  <Show when={running()}>{r.error ? `, ${r.error}` : `, ${rate(r.rate)} over ${r.links} ${r.links === 1 ? "connection" : "connections"}`}</Show>
                </span>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <p class="from">
        From <span title={props.it.urls.join("\n")}>{props.it.urls[0]}</span>
        <Show when={props.it.urls.length > 1}> and {props.it.urls.length - 1} more</Show>
      </p>
      <div class="acts">
        <button onClick={() => navigator.clipboard.writeText(props.it.urls.join(" | ")).then(() => say("Link copied."))}>Copy link</button>
        <Show when={props.it.status === "queued"}>
          <button onClick={() => void api.moveTo(props.it.id, 0)}>Make it next</button>
        </Show>
        <Show when={running() && snap()?.other_link}>
          <button title="Throws away what the first link gave and starts the whole file again from the other link" onClick={() => void api.otherLink(props.it.id)}>
            Start again from the other link
          </button>
        </Show>
        <button class="drop" onClick={() => void api.remove(props.it.id, false)}>
          {props.it.status === "completed" ? "Take off the list" : "Cancel download"}
        </button>
      </div>
    </div>
  );
}

function File(props: { it: Item }) {
  const it = () => props.it;
  const pct = () => percent(it());
  const open = () => opened() === it().id;
  // A file that is not what its name says asks before it is shown, once per click
  const [asking, setAsking] = createSignal(false);
  const contradicts = () => it().proof?.findings.some((f) => f.kind === "mismatch") ?? false;
  let showButton!: HTMLButtonElement;
  const leave = () => {
    setAsking(false);
    queueMicrotask(() => showButton.focus());
  };
  const reveal = () => {
    setAsking(false);
    api.reveal(it().id).catch((e) => say(String(e), true));
  };
  return (
    <li class={`file ${it().status}`} classList={{ open: open() }} data-id={it().id}>
      <div class="line">
        <button class="what" aria-expanded={open()} title={it().file_name} onClick={() => setOpened(open() ? null : it().id)} onDblClick={() => toggle(it())}>
          {name(it())}
        </button>
        <Show when={it().status !== "completed" && pct() != null}>
          <span class="pct">{Math.floor(pct()!)}%</span>
        </Show>
      </div>
      <div
        class="strip"
        data-strip={it().id}
        role="progressbar"
        aria-label={name(it())}
        aria-valuemin="0"
        aria-valuemax="100"
        aria-valuenow={pct() == null ? undefined : Math.floor(pct()!)}
        style={{ "--part": `${pct() ?? 0}%` }}
      />
      <div class="line under">
        <span class="facts">{facts(it())}</span>
        <Show
          when={it().status === "completed"}
          fallback={
            <button onClick={() => (it().kept ? void api.fetchAgain(it().id) : toggle(it()))}>
              {it().kept ? "Fetch again" : it().status === "running" || it().status === "queued" ? "Pause" : it().status === "failed" ? "Try again" : "Resume"}
            </button>
          }
        >
          <button ref={showButton} onClick={() => (contradicts() && !asking() ? setAsking(true) : reveal())}>Show in folder</button>
        </Show>
      </div>
      <Show when={it().status === "completed" && it().proof?.findings.length}>
        <ul class="proof" aria-label="What was checked">
          <For each={it().proof.findings}>
            {(f) => (
              <li data-kind={f.kind}>
                {f.text}
                <Show when={f.kind === "mismatch" && asking()}>
                  <span class="ask" role="group" aria-label="Show this file anyway?">
                    <span>Opening it could run it.</span>
                    <button onClick={reveal}>Show it anyway</button>
                    <button ref={(b) => queueMicrotask(() => b.focus())} onClick={leave}>Leave it</button>
                  </span>
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={open()}>
        <More it={it()} />
      </Show>
    </li>
  );
}

export function Files() {
  let root!: HTMLDivElement;
  const going = createMemo(() => [...items.filter((x) => x.status === "running"), ...items.filter((x) => x.status !== "running" && x.status !== "completed")]);
  const finished = createMemo(() => items.filter((x) => x.status === "completed").sort((a, b) => (b.finished_at ?? 0) - (a.finished_at ?? 0)));

  // arrows walk from file to file, Space pauses or resumes, Delete takes one off the list
  const keys = (e: KeyboardEvent) => {
    const at = e.target as HTMLElement;
    if (!at.classList.contains("what")) return;
    const all = [...root.querySelectorAll<HTMLElement>(".what")];
    const i = all.indexOf(at);
    const item = items.find((x) => String(x.id) === at.closest<HTMLElement>("[data-id]")?.dataset.id);
    const to = { ArrowDown: i + 1, ArrowUp: i - 1, Home: 0, End: all.length - 1 }[e.key];
    if (to != null) all[Math.max(0, Math.min(all.length - 1, to))]?.focus();
    else if (e.key === " " && item) toggle(item);
    else if (e.key === "Delete" && item) void api.remove(item.id, false);
    else return;
    e.preventDefault();
  };
  return (
    <div class="files" ref={root} onKeyDown={keys} aria-label="Downloads" role="region">
      <Show when={going().length}>
        <ul>
          <For each={going()}>{(it) => <File it={it} />}</For>
        </ul>
      </Show>
      <Show when={finished().length}>
        <div class="line finished">
          <h2>Finished</h2>
          <button onClick={() => void clearFinished()}>Clear the list</button>
        </div>
        <ul>
          <For each={finished()}>{(it) => <File it={it} />}</For>
        </ul>
      </Show>
    </div>
  );
}
