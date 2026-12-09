// A stand-in for `pao app` that follows the API contract, for UI work with `?mock=1`.
// Every number it produces is invented; the UI labels mock mode on every screen.
const TICK = 0.01;
const BUILDER = "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8";
const APP_KEY = "MockAppKey1111111111111111111111111111111111";
// Live mode in the mock: this one trader is live (as on the real server), unless `?live=0`.
const LIVE_TRADER = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh";
const LIVE_MAX_USDC = 15;

function fakeAddress(seed) {
  const a = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
  let x = 0;
  for (const c of seed) x = (x * 31 + c.charCodeAt(0)) >>> 0;
  let out = "Mock";
  for (let i = 0; i < 40; i++) { x = (x * 1103515245 + 12345) >>> 0; out += a[x % 58]; }
  return out;
}

export function createMock() {
  const params = new URLSearchParams(location.search);
  const empty = params.get("empty") === "1";
  const liveTraders = params.get("live") === "0" ? [] : [LIVE_TRADER];
  const marks = { SOL: 131.42, BTC: 91250.5, ETH: 3120.1 };
  let slot = 380_000_000;
  const traders = new Map();
  const orders = new Map();
  const listeners = new Set();
  const alertListeners = new Set();
  const alertRegs = new Map();
  const lastState = new Map();
  const history = new Map(); // trader -> last 200 events, as GET /api/events keeps them
  // `?refuse=1`: every live placement is refused, as when Phoenix rejects the shadow simulation.
  // refuse=1: a live order's first send is refused, so arming fails; refuse=later: its later sends are.
  const refuse = params.get("refuse") === "1";
  const refuseLater = params.get("refuse") === "later";
  const signedOut = params.get("signedout") === "1";
  let seq = 0;
  let fees = 0, fills = 0;

  function makeTrader(addr, owner, symbol = "SOL", side = "long", delegated = true) {
    const t = {
      trader: addr, owner, pda_index: 0, subaccount: 0,
      position_authority: delegated ? APP_KEY : owner,
      delegated_to_app: delegated, swap_disabled: false, collateral_usdc: 2412.37,
      positions: [{ symbol, side, base_lots: 1811, size: 18.11, mark: marks[symbol], entry_price: marks[symbol] * (side === "long" ? 0.97 : 1.03), unrealized_pnl_usdc: null }],
      stops: [{ symbol, conditional_id: 7, trigger_price: round(marks[symbol] * (side === "long" ? 0.9 : 1.1)), kind: side === "long" ? "stop_loss" : "stop_loss" }],
      live: liveTraders.includes(addr),
    };
    traders.set(addr, t);
    return t;
  }
  // A small live account: closing the SOL position fits under the cap, closing the BTC one does not.
  // `?short=1`: its SOL position is a short. `?sol=0.004`: its trading wallet holds that much SOL.
  const short = params.get("short") === "1";
  const feeSol = Number(params.get("sol") ?? 0.5);
  const liveT = makeTrader(LIVE_TRADER, fakeAddress("temi"), "SOL", "long");
  Object.assign(liveT, { collateral_usdc: 41.8, stops: [], positions: [
    short
      ? { symbol: "SOL", side: "short", base_lots: 16, size: 0.16, mark: marks.SOL, entry_price: marks.SOL * 1.003, unrealized_pnl_usdc: null }
      : { symbol: "SOL", side: "long", base_lots: 7, size: 0.07, mark: marks.SOL, entry_price: marks.SOL * 0.99, unrealized_pnl_usdc: null },
    { symbol: "BTC", side: "long", base_lots: 3, size: 0.0003, mark: marks.BTC, entry_price: marks.BTC * 0.995, unrealized_pnl_usdc: null },
  ] });
  // `?flat=1`: the live trader holds no position.
  if (params.get("flat") === "1") liveT.positions = [];
  const samples = [liveT, ...["SOL", "SOL", "BTC", "SOL", "ETH", "SOL"].map((s, i) =>
    makeTrader(fakeAddress(`sample${i}`), fakeAddress(`owner${i}`), s, i % 3 === 1 ? "short" : "long"))];

  function round(p) { return Math.round(p / TICK) * TICK; }
  function refresh(t) {
    for (const p of t.positions) {
      p.mark = marks[p.symbol];
      if (p.entry_price != null) p.unrealized_pnl_usdc = (p.side === "long" ? 1 : -1) * (p.mark - p.entry_price) * p.size;
    }
    return structuredClone(t);
  }
  function emit(e) {
    for (const l of listeners) l(e);
    const who = e.type === "order" ? e.order.trader : e.order_id && orders.get(e.order_id)?.view.trader;
    if (who && e.type !== "mark") {
      const h = history.get(who) || [];
      h.push({ ...structuredClone(e), at_ms: Date.now() });
      if (h.length > 200) h.shift();
      history.set(who, h);
    }
    if (e.type === "order" && lastState.get(e.order.order_id) !== e.order.state) {
      lastState.set(e.order.order_id, e.order.state);
      const ev = { armed: "armed", fired: "fired", done: "closed", cancelled: "cancelled", error: "error" }[e.order.state];
      if (ev) alert(ev, e.order, `${e.order.kind} ${e.order.order_id} ${ev}`, e.order.detail);
    }
  }
  const topicKey = (t) => (t.trader ? `t:${t.trader}` : `s:${t.session}`);
  function alert(event, o, title, detail) {
    const a = { source: "ratchet", event, trader: o.trader ?? null, session: null, order_id: o.order_id ?? null, symbol: o.symbol ?? null, kind: o.kind ?? null, title, detail, ts_ms: Date.now() };
    for (const l of alertListeners) l(a);
    const r = alertRegs.get(topicKey(o));
    if (r) { r.webhook.delivered++; r.webhook.last = { ok: true, attempts: 1, status: 200, error: null, ts_ms: a.ts_ms }; }
    return a;
  }
  function orderView(o) { return structuredClone(o.view); }

  function review(owner, trader, name) {
    return {
      tx_base64: "",
      instructions: [{ program: "ComputeBudget", name: "SetComputeUnitLimit" }, { program: "Phoenix", name }],
      checks: [
        { name: "owner signs", ok: true, detail: `${owner} is the trader's owner` },
        { name: "only the reviewed instructions", ok: true, detail: `ComputeBudget + Phoenix ${name}` },
        { name: "real transaction", ok: false, detail: "mock mode: there is no transaction to sign" },
      ],
      simulation: { ok: true, error: null, units: 14210, logs: ["Program log: mock simulation, nothing ran"] },
      lamports_out: 5000,
      signable: false,
    };
  }

  const routes = [
    ["GET", /^\/api\/health$/, () => ({ ok: true, mode: liveTraders.length ? "live" : "shadow", live_traders: liveTraders, live_all: false, app_key: APP_KEY, builder: BUILDER, builder_onboarded: true })],
    ["GET", /^\/api\/wallet\/([^/]+)\/traders$/, ([owner]) => {
      if (empty) return [];
      const addr = fakeAddress(`mine${owner}`);
      return [refresh(traders.get(addr) || makeTrader(addr, owner, "SOL", "long", false))];
    }],
    ["GET", /^\/api\/trader\/([^/]+)\/health$/, ([addr]) => {
      const t = traders.get(addr);
      if (!t) throw new Error("no Phoenix trader account at this address");
      const notional = t.positions.reduce((a, p) => a + p.size * marks[p.symbol], 0);
      const maintenance = notional * 0.025;
      const effective = t.collateral_usdc + t.positions.reduce((a, p) => a + (p.side === "long" ? 1 : -1) * (marks[p.symbol] - p.entry_price) * p.size, 0);
      return {
        trader: addr, slot, effective_collateral_usdc: effective, maintenance_margin_usdc: maintenance, initial_margin_usdc: maintenance * 2,
        margin_ratio: maintenance ? effective / maintenance : null, risk_tier: 0, is_liquidatable: maintenance > 0 && effective < maintenance,
        positions: t.positions.map((p) => ({ symbol: p.symbol, base_lots: p.base_lots, funding_bps_per_hour: 0.15, cost_bps_per_hour: p.side === "long" ? 0.15 : -0.15, unsettled_funding_usdc: -0.12 })),
        source: "mock: invented margin and funding",
      };
    }],
    ["GET", /^\/api\/trader\/([^/]+)$/, ([addr]) => {
      const t = traders.get(addr) || makeTrader(addr, fakeAddress(`o${addr}`));
      const v = refresh(t);
      return t.live ? { ...v, fee_wallet: { address: fakeAddress("privy"), sol: feeSol, low: feeSol < 0.01, can_send: feeSol >= 0.00051 } } : v;
    }],
    ["GET", /^\/api\/sample-traders$/, (_, __, q) => samples.filter((t) => t.positions[0].symbol === (q.get("symbol") || "SOL")).map((t) => ({ trader: t.trader, symbol: t.positions[0].symbol, side: t.positions[0].side, size: t.positions[0].size, has_stop: t.stops.length > 0 }))],
    ["POST", /^\/api\/delegate$/, (_, b) => review(b.owner, b.trader, "DelegateTrader")],
    ["POST", /^\/api\/revoke$/, (_, b) => review(b.owner, b.trader, "DelegateTrader (back to owner)")],
    ["POST", /^\/api\/orders$/, (_, b) => {
      const t = traders.get(b.trader);
      if (!t) throw new Error("unknown trader");
      if (b.kind === "breakeven" && !(b.params.trigger_profit_pct > 0 && b.params.trigger_profit_pct < 100)) throw new Error("trigger_profit_pct must be over 0 and under 100");
      if (b.kind === "auto_protect" && !(b.params.trail_bps >= 1 && b.params.trail_bps <= 5000)) throw new Error("trail_bps must be between 1 and 5000");
      if (!["drawdown_guard", "auto_protect"].includes(b.kind) && !t.positions.some((p) => p.symbol === b.symbol)) throw new Error(`no ${b.symbol} position on this trader`);
      if ((b.kind === "trailing" || b.kind === "bracket") && !(b.params.trail_bps >= 1 && b.params.trail_bps <= 5000)) throw new Error("trail_bps must be between 1 and 5000");
      const trails = (k, p, sym) => (k === "trailing" || k === "bracket" ? [sym] : k === "auto_protect" ? p.symbols || [] : null);
      const mine = trails(b.kind, b.params, b.symbol);
      for (const x of mine ? orders.values() : []) {
        const theirs = x.view.trader === b.trader && ["armed", "fired"].includes(x.view.state) && trails(x.view.kind, x.view.params, x.view.symbol);
        if (!theirs) continue;
        const shared = mine.length && theirs.length ? mine.find((m) => theirs.includes(m)) : mine[0] || theirs[0] || "";
        if (shared === undefined) continue;
        const from = x.view.kind === "auto_protect" ? "a trailing stop from Auto-protect" : x.view.kind === "bracket" ? "a trailing stop from a bracket" : "a trailing stop";
        throw new Error(`${shared ? `This ${shared} position` : "This account"} already has ${from} (${x.view.order_id}). Cancel it first: two orders moving one stop on Phoenix would undo each other.`);
      }
      if (t.live && !b.simulate && feeSol < 0.00051) {
        const w = fakeAddress("privy");
        throw new Error(`the trading wallet ${w} holds ${feeSol.toFixed(6)} SOL, too little to pay for one more send: send SOL to ${w}, then arm again`);
      }
      const id = `ord-${++seq}`;
      // As the server does: a live order opens only once its first send lands; refused, it never opens.
      if (t.live && refuse && !b.simulate && ["trailing", "bracket"].includes(b.kind)) {
        const why = "the shadow simulation failed: Ratchet's fee payer account has no SOL on chain";
        emit({ type: "sim", order_id: id, ok: false, units: null, fill: null, stop_after: null, error: `Live: not sent: ${why}`, live: true, refused: why });
        throw new Error(`couldn't place it: ${why}`);
      }
      const o = { view: { order_id: id, trader: b.trader, symbol: b.symbol, kind: b.kind, params: b.params, state: "armed", detail: "armed", created_ms: Date.now(), simulate: !t.live || !!b.simulate }, high: null, stop: null, last: 0 };
      orders.set(id, o);
      emit({ type: "order", order: orderView(o) });
      return { order_id: id, live: !o.view.simulate, simulate: o.view.simulate };
    }],
    ["GET", /^\/api\/events$/, (_, __, q) => history.get(q.get("trader")) || []],
    ["GET", /^\/api\/templates$/, () => [
      { id: "protect-my-gains", name: "Protect my gains", description: "A 1.5% trailing stop on every position, and on any position you open later. Each stop only ever moves in your favour.", kind: "auto_protect", scope: "account", params: { trail_bps: 150 } },
      { id: "weekend-mode", name: "Weekend mode", description: "A tighter 0.75% trailing stop on every position while you're away, including positions opened later.", kind: "auto_protect", scope: "account", params: { trail_bps: 75 } },
      { id: "breakeven-after-2pct", name: "Breakeven after +2%", description: "Once the price has moved 2% in your favour from your entry, move the position's stop to the entry price. Never loosens a tighter stop.", kind: "breakeven", scope: "position", params: { trigger_profit_pct: 2.0 } },
      { id: "trail-1pct", name: "Trailing stop 1%", description: "A native Phoenix stop 1% behind the best price since arming, ratcheted as the price moves your way.", kind: "trailing", scope: "position", params: { trail_bps: 100 } },
      { id: "cap-loss-100", name: "Cap my loss at $100", description: "Close every position on the account, reduce-only, once their unrealized loss together reaches $100.", kind: "drawdown_guard", scope: "account", params: { max_loss_usdc: 100.0 } },
    ]],
    ["POST", /^\/api\/alerts$/, (_, b) => {
      if (!/^https:\/\/[^/]+\.[^/]+/.test(b.webhook_url || "")) throw new Error("webhook_url must be an https URL");
      const r = { trader: b.trader ?? null, session: b.session ?? null, webhook_url: b.webhook_url, telegram_chat_id: null, webhook: { delivered: 0, failed: 0, dropped: 0, last: null }, telegram: { delivered: 0, failed: 0, dropped: 0, last: null } };
      alertRegs.set(topicKey(b), r);
      return { ...structuredClone(r), token: "mocktoken" };
    }],
    ["GET", /^\/api\/alerts$/, (_, __, q) => structuredClone(alertRegs.get(topicKey(Object.fromEntries(q))) ?? null)],
    ["DELETE", /^\/api\/alerts$/, (_, __, q) => ({ removed: alertRegs.delete(topicKey(Object.fromEntries(q))) })],
    ["POST", /^\/api\/alerts\/test$/, (_, b) => {
      const a = alert("test", b, "Test alert", "Alerts reach you. Order alerts will look like this one.");
      const r = alertRegs.get(topicKey(b));
      return { alert: a, webhook: r ? r.webhook.last : null, telegram: null };
    }],
    // `?signedout=1`: the owner's sign-in ended, so the server lists no orders (as for anyone).
    ["GET", /^\/api\/orders/, (_, __, q) => signedOut ? [] : [...orders.values()].filter((o) => !q.get("trader") || o.view.trader === q.get("trader")).map(orderView)],
    ["GET", /^\/api\/auth\/session$/, () => {
      if (signedOut) throw new Error("sign in with this trader's owner wallet to arm, cancel or change its orders and alerts");
      return { owner: liveT.owner, expires_ms: Date.now() + 7 * 864e5 };
    }],
    ["DELETE", /^\/api\/auth\/session$/, () => ({ signed_out: true })],
    ["DELETE", /^\/api\/orders\/([^/]+)$/, ([id]) => {
      const o = orders.get(id);
      if (!o) throw new Error("no such order");
      o.view.state = "cancelled"; o.view.detail = "cancelled by you";
      emit({ type: "order", order: orderView(o) });
      return {};
    }],
    ["POST", /^\/api\/demo$/, () => {
      const t = samples[1];
      const sid = `demo-${++seq}`;
      routes.find((r) => r[0] === "POST" && String(r[1]).includes("orders"))[2]([], { trader: t.trader, symbol: "SOL", kind: "trailing", params: { trail_bps: 80 } });
      routes.find((r) => r[0] === "POST" && String(r[1]).includes("orders"))[2]([], { trader: t.trader, symbol: "SOL", kind: "cross", params: { ref_symbol: "BTC", direction: "below", level: round(marks.BTC * 0.995), action: { close_pct: 50 } } });
      setTimeout(() => emit({ type: "step", order_id: sid, kind: "demo", step: "source", slot, detail: "mock: the demo marks are invented" }), 600);
      return { session_id: sid, trader: t.trader };
    }],
    ["POST", /^\/api\/demo\/([^/]+)\/orders$/, (_, b) =>
      routes.find((r) => r[0] === "POST" && String(r[1]).includes("orders"))[2]([], { ...b, trader: samples[1].trader, simulate: true })],
    ["GET", /^\/api\/fees$/, (_, __, q) => {
      const out = { builder: BUILDER, onboarded: true, status: { registered: true, fee_bps: 5, can_deposit: true }, simulated_builder_fees_usdc: fees, fills };
      const v = Number(q.get("volume"));
      if (v > 0) { const pf = v * 0.0004; out.estimate = { volume_usdc: v, phoenix_taker_fee_bps: 4, phoenix_fee_usdc: pf, builder_fee_bps: 5, builder_fee_usdc: (v - pf) * 0.0005 }; }
      return out;
    }],
  ];

  function fakeSig() {
    const a = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let out = "";
    for (let i = 0; i < 88; i++) out += a[Math.floor(Math.random() * 58)];
    return out;
  }
  // As the server reports a live send: one sim event: confirmed, failed on the network, or sent but not confirmed yet.
  function sendLive(sim) {
    const signature = fakeSig();
    if (Math.random() < 0.1) {
      emit({ ...sim, ok: false, fill: null, stop_after: null, error: `Live: ${signature} has no status yet and may still land; not resending`, live: true, signature, status: "sent" });
      return false;
    }
    if (Math.random() < 0.2) {
      emit({ ...sim, ok: false, fill: null, stop_after: null, error: `Live: ${signature} landed and failed`, live: true, signature, status: "failed" });
      return false;
    }
    // Landed: the stop is on Phoenix now, where a fresh read of the trader finds it.
    const o = orders.get(sim.order_id), t = o && traders.get(o.view.trader);
    if (t && sim.stop_after != null) {
      t.stops = [...t.stops.filter((s) => !(s.symbol === o.view.symbol && s.kind === "stop_loss")),
        { symbol: o.view.symbol, conditional_id: 1, trigger_price: sim.stop_after, kind: "stop_loss" }];
    }
    emit({ ...sim, live: true, signature, status: "confirmed" });
    return true;
  }
  function step() {
    slot += 3;
    const now = Date.now();
    for (const s of Object.keys(marks)) {
      const drift = s === "SOL" ? 0.0006 : 0.0004;
      marks[s] = round(marks[s] * (1 + (Math.random() - 0.48) * drift * 2));
      emit({ type: "mark", symbol: s, price: marks[s], slot, ts: now });
    }
    for (const o of orders.values()) {
      if (o.view.state !== "armed") continue;
      const t = traders.get(o.view.trader);
      const pos = t && t.positions.find((p) => p.symbol === o.view.symbol);
      if (!pos) continue;
      const m = marks[o.view.symbol];
      const long = pos.side === "long";
      if (o.view.kind === "trailing" || o.view.kind === "bracket") {
        const bps = o.view.params.trail_bps;
        o.high = o.high == null ? m : long ? Math.max(o.high, m) : Math.min(o.high, m);
        const want = long ? Math.floor((o.high * (10000 - bps)) / 10000 / TICK) * TICK : Math.ceil((o.high * (10000 + bps)) / 10000 / TICK) * TICK;
        const crossed = o.stop != null && (long ? m <= o.stop : m >= o.stop);
        if (crossed) { fire(o, pos, m, `mark ${m.toFixed(2)} crossed the stop ${o.stop.toFixed(2)}`); continue; }
        const minStep = (o.view.params.min_step_ticks ?? 5) * TICK;
        const better = o.stop == null || (long ? want - o.stop >= minStep - 1e-9 : o.stop - want >= minStep - 1e-9);
        if (better && slot - o.last >= (o.view.params.min_interval_slots ?? 25)) {
          const first = o.stop == null;
          o.stop = round(want); o.last = slot;
          emit({ type: "step", order_id: o.view.order_id, kind: o.view.kind, step: first ? "armed" : "ratchet", slot, detail: `stop ${first ? "placed" : "moved"} to ${o.stop.toFixed(2)}, ${(bps / 100).toFixed(2)}% behind the best mark ${o.high.toFixed(2)}` });
          const sim = { type: "sim", order_id: o.view.order_id, ok: true, units: 41230 + Math.floor(Math.random() * 900), error: null, fill: null, stop_after: o.stop };
          if (t.live && refuseLater && !first && !o.view.simulate) {
            const why = "the shadow simulation failed: Phoenix rejected it: custom program error: 0x1f";
            emit({ ...sim, ok: false, stop_after: null, error: `Live: not sent: ${why}`, live: true, refused: why });
            o.view.state = "error"; o.view.detail = `stopped: a later send wasn't placed: ${why}. What it placed before stays on Phoenix`;
            emit({ type: "order", order: orderView(o) });
            continue;
          }
          t.live && !o.view.simulate ? sendLive(sim) : emit({ ...sim, simulated: true });
        }
        if (o.view.kind === "bracket" && (long ? m >= o.view.params.take_profit_price : m <= o.view.params.take_profit_price)) fire(o, pos, m, `mark reached the take-profit ${o.view.params.take_profit_price}`);
      } else if (o.view.kind === "cross") {
        const r = marks[o.view.params.ref_symbol];
        const hit = o.view.params.direction === "below" ? r <= o.view.params.level : r >= o.view.params.level;
        if (hit) fire(o, pos, m, `${o.view.params.ref_symbol} ${r.toFixed(2)} went ${o.view.params.direction} ${o.view.params.level}`);
      } else if (o.view.kind === "time_exit") {
        if (now >= o.view.params.at_unix_ms) fire(o, pos, m, "exit time reached");
      } else if (o.view.kind === "scale_out") {
        o.hit ||= new Set();
        for (const l of o.view.params.levels) {
          if (o.hit.has(l.price) || !(long ? m >= l.price : m <= l.price)) continue;
          o.hit.add(l.price);
          const lots = Math.floor((pos.base_lots * l.pct) / 100), quote = lots * (pos.size / pos.base_lots) * m, pfee = quote * 0.0004;
          fees += (quote - pfee) * 0.0005; fills += 1;
          emit({ type: "step", order_id: o.view.order_id, kind: "scale_out", step: "level", slot, detail: `mark ${m.toFixed(2)} reached ${l.price}: close ${l.pct}%` });
          emit({ type: "sim", order_id: o.view.order_id, ok: true, units: 61200, error: null, fill: { lots, avg_price: m, quote_usdc: quote, phoenix_fee_usdc: pfee, builder_fee_usdc: (quote - pfee) * 0.0005 }, stop_after: null });
        }
        if (o.hit.size === o.view.params.levels.length) { o.view.state = "done"; o.view.detail = "every level fired"; emit({ type: "order", order: orderView(o) }); }
      } else if (o.view.kind === "drawdown_guard") {
        if ((pos.unrealized_pnl_usdc ?? 0) <= -o.view.params.max_loss_usdc) fire(o, pos, m, `loss ${(-pos.unrealized_pnl_usdc).toFixed(2)} USDC reached the limit`);
      }
    }
  }
  function fire(o, pos, m, why) {
    const pct = o.view.params.close_pct ?? o.view.params.action?.close_pct ?? 100;
    const lots = Math.floor((pos.base_lots * pct) / 100);
    const quote = lots * (pos.size / pos.base_lots) * m;
    const pfee = quote * 0.0004;
    const bfee = Math.floor((quote - pfee) * 0.0005 * 1e6) / 1e6;
    o.view.state = "fired"; o.view.detail = why;
    emit({ type: "step", order_id: o.view.order_id, kind: o.view.kind, step: "fired", slot, detail: why });
    const sim = { type: "sim", order_id: o.view.order_id, ok: true, units: 88120, error: null, fill: { lots, avg_price: m, quote_usdc: quote, phoenix_fee_usdc: pfee, builder_fee_usdc: bfee }, stop_after: null };
    if (traders.get(o.view.trader)?.live && !o.view.simulate) {
      if (quote > LIVE_MAX_USDC) {
        const why = `notional cap: could fill ${quote.toFixed(2)} USDC, the cap is ${LIVE_MAX_USDC.toFixed(2)}`;
        emit({ ...sim, ok: false, fill: null, error: `Live: not sent: ${why}`, live: true, refused: why });
        o.view.state = "error"; o.view.detail = `not sent: ${why}`;
        emit({ type: "order", order: orderView(o) });
        return;
      }
      if (!sendLive(sim)) {
        o.view.state = "error"; o.view.detail = "the close didn't land";
        emit({ type: "order", order: orderView(o) });
        return;
      }
    } else emit({ ...sim, simulated: true });
    fees += bfee; fills += 1;
    o.view.state = "done"; o.view.detail = `${why}; closed ${pct}%`;
    emit({ type: "order", order: orderView(o) });
  }
  // `?seed=1`: the live trader already has a trailing stop armed (with `?refuse=1`, an attempt refused and never opened).
  if (params.get("seed") === "1") {
    try {
      routes.find(([m, re]) => m === "POST" && re.test("/api/orders"))[2]([], { trader: LIVE_TRADER, symbol: "SOL", kind: "trailing", params: { trail_bps: 80 } });
    } catch { /* refused: only its transaction shows */ }
    step();
  }
  // `?ended=1`: Temi's mix: ended orders (failed, cancelled, stopped) next to the armed one.
  if (params.get("ended") === "1") {
    const ago = (m) => Date.now() - m * 60_000;
    for (const [state, detail, m] of [["error", "the stop send failed three times", 90], ["cancelled", "cancelled by the owner", 60], ...(params.get("flat") === "1" ? [["done", "the position is flat; closed 100%", 10]] : []), ["error", "stopped: the stop on Phoenix couldn't be moved: the send expired", 30]]) {
      const id = `ord-${++seq}`;
      orders.set(id, { view: { order_id: id, trader: LIVE_TRADER, symbol: "SOL", kind: "trailing", params: { trail_bps: 80 }, state, detail, created_ms: ago(m), simulate: false } });
    }
  }
  setInterval(step, 500);

  return {
    async handle(method, path, body) {
      await new Promise((r) => setTimeout(r, 120));
      const [p, qs] = path.split("?");
      for (const [m, re, fn] of routes) {
        const hit = m === method && p.match(re);
        if (hit) return fn(hit.slice(1).map(decodeURIComponent), body, new URLSearchParams(qs || ""));
      }
      throw new Error(`mock: no route for ${method} ${p}`);
    },
    alertStream() {
      const src = { readyState: 1, onmessage: null, close() { alertListeners.delete(l); src.readyState = 2; } };
      const l = (a) => src.onmessage && src.onmessage({ data: JSON.stringify(a) });
      alertListeners.add(l);
      return src;
    },
    stream() {
      const src = { readyState: 1, onmessage: null, onopen: null, onerror: null, close() { listeners.delete(l); src.readyState = 2; } };
      const l = (e) => src.onmessage && src.onmessage({ data: JSON.stringify(e) });
      listeners.add(l);
      setTimeout(() => src.onopen && src.onopen(), 0);
      return src;
    },
  };
}
