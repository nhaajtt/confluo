// The current the window is made of: 240 lines that leave the networks on the left, join into one
// stream and run into the files on the right, where they land on the parts being written.
// Each file is woven from the same lines: a column is filled as far as that part of the file is here.

export const COLS = 256; // the engine reports every file in this many parts
const N = 240;
const STEPS = 180;
const NETS = 6;
const ROWS = 48; // files whose weave fits in the texture: more than a window can show

export interface NetBand {
  top: number;
  height: number;
  /// Part of everything that arrives now; 0 for a network that is cut or quiet.
  share: number;
  rate: number;
  /// How far its speed limit squeezes it: 1 is no limit.
  open: number;
  on: boolean;
  /// Where its name stands: the lines are faint behind words.
  label: { x: number; y: number; w: number; h: number };
}

export interface FileStrip {
  id: number;
  x: number;
  y: number;
  w: number;
  h: number;
  /// How full each part is, 0 to 255. Null: nothing is known but the percentage.
  map: ArrayLike<number> | null;
  part: number;
  done: boolean;
  running: boolean;
  /// Part of the total speed that goes into this file.
  share: number;
  /// What each network has carried of it, adding up to 1.
  mix: number[];
}

export interface Scene {
  nets: NetBand[];
  files: FileStrip[];
  /// Where lines that carry nothing rest: the line under the field for links.
  field: { x: number; y: number; w: number };
  /// The list: weaves are only drawn inside it.
  view: { x: number; y: number; w: number; h: number };
  join: [number, number, number, number];
  rope: number;
  flowing: boolean;
}

const VERTEX = `#version 300 es
precision highp float;
layout(location=0) in vec2 a;
layout(location=1) in vec4 ends;   // start, place in the rope, end y, end x
layout(location=2) in vec4 look;   // colour r g b, strength
layout(location=3) in vec4 move;   // speed, chance, squeeze, dry
uniform vec2 uSize;
uniform vec4 uJoin;
uniform float uRope, uThick, uTime;
uniform vec3 uPoint;
out float vX, vY, vD, vT;
flat out vec4 vLook, vMove;
flat out float vEnd;

float ease(float t) { t = clamp(t, 0., 1.); return t * t * t * (t * (t * 6. - 15.) + 10.); }

vec2 at(float x, float side) {
  float gather = ease((x - uJoin.x) / (uJoin.y - uJoin.x));
  float spread = ease((x - uJoin.z) / (uJoin.w - uJoin.z));
  float turn = 6.28318 * ends.y + (x - uJoin.y) * .011 - uTime * .5;
  float rope = uRope + uThick * sin(turn);
  float start = ends.x + sin(x * .011 - uTime * .3 + ends.y * 9.) * 2.2 * (1. - gather);
  float y = mix(mix(start, rope, gather), ends.z, spread);
  // the lines part around the pointer, like water around a stone
  vec2 d = (vec2(x, y) - uPoint.xy) / (uPoint.z + .001);
  y += side * uPoint.z * exp(-d.x * d.x * .45 - abs(d.y) * .9) * (1. - spread);
  float near = cos(turn) * .5 + .5;
  return vec2(y, mix(1., .45 + .55 * near, gather * (1. - spread)));
}

void main() {
  float x = a.x * ends.w;
  float side = at(clamp(uPoint.x, 0., ends.w), 0.).x < uPoint.y ? -1. : 1.;
  vec2 p = at(x, side), q = at(x + 2., side);
  vec2 along = normalize(vec2(2., q.x - p.x));
  vec2 s = vec2(x, p.x) + vec2(-along.y, along.x) * a.y * 1.8;
  vX = x; vY = s.y; vD = a.y * 1.8; vT = p.y; vLook = look; vMove = move; vEnd = ends.w;
  gl_Position = vec4(s.x / uSize.x * 2. - 1., 1. - s.y / uSize.y * 2., 0., 1.);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
in float vX, vD, vT;
flat in vec4 vLook, vMove;
flat in float vEnd;
uniform float uTime, uRatio, uBase, uFanEnd;
uniform vec4 uWords[6];
in float vY;
out vec4 o;
void main() {
  float run = fract((vX - uTime * vMove.x) / (200. + 260. * vMove.y) + vMove.y * 7.);
  float pulse = smoothstep(.5, 1., run);
  float a = vLook.a * vT * mix(uBase, 1., pulse);
  // a cut network runs dry from its source
  a *= mix(1., .1 + .9 * smoothstep(vMove.w - 60., vMove.w, vX), step(1., vMove.w));
  // over a file only the moving pieces show, and they end in the part being written
  float over = smoothstep(uFanEnd - 8., uFanEnd + 24., vX);
  a *= mix(1., pulse * .9, over);
  a *= smoothstep(0., 10., vEnd - vX + 4.);
  for (int i = 0; i < 6; i++) {
    vec2 half_ = uWords[i].zw * .5, d = abs(vec2(vX, vY) - uWords[i].xy - half_) - half_ + vec2(26., 14.);
    a *= mix(1., .1 + .9 * smoothstep(6., 44., length(max(d, 0.))), step(1., uWords[i].z));
  }
  a *= clamp((.62 - abs(vD)) * uRatio + .5, 0., 1.);
  o = vec4(vLook.rgb * a, a);
}`;

const WEAVE_VERTEX = `#version 300 es
precision highp float;
layout(location=0) in vec2 a;
uniform vec4 uRect;
uniform vec2 uSize;
out vec2 vAt;
void main() {
  vAt = a;
  vec2 s = uRect.xy + a * uRect.zw;
  gl_Position = vec4(s.x / uSize.x * 2. - 1., 1. - s.y / uSize.y * 2., 0., 1.);
}`;

const WEAVE_FRAGMENT = `#version 300 es
precision highp float;
precision highp int;
in vec2 vAt;
uniform vec4 uRect;
uniform sampler2D uMaps;
uniform int uRow;
uniform float uSolid, uLive, uRatio, uMix[${NETS}];
uniform vec3 uInk[${NETS}], uFull;
out vec4 o;
float chance(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }
void main() {
  float lines = max(2., floor(uRect.w / 4.));
  float line = min(lines - 1., floor(vAt.y * lines));
  float in_ = fract(vAt.y * lines);
  float part = min(float(${COLS - 1}), floor(vAt.x * ${COLS}.));
  vec4 d = texelFetch(uMaps, ivec2(int(part), uRow), 0);
  float here = step(chance(vec2(line, part)) * .985 + .005, d.r) * step(.002, d.r);
  // which network's colour a line has: as many lines as that network carried;
  // a file that is all here is one bar, divided along its length the same way
  float where = uSolid > .5 ? vAt.x : (line + .5) / lines, sum = 0.;
  vec3 c = uInk[0];
  for (int i = 0; i < ${NETS}; i++) { if (where >= sum && uMix[i] > 0.) c = uInk[i]; sum += uMix[i]; }
  float gap = mix(.36, 0., uSolid);
  float pitch = uRect.w / lines;
  float edge = clamp((.5 - gap * .5 - abs(in_ - .5)) * pitch * uRatio + .5, 0., 1.);
  edge = mix(edge, 1., smoothstep(.85, 1., uSolid));
  float fresh = d.g * here;
  c = mix(c, uFull, max(fresh * .55, 0.));
  float a = mix(.11, mix(.62, 1., max(max(uSolid, fresh), 1. - uLive)), here) * edge;
  o = vec4(c * a, a);
}`;

type Rgb = [number, number, number];

function rgb(name: string): Rgb {
  const hex = getComputedStyle(document.documentElement).getPropertyValue(name).trim().slice(1);
  return [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255) as Rgb;
}

interface Weave {
  row: number;
  shown: Uint8Array;
  heat: Float32Array;
  solid: number;
  mix: number[];
  seen: boolean;
}

/// Splits `count` things by weight; everyone with any weight gets at least `least`.
function deal(count: number, weights: number[], least: number): number[] {
  const sum = weights.reduce((a, b) => a + b, 0);
  if (sum <= 0) return weights.map(() => 0);
  const given = weights.map((w) => (w > 0 ? Math.max(least, Math.round((w / sum) * count)) : 0));
  let off = count - given.reduce((a, b) => a + b, 0);
  while (off !== 0) {
    const i = given.indexOf(Math.max(...given));
    const step = Math.sign(off);
    given[i]! += step;
    off -= step;
  }
  return given;
}

export class Lines {
  private gl: WebGL2RenderingContext;
  private line!: WebGLProgram;
  private weave!: WebGLProgram;
  private uniforms = new Map<string, WebGLUniformLocation | null>();
  private lineArrays!: WebGLVertexArrayObject;
  private weaveArrays!: WebGLVertexArrayObject;
  private buffer!: WebGLBuffer;
  private now = new Float32Array(N * 12);
  private want = new Float32Array(N * 12);
  private fresh = true;
  private inks: Rgb[] = [];
  private full: Rgb = [1, 1, 1];
  private weaves = new Map<number, Weave>();
  private dry: number[] = new Array<number>(NETS).fill(0);
  private point = { x: -999, y: -999, r: 0, want: 0 };
  private width = 0;
  private height = 0;
  private ratio = 1;
  private time = 0;
  private before = 0;
  private frame = 0;
  private until = 0;
  private lastDraw = 0;
  private strength = 0.5;
  private thick = 10;
  private faint = 0.34;
  private dealt = new Map<string, { weights: number[]; counts: number[] }>();
  still = false;

  constructor(
    private canvas: HTMLCanvasElement,
    private scene: () => Scene | null,
  ) {
    const gl = canvas.getContext("webgl2", { antialias: false, alpha: true, powerPreference: "low-power" });
    if (!gl) throw new Error("no WebGL 2");
    this.gl = gl;
    this.build();
    // a driver that restarts takes everything with it: build it again
    canvas.addEventListener("webglcontextlost", (e) => e.preventDefault());
    canvas.addEventListener("webglcontextrestored", () => {
      this.build();
      this.wake();
    });
    document.addEventListener("visibilitychange", () => this.wake());
  }

  private build() {
    const { gl } = this;
    const make = (vertex: string, fragment: string) => {
      const program = gl.createProgram();
      for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]] as const) {
        const shader = gl.createShader(type)!;
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS) && !gl.isContextLost()) throw new Error(gl.getShaderInfoLog(shader) ?? "shader");
        gl.attachShader(program, shader);
      }
      gl.linkProgram(program);
      return program;
    };
    this.uniforms.clear();
    this.line = make(VERTEX, FRAGMENT);
    this.weave = make(WEAVE_VERTEX, WEAVE_FRAGMENT);

    this.lineArrays = gl.createVertexArray();
    gl.bindVertexArray(this.lineArrays);
    const strip = new Float32Array((STEPS + 1) * 4);
    for (let i = 0; i <= STEPS; i++) strip.set([i / STEPS, -1, i / STEPS, 1], i * 4);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, strip, gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    this.buffer = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, this.buffer);
    gl.bufferData(gl.ARRAY_BUFFER, this.now.byteLength, gl.DYNAMIC_DRAW);
    for (let i = 0; i < 3; i++) {
      gl.enableVertexAttribArray(i + 1);
      gl.vertexAttribPointer(i + 1, 4, gl.FLOAT, false, 48, i * 16);
      gl.vertexAttribDivisor(i + 1, 1);
    }

    this.weaveArrays = gl.createVertexArray();
    gl.bindVertexArray(this.weaveArrays);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0, 1, 0, 0, 1, 1, 1]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const side of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, side, gl.CLAMP_TO_EDGE);
    for (const way of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, way, gl.NEAREST);
    gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RG8, COLS, ROWS);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    for (const w of this.weaves.values()) w.seen = false;
    this.colours();
    this.width = 0;
  }

  /// Reads the colours again after the look changed.
  colours() {
    this.inks = Array.from({ length: NETS }, (_, i) => rgb(`--net-${i + 1}`));
    this.full = rgb("--ink");
    // dark lines on a light ground need more of themselves to be seen
    this.faint = rgb("--ground")[0] > 0.5 ? 0.56 : 0.34;
    this.wake();
  }

  point_(x: number, y: number, on: boolean) {
    const p = this.point;
    if (!p.r) [p.x, p.y] = [x, y];
    [p.x, p.y] = on ? [x, y] : [p.x, p.y];
    p.want = on ? 46 : 0;
    this.wake(1200);
  }

  /// Draws until everything has settled, and for at least `ms` more.
  wake(ms = 900) {
    this.until = Math.max(this.until, performance.now() + ms);
    if (!this.frame && !document.hidden) this.frame = requestAnimationFrame(this.tick);
  }

  private tick = (now: number) => {
    this.frame = 0;
    if (document.hidden) return;
    const scene = this.scene();
    const flowing = !!scene?.flowing;
    // some thirty frames a second are smooth for lines this thin and leave the graphics card alone
    if (now - this.lastDraw >= 26) {
      const dt = Math.min(0.06, (now - (this.before || now)) / 1000);
      this.before = this.lastDraw = now;
      if (scene) this.draw(scene, this.still ? 9 : dt);
    }
    if ((flowing && !this.still) || now < this.until) this.frame = requestAnimationFrame(this.tick);
    else this.before = 0;
  };

  private u(program: WebGLProgram, name: string) {
    const key = `${program === this.line ? "l" : "w"}${name}`;
    let at = this.uniforms.get(key);
    if (at === undefined) this.uniforms.set(key, (at = this.gl.getUniformLocation(program, name)));
    return at;
  }

  /// Deals as before while the weights only waver, so lines don't hop between neighbours all the time.
  private steady(what: string, count: number, weights: number[], least: number): number[] {
    const sum = weights.reduce((a, b) => a + b, 0) || 1;
    const parts = weights.map((w) => w / sum);
    const last = this.dealt.get(what);
    if (last && last.weights.length === parts.length && parts.every((p, i) => Math.abs(p - last.weights[i]!) < 0.05 && !p === !last.weights[i])) return last.counts;
    const counts = deal(count, weights, least);
    if (this.dealt.size > 40) this.dealt.clear();
    this.dealt.set(what, { weights: parts, counts });
    return counts;
  }

  /// Where every line starts, joins and ends, from what the networks and files are doing.
  private plan(s: Scene) {
    const { want } = this;
    const nets = s.nets.slice(0, NETS);
    const live = s.files.filter((f) => f.running && f.share > 0);
    const weights = nets.map((n) => (n.on ? Math.max(n.share, s.flowing ? 0.04 : 1) : 0));
    const idle = weights.every((w) => !w);
    const perNet = this.steady("nets", N, idle ? nets.map(() => 1) : weights.map((w, i) => w || (nets[i]!.on ? 0 : 0.0001)), 10);
    const perFile = live.length ? this.steady(`files ${live.map((f) => f.id).join()}`, 1000, live.map((f) => f.share), 60) : [];
    let at = 0;
    nets.forEach((net, n) => {
      const count = perNet[n]!;
      for (let i = 0; i < count; i++, at++) {
        const o = at * 12;
        const rank = count > 1 ? i / (count - 1) : 0.5;
        // the squeeze of a speed limit: the band leaves its source narrower
        const squeezed = 0.5 + (rank - 0.5) * (0.12 + 0.88 * net.open);
        const chance = Math.abs(Math.sin((at + 1) * 78.233) * 43758.5453) % 1;
        let y = s.field.y;
        let x = s.field.x + s.field.w;
        let strong = this.strength;
        // the first file gets the first lines of every network, and so on; a few always keep the field's line
        if (live.length && at % 14 !== 7) {
          let place = ((i + 0.5) / count) * 1000;
          let f = 0;
          while (f < live.length - 1 && place >= perFile[f]!) place -= perFile[f++]!;
          const file = live[f]!;
          const rows = Math.max(2, Math.floor(file.h / 4));
          const row = Math.min(rows - 1, Math.floor(((at + 0.5) / N) * rows));
          y = file.y + ((row + 0.5) / rows) * file.h;
          x = this.landing(file, chance, at);
          const [from, to] = [s.view.y + 2, s.view.y + s.view.h - 2];
          if (y < from || y > to) {
            x = s.view.x;
            y = Math.min(to, Math.max(from, y));
          }
        } else if (live.length) strong *= 0.6;
        const ink = this.inks[n]!;
        const pace = s.flowing ? (net.on ? 50 + 95 * Math.log10(1 + net.rate / 65536) : 0) : 26;
        want.set([net.top + squeezed * net.height, at / N, y, x, ink[0], ink[1], ink[2], net.on ? strong : strong * 0.5, pace, chance, net.open, this.dry[n]!], o);
      }
    });
    for (; at < N; at++) want[at * 12 + 7] = 0;
  }

  /// The part of a file a line ends in: one that is being written now.
  private landing(file: FileStrip, chance: number, at: number): number {
    const weave = this.weaves.get(file.id);
    if (!weave || !file.map?.length) return file.x + file.w;
    const from = Math.floor(((chance * 7919 + at * 31 + Math.floor(this.time * 0.9 + chance * 5) * 17) % 1) * COLS + at * 37) % COLS;
    for (let k = 0; k < COLS; k++) {
      const c = (from + k) % COLS;
      if (weave.heat[c]! > 0.35) return file.x + ((c + 0.5) / COLS) * file.w;
    }
    return file.x + file.w * Math.max(0.02, file.part);
  }

  /// Brings a file's weave up to date. Returns its row in the texture.
  private weaveOf(f: FileStrip, dt: number): Weave | null {
    let w = this.weaves.get(f.id);
    if (!w) {
      const used = new Set([...this.weaves.values()].map((x) => x.row));
      let row = 0;
      while (used.has(row)) row++;
      if (row >= ROWS) return null;
      w = { row, shown: new Uint8Array(COLS * 2), heat: new Float32Array(COLS), solid: f.done ? 1 : 0, mix: f.mix.slice(), seen: false };
      this.weaves.set(f.id, w);
    }
    let changed = !w.seen;
    const cool = Math.exp(-dt * 1.6);
    for (let c = 0; c < COLS; c++) {
      const full = f.done ? 255 : f.map?.length ? (f.map[Math.floor((c * f.map.length) / COLS)] ?? 0) : (c + 0.5) / COLS <= f.part ? 255 : 0;
      const was = w.shown[c * 2]!;
      if (full > was && w.seen && f.running) w.heat[c] = 1;
      const heat = Math.round(w.heat[c]! * 255);
      if (full !== was || heat !== w.shown[c * 2 + 1]) {
        w.shown[c * 2] = full;
        w.shown[c * 2 + 1] = heat;
        changed = true;
      }
      w.heat[c] = w.heat[c]! < 0.02 ? 0 : w.heat[c]! * cool;
    }
    if (changed) {
      const { gl } = this;
      gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, w.row, COLS, 1, gl.RG, gl.UNSIGNED_BYTE, w.shown);
      w.seen = true;
    }
    const go = 1 - Math.exp(-dt * 5);
    w.solid += ((f.done ? 1 : 0) - w.solid) * go;
    w.mix = Array.from({ length: NETS }, (_, i) => (w.mix[i] ?? 0) + ((f.mix[i] ?? 0) - (w.mix[i] ?? 0)) * go);
    return w;
  }

  private draw(s: Scene, dt: number) {
    const { gl, canvas, point, now, want } = this;
    const [width, height, ratio] = [canvas.clientWidth, canvas.clientHeight, Math.min(2, devicePixelRatio || 1)];
    if (!width || !height) return;
    if (width !== this.width || height !== this.height || ratio !== this.ratio) {
      [this.width, this.height, this.ratio] = [width, height, ratio];
      canvas.width = Math.round(width * ratio);
      canvas.height = Math.round(height * ratio);
      gl.viewport(0, 0, canvas.width, canvas.height);
    }
    if (!this.still) this.time += dt;
    const go = 1 - Math.exp(-dt * 6);
    this.strength += ((s.flowing ? 0.95 : 0.5) - this.strength) * go;
    this.thick += ((s.flowing ? 30 : 13) - this.thick) * go;
    s.nets.slice(0, NETS).forEach((n, i) => {
      this.dry[i] = n.on ? 0 : Math.min(width * 1.1, Math.max(1, this.dry[i]!) + dt * width * 1.4);
    });
    point.r += (point.want - point.r) * go;
    if (point.r < 0.5 && !point.want) point.r = 0;

    const kept = new Set(s.files.map((f) => f.id));
    for (const id of [...this.weaves.keys()]) if (!kept.has(id)) this.weaves.delete(id);
    const woven = s.files.map((f) => [f, this.weaveOf(f, dt)] as const);

    this.plan(s);
    const follow = this.fresh ? 1 : 1 - Math.exp(-dt * 7);
    this.fresh = false;
    for (let i = 0; i < now.length; i++) {
      const k = i % 12;
      // a pace that slides would make the pieces jump: only positions and colours glide
      now[i] = k < 8 || k === 10 ? now[i]! + (want[i]! - now[i]!) * follow : want[i]!;
    }

    gl.disable(gl.SCISSOR_TEST);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);

    gl.useProgram(this.weave);
    const w = (name: string) => this.u(this.weave, name);
    gl.bindVertexArray(this.weaveArrays);
    gl.enable(gl.SCISSOR_TEST);
    const v = s.view;
    gl.scissor(Math.round(v.x * ratio), Math.round((height - v.y - v.h) * ratio), Math.max(0, Math.round(v.w * ratio)), Math.max(0, Math.round(v.h * ratio)));
    gl.uniform2f(w("uSize"), width, height);
    gl.uniform1f(w("uRatio"), ratio);
    gl.uniform3fv(w("uInk"), this.inks.flat());
    gl.uniform3fv(w("uFull"), this.full);
    for (const [f, weave] of woven) {
      if (!weave || f.y > v.y + v.h || f.y + f.h < v.y) continue;
      gl.uniform4f(w("uRect"), f.x, f.y, f.w, f.h);
      gl.uniform1i(w("uRow"), weave.row);
      gl.uniform1f(w("uSolid"), weave.solid);
      gl.uniform1f(w("uLive"), f.running ? 1 : 0);
      gl.uniform1fv(w("uMix"), weave.mix);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
    }
    gl.disable(gl.SCISSOR_TEST);

    gl.useProgram(this.line);
    const l = (name: string) => this.u(this.line, name);
    gl.bindVertexArray(this.lineArrays);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.buffer);
    gl.bufferSubData(gl.ARRAY_BUFFER, 0, now);
    gl.uniform2f(l("uSize"), width, height);
    gl.uniform4fv(l("uJoin"), s.join);
    gl.uniform1f(l("uRope"), s.rope);
    gl.uniform1f(l("uThick"), this.thick);
    gl.uniform1f(l("uTime"), this.time);
    gl.uniform1f(l("uRatio"), ratio);
    gl.uniform1f(l("uBase"), s.flowing ? this.faint : 0.6);
    gl.uniform1f(l("uFanEnd"), s.join[3]);
    gl.uniform4fv(l("uWords"), Array.from({ length: NETS }, (_, i) => s.nets[i]?.label).flatMap((b) => (b ? [b.x, b.y, b.w, b.h] : [0, 0, 0, 0])));
    gl.uniform3f(l("uPoint"), point.x, point.y, point.r);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, (STEPS + 1) * 2, N);
    gl.bindVertexArray(null);
  }

  stop() {
    cancelAnimationFrame(this.frame);
    this.until = 0;
  }
}
