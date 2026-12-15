// Hand over: one file from this PC to another PC, or one taken from another PC.

import { createSignal, For, onCleanup, onMount, Show } from "solid-js";
import { open as pickFile } from "@tauri-apps/plugin-dialog";
import { say } from "./actions";
import { api, type HandNetwork, type HandNotice, onHand, type HandView } from "./api";
import { bytes } from "./format";
import { type Key, t } from "./handtext";

const FOCUSABLE = "button:not([disabled]), input:not([disabled]), [tabindex]:not([tabindex='-1'])";

const [handOpen, setHandOpen] = createSignal(false);
const [view, setView] = createSignal<HandView | null>(null);
export { handOpen, setHandOpen };

/// The job is the program's, not the window's: the window asks for it again whenever it opens.
export async function watchHand(): Promise<() => void> {
  setView(await api.handView());
  const un = await onHand(setView);
  return un;
}

/// True while something is going on, so that the header can say so.
export const handBusy = () => ["connecting", "waiting", "asking", "running"].includes(view()?.phase ?? "");

/// How a job ended, in the language of the window; what the engine says in English when there is no code for it.
function why(v: HandView): string {
  if (!v.reason) return v.message;
  // A disk or a local fault has a detail from the system; it is shown as it is, after the words of the window.
  const detail =
    (v.reason === "errDisk" || v.reason === "errLocal") && v.message.includes(": ")
      ? v.message.slice(v.message.indexOf(": ") + 2)
      : "";
  return detail ? `${t(v.reason as Key)} ${detail}` : t(v.reason as Key);
}

/// What to tell the person about a file or its name, in the language of the window.
function Notices(props: { list: HandNotice[]; name: string }) {
  const say = (n: HandNotice): string => {
    if (n.code === "hidden") {
      return t("noticeHidden", { name: props.name, claim: t(`claim_${n.claim}` as Key), ending: n.ending, kind: t(`hide_${n.kind}` as Key) });
    }
    if (n.code === "program") {
      return t("noticeProgram", { name: props.name, claim: t(`claim_${n.claim}` as Key), kind: t(`is_${n.kind}` as Key) });
    }
    return t("noticeUnlooked", { name: props.name });
  };
  return <For each={props.list}>{(n) => <p class="warn">{say(n)}</p>}</For>;
}

function left(secs: number): string {
  return secs >= 60 ? t("minutes", { n: Math.floor(secs / 60), s: secs % 60 }) : t("seconds", { s: secs });
}

function Networks(props: { nets: HandNetwork[]; ticked: Set<string>; onToggle: (ip: string) => void }) {
  return (
    <Show when={props.nets.length} fallback={<p>{t("noNetworks")}</p>}>
      <For each={props.nets}>
        {(n) => (
          <>
            <button class="switch" role="switch" aria-checked={props.ticked.has(n.ip)} onClick={() => props.onToggle(n.ip)}>
              <span>
                {n.label}, {n.ip}
                <Show when={n.note}>
                  <small>{t(`net_${n.note!}` as Key)}</small>
                </Show>
              </span>
              <i aria-hidden="true" />
            </button>
            <Show when={n.public && props.ticked.has(n.ip)}>
              <p class="warn">{t("publicWarn", { label: n.label })}</p>
            </Show>
          </>
        )}
      </For>
    </Show>
  );
}

function Progress(props: { v: HandView }) {
  const share = () => (props.v.size ? Math.min(100, Math.floor((props.v.done * 100) / props.v.size)) : 0);
  return (
    <div class="hand-progress">
      <div role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={share()} aria-label={props.v.name}>
        <i style={{ width: `${share()}%` }} />
      </div>
      <p>{t("progress", { done: bytes(props.v.done), size: bytes(props.v.size) })}</p>
      <For each={props.v.lanes}>
        {(l) => (
          <p class="lane" classList={{ gone: !l.alive }}>
            {l.network}: {bytes(l.bytes)}
          </p>
        )}
      </For>
    </div>
  );
}

export function HandOver() {
  let panel!: HTMLDivElement;
  const [nets, setNets] = createSignal<HandNetwork[]>([]);
  const [ticked, setTicked] = createSignal(new Set<string>());
  const [file, setFile] = createSignal("");
  const [code, setCode] = createSignal("");
  const [bad, setBad] = createSignal("");
  // Focus goes back to what opened it.
  const opener = document.activeElement as HTMLElement | null;
  onCleanup(() => opener?.focus());
  const close = () => setHandOpen(false);
  const toggle = (ip: string) => {
    const next = new Set(ticked());
    if (next.has(ip)) next.delete(ip);
    else next.add(ip);
    setTicked(next);
  };
  const keys = (e: KeyboardEvent) => {
    if (e.key === "Escape") {
      e.stopPropagation();
      close();
      return;
    }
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
  onMount(async () => {
    panel.querySelector<HTMLElement>("button")?.focus();
    const list = await api.handNetworks();
    setNets(list);
    setTicked(new Set(list.filter((n) => n.ticked).map((n) => n.ip)));
  });
  const chosen = () => [...ticked()];
  const v = () => view();
  const idle = () => !v() || ["", "idle"].includes(v()!.phase);
  const finish = async () => {
    await api.handClear();
    setFile("");
    setCode("");
    setBad("");
  };
  onCleanup(() => setBad(""));
  const begin = (run: () => Promise<void>) => void run().catch((e) => setBad(String(e)));

  return (
    <div class="scrim" onClick={(e) => e.target === e.currentTarget && close()}>
      <div class="setup hand" ref={panel} role="dialog" aria-modal="true" aria-label={t("title")} onKeyDown={keys}>
        <div class="line">
          <h2>{t("title")}</h2>
          <button onClick={close}>{t("done")}</button>
        </div>

        <Show when={idle()}>
          <section>
            <h3>{t("send")}</h3>
            <p>{t("sendHelp")}</p>
            <div class="set">
              <span>
                {file() ? file().split(/[\\/]/).pop() : t("noFile")}
                <Show when={file()}>
                  <small title={file()}>{file()}</small>
                </Show>
              </span>
              <button
                onClick={async () => {
                  const f = await pickFile({ multiple: false, directory: false });
                  if (typeof f === "string") setFile(f);
                }}
              >
                {t("chooseFile")}
              </button>
            </div>
            <p>{t("networks")}</p>
            <Networks nets={nets()} ticked={ticked()} onToggle={toggle} />
            <p>{t("firewall")}</p>
            <div class="set">
              <span />
              <button class="main" disabled={!file() || !chosen().length} onClick={() => begin(() => api.handSend(file(), chosen()))}>
                {t("start")}
              </button>
            </div>
          </section>
          <section>
            <h3>{t("receive")}</h3>
            <p>{t("receiveHelp")}</p>
            <label class="set">
              <span>{t("code")}</span>
              <input class="wide" type="text" autocomplete="off" spellcheck={false} aria-label={t("code")} placeholder={t("codePlaceholder")} value={code()} onInput={(e) => setCode(e.currentTarget.value)} />
            </label>
            <div class="set">
              <span />
              <button class="main" disabled={!code().trim()} onClick={() => begin(() => api.handReceive(code(), chosen()))}>
                {t("take")}
              </button>
            </div>
          </section>
        </Show>

        <Show when={bad()}>
          <p class="warn" role="alert">
            {bad()}
          </p>
        </Show>

        <Show when={v()?.role === "send" && !idle()}>
          <section aria-live="polite">
            <h3>{t("send")}</h3>
            <Show when={v()!.name}>
              <p>
                {v()!.name} ({bytes(v()!.size)})
              </p>
            </Show>
            <Show when={v()!.phase === "connecting"}>
              <p>{t("connecting")}</p>
            </Show>
            <Show when={v()!.phase === "waiting"}>
              <div class="set">
                <span>
                  {t("code")}
                  <small class="code">{v()!.code}</small>
                </span>
                <button onClick={() => navigator.clipboard.writeText(v()!.code).then(() => say(t("copied")))}>{t("copy")}</button>
              </div>
              <p>{t("once")}</p>
              <p>{t("timeLeft", { t: left(v()!.seconds_left) })}</p>
              <For each={v()!.warnings}>{(w) => <p class="warn">{t("publicWarn", { label: w })}</p>}</For>
              <p>{t("waiting")}</p>
            </Show>
            <Show when={v()!.phase === "running"}>
              <Show when={v()!.from}>
                <p>{t("takenBy", { from: v()!.from! })}</p>
              </Show>
              <Progress v={v()!} />
            </Show>
            <Show when={v()!.phase === "done" || v()!.phase === "failed"}>
              <p classList={{ warn: v()!.phase === "failed" }}>
                {v()!.phase === "done" ? t("finished") : t("failed")}. {why(v()!)}
              </p>
              <Notices list={v()!.notices} name={v()!.name} />
            </Show>
            <div class="set">
              <span />
              <Show when={handBusy()} fallback={<button onClick={() => void finish()}>{t("over")}</button>}>
                <button onClick={() => void api.handStop()}>{t("stop")}</button>
              </Show>
            </div>
          </section>
        </Show>

        <Show when={v()?.role === "receive" && !idle()}>
          <section aria-live="polite">
            <h3>{t("receive")}</h3>
            <Show when={v()!.phase === "connecting"}>
              <p>{t("connecting")}</p>
            </Show>
            <Show when={v()!.phase === "asking"}>
              <p>{t("offerTitle", { name: v()!.name, size: bytes(v()!.size) })}</p>
              <Show when={v()!.free != null}>
                <p>{t("free", { size: bytes(v()!.free!) })}</p>
              </Show>
              <Show when={v()!.claims}>
                <p>{t("claims", { claims: t(`claim_${v()!.claims!}` as Key) })}</p>
              </Show>
              <Notices list={v()!.notices} name={v()!.name} />
              <p>{t("check")}</p>
              <div class="set">
                <button onClick={() => void api.handAnswer(false)}>{t("decline")}</button>
                <button class="main" onClick={() => void api.handAnswer(true)}>
                  {t("accept")}
                </button>
              </div>
            </Show>
            <Show when={v()!.phase === "running"}>
              <p>{v()!.name}</p>
              <Progress v={v()!} />
            </Show>
            <Show when={v()!.phase === "done" || v()!.phase === "failed"}>
              <p classList={{ warn: v()!.phase === "failed" }}>
                {v()!.phase === "done" ? t("finished") : t("failed")}. {why(v()!)}
              </p>
              <div class="set">
                <Show when={v()!.saved} fallback={<span />}>
                  <button onClick={() => void api.handReveal()}>{t("show")}</button>
                </Show>
                <button onClick={() => void finish()}>{t("over")}</button>
              </div>
            </Show>
            <Show when={v()!.phase === "connecting" || v()!.phase === "running"}>
              <div class="set">
                <span />
                <button onClick={() => void api.handStop()}>{t("stop")}</button>
              </div>
            </Show>
          </section>
        </Show>
      </div>
    </div>
  );
}
