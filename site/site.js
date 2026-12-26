"use strict";
const $ = (s) => document.querySelector(s);
const INK = "#0a0a0b", BONE = "#f4f2ee", HEAT = "#ff5a26";
const calm = matchMedia("(prefers-reduced-motion: reduce)");
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));

/** Matches a canvas to its size on screen and returns it in CSS pixels. */
function fit(canvas) {
  const k = Math.min(devicePixelRatio || 1, 2);
  const w = canvas.clientWidth, h = canvas.clientHeight;
  const W = Math.round(w * k), H = Math.round(h * k);
  if (canvas.width !== W || canvas.height !== H) { canvas.width = W; canvas.height = H; }
  const c = canvas.getContext("2d");
  c.setTransform(k, 0, 0, k, 0, 0);
  return [c, w, h];
}

/** A strip with two ends to drag. Values run from 0 to 1. */
function trimmer(name, from, to, paint, changed) {
  const el = document.createElement("div");
  el.className = "track";
  const canvas = document.createElement("canvas");
  el.append(canvas);
  const range = { from, to, el };
  const LEAST = 0.04;
  const grips = ["from", "to"].map((side) => {
    const g = document.createElement("button");
    g.type = "button";
    g.className = "grip";
    g.setAttribute("role", "slider");
    g.setAttribute("aria-label", `${name}, ${side === "from" ? "start" : "end"}`);
    g.setAttribute("aria-valuemin", 0);
    g.setAttribute("aria-valuemax", 100);
    const set = (v) => {
      range[side] = side === "from" ? clamp(v, 0, range.to - LEAST) : clamp(v, range.from + LEAST, 1);
      range.draw();
      changed();
    };
    g.addEventListener("pointerdown", (e) => { g.setPointerCapture(e.pointerId); e.preventDefault(); g.focus({ focusVisible: false }); });
    g.addEventListener("pointermove", (e) => {
      if (!g.hasPointerCapture(e.pointerId)) return;
      const r = el.getBoundingClientRect();
      set((e.clientX - r.left) / r.width);
    });
    g.addEventListener("keydown", (e) => {
      const d = { ArrowLeft: -0.01, ArrowDown: -0.01, ArrowRight: 0.01, ArrowUp: 0.01, PageDown: -0.1, PageUp: 0.1 }[e.key];
      if (d) { e.preventDefault(); set(range[side] + d); }
    });
    el.append(g);
    return [side, g];
  });
  range.draw = () => {
    for (const [side, g] of grips) {
      g.style.left = `${range[side] * 100}%`;
      g.setAttribute("aria-valuenow", Math.round(range[side] * 100));
    }
    const [c, w, h] = fit(canvas);
    if (!w) return;
    c.clearRect(0, 0, w, h);
    paint(c, w, h, range);
  };
  new ResizeObserver(range.draw).observe(el);
  return range;
}

// ------------------------------------------------------------------ the range
// Every frame is written down as plain numbers. The last eight seconds are kept,
// and a saved clip draws the same numbers again.
const KEEP = 8;
const field = $("#field"), tape = $("#tape"), saveButton = $("#save");
let frames = [], clays = [], shards = [], hits = [], shots = [];
let clock = 0, nextThrow = 0.3, last = 0, playing = false, onScreen = true;
let aim = null, bot = { x: 0.6, y: 0.4 }, touched = false, rewind = null;

function throwClay(W, H) {
  const left = Math.random() < 0.5;
  // Mostly over the open right-hand side, away from the headline.
  const start = left ? 0.3 + Math.random() * 0.2 : 1.03;
  clays.push({
    x: start * W, y: H * (0.72 + Math.random() * 0.1),
    vx: (left ? 1 : -1) * W * (0.13 + Math.random() * 0.12),
    vy: -H * (0.9 + Math.random() * 0.13), turn: Math.random() * 6, size: clamp(W / 46, 20, 32),
  });
}
function shoot(x, y, reach) {
  shots.push({ x, y, t: clock });
  const i = clays.findIndex((c) => Math.hypot(c.x - x, c.y - y) < c.size + reach);
  if (i < 0) return false;
  const c = clays.splice(i, 1)[0];
  for (let n = 0; n < 16; n++) {
    const a = Math.random() * 6.283, v = 90 + Math.random() * 380;
    shards.push({ x: c.x, y: c.y, vx: Math.cos(a) * v + c.vx * 0.5, vy: Math.sin(a) * v + c.vy * 0.3, a, spin: Math.random() * 16 - 8, size: c.size * (0.18 + Math.random() * 0.36), t: clock });
  }
  hits.push(clock);
  return true;
}
function step(dt, W, H) {
  clock += dt;
  if (clock > nextThrow) { throwClay(W, H); nextThrow = clock + 0.55 + Math.random() * 0.75; }
  for (const c of clays) { c.vy += H * 0.78 * dt; c.x += c.vx * dt; c.y += c.vy * dt; c.turn += dt * 5; }
  for (const s of shards) { s.vy += H * 0.9 * dt; s.x += s.vx * dt; s.y += s.vy * dt; s.a += s.spin * dt; }
  clays = clays.filter((c) => c.y < H + 60 && c.x > -80 && c.x < W + 120);
  shards = shards.filter((s) => clock - s.t < 1);
  shots = shots.filter((s) => clock - s.t < 0.22);
  hits = hits.filter((t) => clock - t < KEEP);
  // Until someone plays, the range plays by itself.
  if (!touched) {
    const c = clays.find((q) => q.vy > -H * 0.32 && q.x > W * 0.35);
    const to = c ? { x: c.x / W, y: c.y / H } : { x: 0.7, y: 0.4 };
    const k = 1 - Math.exp(-dt * 9);
    bot.x += (to.x - bot.x) * k; bot.y += (to.y - bot.y) * k;
    if (c && Math.hypot(bot.x * W - c.x, bot.y * H - c.y) < 12) shoot(c.x, c.y, 4);
  }
  const at = touched ? aim : { x: bot.x * W, y: bot.y * H };
  frames.push({
    t: clock, W, H, at: at && [at.x, at.y],
    clays: clays.map((c) => [c.x, c.y, c.turn, c.size]),
    shards: shards.map((s) => [s.x, s.y, s.a, s.size, 1 - (clock - s.t)]),
    shots: shots.map((s) => [s.x, s.y, (clock - s.t) / 0.22]),
  });
  while (frames.length && clock - frames[0].t > KEEP) frames.shift();
}
function draw(c, f, aimed) {
  for (const [x, y, a, s, life] of f.shards) {
    c.save(); c.translate(x, y); c.rotate(a);
    c.globalAlpha = clamp(life * 1.6, 0, 1); c.fillStyle = HEAT;
    c.beginPath(); c.moveTo(-s, -s * 0.5); c.lineTo(s, -s * 0.2); c.lineTo(s * 0.1, s * 0.7); c.fill();
    c.restore();
  }
  c.globalAlpha = 1;
  for (const [x, y, turn, s] of f.clays) {
    const lean = Math.sin(turn) * 0.35;
    c.save(); c.translate(x, y); c.rotate(lean);
    c.fillStyle = "#b93a12"; c.beginPath(); c.ellipse(0, s * 0.16, s, s * 0.4, 0, 0, 7); c.fill();
    c.fillStyle = HEAT; c.beginPath(); c.ellipse(0, 0, s, s * 0.4, 0, 0, 7); c.fill();
    c.strokeStyle = "#b93a12"; c.lineWidth = s * 0.07; c.beginPath(); c.ellipse(0, -s * 0.02, s * 0.6, s * 0.22, 0, 0, 7); c.stroke();
    c.restore();
  }
  for (const [x, y, age] of f.shots) {
    c.strokeStyle = BONE; c.globalAlpha = 1 - age; c.lineWidth = 3 * (1 - age) + 0.5;
    c.beginPath(); c.arc(x, y, 12 + age * 46, 0, 7); c.stroke();
  }
  c.globalAlpha = 1;
  if (aimed && f.at) {
    const [x, y] = f.at;
    c.strokeStyle = BONE; c.lineWidth = 2.5; c.beginPath();
    for (const [a, b] of [[1, 0], [-1, 0], [0, 1], [0, -1]]) { c.moveTo(x + a * 7, y + b * 7); c.lineTo(x + a * 18, y + b * 18); }
    c.stroke();
  }
}
/** Bars for how much was going on, notches for hits; now is at the right end. */
function drawTape(cut) {
  const [c, w, h] = fit(tape);
  c.clearRect(0, 0, w, h);
  c.fillStyle = "#2a2a2d";
  for (let s = 0; s <= KEEP; s++) c.fillRect(Math.min(w - 2, (s / KEEP) * w), 0, 2, h);
  const at = (t) => w * (1 - (clock - t) / KEEP);
  const step = 5;
  c.fillStyle = BONE;
  let i = 0;
  for (let x = 0; x < w; x += step) {
    const t = clock - KEEP * (1 - x / w);
    while (i < frames.length - 1 && frames[i].t < t) i++;
    if (!frames.length || t < frames[0].t) continue;
    const f = frames[i], n = f.clays.length * 0.16 + f.shards.length * 0.018 + 0.05;
    const bar = h * clamp(n, 0.05, 0.72);
    c.globalAlpha = cut != null && x > cut * w ? 0.25 : 0.8;
    c.fillRect(x, (h - bar) / 2, 2.5, bar);
  }
  c.globalAlpha = 1; c.fillStyle = HEAT;
  for (const t of hits) c.fillRect(at(t) - 2, 0, 4, h);
  if (cut != null) { c.fillStyle = BONE; c.fillRect(cut * w - 2, 0, 4, h); }
}
function tick(now) {
  if (!playing) return;
  requestAnimationFrame(tick);
  const dt = Math.min((now - last) / 1000, 0.05);
  last = now;
  const [c, W, H] = fit(field);
  c.clearRect(0, 0, W, H);
  if (rewind) {
    rewind.p = Math.min(1, rewind.p + dt / 0.75);
    const back = 1 - rewind.p * rewind.p * (3 - 2 * rewind.p);
    draw(c, frames[Math.floor(back * (frames.length - 1))], true);
    drawTape(back);
    if (rewind.p === 1) { rewind = null; openClip(); }
    return;
  }
  step(dt, W, H);
  draw(c, frames[frames.length - 1], !touched);
  drawTape();
}
function run() {
  const want = onScreen && !document.hidden && !$("#clip").open && (!calm.matches || touched);
  if (want && !playing) { playing = true; last = performance.now(); requestAnimationFrame(tick); }
  playing = want;
}
function still() {
  // Reduced motion: one quiet picture until the person starts the range.
  const [c, W, H] = fit(field);
  if (!frames.length) for (let i = 0; i < 260; i++) step(1 / 60, W, H);
  c.clearRect(0, 0, W, H); draw(c, frames[frames.length - 1], false); drawTape();
}
const place = (e) => { const r = field.getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top }; };
field.addEventListener("pointermove", (e) => { aim = place(e); });
field.addEventListener("pointerdown", (e) => {
  if (e.button || rewind) return;
  if (!touched) { touched = true; run(); }
  aim = place(e);
  const hit = shoot(aim.x, aim.y, e.pointerType === "touch" ? 34 : 14);
  if (hit) $("#hint").textContent = "Nice hit. It’s in the last 8 seconds, so you can still save it.";
});
new IntersectionObserver(([e]) => { onScreen = e.isIntersecting; run(); }).observe(field);
document.addEventListener("visibilitychange", run);
calm.addEventListener("change", run);
new ResizeObserver(() => { if (!playing) still(); }).observe(field);

// ------------------------------------------------------------- the saved clip
const clip = $("#clip"), screen_ = $("#screen");
const sound = new Audio("clip-sound.wav");
sound.preload = "none";
let kept = null, clipTime = 0, clipTrim = null, clipRun = 0;

function save() {
  if (clip.open || rewind || frames.length < 30) return;
  sound.currentTime = 0;
  sound.play().catch(() => {}); // the page still works without it
  if (calm.matches || !playing) openClip(); else rewind = { p: 0 };
}
function openClip() {
  const first = frames[0].t;
  kept = { frames: frames.slice(), hits: hits.map((t) => t - first), first, long: clock - first };
  // Start just before the first hit, as a person would.
  const from = kept.hits.length ? clamp((kept.hits[0] - 1.2) / kept.long, 0, 0.8) : 0;
  clipTrim = trimmer("Clip", from, 1, paintClip, clipText);
  $("#trim").replaceChildren(clipTrim.el);
  // A phone held upright gets a square clip, so the clays stay in the picture.
  const f = kept.frames[0], tall = f.H > f.W;
  screen_.height = tall ? screen_.width : (screen_.width * 9) / 16;
  screen_.style.aspectRatio = tall ? "1" : "";
  const n = kept.hits.length;
  $("#clip-title").textContent = n ? `Clip saved, ${n} hit${n === 1 ? "" : "s"}` : "Clip saved";
  clipTime = from * kept.long;
  clip.showModal();
  run();
  clipText();
  last = performance.now();
  cancelAnimationFrame(clipRun);
  clipRun = requestAnimationFrame(clipTick);
}
function clipText() {
  $("#clip-text").textContent = `${((clipTrim.to - clipTrim.from) * kept.long).toFixed(1)} seconds, saved after it happened. The app does this with your games.`;
}
function paintClip(c, w, h, r) {
  c.fillStyle = INK;
  for (let x = 2; x < w; x += 6) {
    const f = kept.frames[Math.floor((x / w) * (kept.frames.length - 1))];
    const bar = h * clamp(f.clays.length * 0.16 + f.shards.length * 0.018 + 0.06, 0.06, 0.8);
    c.globalAlpha = x / w >= r.from && x / w <= r.to ? 0.85 : 0.18;
    c.fillRect(x, (h - bar) / 2, 3, bar);
  }
  c.globalAlpha = 1; c.fillStyle = HEAT;
  const x = (clipTime / kept.long) * w;
  c.fillRect(x - 1, 0, 2, h);
}
function clipTick(now) {
  if (!clip.open) return;
  clipRun = requestAnimationFrame(clipTick);
  const dt = Math.min((now - last) / 1000, 0.05);
  last = now;
  clipTime += dt;
  const a = clipTrim.from * kept.long, b = clipTrim.to * kept.long;
  if (clipTime > b || clipTime < a) clipTime = a;
  const list = kept.frames;
  let lo = 0, hi = list.length - 1;
  while (lo < hi) { const m = (lo + hi) >> 1; if (list[m].t - kept.first < clipTime) lo = m + 1; else hi = m; }
  const f = list[lo], c = screen_.getContext("2d"), W = screen_.width, H = screen_.height;
  // Fill the picture, leaning to the right where the clays fly.
  const k = Math.max(W / f.W, H / f.H);
  c.setTransform(1, 0, 0, 1, 0, 0);
  c.fillStyle = "#161618"; c.fillRect(0, 0, W, H);
  c.setTransform(k, 0, 0, k, (W - f.W * k) * 0.75, (H - f.H * k) * (H === W ? 0.15 : 0.35));
  draw(c, f, true);
  clipTrim.draw();
}
saveButton.addEventListener("click", save);
addEventListener("keydown", (e) => {
  if (e.key === "F9" && e.ctrlKey && e.shiftKey && onScreen) { e.preventDefault(); save(); }
});
$("#close").addEventListener("click", () => clip.close());
$("#again").addEventListener("click", () => clip.close());
clip.addEventListener("click", (e) => { if (e.target === clip) clip.close(); });
clip.addEventListener("close", () => { frames = []; clays = []; shards = []; hits = []; shots = []; nextThrow = clock; run(); });

// --------------------------------------------------------------------- scenes
const shotsList = document.querySelectorAll(".shots img"), scenes = document.querySelectorAll(".switcher button");
scenes.forEach((b) => b.addEventListener("click", () => {
  scenes.forEach((o) => o.setAttribute("aria-pressed", o === b));
  shotsList.forEach((img, i) => { img.hidden = i !== Number(b.dataset.shot); });
}));

// --------------------------------------------------------------------- editor
const LONG = 22;
const strip = new Image();
strip.src = "img/strip.webp";
const bump = (t, mid, wide) => Math.exp(-(((t - mid) / wide) ** 2));
const voices = {
  Game: (t) => 0.16 + 0.5 * bump(t, 5, 1.6) + 0.8 * bump(t, 12.6, 1.5) + 0.45 * bump(t, 18, 2),
  Chat: (t) => 0.75 * bump(t, 3, 0.9) + 0.6 * bump(t, 13.8, 1.1) + 0.7 * bump(t, 16, 0.8),
  Mic: (t) => 0.55 * bump(t, 1.4, 0.7) + 0.5 * bump(t, 7.5, 0.8) + 0.95 * bump(t, 13.4, 1.2) + 0.5 * bump(t, 20, 0.7),
};
const noise = (n) => { const v = Math.sin(n * 127.1 + 11.7) * 43758.5453; return v - Math.floor(v); };
const lanes = [];
let head = 0, rolling = false, headLast = 0;

function wave(name) {
  return (c, w, h, r) => {
    const lane = lanes.find((l) => l.name === name);
    c.fillStyle = INK;
    for (let x = 1, i = 0; x < w; x += 5, i++) {
      const p = x / w, bar = Math.max(2, h * 0.86 * clamp(voices[name](p * LONG) * (0.35 + 0.65 * noise(i + name.length * 99)), 0, 1));
      c.globalAlpha = p < r.from || p > r.to || lane?.muted ? 0.16 : 0.9;
      c.fillRect(x, (h - bar) / 2, 3, bar);
    }
    c.globalAlpha = 1;
  };
}
function film(c, w, h, r) {
  const tile = (h * 16) / 9;
  if (strip.complete && strip.naturalWidth) for (let x = 0; x < w; x += tile) c.drawImage(strip, x, 0, tile, h);
  c.fillStyle = "rgb(228 224 216 / .84)";
  c.fillRect(0, 0, r.from * w, h);
  c.fillRect(r.to * w, 0, w, h);
}
const headLine = document.createElement("div");
headLine.className = "head-line";
for (const [name, from, to] of [["Video", 0.12, 0.94], ["Game", 0.12, 0.94], ["Chat", 0.55, 0.8], ["Mic", 0.5, 0.72]]) {
  const row = document.createElement("div");
  row.className = "lane";
  const label = document.createElement("div");
  label.className = "lane-name";
  label.append(name);
  const lane = { name, muted: false };
  lanes.push(lane);
  if (name !== "Video") {
    const b = document.createElement("button");
    b.type = "button"; b.textContent = "Mute";
    b.setAttribute("aria-label", `Mute ${name}`);
    b.setAttribute("aria-pressed", false);
    b.addEventListener("click", () => {
      lane.muted = !lane.muted;
      b.setAttribute("aria-pressed", lane.muted);
      b.textContent = lane.muted ? "Muted" : "Mute";
      lane.range.draw(); showHead();
    });
    label.append(b);
  }
  lane.range = trimmer(name, from, to, name === "Video" ? film : wave(name), () => showHead());
  row.append(label, lane.range.el);
  $("#lanes").append(row);
}
$("#lanes").append(headLine);
strip.addEventListener("load", () => lanes[0].range.draw());
head = lanes[0].range.from;

function showHead() {
  const v = lanes[0].range;
  head = clamp(head, v.from, v.to);
  const box = v.el, base = $("#lanes").getBoundingClientRect(), r = box.getBoundingClientRect();
  headLine.style.left = `${r.left - base.left + head * r.width}px`;
  const t = head * LONG;
  $("#time").textContent = `0:${t.toFixed(1).padStart(4, "0")}`;
  const heard = lanes.slice(1).filter((l) => !l.muted && head >= l.range.from && head <= l.range.to).map((l) => l.name.toLowerCase());
  $("#hear").textContent = heard.length ? `Here you hear ${heard.length > 1 ? `${heard.slice(0, -1).join(", ")} and ${heard.at(-1)}` : heard[0]}` : "Silent here";
}
function roll(now) {
  if (!rolling) return;
  head += Math.min((now - headLast) / 1000, 0.05) / LONG * 2;
  headLast = now;
  if (head >= lanes[0].range.to) { head = lanes[0].range.from; setRolling(false); }
  showHead();
  requestAnimationFrame(roll);
}
function setRolling(on) {
  rolling = on;
  $("#play").textContent = on ? "Pause" : "Play";
  if (on) { headLast = performance.now(); requestAnimationFrame(roll); }
}
$("#play").addEventListener("click", () => setRolling(!rolling));
new IntersectionObserver(([e]) => { if (!e.isIntersecting && rolling) setRolling(false); }).observe($("#desk"));
new ResizeObserver(showHead).observe($("#lanes"));
showHead();
