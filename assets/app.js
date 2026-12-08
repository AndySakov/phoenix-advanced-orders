(function () {
  "use strict";
  const E = window.PaoEngine;
  const LOTS = 1811;
  const OWN_STOP = 5580;
  const PHOENIX_FEE_RATE = 328360 / 1042411600;
  const REAL = {
    trail: { fee: { slot: 477549706, usdc: 0.513443 } },
    cross: { fee: { slot: 477551057, usdc: 0.255446 }, proceeds: 511.0535 },
  };
  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const css = getComputedStyle(document.documentElement);
  const v = (n) => css.getPropertyValue(n).trim();
  const C = { text: v("--text"), muted: v("--muted"), line: v("--line"), panel: v("--panel"), green: v("--green"), red: v("--red"), ghost: "rgba(237,237,237,0.16)" };
  const MONO = "'JetBrains Mono', ui-monospace, monospace";
  const SANS = "Inter, system-ui, sans-serif";

  const px = (t) => (t / 100).toFixed(2);
  const usd = (n, d = 2) => n.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
  const int = (n) => n.toLocaleString("en-US");
  const solOf = (lots) => (lots / 100).toFixed(2);
  const clock = (ms) => { const s = Math.max(0, Math.round(ms / 1000)); return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0"); };

  let tape = [];

  function Board(root, getSettings, onRender) {
    const canvas = root.querySelector("canvas");
    const play = root.querySelector(".play");
    const playLabel = play.querySelector(".play-label");
    const scrub = root.querySelector(".scrub input");
    const clockOut = root.querySelector(".clock");
    const ctx = canvas.getContext("2d");
    let W = 0, H = 0, cursor = 0, playing = false, result = null, raf = 0, t0 = 0, msStart = 0;
    const speed = 30;

    function size() {
      const r = canvas.getBoundingClientRect();
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      W = r.width; H = r.height;
      canvas.width = Math.round(W * dpr); canvas.height = Math.round(H * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    function layout() {
      const narrow = W < 560;
      const L = 12, R = narrow ? 52 : 66, T = 16, gap = 28;
      const solH = Math.round((H - T - gap - 12) * 0.66);
      const btcT = T + solH + gap;
      return { L, R, T, solH, btcT, btcH: H - btcT - 12, w: W - L - R };
    }
    function recompute() { result = E.run(tape, getSettings()); render(); }
    function render() {
      if (!tape.length || !result) return;
      const row = tape[cursor];
      if (scrub) { scrub.value = cursor; scrub.setAttribute("aria-valuetext", clock(row.ms - tape[0].ms) + " in, SOL " + px(row.sol)); }
      if (clockOut) clockOut.textContent = clock(row.ms - tape[0].ms) + " / " + clock(tape[tape.length - 1].ms - tape[0].ms);
      draw();
      if (onRender) onRender(cursor, result);
    }
    function draw() {
      const g = layout(), n = tape.length, cur = cursor, s = getSettings();
      ctx.clearRect(0, 0, W, H);
      const X = (i) => g.L + (i / (n - 1)) * g.w;
      let sMin = OWN_STOP, sMax = -Infinity, bMin = Infinity, bMax = -Infinity;
      for (const r of tape) { sMin = Math.min(sMin, r.sol); sMax = Math.max(sMax, r.sol); bMin = Math.min(bMin, r.btc); bMax = Math.max(bMax, r.btc); }
      result.stopAt.forEach((x) => { if (x !== null) sMin = Math.min(sMin, x); });
      sMin -= 6; sMax += 6;
      if (s.cross) { bMin = Math.min(bMin, s.cross.level); bMax = Math.max(bMax, s.cross.level); }
      bMin -= 25; bMax += 25;
      const YS = (t) => g.T + (1 - (t - sMin) / (sMax - sMin)) * g.solH;
      const YB = (b) => g.btcT + (1 - (b - bMin) / (bMax - bMin)) * g.btcH;

      ctx.lineWidth = 1; ctx.textBaseline = "middle"; ctx.font = "400 10.5px " + MONO;
      for (let t = Math.ceil(sMin / 25) * 25; t <= sMax; t += 25) {
        const y = Math.round(YS(t)) + 0.5;
        ctx.strokeStyle = C.line; ctx.beginPath(); ctx.moveTo(g.L, y); ctx.lineTo(g.L + g.w, y); ctx.stroke();
        ctx.fillStyle = C.muted; ctx.textAlign = "left"; ctx.fillText(px(t), g.L + g.w + 10, y);
      }
      for (let b = Math.ceil(bMin / 100) * 100; b <= bMax; b += 100) {
        const y = Math.round(YB(b)) + 0.5;
        ctx.strokeStyle = C.line; ctx.beginPath(); ctx.moveTo(g.L, y); ctx.lineTo(g.L + g.w, y); ctx.stroke();
        ctx.fillStyle = C.muted; ctx.fillText(int(b), g.L + g.w + 10, y);
      }
      ctx.setLineDash([4, 4]); ctx.strokeStyle = C.muted; ctx.lineWidth = 1;
      const yo = Math.round(YS(OWN_STOP)) + 0.5;
      ctx.beginPath(); ctx.moveTo(g.L, yo); ctx.lineTo(g.L + g.w, yo); ctx.stroke();
      if (s.cross) {
        const yl = Math.round(YB(s.cross.level)) + 0.5;
        ctx.beginPath(); ctx.moveTo(g.L, yl); ctx.lineTo(g.L + g.w, yl); ctx.stroke();
      }
      ctx.setLineDash([]);
      ctx.font = "500 11px " + SANS; ctx.fillStyle = C.muted; ctx.textAlign = "right";
      ctx.fillText("your stop 55.80", g.L + g.w - 6, yo + 10);
      ctx.textAlign = "left";
      if (s.cross) ctx.fillText("BTC " + (s.cross.below ? "≤ " : "≥ ") + int(s.cross.level) + " closes " + s.cross.pct + "%", g.L + 36, YB(s.cross.level) + (s.cross.below ? 10 : -10));

      const series = (get, Y, from, to, color, w) => {
        ctx.strokeStyle = color; ctx.lineWidth = w; ctx.lineJoin = "round"; ctx.beginPath();
        for (let i = from; i <= to; i++) { const x = X(i), y = Y(get(tape[i])); i === from ? ctx.moveTo(x, y) : ctx.lineTo(x, y); }
        ctx.stroke();
      };
      series((r) => r.sol, YS, 0, n - 1, C.ghost, 1.2);
      series((r) => r.btc, YB, 0, n - 1, C.ghost, 1.2);
      series((r) => r.sol, YS, 0, cur, C.text, 1.5);
      series((r) => r.btc, YB, 0, cur, C.text, 1.5);

      const crossStep = result.steps.find((x) => x.kind === "crossed" || x.kind === "breached");
      const endI = crossStep ? Math.min(cur, crossStep.i) : cur;
      ctx.strokeStyle = C.green; ctx.lineWidth = 2.5; ctx.lineJoin = "miter"; ctx.beginPath();
      let prev = null, started = false;
      for (let i = 0; i <= endI; i++) {
        const sv = result.stopAt[i]; if (sv === null) continue;
        const x = X(i), y = YS(sv);
        if (!started) { ctx.moveTo(x, y); started = true; } else if (sv !== prev) { ctx.lineTo(x, YS(prev)); ctx.lineTo(x, y); }
        prev = sv;
      }
      if (started) ctx.lineTo(X(endI), YS(prev));
      ctx.stroke();

      const fired = result.steps.find((x) => x.kind === "fired");
      if (fired && fired.i <= cur) {
        const x = X(fired.i), yb = YB(tape[fired.i].btc), ys = YS(tape[fired.i].sol);
        ctx.strokeStyle = C.text; ctx.lineWidth = 1; ctx.setLineDash([2, 3]);
        ctx.beginPath(); ctx.moveTo(x, yb); ctx.lineTo(x, ys); ctx.stroke(); ctx.setLineDash([]);
        ring(x, yb, C.text); ring(x, ys, C.text);
        const close = result.steps.find((x) => x.kind === "close" && x.why === "cross");
        label(close ? "sold " + solOf(close.lots) + " SOL" : "fired, already flat", x, ys + 20, C.text, g);
      }
      if (crossStep && crossStep.i <= cur) {
        const x = X(crossStep.i), y = YS(crossStep.stop);
        ring(x, y, C.green);
        label("stop hit at " + px(crossStep.stop), x, y + 20, C.text, g);
      }
      ctx.font = "500 11px " + SANS; ctx.fillStyle = C.muted; ctx.textAlign = "left";
      ctx.fillText("SOL", g.L + 4, g.T + 6); ctx.fillText("BTC", g.L + 4, g.btcT + 6);

      const xc = Math.round(X(cur)) + 0.5;
      ctx.strokeStyle = "rgba(237,237,237,0.35)"; ctx.lineWidth = 1;
      ctx.beginPath(); ctx.moveTo(xc, g.T - 6); ctx.lineTo(xc, H - 6); ctx.stroke();
      dot(xc, YS(tape[cur].sol), C.text); dot(xc, YB(tape[cur].btc), C.text);
      if (result.stopAt[cur] !== null && !(crossStep && cur > crossStep.i)) dot(xc, YS(result.stopAt[cur]), C.green);
    }
    function dot(x, y, c) { ctx.fillStyle = c; ctx.beginPath(); ctx.arc(x, y, 3.5, 0, Math.PI * 2); ctx.fill(); }
    function ring(x, y, c) { ctx.fillStyle = C.panel; ctx.strokeStyle = c; ctx.lineWidth = 2; ctx.beginPath(); ctx.arc(x, y, 5.5, 0, Math.PI * 2); ctx.fill(); ctx.stroke(); }
    function label(text, x, y, c, g) {
      ctx.font = "500 11px " + SANS;
      const w = ctx.measureText(text).width;
      const tx = Math.min(Math.max(x - w / 2, g.L + 2), g.L + g.w - w - 2);
      ctx.textAlign = "left"; ctx.lineJoin = "round"; ctx.strokeStyle = C.panel; ctx.lineWidth = 5; ctx.strokeText(text, tx, y + 0.5);
      ctx.fillStyle = c; ctx.fillText(text, tx, y + 0.5);
    }
    function setPlaying(on) {
      playing = on;
      play.setAttribute("aria-pressed", String(on));
      playLabel.textContent = on ? "Pause" : (cursor >= tape.length - 1 ? "Replay the demo" : "Resume");
      cancelAnimationFrame(raf);
      if (on) {
        if (cursor >= tape.length - 1) cursor = 0;
        t0 = performance.now(); msStart = tape[cursor].ms;
        raf = requestAnimationFrame(tick);
      }
    }
    function tick(now) {
      const target = msStart + (now - t0) * speed;
      let i = cursor;
      while (i < tape.length - 1 && tape[i + 1].ms <= target) i++;
      if (i !== cursor) { cursor = i; render(); }
      if (cursor >= tape.length - 1) { setPlaying(false); render(); return; }
      raf = requestAnimationFrame(tick);
    }
    function seek(i) {
      cursor = Math.max(0, Math.min(tape.length - 1, i));
      if (playing) { t0 = performance.now(); msStart = tape[cursor].ms; }
      render();
    }
    function start() {
      cursor = tape.length - 1;
      if (scrub) scrub.max = tape.length - 1;
      size();
      play.addEventListener("click", () => setPlaying(!playing));
      if (scrub) scrub.addEventListener("input", () => { if (playing) setPlaying(false); seek(Number(scrub.value)); });
      let dragging = false;
      const fromPointer = (e) => {
        const r = canvas.getBoundingClientRect(), g = layout();
        seek(Math.round(Math.max(0, Math.min(1, (e.clientX - r.left - g.L) / g.w)) * (tape.length - 1)));
      };
      canvas.addEventListener("pointerdown", (e) => { dragging = true; if (playing) setPlaying(false); fromPointer(e); canvas.setPointerCapture(e.pointerId); });
      canvas.addEventListener("pointermove", (e) => { if (dragging) fromPointer(e); });
      canvas.addEventListener("pointerup", () => { dragging = false; });
      canvas.addEventListener("pointercancel", () => { dragging = false; });
      new ResizeObserver(() => { size(); render(); }).observe(canvas);
      recompute();
    }
    return { start, recompute };
  }

  // Try it
  const $ = (s) => document.querySelector(s);
  const f = {
    trailOn: $("#trail-on"), trail: $("#trail"), trailOut: $("#trail-out"),
    crossOn: $("#cross-on"), crossDir: $("#cross-dir"), crossLevel: $("#cross-level"),
    mode: $("#mode"), reset: $("#reset"),
    stop: $("#r-stop"), moved: $("#r-moved"), outcome: $("#r-outcome"), outNote: $("#r-outcome-note"), fee: $("#r-fee"), feeNote: $("#r-fee-note"),
  };
  let preset = "trail";
  function trySettings() {
    const pct = Number(document.querySelector('input[name="pct"]:checked').value);
    return {
      trailBps: f.trailOn.checked ? Number(f.trail.value) : null,
      liveStop: OWN_STOP, lots: LOTS,
      cross: f.crossOn.checked ? { level: Number(f.crossLevel.value) || 45700, below: f.crossDir.value === "below", pct } : null,
    };
  }
  function matchPreset(s) {
    if (s.trailBps === 80 && !s.cross) return "trail";
    if (!s.trailBps && s.cross && s.cross.below && s.cross.level === 45700 && s.cross.pct === 50) return "cross";
    return null;
  }
  function word(el, n, w) { el.textContent = n || w; el.classList.toggle("word", !n); }
  function tryRender(i, result) {
    const s = trySettings();
    const slot = tape[i].slot;
    const done = result.steps.filter((x) => x.slot <= slot);
    const crossed = done.find((x) => x.kind === "crossed" || x.kind === "breached");
    const closes = done.filter((x) => x.kind === "close");
    const stop = result.stopAt[i];
    const lots = result.lotsAt[i];
    const real = preset ? REAL[preset] : null;

    if (s.trailBps && stop !== null) {
      f.stop.textContent = px(stop);
      const armed = done.find((x) => x.kind === "armed" || x.kind === "kept");
      const d = armed ? stop - armed.stop : 0;
      word(f.moved, d > 0 ? "+" + px(d) : null, "not yet");
    } else {
      f.stop.textContent = "55.80";
      word(f.moved, null, s.trailBps ? "not yet" : "off");
    }
    let out = 0;
    closes.forEach((c) => {
      let price = c.why === "backstop" && crossed ? crossed.stop : c.mark;
      if (real && preset === "cross" && c.why === "cross") price = (REAL.cross.proceeds / (c.lots / 100)) * 100;
      out += ((price - OWN_STOP) / 100) * (c.lots / 100);
    });
    if (lots > 0 && s.trailBps && stop !== null && stop > OWN_STOP) out += ((stop - OWN_STOP) / 100) * (lots / 100);
    f.outcome.textContent = (out >= 0 ? "+$" : "−$") + usd(Math.abs(out));
    f.outcome.classList.toggle("pos", out > 0.004);
    f.outNote.textContent = "over your own 55.80 stop, on " + solOf(LOTS) + " SOL";

    let fee = 0;
    if (real) { if (slot >= real.fee.slot) fee = real.fee.usdc; }
    else closes.forEach((c) => {
      const price = c.why === "backstop" && crossed ? crossed.stop : c.mark;
      fee += 0.0005 * (c.lots / 100) * (price / 100) * (1 - PHOENIX_FEE_RATE);
    });
    f.fee.textContent = "$" + usd(fee, 3);
    f.feeNote.textContent = real ? "from the real run" : "estimate";
  }
  const tryBoard = Board($("#try-board"), trySettings, tryRender);
  function changed() {
    f.trail.disabled = !f.trailOn.checked;
    [f.crossDir, f.crossLevel].concat([...document.querySelectorAll('input[name="pct"]')]).forEach((x) => (x.disabled = !f.crossOn.checked));
    f.trailOut.textContent = (f.trail.value / 100).toFixed(2) + "%";
    preset = matchPreset(trySettings());
    f.mode.textContent = preset
      ? "These settings match a real run on a real trader's position."
      : "Your settings replay in your browser with the engine's exact rules. The real runs are 0.80% trail on its own, or BTC ≤ 45,700 closing half.";
    f.reset.hidden = preset === "trail";
    tryBoard.recompute();
  }
  [f.trailOn, f.crossOn, f.crossDir].forEach((x) => x.addEventListener("change", changed));
  f.trail.addEventListener("input", changed);
  f.crossLevel.addEventListener("change", () => {
    let val = Math.round(Number(f.crossLevel.value) / 10) * 10;
    if (!isFinite(val) || val < 45000) val = 45000;
    if (val > 47000) val = 47000;
    f.crossLevel.value = val; changed();
  });
  document.querySelectorAll('input[name="pct"]').forEach((r) => r.addEventListener("change", changed));
  f.reset.addEventListener("click", () => { f.trailOn.checked = true; f.trail.value = 80; f.crossOn.checked = false; changed(); });

  function problemChart(canvas) {
    const ctx = canvas.getContext("2d");
    const res = E.run(tape, { trailBps: 80, liveStop: OWN_STOP, lots: LOTS, cross: null });
    const hit = res.steps.find((x) => x.kind === "crossed");
    const ratchets = res.steps.filter((x) => x.kind === "ratchet");
    const last = ratchets[ratchets.length - 1];
    const endMs = tape[0].ms + 300000;
    let n = tape.findIndex((r) => r.ms > endMs); if (n < 0) n = tape.length;
    function draw() {
      const r = canvas.getBoundingClientRect(), dpr = Math.min(window.devicePixelRatio || 1, 2);
      const W = r.width, H = r.height;
      canvas.width = Math.round(W * dpr); canvas.height = Math.round(H * dpr); ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      const L = 12, R = W < 560 ? 52 : 66, T = 22, B = 44, w = W - L - R, h = H - T - B;
      let lo = OWN_STOP, hi = -Infinity;
      for (let i = 0; i < n; i++) { lo = Math.min(lo, tape[i].sol); hi = Math.max(hi, tape[i].sol); }
      lo -= 8; hi += 8;
      const X = (i) => L + (i / (n - 1)) * w, Y = (v) => T + (1 - (v - lo) / (hi - lo)) * h;
      ctx.clearRect(0, 0, W, H); ctx.lineWidth = 1; ctx.textBaseline = "middle";
      ctx.font = "400 10.5px " + MONO;
      for (let v = Math.ceil(lo / 25) * 25; v <= hi; v += 25) {
        const y = Math.round(Y(v)) + 0.5;
        ctx.strokeStyle = C.line; ctx.beginPath(); ctx.moveTo(L, y); ctx.lineTo(L + w, y); ctx.stroke();
        ctx.fillStyle = C.muted; ctx.textAlign = "left"; ctx.fillText(px(v), L + w + 10, y);
      }
      ctx.font = "500 11px " + SANS; ctx.fillStyle = C.muted;
      for (let m = 0; m <= 5; m += W < 560 ? 2.5 : 1) { const i = Math.min(n - 1, tape.findIndex((r) => r.ms >= tape[0].ms + m * 60000)); ctx.textAlign = m === 0 ? "left" : m === 5 ? "right" : "center"; ctx.fillText(m === 0 ? "start" : m + " min", X(i), H - 8); }
      ctx.setLineDash([4, 4]); ctx.strokeStyle = C.muted;
      const yo = Math.round(Y(OWN_STOP)) + 0.5; ctx.beginPath(); ctx.moveTo(L, yo); ctx.lineTo(L + w, yo); ctx.stroke(); ctx.setLineDash([]);
      ctx.textAlign = "right"; ctx.fillText("your stop 55.80", L + w - 6, yo + 11);
      ctx.strokeStyle = C.text; ctx.lineWidth = 1.4; ctx.lineJoin = "round"; ctx.beginPath();
      for (let i = 0; i < n; i++) { i ? ctx.lineTo(X(i), Y(tape[i].sol)) : ctx.moveTo(X(i), Y(tape[i].sol)); }
      ctx.stroke();
      ctx.strokeStyle = C.green; ctx.lineWidth = 2.5; ctx.lineJoin = "miter"; ctx.beginPath();
      let prev = null;
      for (let i = 0; i <= hit.i; i++) {
        const v = res.stopAt[i]; if (v === null) continue;
        if (prev === null) ctx.moveTo(X(i), Y(v)); else if (v !== prev) { ctx.lineTo(X(i), Y(prev)); ctx.lineTo(X(i), Y(v)); }
        prev = v;
      }
      ctx.stroke();
      ctx.textAlign = "left"; ctx.fillStyle = C.green; ctx.fillText("Ratchet's stop", X(Math.round(ratchets[1].i * 3)), Y(ratchets[1].to) + 13);
      [[0, res.stopAt[0]], [last.i, last.to], [hit.i, hit.stop]].forEach(([i, v], k) => {
        const x = X(i), y = Y(v) + (k === 2 ? 0 : 0);
        ctx.fillStyle = C.panel; ctx.strokeStyle = k === 2 ? C.green : C.text; ctx.lineWidth = 1.5;
        const cx = x + (k === 0 ? 10 : 0), cy = k === 0 ? Y(OWN_STOP) + 16 : k === 1 ? y + 16 : y;
        ctx.beginPath(); ctx.arc(cx, cy, 9, 0, Math.PI * 2); ctx.fill(); ctx.stroke();
        ctx.fillStyle = C.text; ctx.textAlign = "center"; ctx.font = "500 10.5px " + MONO;
        ctx.fillText(String(k + 1), cx, cy + 0.5);
        ctx.font = "500 11px " + SANS;
      });
    }
    draw();
    new ResizeObserver(draw).observe(canvas);
  }

  const heroBoard = Board($("#hero-board"), () => ({ trailBps: 80, liveStop: OWN_STOP, lots: LOTS, cross: null }), null);

  document.querySelectorAll("[data-play-pitch]").forEach((a) => a.addEventListener("click", () => {
    const vid = document.getElementById("pitch-video");
    setTimeout(() => { vid.play().catch(() => {}); }, reduceMotion ? 0 : 500);
  }));

  fetch("data/sol-btc-600s.tsv")
    .then((r) => { if (!r.ok) throw new Error(r.status); return r.text(); })
    .then((text) => { tape = E.parseTape(text); problemChart(document.getElementById("problem-chart")); heroBoard.start(); tryBoard.start(); changed(); })
    .catch(() => { document.querySelectorAll(".board-fail").forEach((p) => (p.hidden = false)); });
})();
