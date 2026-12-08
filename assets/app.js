(function () {
  "use strict";
  const E = window.PaoEngine;
  const $ = (s) => document.querySelector(s);

  const LOTS = 1811;
  const OWN_STOP = 5580;
  const PHOENIX_FEE_RATE = 328360 / 1042411600;

  const REAL = {
    trail: {
      file: "data/shadow/replay-long-EZZeco-stand-in.txt",
      lines: [
        [0, "builder: stand-in E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ (someone else's, public key only)", "note"],
        [0, "trader EZZecoTQipPxYw6Ub2dN2G74oa6pgkNAzYZK75isqhCq: SOL Long 1811 base lots, live stop #1 at 55.8", "note"],
        [0, "  position authority H1wegM169kg23qu8XJAHJfcX2NHwSBibKkBgsZw7tmnL (signs; simulated, never sent)", "note"],
        [477548661, "slot 477548661  armed at mark 56.32", "armed"],
        [477548661, "sim at slot 477568940: ok, Some(47298) CU, stops after [(1, 5586)]", "sim"],
        [477548665, "slot 477548665  rate limited (wanted 55.92)", "limited"],
        [477548686, "slot 477548686  ratchet 55.86 -> 55.95", "ratchet"],
        [477548686, "sim at slot 477568941: ok, Some(47298) CU, stops after [(1, 5595)]", "sim"],
        [477548692, "slot 477548692  rate limited (wanted 56.01)", "limited"],
        [477548711, "slot 477548711  ratchet 55.95 -> 56.12", "ratchet"],
        [477548711, "sim at slot 477568942: ok, Some(47298) CU, stops after [(1, 5612)]", "sim"],
        [477549440, "slot 477549440  ratchet 56.12 -> 56.18", "ratchet"],
        [477549440, "sim at slot 477568943: ok, Some(47298) CU, stops after [(1, 5618)]", "sim"],
        [477549452, "slot 477549452  rate limited (wanted 56.25)", "limited"],
        [477549465, "slot 477549465  ratchet 56.18 -> 56.26", "ratchet"],
        [477549465, "sim at slot 477568944: ok, Some(47298) CU, stops after [(1, 5626)]", "sim"],
        [477549475, "slot 477549475  rate limited (wanted 56.32)", "limited"],
        [477549490, "slot 477549490  ratchet 56.26 -> 56.36", "ratchet"],
        [477549490, "sim at slot 477568945: ok, Some(47298) CU, stops after [(1, 5636)]", "sim"],
        [477549686, "slot 477549686  crossed: mark 56.36 reached stop 56.36; Phoenix's keeper should fire native stop #1. Backstop due at slot 477549706", "crossed"],
        [477549706, "slot 477549706  backstop: position re-read at 1811 base lots, keeper hasn't filled; the engine closes 1811 lots reduce-only at mark 56.36", "backstop"],
        [477549706, "sim at slot 477568946: ok, Some(188952) CU, 1 fill(s): [filled 1811 lots for 1027210600 quote lots], position after 0, builder fee 513443 quote lots", "sim"],
        [477549706, "race: the keeper fills the whole position, then the backstop's 1811 lots", "note"],
        [477549706, "sim at slot 477568954: FAILED at instruction 2 OrderReduceOnlyIncreaseExposure (position: 0 base lots, order: 1811 base lots)", "sim"],
        [477549706, "race: the keeper fills half (905 lots), then the backstop's 1811 lots", "note"],
        [477549706, "sim at slot 477568955: ok, Some(294113) CU, 2 fill(s), position after 0", "sim"],
      ],
      fee: { slot: 477549706, usdc: 0.513443, proceeds: 1027.2106, label: "1,811 lots closed by the backstop" },
      txs: [[477548661, 1], [477548686, 1], [477548711, 1], [477549440, 1], [477549465, 1], [477549490, 1], [477549706, 1]],
    },
    cross: {
      file: "data/shadow/cross-close-half-long-EZZeco-stand-in.txt",
      lines: [
        [0, "builder: stand-in E32qxm1PAH47vF3adQZR387PcSLseEYvuE9nPEy59pfJ (someone else's, public key only)", "note"],
        [0, "trader EZZecoTQipPxYw6Ub2dN2G74oa6pgkNAzYZK75isqhCq at slot 477583024: SOL Long 1811 base lots", "note"],
        [0, "order BTC-AtOrBelow-45700-SOL: when BTC is AtOrBelow 45700, Close { percent: 50 } on SOL", "note"],
        [477551056, "slot 477551056  fired: BTC 45696 crossed 45700; SOL mark 56.61; client order id 0x52963ec447cb042414566071027807a8", "fired"],
        [477551057, "slot 477551057  close 905 of 1811 lots reduce-only, limit 56.0439", "close"],
        [477551057, "sim at slot 477583025: ok, Some(191059) CU, 1 fill(s): [filled 905 lots for 511053500 quote lots], position after 906, builder fee 255446 quote lots", "sim"],
        [477551057, "without the guard, the same IOC sent twice in one transaction", "note"],
        [477551057, "sim at slot 477583026: ok, Some(373212) CU, 2 fill(s): [filled 905 lots for 511144000 quote lots; filled 905 lots for 511144000 quote lots], position after 1", "sim"],
        [477551058, "slot 477551058  done: the simulated post-state reads 906 lots, at or under what the order leaves; no second transaction", "note"],
      ],
      fee: { slot: 477551057, usdc: 0.255446, proceeds: 511.0535, label: "905 lots closed when BTC fired" },
      txs: [[477551057, 1]],
    },
  };

  const PRESETS = {
    trail: { trailBps: 80, cross: null },
    cross: { trailBps: null, cross: { level: 45700, below: true, pct: 50 } },
    both: { trailBps: 120, cross: { level: 45700, below: true, pct: 50 } },
  };

  const el = {
    chart: $("#chart"), scrub: $("#scrub"), play: $("#play"), playLabel: $("#play-label"),
    trailOn: $("#trail-on"), trail: $("#trail"), trailOut: $("#trail-out"),
    crossOn: $("#cross-on"), crossDir: $("#cross-dir"), crossLevel: $("#cross-level"),
    stamp: $("#stamp"), ledger: $("#ledger"), regNote: $("#reg-note"), outcome: $("#outcome"),
    oSlot: $("#o-slot"), oTime: $("#o-time"), oSol: $("#o-sol"), oStop: $("#o-stop"), oBtc: $("#o-btc"),
    board: $("#board"),
  };
  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  let tape = [];
  let result = null;
  let preset = "trail";
  let cursor = 0;
  let playing = false;
  let speed = 30;
  let ledgerItems = [];
  let lastOn = -1;

  const px = (t) => (t / 100).toFixed(2);
  const usd = (n, d = 2) => n.toLocaleString("en-US", { minimumFractionDigits: d, maximumFractionDigits: d });
  const int = (n) => n.toLocaleString("en-US");
  const sol = (lots) => (lots / 100).toFixed(2);
  const clock = (ms) => { const s = Math.max(0, Math.round(ms / 1000)); return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0"); };

  function settings() {
    const pct = Number(document.querySelector('input[name="pct"]:checked').value);
    return {
      trailBps: el.trailOn.checked ? Number(el.trail.value) : null,
      liveStop: OWN_STOP,
      lots: LOTS,
      cross: el.crossOn.checked ? { level: Number(el.crossLevel.value) || 45700, below: el.crossDir.value === "below", pct } : null,
    };
  }

  function applyPreset(name) {
    const p = PRESETS[name];
    el.trailOn.checked = !!p.trailBps;
    if (p.trailBps) el.trail.value = p.trailBps;
    el.crossOn.checked = !!p.cross;
    if (p.cross) {
      el.crossDir.value = p.cross.below ? "below" : "above";
      el.crossLevel.value = p.cross.level;
      document.querySelector('input[name="pct"][value="' + p.cross.pct + '"]').checked = true;
    }
    preset = name;
  }

  function recompute() {
    const s = settings();
    el.trailOut.textContent = el.trail.value + " bps (" + (el.trail.value / 100).toFixed(2) + "%)";
    $(".lever-red").classList.toggle("off", !el.trailOn.checked);
    $(".lever-yellow").classList.toggle("off", !el.crossOn.checked);
    result = E.run(tape, s);
    document.querySelectorAll(".preset").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.preset === preset)));
    const real = preset === "trail" || preset === "cross";
    el.stamp.textContent = real ? "Real run, simulated against mainnet" : "Replayed in your browser with the engine's rules";
    el.stamp.classList.toggle("browser", !real);
    el.regNote.textContent = real ? REAL[preset].file.replace("data/shadow/", "") : "replayed in your browser";
    buildLedger();
    render();
  }

  function stepText(st) {
    const s = "slot " + st.slot + "  ";
    switch (st.kind) {
      case "armed": return s + "armed at mark " + px(st.mark) + ", stop " + px(st.stop);
      case "kept": return s + "armed at mark " + px(st.mark) + "; your stop at " + px(st.stop) + " is tighter, kept";
      case "limited": return s + "rate limited (wanted " + px(st.wanted) + ")";
      case "ratchet": return s + "ratchet " + px(st.from) + " -> " + px(st.to);
      case "crossed": return s + "crossed: mark " + px(st.mark) + " reached stop " + px(st.stop) + "; Phoenix's keeper should fire the native stop. Backstop due at slot " + (st.slot + E.BACKSTOP_SLOTS);
      case "breached": return s + "breached: the stop the trail wants (" + px(st.stop) + ") is through the mark " + px(st.mark) + "; exit with a reduce-only IOC";
      case "backstop": return s + "backstop: " + (st.lots > 0 ? "position re-read at " + st.lots + " lots, keeper hasn't filled (not simulated here)" : "position is flat");
      case "fired": return s + "fired: BTC " + int(st.btc) + " crossed " + int(st.level) + "; SOL mark " + px(st.mark);
      case "close": return s + "close " + st.lots + " lots reduce-only at mark " + px(st.mark) + ", " + st.left + " left";
      case "flat": return s + "position already flat; nothing to close";
      default: return s + st.kind;
    }
  }

  function buildLedger() {
    const real = REAL[preset];
    const rows = real
      ? real.lines.map(([slot, text, kind]) => ({ slot, text, kind }))
      : result.steps.map((st) => ({ slot: st.slot, text: stepText(st), kind: st.kind }));
    el.ledger.innerHTML = "";
    ledgerItems = rows.map((r) => {
      const li = document.createElement("li");
      li.textContent = r.text;
      li.className = (r.kind === "sim" ? "sim" : "k-" + r.kind);
      el.ledger.appendChild(li);
      return { li, slot: r.slot };
    });
    if (!rows.length) {
      const li = document.createElement("li");
      li.textContent = "Turn on a trailing stop or a BTC trigger.";
      li.className = "k-note on";
      el.ledger.appendChild(li);
    }
    lastOn = -1;
  }

  function updateLedger(slot) {
    let latest = -1;
    ledgerItems.forEach((it, idx) => {
      const on = it.slot === 0 || it.slot <= slot;
      it.li.classList.toggle("on", on);
      if (on) latest = idx;
    });
    if (latest !== lastOn) {
      if (latest >= 0) {
        const li = ledgerItems[latest].li;
        if (playing && !reduceMotion && lastOn >= 0) {
          li.classList.add("fresh");
          setTimeout(() => li.classList.remove("fresh"), 700);
        }
        const box = el.ledger;
        const target = li.offsetTop - box.clientHeight + li.offsetHeight + 8;
        box.scrollTop = Math.max(0, target);
      }
      lastOn = latest;
    }
  }

  function stateAt(i) {
    const slot = tape[i].slot;
    const done = result.steps.filter((s) => s.slot <= slot);
    const s = settings();
    const out = { slot, done, stop: result.stopAt[i], lots: result.lotsAt[i], s };
    out.armed = done.find((d) => d.kind === "armed" || d.kind === "kept");
    out.crossed = done.find((d) => d.kind === "crossed" || d.kind === "breached");
    out.fired = done.find((d) => d.kind === "fired");
    out.closes = done.filter((d) => d.kind === "close");
    out.ratchets = done.filter((d) => d.kind === "ratchet").length;
    return out;
  }

  function renderOutcome(i) {
    const st = stateAt(i);
    const real = REAL[preset];
    let html = "";
    const covered = st.crossed ? result.lotsAt[st.crossed.i] : st.lots;
    if (st.s.trailBps && st.stop !== null) {
      const diff = st.stop - OWN_STOP;
      const gain = (diff / 100) * (covered / 100);
      html += '<p class="o-label">' + (st.crossed ? "Stop crossed at" : "Worst-case exit now") + "</p>";
      html += '<p class="o-big">' + px(st.stop) + " <small>vs your 55.80</small></p>";
      html += '<p class="o-sub">' + (diff > 0
        ? "<b>+" + px(diff) + "</b> a SOL, <b class=\"up\">+" + usd(gain) + " USDC</b> on " + sol(covered) + " SOL"
        : "Your own stop is still the tighter one.") + "</p>";
    } else if (st.s.trailBps) {
      html += '<p class="o-label">Worst-case exit</p><p class="o-big">55.80 <small>your stop</small></p><p class="o-sub">The trail arms at the first mark.</p>';
    } else {
      html += '<p class="o-label">Your stop</p><p class="o-big">55.80 <small>fixed</small></p><p class="o-sub">No trailing stop. BTC decides.</p>';
    }

    const rows = [];
    rows.push(["SOL mark", px(tape[i].sol)]);
    rows.push(["Position", sol(st.lots) + " SOL"]);
    if (st.s.trailBps) rows.push(["Ratchets", String(st.ratchets)]);
    if (st.s.cross) {
      const c = st.s.cross;
      const cc = st.closes.find((x) => x.why === "cross");
      let v = "waiting";
      if (st.fired) {
        if (!cc) v = "fired, position flat";
        else if (real && preset === "cross") v = "sold 9.05 SOL for " + usd(real.fee.proceeds) + " USDC";
        else v = "sold " + sol(cc.lots) + " SOL at ~" + px(cc.mark);
      }
      rows.push(["BTC " + (c.below ? "≤ " : "≥ ") + int(c.level), v]);
    }
    let fee = 0;
    let feeNote = "";
    if (real) {
      feeNote = "simulated";
      if (st.slot >= real.fee.slot) fee = real.fee.usdc;
      const txs = real.txs.filter(([sl]) => sl <= st.slot).length;
      rows.push(["Transactions built", txs + " simulated, 0 failed"]);
    } else {
      st.closes.forEach((c) => {
        const price = c.why === "backstop" && st.crossed ? st.crossed.stop : c.mark;
        fee += 0.0005 * (c.lots / 100) * (price / 100) * (1 - PHOENIX_FEE_RATE);
      });
      feeNote = "estimate";
      const txs = (st.armed && st.armed.kind === "armed" ? 1 : 0) + st.ratchets + st.closes.length;
      rows.push(["Transactions to build", String(txs)]);
    }
    rows.push(["Builder fee, " + (feeNote || "estimate"), usd(fee, 3) + " USDC"]);
    html += "<dl>" + rows.map(([k, v]) => "<div><dt>" + k + "</dt><dd>" + v + "</dd></div>").join("") + "</dl>";
    const foot = real
      ? "Fills and fee from simulateTransaction against mainnet on trader EZZeco…, with a stand-in builder's key. Nothing was sent."
      : "Replayed in your browser with the engine's rules. Fills are estimated at the mark; the keeper isn't simulated.";
    html += '<p class="o-foot">' + foot + "</p>";
    el.outcome.innerHTML = html;
  }

  // Canvas
  const ctx = el.chart.getContext("2d");
  let W = 0, H = 0, dpr = 1;
  const css = getComputedStyle(document.documentElement);
  const C = {
    ink: css.getPropertyValue("--ink").trim(), ink2: css.getPropertyValue("--ink-2").trim(),
    red: css.getPropertyValue("--red").trim(), redDeep: css.getPropertyValue("--red-deep").trim(),
    yellow: css.getPropertyValue("--yellow").trim(), yellowDeep: css.getPropertyValue("--yellow-deep").trim(),
    rule: "#c4cec7", ghost: "rgba(20,26,25,0.18)", board: css.getPropertyValue("--board").trim(), spare: css.getPropertyValue("--spare").trim(),
  };

  function sizeCanvas() {
    const r = el.chart.getBoundingClientRect();
    dpr = Math.min(window.devicePixelRatio || 1, 2);
    W = r.width; H = r.height;
    el.chart.width = Math.round(W * dpr);
    el.chart.height = Math.round(H * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  function layout() {
    const narrow = W < 560;
    const L = 10, R = narrow ? 50 : 64, T = 14;
    const gap = 26;
    const solH = Math.round((H - T - gap - 10) * 0.64);
    const btcT = T + solH + gap;
    const btcH = H - btcT - 10;
    return { L, R, T, solH, btcT, btcH, w: W - L - R, narrow };
  }

  function render() {
    if (!tape.length) return;
    const i = cursor;
    const row = tape[i];
    el.oSlot.textContent = row.slot;
    el.oTime.textContent = clock(row.ms - tape[0].ms) + " of " + clock(tape[tape.length - 1].ms - tape[0].ms);
    el.oSol.textContent = px(row.sol);
    el.oStop.textContent = result.stopAt[i] !== null ? px(result.stopAt[i]) : "55.80";
    el.oBtc.textContent = int(row.btc);
    el.scrub.value = i;
    el.scrub.setAttribute("aria-valuetext", "slot " + row.slot + ", " + clock(row.ms - tape[0].ms) + " in, SOL " + px(row.sol));
    draw(i);
    renderOutcome(i);
    updateLedger(row.slot);
  }

  function draw(cur) {
    const g = layout();
    const n = tape.length;
    ctx.clearRect(0, 0, W, H);
    const X = (i) => g.L + (i / (n - 1)) * g.w;

    let sMin = Infinity, sMax = -Infinity, bMin = Infinity, bMax = -Infinity;
    for (const r of tape) { sMin = Math.min(sMin, r.sol); sMax = Math.max(sMax, r.sol); bMin = Math.min(bMin, r.btc); bMax = Math.max(bMax, r.btc); }
    sMin = Math.min(sMin, OWN_STOP);
    result.stopAt.forEach((v) => { if (v !== null) sMin = Math.min(sMin, v); });
    sMin -= 6; sMax += 6;
    const c = settings().cross;
    if (c) { bMin = Math.min(bMin, c.level); bMax = Math.max(bMax, c.level); }
    bMin -= 25; bMax += 25;
    const YS = (t) => g.T + (1 - (t - sMin) / (sMax - sMin)) * g.solH;
    const YB = (b) => g.btcT + (1 - (b - bMin) / (bMax - bMin)) * g.btcH;

    ctx.font = "500 11px 'Red Hat Mono', ui-monospace, monospace";
    ctx.textBaseline = "middle";
    // SOL grid
    ctx.lineWidth = 1;
    for (let t = Math.ceil(sMin / 25) * 25; t <= sMax; t += 25) {
      const y = Math.round(YS(t)) + 0.5;
      ctx.strokeStyle = C.rule; ctx.beginPath(); ctx.moveTo(g.L, y); ctx.lineTo(g.L + g.w, y); ctx.stroke();
      ctx.fillStyle = C.ink2; ctx.textAlign = "left"; ctx.fillText(px(t), g.L + g.w + 8, y);
    }
    // BTC grid
    const bStep = 100;
    for (let b = Math.ceil(bMin / bStep) * bStep; b <= bMax; b += bStep) {
      const y = Math.round(YB(b)) + 0.5;
      ctx.strokeStyle = C.rule; ctx.beginPath(); ctx.moveTo(g.L, y); ctx.lineTo(g.L + g.w, y); ctx.stroke();
      ctx.fillStyle = C.ink2; ctx.fillText(int(b), g.L + g.w + 8, y);
    }
    // panel labels
    ctx.font = "700 12px Archivo, system-ui, sans-serif";

    // divider between tracks
    ctx.strokeStyle = C.ink; ctx.lineWidth = 1.5;
    const dy = g.btcT - 13;
    ctx.beginPath(); ctx.moveTo(g.L, dy); ctx.lineTo(g.L + g.w, dy); ctx.stroke();

    // own stop
    ctx.setLineDash([5, 4]); ctx.strokeStyle = C.ink2; ctx.lineWidth = 1.5;
    const yo = YS(OWN_STOP);
    ctx.beginPath(); ctx.moveTo(g.L, yo); ctx.lineTo(g.L + g.w, yo); ctx.stroke();
    ctx.setLineDash([]);
    ctx.font = "600 11px Archivo, system-ui, sans-serif"; ctx.fillStyle = C.ink2;
    ctx.textAlign = "right"; ctx.fillText("your own stop 55.80", g.L + g.w - 8, yo - 9); ctx.textAlign = "left";

    // cross level
    if (c) {
      const yl = YB(c.level);
      ctx.strokeStyle = C.yellowDeep; ctx.lineWidth = 3;
      ctx.beginPath(); ctx.moveTo(g.L, yl); ctx.lineTo(g.L + g.w, yl); ctx.stroke();
      ctx.strokeStyle = C.yellow; ctx.lineWidth = 1.5;
      ctx.beginPath(); ctx.moveTo(g.L, yl); ctx.lineTo(g.L + g.w, yl); ctx.stroke();
      ctx.fillStyle = C.ink; ctx.font = "700 11px Archivo, system-ui, sans-serif";
      const label = "BTC " + (c.below ? "≤ " : "≥ ") + int(c.level) + ": close " + c.pct + "% of SOL";
      ctx.fillText(label, g.L + 80, yl + (c.below ? 10 : -10));
    }

    // lines: ghost then lit
    function series(get, Y, from, to, color, width) {
      ctx.strokeStyle = color; ctx.lineWidth = width; ctx.lineJoin = "round";
      ctx.beginPath();
      for (let i = from; i <= to; i++) { const x = X(i), y = Y(get(tape[i])); i === from ? ctx.moveTo(x, y) : ctx.lineTo(x, y); }
      ctx.stroke();
    }
    series((r) => r.sol, YS, 0, n - 1, C.ghost, 1.25);
    series((r) => r.btc, YB, 0, n - 1, C.ghost, 1.25);
    series((r) => r.sol, YS, 0, cur, C.ink, 1.6);
    series((r) => r.btc, YB, 0, cur, C.ink, 1.6);

    // high-water
    ctx.setLineDash([2, 3]); ctx.strokeStyle = C.ink2; ctx.lineWidth = 1;
    ctx.beginPath();
    let started = false;
    for (let i = 0; i <= cur; i++) {
      const h = result.highAt[i]; if (h === null) continue;
      const y = YS(h), x = X(i);
      if (!started) { ctx.moveTo(x, y); started = true; } else { ctx.lineTo(x, y); }
    }
    ctx.stroke(); ctx.setLineDash([]);

    // stop staircase
    const crossStep = result.steps.find((s) => s.kind === "crossed" || s.kind === "breached");
    const endI = crossStep ? Math.min(cur, crossStep.i) : cur;
    ctx.strokeStyle = C.red; ctx.lineWidth = 3; ctx.lineJoin = "miter";
    ctx.beginPath();
    let prev = null; started = false;
    for (let i = 0; i <= endI; i++) {
      const v = result.stopAt[i]; if (v === null) continue;
      const x = X(i), y = YS(v);
      if (!started) { ctx.moveTo(x, y); started = true; }
      else if (v !== prev) { ctx.lineTo(x, YS(prev)); ctx.lineTo(x, y); }
      prev = v;
    }
    if (started) ctx.lineTo(X(endI), YS(prev));
    ctx.stroke();
    // ratchet plates
    result.steps.forEach((s) => {
      if (s.kind !== "ratchet" || s.i > cur) return;
      const x = X(s.i), y = YS(s.to);
      ctx.fillStyle = C.red; ctx.fillRect(x - 3, y - 3, 6, 6);
    });

    // cross-market: interlock line
    const fired = result.steps.find((s) => s.kind === "fired");
    if (fired && fired.i <= cur) {
      const x = X(fired.i);
      const yb = YB(tape[fired.i].btc), ys = YS(tape[fired.i].sol);
      ctx.strokeStyle = C.yellowDeep; ctx.lineWidth = 2;
      ctx.beginPath(); ctx.moveTo(x, yb); ctx.lineTo(x, ys); ctx.stroke();
      lamp(x, yb, C.yellow, C.ink);
      const close = result.steps.find((s) => s.kind === "close" && s.why === "cross");
      ctx.fillStyle = C.yellow; ctx.strokeStyle = C.ink; ctx.lineWidth = 1.5;
      ctx.fillRect(x - 6, ys - 6, 12, 12); ctx.strokeRect(x - 6, ys - 6, 12, 12);
      tag(close ? "sold " + sol(close.lots) + " SOL" : "fired, already flat", x, ys - 16, C.yellow, C.ink, g);
    }
    if (crossStep && crossStep.i <= cur) {
      const x = X(crossStep.i), y = YS(crossStep.stop);
      lamp(x, y, C.red, "#fff");
      tag("stop " + px(crossStep.stop) + " crossed", x, y + 22, C.red, "#fff", g);
    }

    ctx.font = "700 12px Archivo, system-ui, sans-serif";
    ctx.textAlign = "left";
    [["SOL mark", g.T + 10], ["BTC mark", g.btcT + 10]].forEach(([t, y]) => {
      const w = ctx.measureText(t).width + 10;
      ctx.fillStyle = C.board; ctx.fillRect(g.L + 1, y - 9, w, 18);
      ctx.fillStyle = C.ink; ctx.fillText(t, g.L + 6, y);
    });
    // cursor
    const xc = X(cur);
    ctx.strokeStyle = C.ink; ctx.lineWidth = 1.5;
    ctx.beginPath(); ctx.moveTo(xc, g.T); ctx.lineTo(xc, H - 8); ctx.stroke();
    dot(xc, YS(tape[cur].sol)); dot(xc, YB(tape[cur].btc));
    if (result.stopAt[cur] !== null && !(crossStep && cur > crossStep.i)) {
      ctx.fillStyle = C.red; ctx.beginPath(); ctx.arc(xc, YS(result.stopAt[cur]), 4.5, 0, Math.PI * 2); ctx.fill();
    }
  }

  function lamp(x, y, fill, ring) {
    ctx.fillStyle = fill; ctx.strokeStyle = C.ink; ctx.lineWidth = 2;
    ctx.beginPath(); ctx.arc(x, y, 8, 0, Math.PI * 2); ctx.fill(); ctx.stroke();
    ctx.fillStyle = ring; ctx.beginPath(); ctx.arc(x - 2, y - 2, 2.2, 0, Math.PI * 2); ctx.fill();
  }
  function dot(x, y) {
    ctx.fillStyle = C.spare; ctx.strokeStyle = C.ink; ctx.lineWidth = 2;
    ctx.beginPath(); ctx.arc(x, y, 4, 0, Math.PI * 2); ctx.fill(); ctx.stroke();
  }
  function tag(text, x, y, bg, fg, g) {
    ctx.font = "700 11px Archivo, system-ui, sans-serif";
    const w = ctx.measureText(text).width + 12;
    let tx = Math.min(Math.max(x - w / 2, g.L + 2), g.L + g.w - w - 2);
    ctx.fillStyle = bg; ctx.strokeStyle = C.ink; ctx.lineWidth = 1.5;
    roundRect(tx, y - 10, w, 20, 4); ctx.fill(); ctx.stroke();
    ctx.fillStyle = fg; ctx.textAlign = "left"; ctx.fillText(text, tx + 6, y + 0.5);
  }
  function roundRect(x, y, w, h, r) {
    ctx.beginPath(); ctx.moveTo(x + r, y); ctx.arcTo(x + w, y, x + w, y + h, r); ctx.arcTo(x + w, y + h, x, y + h, r);
    ctx.arcTo(x, y + h, x, y, r); ctx.arcTo(x, y, x + w, y, r); ctx.closePath();
  }

  // Playback
  let t0 = 0, msStart = 0, raf = 0;
  function setPlaying(on) {
    playing = on;
    el.board.classList.toggle("playing", on);
    el.play.setAttribute("aria-label", on ? "Pause" : "Play the tape");
    el.playLabel.textContent = on ? "Pause" : (cursor >= tape.length - 1 ? "Play the tape" : "Resume");
    cancelAnimationFrame(raf);
    if (on) {
      if (cursor >= tape.length - 1) { cursor = 0; buildLedgerScrollTop(); }
      t0 = performance.now(); msStart = tape[cursor].ms;
      raf = requestAnimationFrame(tick);
    }
  }
  function buildLedgerScrollTop() { el.ledger.scrollTop = 0; lastOn = -1; }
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

  function bind() {
    el.play.addEventListener("click", () => setPlaying(!playing));
    el.scrub.addEventListener("input", () => { if (playing) setPlaying(false); seek(Number(el.scrub.value)); });
    document.querySelectorAll('input[name="speed"]').forEach((r) => r.addEventListener("change", () => {
      speed = Number(r.value);
      if (playing) { t0 = performance.now(); msStart = tape[cursor].ms; }
    }));
    const custom = () => { preset = null; recompute(); };
    [el.trailOn, el.crossOn, el.crossDir].forEach((x) => x.addEventListener("change", custom));
    el.trail.addEventListener("input", custom);
    el.crossLevel.addEventListener("change", () => {
      let v = Math.round(Number(el.crossLevel.value) / 10) * 10;
      if (!isFinite(v) || v < 45000) v = 45000;
      if (v > 47000) v = 47000;
      el.crossLevel.value = v;
      custom();
    });
    document.querySelectorAll('input[name="pct"]').forEach((r) => r.addEventListener("change", custom));
    document.querySelectorAll(".preset").forEach((b) => b.addEventListener("click", () => {
      applyPreset(b.dataset.preset); recompute();
    }));
    let dragging = false;
    const fromPointer = (e) => {
      const r = el.chart.getBoundingClientRect();
      const g = layout();
      const f = (e.clientX - r.left - g.L) / g.w;
      seek(Math.round(Math.max(0, Math.min(1, f)) * (tape.length - 1)));
    };
    el.chart.addEventListener("pointerdown", (e) => { dragging = true; if (playing) setPlaying(false); fromPointer(e); el.chart.setPointerCapture(e.pointerId); });
    el.chart.addEventListener("pointermove", (e) => { if (dragging) fromPointer(e); });
    el.chart.addEventListener("pointerup", () => { dragging = false; });
    el.chart.addEventListener("pointercancel", () => { dragging = false; });
    new ResizeObserver(() => { sizeCanvas(); render(); }).observe(el.chart);
  }

  // Pitch, copy, calculator
  document.querySelectorAll("[data-play-pitch]").forEach((a) => a.addEventListener("click", () => {
    const v = document.getElementById("pitch-video");
    setTimeout(() => { v.play().catch(() => {}); }, reduceMotion ? 0 : 450);
  }));
  document.querySelectorAll(".copy").forEach((b) => b.addEventListener("click", () => {
    const text = b.previousElementSibling.textContent;
    const done = () => { b.textContent = "Copied"; setTimeout(() => (b.textContent = "Copy"), 1400); };
    if (navigator.clipboard) navigator.clipboard.writeText(text).then(done, () => (b.textContent = "Select and copy"));
    else b.textContent = "Select and copy";
  }));
  const vol = $("#calc-vol"), calcOut = $("#calc-out");
  const VOLS = [10000, 25000, 50000, 100000, 250000, 500000, 1000000, 2500000, 5000000, 10000000];
  function calc() {
    const v = VOLS[Number(vol.value)];
    const fee = 0.0005 * v * (1 - PHOENIX_FEE_RATE);
    calcOut.innerHTML = "≈ " + usd(fee) + " USDC a day on " + int(v) + " USDC of proceeds<small>About " + int(Math.round(fee * 365)) + " USDC a year at that rate.</small>";
    vol.setAttribute("aria-valuetext", int(v) + " USDC a day");
  }
  vol.addEventListener("input", calc);
  calc();

  fetch("data/sol-btc-600s.tsv")
    .then((r) => { if (!r.ok) throw new Error(r.status); return r.text(); })
    .then((text) => {
      tape = E.parseTape(text);
      el.scrub.max = tape.length - 1;
      cursor = tape.length - 1;
      applyPreset("trail");
      sizeCanvas();
      bind();
      recompute();
    })
    .catch(() => {
      el.outcome.innerHTML = '<p class="o-label">The tape didn\'t load</p><p class="o-sub">Reload the page. The recording is <a href="data/sol-btc-600s.tsv">data/sol-btc-600s.tsv</a>.</p>';
    });
})();
