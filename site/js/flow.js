// The lines behind the page. The same 200 of them change shape from section to section:
// three networks that join, the bands you set, a file filling up, a narrow place, a photograph, the name.
import { nets, changed } from "./nets.js";
import { makeFile, COLS } from "./file.js";

export const still = matchMedia("(prefers-reduced-motion: reduce)");

const N = 200, STEPS = 220;
const SHARE = [100, 60, 40];

const VERTEX = `#version 300 es
precision highp float;
precision highp int;
layout(location=0) in vec2 a;
layout(location=1) in vec4 b;
uniform vec2 uSize;
uniform int uA, uB;
uniform float uMorph, uTime, uNeck, uTwist, uRows;
uniform vec3 uFlow, uSpeed, uPoint;
uniform vec2 uBand[3];
uniform vec4 uJoin, uRect[8], uRow[3];
out float vX, vY, vT, vD, vHalf, vAlpha;
flat out vec4 vLine;
flat out float vW;
const float N = ${N}.;

// x, y, half the width, strength
vec4 at(int k, float t) {
  int n = int(b.x);
  float id = b.z, rank = b.y, spare = mod(id, 2.);
  float sum = max(.001, uFlow.x + uFlow.y + uFlow.z);
  float before = n == 0 ? 0. : n == 1 ? uFlow.x : uFlow.x + uFlow.y;
  float all = (before + rank * uFlow[n]) / sum;
  vec4 q = uRect[k];
  float x = q.x + (t * 1.04 - .02) * q.z;
  if (k == 0) {
    float u = (x - q.x) / q.z;
    float y = mix(uBand[n].x, uBand[n].y, rank) + sin(u * 4.6 - uTime * .22 + rank * 1.3 + b.x * 2.1) * .008;
    float j = clamp((u - uJoin.x) / (uJoin.y - uJoin.x), 0., 1.);
    j = j * j * j * (j * (j * 6. - 15.) + 10.);
    float turn = 6.28318 * all + (u - uJoin.y) * uTwist - uTime * .42;
    float rope = uJoin.z + uJoin.w * sqrt(sum) * sin(turn);
    float near = cos(turn) * .5 + .5;
    return vec4(x, q.y + q.w * mix(y, rope, j), mix(.6, .45 + .5 * near, j), (1. - spare) * mix(1., .3 + .7 * near, j));
  }
  if (k == 1) {
    vec4 r = uRow[n];
    return vec4(r.x + t * r.z * uSpeed[n], r.y + (rank * .98 + .01) * r.w, .6, 1. - spare);
  }
  if (k == 2) return vec4(q.x + t * q.z, q.y + (id + .5) * q.w / uRows, max(.5, q.w / uRows * .5 - .5), step(id, uRows - .5));
  if (k == 3) return vec4(x, q.y + all * q.w, .6, 1. - spare);
  if (k == 4) {
    float d = (x - q.x - uNeck * q.z) / (.07 * uSize.x + 26.);
    return vec4(x, q.y + q.w * (.5 + (all - .5) * (1. - .94 * exp(-d * d))), .6, 1. - spare);
  }
  if (k == 5) return vec4(x, (id + .5) * uSize.y / N, uSize.y / N * .5 + 1., 1.);
  if (k == 6) return vec4(x, q.y + (id + .5) * q.w / N, .5, 1.);
  return vec4(x, q.y + (id + .5) * q.w / N, .5, 1. - spare);
}

vec4 blend(float t, float w) { return uA == uB ? at(uA, t) : mix(at(uA, t), at(uB, t), w); }

vec4 place(float t, float w, float side) {
  vec4 p = blend(t, w);
  // A stone in the stream: the lines part around the pointer.
  vec2 d = (p.xy - uPoint.xy) / (uPoint.z + .001);
  p.y += side * uPoint.z * exp(-d.x * d.x * .42 - abs(d.y) * .85);
  return p;
}

void main() {
  float lag = abs(b.z / N - .5) * 2.;
  float w = clamp(uMorph * 1.5 - lag * .5, 0., 1.);
  // Daylight rises from the bottom edge, together with the section it belongs to.
  if (uB == 5) w = clamp((b.z / N - 1. + uMorph * 1.2) / .2, 0., 1.);
  w = w * w * (3. - 2. * w);
  // Which side a line takes is settled where it meets the pointer, so it never tears.
  float side = blend(clamp((uPoint.x / uSize.x + .02) / 1.04, 0., 1.), w).y < uPoint.y ? -1. : 1.;
  vec4 p = place(a.x, w, side), q = place(a.x + .003, w, side);
  vec2 along = normalize(q.xy - p.xy + vec2(1e-4, 0.));
  float reach = max(p.z, (uA >= 5 || uB >= 5) ? uSize.y / N * .5 + 1. : 0.) + 1.;
  vec2 s = p.xy + vec2(-along.y, along.x) * a.y * reach;
  vX = p.x; vY = p.y; vT = a.x; vD = a.y * reach; vHalf = p.z; vAlpha = p.w;
  vLine = b; vW = w;
  gl_Position = vec4(s.x / uSize.x * 2. - 1., 1. - s.y / uSize.y * 2., 0., 1.);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
precision highp int;
in float vX, vY, vT, vD, vHalf, vAlpha;
flat in vec4 vLine;
flat in float vW;
uniform vec2 uSize;
uniform int uA, uB;
uniform float uTime, uRatio, uKill, uReveal, uPhotoShape;
uniform vec3 uInk[3], uPaper, uFlow;
uniform vec2 uGate[3];
uniform vec4 uRect[8];
uniform sampler2D uFile, uPhoto, uWord;
out vec4 o;
const float N = ${N}.;
float on(int k) { return (uA == k ? (uA == uB ? 1. : 1. - vW) : 0.) + (uB == k && uA != uB ? vW : 0.); }
void main() {
  int n = int(vLine.x);
  float id = vLine.z, chance = vLine.w;
  vec3 c = uInk[n];
  float half_ = vHalf;
  // The pieces running along a line, quicker on a quicker network.
  float run = fract((vX - uTime * (90. + 260. * uFlow[n])) / (240. + 300. * chance) + chance * 9.);
  float pulse = smoothstep(.55, 1., run);
  float a = vAlpha * mix(.36, 1., pulse);
  a *= mix(1., smoothstep(uGate[n].x - .05, uGate[n].x, vT) * (1. - smoothstep(uGate[n].y - .05, uGate[n].y, vT)), on(0) + on(1) + on(3) + on(4));

  float f = on(3);
  if (f > 0.) {
    float x = vX / uSize.x, cut = 1.;
    for (int i = 0; i < 12; i++) {
      float c0 = .05 + float(i) * .079 + .022 * sin(float(i) * 2.4);
      float wide = i == 7 ? .02 : .0045;
      cut = min(cut, smoothstep(wide, wide + .0012, abs(x - c0)));
    }
    a *= mix(1., cut * (step(x, uKill + (chance - .5) * .07)), f);
  }
  a = mix(a, min(1., a * 1.7), f);
  f = on(2);
  if (f > 0.) {
    float at = clamp(vT, 0., .9999) * ${COLS}.;
    vec4 d = texelFetch(uFile, ivec2(int(at), int(id)), 0);
    float in_ = fract(at);
    vec3 who = uInk[int(d.r * 255. + .5)];
    float full = step(in_, d.g) * step(.001, d.g);
    c = mix(c, mix(uInk[0], who, full), f);
    a = mix(a, vAlpha * mix(.11, 1., full) * step(.06, in_), f);
  }
  f = on(5);
  if (f > 0.) { c = mix(c, uPaper, f); a = mix(a, 1., f); }
  f = on(6);
  if (f > 0.) {
    vec4 q = uRect[6];
    float shape = q.z / q.w;
    vec2 fit = shape > uPhotoShape ? vec2(1., uPhotoShape / shape) : vec2(shape / uPhotoShape, 1.);
    vec2 here = vec2(gl_FragCoord.x / uRatio, uSize.y - gl_FragCoord.y / uRatio);
    vec2 mid = (vec2(here.x, vY) - q.xy) / q.zw, exact = (here - q.xy) / q.zw;
    float light = dot(texture(uPhoto, (mid - .5) * fit + .5).rgb, vec3(.3, .59, .11));
    vec3 real = texture(uPhoto, (exact - .5) * fit + .5).rgb;
    float pitch = q.w / N, r = clamp(uReveal * 1.7 - .7 * (1. - id / N), 0., 1.);
    r = r * r * (3. - 2. * r);
    half_ = mix(half_, mix(.2 + smoothstep(.1, .8, light) * pitch * .47, pitch * .5 + 1., r), f);
    c = mix(c, mix(uInk[0], real, r), f);
    a = mix(a, 1., f);
  }
  f = on(7);
  if (f > 0.) {
    vec4 q = uRect[7];
    float ink = texture(uWord, vec2((vX - q.x) / q.z, (vY - q.y) / q.w)).r;
    half_ = mix(half_, mix(.5, q.w / N * .74, ink), f);
    a = mix(a, vAlpha * mix(.2 + .5 * pulse, 1., ink), f);
    c = mix(c, mix(c, uInk[0], ink), f);
  }
  if (uA != uB && uB != 5) a *= 1. - 2.6 * vW * (1. - vW);
  a *= clamp((half_ - abs(vD)) * uRatio + .5, 0., 1.);
  o = vec4(c * a, a);
}`;

const colour = (name) => {
  const hex = getComputedStyle(document.documentElement).getPropertyValue(name).trim().slice(1);
  return [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
};

export function flow(told = () => {}) {
  const canvas = document.createElement("canvas");
  canvas.className = "flow";
  canvas.setAttribute("aria-hidden", "true");
  const gl = canvas.getContext("webgl2", { antialias: false, alpha: true, powerPreference: "high-performance" });
  if (!gl) return false;
  const program = gl.createProgram();
  for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) { console.error(gl.getShaderInfoLog(shader)); return false; }
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) { console.error(gl.getProgramInfoLog(program)); return false; }
  gl.useProgram(program);
  document.body.prepend(canvas);
  document.documentElement.classList.add("live");

  const u = new Proxy({}, { get: (seen, name) => (name in seen ? seen[name] : (seen[name] = gl.getUniformLocation(program, name))) });
  const strip = new Float32Array((STEPS + 1) * 4);
  for (let i = 0; i <= STEPS; i++) strip.set([i / STEPS, -1, i / STEPS, 1], i * 4);
  const lines = new Float32Array(N * 4);
  let at = 0;
  SHARE.forEach((count, n) => {
    for (let i = 0; i < count; i++, at++) lines.set([n, i / (count - 1), at, Math.abs(Math.sin(at * 78.233) * 43758.5453) % 1], at * 4);
  });
  [[strip, 2, 0], [lines, 4, 1]].forEach(([data, size, divisor], i) => {
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
    gl.enableVertexAttribArray(i);
    gl.vertexAttribPointer(i, size, gl.FLOAT, false, 0, 0);
    gl.vertexAttribDivisor(i, divisor);
  });
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

  const texture = (unit, filter) => {
    const made = gl.createTexture();
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.bindTexture(gl.TEXTURE_2D, made);
    for (const side of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, side, gl.CLAMP_TO_EDGE);
    for (const way of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, way, filter);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 1, 1, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
    return (source) => {
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, source);
    };
  };
  texture(0, gl.NEAREST);
  const setPhoto = texture(1, gl.LINEAR), setWord = texture(2, gl.LINEAR);
  gl.uniform1i(u.uFile, 0); gl.uniform1i(u.uPhoto, 1); gl.uniform1i(u.uWord, 2);
  gl.uniform3fv(u["uInk"], [...colour("--ink"), ...colour("--accent"), ...colour("--steel")]);
  gl.uniform3fv(u.uPaper, colour("--paper"));

  let file = { run() {} };
  const sections = [...document.querySelectorAll("[data-scene]")].map((el) => ({
    el, scene: +el.dataset.scene, ready: "ready" in el.dataset, field: el.querySelector(".field") || el, hold: 0,
  }));
  const bands = [...document.querySelectorAll(".band[data-net]")];
  const photo = document.querySelector("img[data-photo]");
  if (photo) {
    const use = () => { setPhoto(photo); gl.uniform1f(u.uPhotoShape, photo.naturalWidth / photo.naturalHeight); draw(); };
    photo.decode().then(use, () => {});
  }
  if (sections.some((s) => s.scene === 7)) document.fonts.load("800 100px Archivo", "Confluo").then(() => {
    const word = document.createElement("canvas");
    word.width = 2048; word.height = 512;
    const ctx = word.getContext("2d");
    ctx.fontStretch = "condensed";
    ctx.font = "800 400px Archivo";
    const m = ctx.measureText("Confluo");
    const side = 66;
    ctx.setTransform((word.width - side * 2) / (m.actualBoundingBoxLeft + m.actualBoundingBoxRight), 0, 0, (word.height - 24) / (m.actualBoundingBoxAscent + m.actualBoundingBoxDescent), side, 12);
    ctx.fillStyle = "#fff";
    ctx.fillText("Confluo", m.actualBoundingBoxLeft, m.actualBoundingBoxAscent);
    setWord(word);
    draw();
  });

  const share = nets.map((n) => n.speed / 660), speed = nets.map((n) => n.speed / 1000), gate = nets.map((_, n) => [-0.1, still.matches ? 1.2 : -0.25 * n]);
  const point = { x: -999, y: -999, r: 0, want: 0, seen: 0 };
  if (matchMedia("(hover: hover)").matches && !still.matches) {
    addEventListener("pointermove", (e) => { if (!point.r) { point.x = e.clientX; point.y = e.clientY; } point.tx = e.clientX; point.ty = e.clientY; point.want = 64; }, { passive: true });
    document.documentElement.addEventListener("pointerleave", () => { point.want = 0; });
  }

  let width = 0, height = 0, ratio = 1, time = 3, neck = 0.1, before = performance.now();
  const size = () => {
    width = document.documentElement.clientWidth; height = innerHeight; ratio = Math.min(2, devicePixelRatio || 1);
    canvas.width = Math.round(width * ratio); canvas.height = Math.round(height * ratio);
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.uniform2f(u.uSize, width, height); gl.uniform1f(u.uRatio, ratio);
    const tall = width <= 820;
    gl.uniform2fv(u.uBand, tall ? [0.585, 0.69, 0.82, 0.88, 0.935, 0.975] : [0.115, 0.3, 0.8, 0.9, 0.93, 0.985]);
    gl.uniform4f(u.uJoin, tall ? 0.3 : 0.5, tall ? 0.84 : 0.83, tall ? 0.765 : 0.53, tall ? 0.062 : 0.105);
    gl.uniform1f(u.uTwist, tall ? 3 : 7);
  };

  const rects = new Float32Array(32);
  function measure() {
    let now = 0;
    sections.forEach((s, i) => {
      const r = s.el.getBoundingClientRect();
      s.top = r.top;
      s.seen = r.top < height && r.bottom > 0;
      s.hold = Math.min(1, Math.max(0, -r.top / Math.max(1, r.height - height)));
      if (r.top < height - 1) now = i;
      if (!s.seen) return;
      const f = s.field.getBoundingClientRect();
      let { y, height: h } = f;
      if (s.scene === 2) { const pitch = Math.max(2, Math.ceil((h / N) * ratio)) / ratio, rows = Math.min(N, Math.floor(h / pitch)); if (rows !== file.rows) { file = makeFile(rows); file.run(still.matches ? 16 : 5); gl.uniform1f(u.uRows, rows); } h = pitch * rows; y = Math.round(y * ratio) / ratio; }
      rects.set([s.scene === 3 || s.scene === 4 ? 0 : f.x, y, s.scene === 3 || s.scene === 4 ? width : f.width, h], s.scene * 4);
    });
    const b = sections[now], a = sections[now - 1];
    const begin = b.scene === 5 ? 1 : 0.72;
    let morph = !a || b.ready ? 1 : Math.min(1, Math.max(0, (begin - b.top / height) / begin));
    if (still.matches) morph = morph > 0.5 ? 1 : 0;
    return morph >= 1 || !a ? { a: b, b, morph: 0 } : morph <= 0 ? { a, b: a, morph: 0 } : { a, b, morph };
  }

  function draw() {
    const view = measure();
    if (!sections.some((s) => s.seen)) return false;
    const scenes = [view.a.scene, view.b.scene];
    gl.uniform1i(u.uA, scenes[0]); gl.uniform1i(u.uB, scenes[1]);
    gl.uniform1f(u.uMorph, view.morph); gl.uniform1f(u.uTime, time);
    gl.uniform4fv(u.uRect, rects);
    gl.uniform3fv(u.uFlow, share); gl.uniform3fv(u.uSpeed, speed); gl.uniform2fv(u.uGate, gate.flat());
    if (scenes.includes(1)) gl.uniform4fv(u.uRow, bands.flatMap((el) => { const r = el.getBoundingClientRect(); return [r.x, r.y, r.width, r.height]; }));
    if (scenes.includes(2) && file.data) {
      gl.activeTexture(gl.TEXTURE0);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, COLS, file.rows, 0, gl.RGBA, gl.UNSIGNED_BYTE, file.data);
    }
    const hold = (scene) => { const s = sections.find((one) => one.scene === scene); return s ? s.hold : 0; };
    gl.uniform1f(u.uKill, still.matches ? 2 : 0.42 + hold(3) * 1);
    const five = hold(4) * 5, place = Math.min(4, Math.floor(five)), want = (place + 0.5) / 5;
    neck += (want - neck) * (still.matches ? 1 : 0.07);
    gl.uniform1f(u.uNeck, neck);
    const reveal = still.matches ? (hold(6) > 0.3 ? 1 : 0) : Math.min(1, Math.max(0, hold(6) * 1.7 - 0.25));
    gl.uniform1f(u.uReveal, reveal);
    const free = [0, 3, 4, 6].includes(scenes[1]);
    gl.uniform3f(u.uPoint, point.x, point.y, free ? point.r * (scenes[1] === 6 ? 1 - reveal : 1) : 0);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, (STEPS + 1) * 2, N);
    told({ scene: view.b.scene, place, reveal, file });
    return true;
  }

  function settle(dt) {
    nets.forEach((net, n) => {
      const go = still.matches ? 1 : 1 - Math.exp(-dt * 4);
      const flowing = net.on && net.speed > 0;
      share[n] += ((flowing ? net.speed / 660 : 0) - share[n]) * go;
      speed[n] += (net.speed / 1000 - speed[n]) * Math.min(1, go * 4);
      // Cut at the source, a network runs dry from its start; let back in, it fills from its start.
      const g = gate[n], step = still.matches ? 9 : dt * 1.3;
      if (flowing) {
        if (g[0] > 1) { g[0] = -0.1; g[1] = 0; }
        if (g[0] > 0) g[0] = -0.1;
        g[1] = Math.min(1.2, g[1] + step);
      } else g[0] = Math.min(1.2, g[0] + step);
    });
    point.r += (point.want - point.r) * (1 - Math.exp(-dt * 6));
    if (point.want) { point.x += (point.tx - point.x) * (1 - Math.exp(-dt * 12)); point.y += (point.ty - point.y) * (1 - Math.exp(-dt * 12)); }
  }

  size();
  addEventListener("resize", () => { size(); draw(); });
  if (still.matches) {
    draw();
    const again = () => { settle(1); draw(); };
    changed(() => { file.run(3); again(); });
    addEventListener("scroll", () => requestAnimationFrame(again), { passive: true });
    again();
  } else {
    const tick = (now) => {
      const dt = Math.min(0.05, (now - before) / 1000);
      before = now;
      time += dt;
      settle(dt);
      if (sections.some((s) => s.scene === 2 && s.seen)) file.run(dt);
      draw();
      requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  }
  return true;
}
