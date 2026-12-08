// The engine's rules from crates/pao/src/trailing.rs and cross.rs, for a long, in integer
// ticks of 0.01. Pure: same tape and settings give the same steps.
(function (root) {
  "use strict";

  const MIN_STEP = 5;
  const MIN_INTERVAL_SLOTS = 25;
  const BACKSTOP_SLOTS = 20;

  function parseTape(text) {
    const rows = [];
    for (const line of text.split("\n")) {
      const f = line.trim().split(/\s+/);
      if (f.length !== 4) continue;
      rows.push({
        slot: Number(f[0]),
        ms: Number(f[1]),
        sol: Math.round(Number(f[2]) * 100),
        btc: Number(f[3]),
      });
    }
    return rows;
  }

  function stopFor(bps, high) {
    const stop = Math.floor((high * (10000 - bps)) / 10000);
    return stop > 0 ? stop : null;
  }

  // settings: { trailBps|null, liveStop (ticks)|null, lots, cross: {level, below, pct}|null }
  function run(tape, settings) {
    const n = tape.length;
    const stopAt = new Array(n).fill(null);
    const highAt = new Array(n).fill(null);
    const lotsAt = new Array(n).fill(settings.lots);
    const steps = [];
    let lots = settings.lots;

    let trail = null;
    let trailDone = false;
    let crossFired = null;
    let crossDone = false;
    let backstopDue = null;
    let pendingClose = null;

    for (let i = 0; i < n; i++) {
      const { slot, sol, btc } = tape[i];

      if (pendingClose && pendingClose.slot <= slot) {
        const size = Math.min(pendingClose.lots, lots);
        if (size > 0) {
          lots -= size;
          steps.push({ i, slot, kind: "close", lots: size, mark: sol, left: lots, why: pendingClose.why });
        } else {
          steps.push({ i, slot, kind: "flat", why: pendingClose.why });
        }
        pendingClose = null;
      }

      if (settings.trailBps && !trail && !trailDone) {
        const first = stopFor(settings.trailBps, sol);
        if (first !== null) {
          const live = settings.liveStop;
          if (live !== null && live >= first) {
            trail = { high: sol, stop: live, last: slot, limited: false };
            steps.push({ i, slot, kind: "kept", mark: sol, stop: live });
          } else {
            trail = { high: sol, stop: first, last: slot, limited: false };
            steps.push({ i, slot, kind: "armed", mark: sol, stop: first });
          }
        }
      } else if (trail && !trailDone && lots > 0) {
        const t = trail;
        if (sol <= t.stop) {
          trailDone = true;
          steps.push({ i, slot, kind: "crossed", mark: sol, stop: t.stop });
          backstopDue = slot + BACKSTOP_SLOTS;
        } else {
          if (sol > t.high) t.high = sol;
          const wanted = stopFor(settings.trailBps, t.high);
          if (wanted !== null) {
            const gain = wanted - t.stop;
            if (gain < MIN_STEP) {
              t.limited = false;
            } else if (slot - t.last < MIN_INTERVAL_SLOTS) {
              if (!t.limited) steps.push({ i, slot, kind: "limited", wanted });
              t.limited = true;
            } else if (sol <= wanted) {
              trailDone = true;
              steps.push({ i, slot, kind: "breached", mark: sol, stop: wanted });
              pendingClose = { slot: slot + 1, lots, why: "breach" };
            } else {
              steps.push({ i, slot, kind: "ratchet", from: t.stop, to: wanted });
              t.stop = wanted;
              t.last = slot;
              t.limited = false;
            }
          }
        }
      }

      if (backstopDue !== null && slot >= backstopDue) {
        steps.push({ i, slot, kind: "backstop", lots, mark: sol });
        if (lots > 0) pendingClose = { slot, lots, why: "backstop" };
        backstopDue = null;
        if (pendingClose) {
          const size = Math.min(pendingClose.lots, lots);
          lots -= size;
          steps.push({ i, slot, kind: "close", lots: size, mark: sol, left: lots, why: "backstop" });
          pendingClose = null;
        }
      }

      const c = settings.cross;
      if (c && !crossFired && !crossDone) {
        const hit = c.below ? btc <= c.level : btc >= c.level;
        if (hit) {
          crossFired = { i, slot };
          steps.push({ i, slot, kind: "fired", btc, level: c.level, mark: sol, below: c.below });
          if (lots > 0) {
            pendingClose = { slot: slot + 1, lots: Math.floor((lots * c.pct) / 100), why: "cross" };
          } else {
            pendingClose = { slot: slot + 1, lots: 0, why: "cross" };
          }
          crossDone = true;
        }
      }

      stopAt[i] = trail && !trailDone ? trail.stop : trail && trailDone ? trail.stop : null;
      highAt[i] = trail ? trail.high : null;
      lotsAt[i] = lots;
    }
    return { steps, stopAt, highAt, lotsAt, trailDone };
  }

  const api = { parseTape, run, stopFor, MIN_STEP, MIN_INTERVAL_SLOTS, BACKSTOP_SLOTS };
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  else root.PaoEngine = api;
})(this);
