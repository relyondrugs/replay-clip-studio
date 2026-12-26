"use strict";
const $ = (s) => document.querySelector(s);
const INK = "#0a0a0b", LONG = 8;
const calm = matchMedia("(prefers-reduced-motion: reduce)");
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));
const make = (tag, cls, text) => { const e = document.createElement(tag); if (cls) e.className = cls; if (text) e.textContent = text; return e; };
const icon = (id) => { const s = document.createElementNS("http://www.w3.org/2000/svg", "svg"), u = document.createElementNS(s.namespaceURI, "use"); u.setAttribute("href", `#i-${id}`); s.append(u); s.setAttribute("aria-hidden", true); return s; };
/** Loudness of each sound track in the 8 second clip, 200 steps, measured from the files. */
const PEAKS = {"game":[66,74,68,61,68,49,39,44,34,37,36,43,44,40,41,45,45,34,44,56,40,38,51,41,39,41,37,37,53,47,36,41,33,31,38,42,42,44,37,35,40,38,34,33,36,35,36,32,31,34,29,28,29,27,26,26,26,26,26,26,23,25,25,25,24,26,24,23,23,25,21,23,21,19,17,18,17,16,14,16,16,26,52,57,79,74,45,67,97,64,49,85,99,92,70,58,56,36,35,38,35,24,27,26,24,29,37,49,47,42,49,44,40,35,33,30,29,38,34,38,34,30,31,36,32,33,28,27,30,28,27,32,25,30,29,27,28,28,25,28,25,27,29,26,29,32,25,24,27,23,24,27,36,34,42,28,25,32,28,40,32,30,27,29,27,24,29,25,24,27,25,30,26,27,28,26,27,24,25,28,25,26,26,24,24,25,26,24,27,24,24,21,23,26,24,25,26,24,29,28],"chat":[0,0,0,0,0,0,0,0,0,0,0,0,1,12,18,52,68,68,34,22,60,69,44,62,73,64,42,12,3,7,6,4,5,9,14,52,57,67,44,60,99,91,61,23,13,6,11,5,9,15,44,77,63,55,60,64,68,65,63,46,22,10,7,1,11,10,1,0,0,0,1,29,20,10,10,10,11,51,18,9,35,69,31,14,19,41,48,43,10,12,8,5,9,26,40,34,42,54,65,38,10,12,17,25,18,14,7,1,19,26,23,20,6,18,29,43,31,31,39,44,27,30,22,37,39,41,33,9,19,45,25,12,9,25,42,41,36,30,13,13,8,1,1,1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"mic":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,5,16,27,30,45,88,87,66,63,56,41,50,80,80,62,57,36,40,71,87,68,58,48,38,79,89,66,49,31,25,37,89,99,96,89,84,78,79,75,72,59,40,26,16,11,4,3,4,4,6,9,11,11,6,7,30,16,7,4,38,30,7,5,25,29,9,5,51,63,12,6,28,35,7,12,20,20,18,15,12,2,7,12,15,17,16,15,12,10,3,1,5,11,13,19,15,72,61,37,21,14,19,26,9,62,45,24,27,36,27,21,21,33,35,38,28,52,56,25,36,14,3,16,19,34,25,7,2,3,17,16,13,11,4,6,1,3,1,0,0,0,0,0,0,0,0,0]};
const level = (name, t) => PEAKS[name][clamp(Math.floor((t / LONG) * 200), 0, 199)] / 99;

/** Plays a video while it is on screen, loading it the first time. */
function start(v) { if (v.dataset.src) { v.src = v.dataset.src; delete v.dataset.src; } if (!calm.matches) v.play().catch(() => {}); }

// ------------------------------------------------- the stage: game, then app
const stage = $("#stage"), app = $("#app"), preview = $("#preview"), hero = $("#hero"), nav = $("#nav"), title = $("#stage-title");
let progress = 0;
function layout() {
  const room = stage.offsetHeight - innerHeight;
  let p = clamp(scrollY / (room * 0.8), 0, 1);
  if (calm.matches) p = p < 0.4 ? 0 : 1;
  progress = p;
  const e = p * p * (3 - 2 * p), pin = stage.firstElementChild;
  const w = preview.offsetWidth, h = preview.offsetHeight, x = preview.offsetLeft + w / 2, y = preview.offsetTop + h / 2;
  const big = Math.max(pin.clientWidth / w, pin.clientHeight / h) * 1.005;
  const dx = (pin.clientWidth / 2 - app.offsetLeft - x) * (1 - e), dy = (pin.clientHeight / 2 - app.offsetTop - y) * (1 - e);
  app.style.transformOrigin = `${x}px ${y}px`;
  app.style.transform = p === 1 ? "none" : `translate(${dx}px, ${dy}px) scale(${big ** (1 - e)})`;
  hero.style.opacity = clamp(1 - p * 3.2, 0, 1);
  hero.style.visibility = p > 0.32 ? "hidden" : "visible";
  title.style.opacity = clamp((p - 0.86) / 0.14, 0, 1);
  nav.classList.toggle("clear", scrollY < room * 0.5);
  if (p < 0.3 && scene !== 0) pick(0);
}
addEventListener("scroll", layout, { passive: true });
addEventListener("resize", layout);
app.addEventListener("focusin", (e) => { if (progress < 1 && e.target.matches(":focus-visible")) scrollTo(0, (stage.offsetHeight - innerHeight) * 0.9); });

// ---------------------------------------------------------- the app's controls
const back = $("#shot0back"), pip = $("#pip"), shots = [$("#shot0"), $("#shot1"), $("#shot2")];
const SCENES = [
  { name: "Ranked", game: "Fortnite", clip: "Victory Royale", sources: [["Fortnite", "pad"]] },
  { name: "With friends", game: "Fortnite", clip: "Build fight", sources: [["Friend’s view", "screen"], ["Fortnite", "pad"]] },
  { name: "Practice", game: "Fortnite", clip: "Practice builds", sources: [["Fortnite", "pad"]] },
];
let scene = 0, replayOn = true, length = 30, held = 8, recording = 0, rewinding = false;
const hidden = new Set(), muted = new Set();

SCENES.forEach((s, i) => {
  const b = make("button", "", s.name);
  b.type = "button"; b.setAttribute("aria-pressed", i === 0);
  b.addEventListener("click", () => pick(i));
  $("#scenes").append(b);
});
function pick(i) {
  scene = i;
  [...$("#scenes").children].forEach((b, n) => b.setAttribute("aria-pressed", n === i));
  $("#pill-game").textContent = SCENES[i].game;
  show();
  $("#sources").replaceChildren(...SCENES[i].sources.map(([name, ic]) => {
    const row = make("div"), eye = make("button");
    row.append(icon(ic), name, eye); eye.append(icon("eye")); eye.type = "button";
    const sync = () => { const off = hidden.has(name); row.className = off ? "off" : ""; eye.setAttribute("aria-label", `${off ? "Show" : "Hide"} ${name}`); };
    eye.addEventListener("click", () => { hidden.has(name) ? hidden.delete(name) : hidden.add(name); sync(); show(); });
    sync();
    return row;
  }));
}
function show() {
  shots.forEach((v, n) => {
    const on = n === scene;
    v.classList.toggle("live", on && !hidden.has(SCENES[n].game));
    if (on) start(v); else if (n) v.pause();
  });
  const two = scene === 1 && !hidden.has("Friend’s view");
  pip.classList.toggle("live", two);
  if (two) start(pip); else pip.pause();
}
const meters = [["Game", "pad"], ["Chat", "chat"], ["Mic", "mic"]].map(([name, ic]) => {
  const c = make("div", "chan"), top = make("span"), m = make("div", "m"), l = make("i"), r = make("i"), b = make("button", "", "Mute");
  top.append(icon(ic), name); m.append(l, r, make("b")); b.type = "button"; b.setAttribute("aria-label", `Mute ${name}`); b.setAttribute("aria-pressed", false);
  b.addEventListener("click", () => { muted.has(name) ? muted.delete(name) : muted.add(name); const on = muted.has(name); b.setAttribute("aria-pressed", on); b.textContent = on ? "Muted" : "Mute"; });
  c.append(top, m, b); $("#mixer").append(c);
  return { name, l, r, v: 0 };
});

const latest = $("#latest");
function addClip(name, when, picture, fresh) {
  const li = make("li", fresh ? "new" : "");
  li.append(picture, name, make("small", "", when));
  latest.prepend(li);
  while (latest.children.length > 6) latest.lastChild.remove();
}
for (const [n, name, when] of [[4, "Hard landing", "Yesterday, 21:08"], [6, "Top floor", "Today, 18:39"], [5, "One pump", "Today, 20:12"]]) {
  const img = new Image(); img.src = `media/clip${n}.webp`; img.alt = ""; addClip(name, when, img);
}
const sound = new Audio("clip-sound.wav");
sound.preload = "none";
let toastTimer = 0;
function store() {
  const v = shots[scene], c = make("canvas"); c.width = 320; c.height = 180;
  c.getContext("2d").drawImage(v, 0, 0, 320, 180);
  addClip(SCENES[scene].clip, "Just now", c, true);
  $("#toast").textContent = "Clip saved"; $("#toast").classList.add("on");
  clearTimeout(toastTimer); toastTimer = setTimeout(() => $("#toast").classList.remove("on"), 2200);
}
function save() {
  if (rewinding || !replayOn) return;
  sound.currentTime = 0; sound.play().catch(() => {});
  if (progress > 0.3 || calm.matches || back.readyState < 2) { store(); if (progress <= 0.3) said(); return; }
  // On the full-screen game: run the last seconds backwards, then play the clip.
  const v = shots[0];
  rewinding = true;
  v.pause();
  store();
  back.currentTime = clamp((LONG - v.currentTime) / 5, 0, back.duration - 0.05);
  back.play().then(() => back.classList.add("live")).catch(finish);
  back.onended = finish;
}
function finish() {
  if (!rewinding) return;
  rewinding = false;
  const v = shots[0];
  v.currentTime = 0;
  v.play().catch(() => {});
  v.addEventListener("seeked", () => back.classList.remove("live"), { once: true });
  said();
}
function said() { $("#hint").textContent = "Saved. Scroll down and it’s in the app, under Latest clips."; }
$("#save").addEventListener("click", save);
$("#app-save").addEventListener("click", save);
addEventListener("keydown", (e) => { if (e.key === "F9" && e.ctrlKey && e.shiftKey && scrollY < stage.offsetHeight) { e.preventDefault(); save(); } });
$("#replay").addEventListener("click", (e) => {
  replayOn = !replayOn; held = 0;
  e.currentTarget.setAttribute("aria-checked", replayOn);
  $("#dot-replay").classList.toggle("on", replayOn);
  $("#pill-replay").textContent = replayOn ? "Replay on" : "Replay off";
  $("#app-save").disabled = !replayOn;
});
[...$("#lengths").children].forEach((b) => b.addEventListener("click", () => {
  length = parseInt(b.textContent, 10);
  [...$("#lengths").children].forEach((o) => o.setAttribute("aria-pressed", o === b));
}));
$("#rec").addEventListener("click", () => { recording = recording ? 0 : performance.now(); });

let before = performance.now(), slow = 0;
function frame(now) {
  requestAnimationFrame(frame);
  const dt = Math.min((now - before) / 1000, 0.1); before = now;
  if (scrollY > stage.offsetHeight) return;
  const t = rewinding ? clamp(LONG - back.currentTime * 5, 0, LONG) : shots[0].currentTime;
  if (progress < 0.32) { $("#reel-head").style.left = $("#reel-dim").style.left = `${(t / LONG) * 100}%`; }
  if (replayOn) held = Math.min(60, held + dt);
  if (now - slow < 45) return;
  slow = now;
  for (const m of meters) {
    const talk = Math.max(0, Math.sin(now / 900 + m.name.length) * Math.sin(now / 130 + m.name.length * 7));
    const aim = muted.has(m.name) || calm.matches ? 0 : m.name === "Game" ? 0.5 + level("game", shots[scene].currentTime) * 0.4 : scene === 0 ? level(m.name.toLowerCase(), t) * 0.85 : talk * 0.8;
    m.v = Math.max(aim, m.v - 0.045);
    m.l.style.setProperty("--gap", `${(1 - m.v) * 100}%`); m.r.style.setProperty("--gap", `${(1 - m.v * 0.95) * 100}%`);
  }
  const have = Math.min(held, length);
  $("#fill").style.transform = `scaleX(${replayOn ? have / length : 0})`;
  $("#kept").textContent = replayOn ? `Keeping the last ${Math.floor(have)} s` : "Off. Nothing is kept.";
  const s = recording ? Math.floor((now - recording) / 1000) : 0, clock = `${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`;
  $("#pill-rec").textContent = recording ? `Recording ${clock}` : "Not recording";
  $("#dot-rec").classList.toggle("red", !!recording);
  $("#rec span").textContent = recording ? "Stop" : "Record";
}
pick(0); layout(); requestAnimationFrame(frame);
document.fonts.ready.then(layout);

// --------------------------------------------------------------------- editor
function fit(canvas) {
  const k = Math.min(devicePixelRatio || 1, 2), w = canvas.clientWidth, h = canvas.clientHeight;
  canvas.width = Math.round(w * k); canvas.height = Math.round(h * k);
  const c = canvas.getContext("2d"); c.scale(k, k); return [c, w, h];
}
/** Frames of the clip side by side, as many as fit without squashing them. */
function film(c, w, h, pic) {
  if (!pic.naturalWidth) return;
  const n = clamp(Math.ceil(w / (h * 16 / 9)), 1, 16), tw = w / n, sw = Math.min(192, (tw / h) * 108), sh = (sw / tw) * h;
  for (let i = 0; i < n; i++) c.drawImage(pic, Math.floor((i / n) * 16) * 192 + (192 - sw) / 2, (108 - sh) / 2, sw, sh, i * tw, 0, tw, h);
}
function trimmer(name, paint, changed) {
  const el = make("div", "track"), canvas = make("canvas"), r = { from: 0, to: 1, el };
  el.append(canvas);
  const grips = ["from", "to"].map((side) => {
    const g = make("button", "grip");
    g.type = "button"; g.setAttribute("role", "slider"); g.setAttribute("aria-label", `${name}, ${side === "from" ? "start" : "end"}`); g.setAttribute("aria-valuemin", 0); g.setAttribute("aria-valuemax", LONG);
    const set = (v) => { r[side] = side === "from" ? clamp(v, 0, r.to - 0.04) : clamp(v, r.from + 0.04, 1); r.draw(); changed(); };
    g.addEventListener("pointerdown", (e) => { g.setPointerCapture(e.pointerId); e.preventDefault(); });
    g.addEventListener("pointermove", (e) => { if (g.hasPointerCapture(e.pointerId)) { const b = el.getBoundingClientRect(); set((e.clientX - b.left) / b.width); } });
    g.addEventListener("keydown", (e) => { const d = { ArrowLeft: -0.0125, ArrowDown: -0.0125, ArrowRight: 0.0125, ArrowUp: 0.0125 }[e.key]; if (d) { e.preventDefault(); set(r[side] + d); } });
    el.append(g);
    return [side, g];
  });
  r.draw = () => {
    for (const [side, g] of grips) { g.style.left = `${r[side] * 100}%`; g.setAttribute("aria-valuenow", (r[side] * LONG).toFixed(1)); }
    const [c, w, h] = fit(canvas); if (w) paint(c, w, h, r);
  };
  new ResizeObserver(r.draw).observe(el);
  return r;
}
const strip = new Image(); strip.src = "media/strip.webp";
const cut = $("#cut"), lanes = [], line = make("div", "head-line");
let head = 0, playing = false, tape = null;
for (const name of ["Video", "Game", "Chat", "Mic"]) {
  const lane = { name, muted: false }, row = make("div", "lane"), label = make("div", "lane-name", name);
  if (name !== "Video") {
    const b = make("button", "", "Mute"); b.type = "button"; b.setAttribute("aria-label", `Mute ${name}`); b.setAttribute("aria-pressed", false);
    b.addEventListener("click", () => { lane.muted = !lane.muted; b.setAttribute("aria-pressed", lane.muted); b.textContent = lane.muted ? "Muted" : "Mute"; lane.range.draw(); place(); });
    label.append(b);
  }
  lane.range = trimmer(name, (c, w, h, r) => {
    if (name === "Video") {
      film(c, w, h, strip);
      c.fillStyle = "rgb(230 226 218 / .85)"; c.fillRect(0, 0, r.from * w, h); c.fillRect(r.to * w, 0, w, h);
      return;
    }
    c.fillStyle = INK;
    for (let x = 1; x < w; x += 5) {
      const p = x / w, bar = Math.max(2, h * 0.9 * level(name.toLowerCase(), p * LONG));
      c.globalAlpha = p < r.from || p > r.to || lane.muted ? 0.15 : 1;
      c.fillRect(x, (h - bar) / 2, 3, bar);
    }
  }, place);
  lanes.push(lane); row.append(label, lane.range.el); $("#lanes").append(row);
}
$("#lanes").append(line);
const reel = $("#reel"), win = new Image(), drawReel = () => film(...fit(reel), win);
win.src = "media/win-strip.webp";
win.addEventListener("load", drawReel);
strip.addEventListener("load", () => { lanes[0].range.draw(); });
new ResizeObserver(drawReel).observe(reel);
const heard = (l) => !l.muted && head / LONG >= l.range.from && head / LONG <= l.range.to;
function place() {
  const v = lanes[0].range;
  if (!playing) head = clamp(head, v.from * LONG, v.to * LONG);
  const a = $("#lanes").getBoundingClientRect(), b = v.el.getBoundingClientRect();
  line.style.left = `${b.left - a.left + (head / LONG) * b.width}px`; line.style.top = `${b.top - a.top - 8}px`;
  $("#time").textContent = `0:${head.toFixed(1).padStart(4, "0")}`;
  const on = lanes.slice(1).filter(heard).map((l) => l.name.toLowerCase());
  $("#hear").textContent = on.length ? `Here you hear ${on.length > 1 ? `${on.slice(0, -1).join(", ")} and ${on.at(-1)}` : on[0]}.` : "Silent here.";
  if (tape) for (const l of lanes.slice(1)) tape.gain[l.name].gain.setTargetAtTime(heard(l) ? 1 : 0, tape.ctx.currentTime, 0.012);
}
async function load() {
  const ctx = new AudioContext(), gain = {}, data = {};
  await Promise.all(["Game", "Chat", "Mic"].map(async (n) => {
    data[n] = await ctx.decodeAudioData(await (await fetch(`media/${n.toLowerCase()}.mp3`)).arrayBuffer());
    gain[n] = ctx.createGain(); gain[n].connect(ctx.destination);
  }));
  return { ctx, gain, data, nodes: [] };
}
async function play() {
  const b = $("#play");
  if (playing) { stop(); return; }
  b.disabled = true;
  try { tape ??= await load(); await tape.ctx.resume(); } catch { tape = null; } // without sound the picture still plays
  b.disabled = false;
  const v = lanes[0].range;
  if (head >= v.to * LONG - 0.1) head = v.from * LONG;
  playing = true; b.textContent = "Pause";
  cut.currentTime = head; await cut.play().catch(() => {});
  if (!playing) return;
  if (tape) {
    place();
    tape.nodes = Object.entries(tape.data).map(([n, d]) => { const s = tape.ctx.createBufferSource(); s.buffer = d; s.connect(tape.gain[n]); s.start(0, cut.currentTime); return s; });
  }
  requestAnimationFrame(run);
}
function run() {
  if (!playing) return;
  head = cut.currentTime;
  if (cut.ended || head >= lanes[0].range.to * LONG - 0.03) { stop(); head = lanes[0].range.from * LONG; cut.currentTime = head; place(); return; }
  place(); requestAnimationFrame(run);
}
function stop() {
  playing = false; cut.pause(); $("#play").textContent = "Play with sound";
  tape?.nodes.forEach((s) => s.stop()); if (tape) tape.nodes = [];
}
$("#play").addEventListener("click", play);
new IntersectionObserver(([e]) => { if (!e.isIntersecting && playing) stop(); }).observe($("#editor"));
new ResizeObserver(place).observe($("#lanes"));

// -------------------------------------------------------------------- library
const CLIPS = [
  [["Victory Royale", 22, 1, "win", 2.4], ["Build fight", 24, 2, "fight", 3.6], ["One pump", 31, 5, "box", 4.6], ["Practice", 12, 3, "build", 2]],
  [["Hard landing", 15, 4, "sled", 2.8], ["Top floor", 20, 6, "tilt", 1.2], ["High ground", 27, 8, "fight", 0], ["Last circle", 18, 7, "win", 0]],
];
CLIPS.forEach((row, i) => row.forEach(([name, secs, pic, file, at]) => {
  const b = make("button", "clip"), img = new Image(), cap = make("span");
  b.type = "button"; b.style.setProperty("--s", secs);
  img.src = `media/clip${pic}.webp`; img.alt = ""; img.loading = "lazy";
  cap.append(make("b", "", name), `0:${String(secs).padStart(2, "0")}`);
  b.append(img, cap);
  let v = null;
  const on = () => {
    if (!v) { v = make("video"); v.src = `media/${file}.mp4`; v.muted = v.playsInline = v.loop = true; v.currentTime = at; b.insertBefore(v, cap); v.addEventListener("playing", () => { if (!v.paused) b.classList.add("on"); }); }
    v.play().catch(() => {});
  };
  const off = () => { b.classList.remove("on"); if (v) { v.pause(); v.currentTime = at; } };
  b.addEventListener("pointerenter", (e) => { if (e.pointerType === "mouse" && !calm.matches) on(); });
  b.addEventListener("pointerleave", (e) => { if (e.pointerType === "mouse") off(); });
  b.addEventListener("blur", off);
  b.addEventListener("click", (e) => (b.classList.contains("on") && e.pointerType !== "mouse" ? off() : on()));
  $(`.row[data-row="${i}"]`).append(b);
}));

// Background videos run only while they can be seen.
const watch = new IntersectionObserver((all) => all.forEach((e) => (e.isIntersecting ? start(e.target) : e.target.pause())));
document.querySelectorAll("video[data-play]").forEach((v) => watch.observe(v));
new IntersectionObserver(([e]) => { if (e.isIntersecting) { if (!rewinding) show(); } else { shots.forEach((v) => v.pause()); pip.pause(); } }).observe(stage);
