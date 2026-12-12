// A simulated file. Every network has eight connections. Each works through a stretch, then takes another
// wherever something is missing, so whatever a cut network leaves unfinished is picked up by the others.
import { nets } from "./nets.js";

export const COLS = 60;
const HANDS = 8, WHOLE = 24;

export function makeFile(rows) {
  const total = COLS * rows;
  const data = new Uint8Array(total * 4);
  const state = new Uint8Array(total);
  let hands, done, rest;
  const count = [0, 0, 0];

  function reset() {
    data.fill(0);
    state.fill(0);
    count.fill(0);
    done = rest = 0;
    hands = nets.map(() => Array.from({ length: HANDS }, () => ({ at: -1, part: 0, left: 0, next: 0 })));
  }
  reset();

  // The first free piece from where this connection stands, or from the middle of what is left.
  function claim(hand) {
    if (done >= total) return -1;
    if (hand.left-- <= 0) { hand.next = Math.floor(Math.random() * total); hand.left = 20 + Math.random() * 150; }
    for (let i = 0; i < total; i++) {
      const k = (hand.next + i) % total;
      if (!state[k]) return k;
    }
    return -1;
  }

  return {
    data,
    rows,
    get done() { return done / total; },
    share: (n) => (done ? count[n] / done : 0),
    run(seconds) {
      for (let left = seconds; left > 0; left -= 0.04) {
        const dt = Math.min(0.04, left);
        if (done >= total) { rest += dt; if (rest > 3) reset(); continue; }
        nets.forEach((net, n) => hands[n].forEach((hand) => {
          if (!net.on || !net.speed) {
            if (hand.at >= 0) { state[hand.at] = 0; data[hand.at * 4 + 1] = 0; hand.at = -1; hand.part = 0; }
            return;
          }
          let work = (dt * total * net.speed) / (660 * WHOLE * HANDS);
          while (work > 0) {
            if (hand.at < 0) {
              hand.at = claim(hand);
              if (hand.at < 0) return;
              state[hand.at] = 1;
              hand.part = 0;
              data[hand.at * 4] = n;
            }
            const add = Math.min(1 - hand.part, work);
            hand.part += add;
            work -= add;
            data[hand.at * 4 + 1] = Math.round(hand.part * 255);
            if (hand.part > 0.999) { state[hand.at] = 2; data[hand.at * 4 + 1] = 255; hand.next = hand.at + 1; hand.at = -1; done++; count[n]++; }
          }
        }));
      }
    },
  };
}
