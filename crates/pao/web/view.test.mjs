import { test } from "node:test";
import assert from "node:assert/strict";
import { tpslLegs, landed, ratchetLine } from "./view.js";

test("a short shows its stop above its take-profit, a long the other way round", () => {
  const short = [
    { symbol: "SOL", conditional_id: 1, trigger_price: 58.1, kind: "take_profit" },
    { symbol: "SOL", conditional_id: 1, trigger_price: 60.48, kind: "stop_loss" },
  ];
  assert.deepEqual(tpslLegs(short), [{ label: "SL", price: 60.48 }, { label: "TP", price: 58.1 }]);
  const long = [
    { trigger_price: 55, kind: "stop_loss" },
    { trigger_price: 65, kind: "take_profit" },
    { trigger_price: 65, kind: "take_profit" },
  ];
  assert.deepEqual(tpslLegs(long), [{ label: "TP", price: 65 }, { label: "SL", price: 55 }]);
  assert.deepEqual(tpslLegs([{ trigger_price: 60.56, kind: "stop_loss" }]), [{ label: "SL", price: 60.56 }]);
  assert.deepEqual(tpslLegs([{ trigger_price: 61, kind: "trigger_above" }]), []);
});

test("only a live send that reached the chain counts as landed", () => {
  assert.equal(landed({ type: "sim", live: true, status: "confirmed" }), true);
  assert.equal(landed({ type: "sim", live: true, status: "failed" }), true);
  assert.equal(landed({ type: "sim", live: true, status: "sending" }), false);
  assert.equal(landed({ type: "sim", live: true, refused: "x" }), false);
  assert.equal(landed({ type: "sim", simulated: true, ok: true }), false);
  assert.equal(landed({ type: "order", live: true, status: "confirmed" }), false);
});

test("Ratchet's line falls back to each armed order's last stop", () => {
  const seen = [{ slot: 10, price: 60.5 }];
  assert.equal(ratchetLine(seen, [], {}, 1), seen);
  assert.deepEqual(ratchetLine([], [{ order_id: "ord-1" }, { order_id: "ord-2" }], { "ord-1": 60.56 }, 7), [{ slot: 7, price: 60.56 }]);
  assert.deepEqual(ratchetLine([], [], { "ord-1": 60.56 }, 7), []);
});

import { simRow } from "./view.js";
const price = (p) => p.toFixed(2);
const trail = { kind: "trailing", label: "Trailing stop", simulate: false };

test("transaction rows say what happened, with the order type and every column", () => {
  assert.deepEqual(simRow({ ok: true, stop_after: 60.56, live: true }, { o: trail, held: "0.16 SOL", price }),
    { kind: "orders", text: "Trailing stop placed at 60.56", size: "0.16 SOL", price: 60.56, fee: 0, bfee: 0 });
  assert.equal(simRow({ ok: true, stop_after: 60.06, live: true }, { o: trail, prevStop: 60.56, held: "0.16 SOL", price }).text,
    "Trailing stop moved to 60.06");
  assert.deepEqual(
    simRow({ ok: true, live: true, fill: { lots: 16, avg_price: 60.06, phoenix_fee_usdc: 0.0038, builder_fee_usdc: 0.0019 } },
      { o: trail, filled: "0.16 SOL", price }),
    { kind: "fills", text: "Stop hit, closed 0.16 SOL at 60.06", size: "0.16 SOL", price: 60.06, fee: 0.0038, bfee: 0.0019 });
  assert.equal(simRow({ ok: true, fill: { avg_price: 61, phoenix_fee_usdc: 0, builder_fee_usdc: 0 } }, { o: { kind: "time_exit", label: "Time exit" }, filled: "0.1 SOL", price }).text,
    "Time exit, closed 0.1 SOL at 61.00");
});

test("a simulation shows only for an order armed with Simulate, or in the demo", () => {
  assert.equal(simRow({ ok: true, stop_after: 60.5, simulated: true }, { o: trail, price }), null);
  assert.equal(simRow({ ok: true, stop_after: 60.5, simulated: true }, { o: undefined, price }), null);
  assert.equal(simRow({ ok: true, stop_after: 60.5, simulated: true }, { o: { ...trail, simulate: true }, held: "1 SOL", price }).text,
    "Trailing stop (simulated) placed at 60.50");
  assert.equal(simRow({ ok: true, stop_after: 60.5, simulated: true }, { o: trail, demo: true, held: "1 SOL", price }).text,
    "Trailing stop placed at 60.50");
});

import { saveView, loadView, clearViews } from "./view.js";
function memory() {
  const m = new Map();
  return { get length() { return m.size; }, key: (i) => [...m.keys()][i] ?? null, getItem: (k) => m.get(k) ?? null, setItem: (k, v) => m.set(k, String(v)), removeItem: (k) => m.delete(k) };
}

test("the owner's last view is kept per trader and cleared on sign-out", () => {
  const s = memory();
  s.setItem("ratchet.dismissed", "[]");
  const view = { owner: "O", account: { trader: "T1", positions: [{ symbol: "SOL" }] }, orders: [{ order_id: "ord-1" }], feed: [{ text: "Trailing stop placed at 60.56" }] };
  saveView(s, "T1", view, 5);
  saveView(s, "T2", { ...view, account: { trader: "T2", positions: [] } }, 6);
  assert.deepEqual(loadView(s, "T1"), { ...view, at: 5 });
  assert.equal(loadView(s, "T3"), null);
  s.setItem("ratchet.view.T4", "{not json");
  assert.equal(loadView(s, "T4"), null);
  clearViews(s);
  assert.equal(loadView(s, "T1"), null);
  assert.equal(loadView(s, "T2"), null);
  assert.equal(s.getItem("ratchet.dismissed"), "[]");
});
