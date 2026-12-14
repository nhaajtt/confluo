// Put into every page and frame of the film before its own scripts: time stands still until the
// recorder moves it on, so each frame is drawn at its exact moment however slow the computer is.
(() => {
  const top = window.top;
  const T = (top.__T ??= { now: 0, id: 0, timers: new Map(), frames: [], pages: new Set(), seen: new WeakMap(), base: Date.now(), idle: top.setTimeout.bind(top) });
  T.pages.add(window);
  performance.now = () => T.now;
  Date.now = () => T.base + T.now;
  window.requestAnimationFrame = (f) => (T.frames.push([++T.id, f]), T.id);
  window.cancelAnimationFrame = (id) => (T.frames = T.frames.filter((x) => x[0] !== id));
  window.setTimeout = (f, ms = 0, ...args) => (T.timers.set(++T.id, { at: T.now + (+ms || 0), f, args }), T.id);
  window.setInterval = (f, ms = 0, ...args) => (T.timers.set(++T.id, { at: T.now + (+ms || 0), every: Math.max(1, +ms || 0), f, args }), T.id);
  window.clearTimeout = window.clearInterval = (id) => void T.timers.delete(id);
  if (window !== top) return;

  const settle = () => new Promise((r) => T.idle(r, 0));
  /** Moves the film on by ms: timers, then drawing, then every CSS movement. */
  top.__tick = async (ms) => {
    T.now += ms;
    for (const [id, t] of [...T.timers].sort((a, b) => a[1].at - b[1].at)) {
      if (t.at > T.now || !T.timers.has(id)) continue;
      if (t.every) t.at += t.every;
      else T.timers.delete(id);
      if (typeof t.f === 'function') t.f(...t.args);
    }
    await settle();
    const now = T.frames;
    T.frames = [];
    for (const [, f] of now) f(T.now);
    await settle();
    for (const page of T.pages) {
      const doc = page.document;
      if (!doc) continue;
      for (const a of doc.getAnimations()) {
        if (!T.seen.has(a)) {
          T.seen.set(a, T.now);
          a.pause();
        }
        const at = T.now - T.seen.get(a);
        const end = a.effect?.getComputedTiming().endTime ?? 0;
        if (at >= end) a.finish();
        else a.currentTime = at;
      }
      // pictures that were just put on the page are decoded before the frame is taken
      const waiting = [...doc.images].filter((i) => !i.complete);
      if (waiting.length) await Promise.race([Promise.all(waiting.map((i) => i.decode().catch(() => {}))), new Promise((r) => T.idle(r, 800))]);
    }
    return top.__done === true;
  };
})();
