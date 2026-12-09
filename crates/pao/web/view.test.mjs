import { test } from "node:test";
import assert from "node:assert/strict";
import { tpslLegs, landed, ratchetLine, triggerRefusal } from "./view.js";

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


import { yRange } from "./chart.js";
test("the chart range always holds the price and both stop lines", () => {
  const marks = [{ slot: 1, price: 58.9 }, { slot: 2, price: 59.0 }, { slot: 3, price: 58.95 }];
  const stops = [{ slot: 1, price: 60.56 }, { slot: 3, price: 60.06 }];
  const [lo, hi] = yRange(marks, stops, [59.69, 61.2]);
  for (const p of [58.9, 59.0, 60.56, 60.06, 59.69, 61.2]) assert.ok(p > lo && p < hi, `${p} in ${lo}..${hi}`);
  assert.ok(hi - 61.2 > 0.1 && 58.9 - lo > 0.1, "padded");
  const [flo, fhi] = yRange(marks, [], [70]);
  assert.ok(flo < 58.9 && fhi > 70, "a far native stop is still in range");
});

test("a trigger refused for the mark on chain says why in a trader's words", () => {
  assert.equal(
    triggerRefusal("refused to sign the final transaction: a long's stop must sit at least 0.10% below the mark: its trigger is 6000 ticks, the mark 6006 (0.09% below)"),
    "The stop was 0.09% below the mark price. A live stop must sit at least 0.10% below it, so a small move can't close the position early. Ratchet didn't send it.");
  assert.equal(
    triggerRefusal("a short's take-profit must sit at least 0.10% below the mark: its trigger is 10000 ticks, the mark 10000 (at the mark)"),
    "The take-profit was at the mark price. A live take-profit must sit at least 0.10% below it, so a small move can't close the position early. Ratchet didn't send it.");
  assert.match(triggerRefusal("the mark on chain is 51 slots old (at most 50): too stale to check the order's triggers against"), /hadn't updated/);
  assert.match(triggerRefusal("no mark price on chain to check the order's triggers against"), /couldn't read Phoenix's mark price/);
  assert.equal(triggerRefusal("a send is already in flight for this trader"), null);
});

import { splitOrders } from "./view.js";
test("open orders are only the working ones; ended ones are set apart, dismissed ones still findable", () => {
  const o = (id, state, detail, created_ms) => ({ order_id: id, state, detail, created_ms });
  const list = [
    o("ord-1", "error", "the oracle went stale", 1), o("ord-2", "cancelled", null, 2),
    o("ord-3", "error", "stopped: the stop send failed", 3), o("ord-4", "armed", null, 4),
    o("ord-5", "placing", null, 5), o("ord-6", "fired", null, 6), o("ord-7", "done", null, 7), o("ord-8", "not_placed", "refused", 8),
  ];
  const s = splitOrders(list, new Set(["ord-1"]));
  assert.deepEqual(s.open.map((x) => x.order_id), ["ord-6", "ord-5", "ord-4"]);
  assert.deepEqual(s.ended.map((x) => x.order_id), ["ord-8", "ord-7", "ord-3", "ord-2"]);
  assert.deepEqual(s.dismissed.map((x) => x.order_id), ["ord-1"]);
  const temi = splitOrders(list.slice(0, 4));
  assert.equal(temi.open.length, 1);
  assert.equal(temi.ended.length, 3);
});

import { emptyOrdersNote, noPositionNote } from "./view.js";
test("an empty order list from a page without the owner's sign-in never reads as no orders", () => {
  assert.equal(emptyOrdersNote({ ownerView: true, needSignIn: false }).text, "No open orders.");
  assert.equal(emptyOrdersNote({ ownerView: false, needSignIn: true }).kind, "signin");
  const n = emptyOrdersNote({ ownerView: false, needSignIn: false });
  assert.equal(n.kind, "owner-only");
  assert.doesNotMatch(n.text, /No open orders/);
});
test("with no position the ticket says there is none to protect, never an undefined market", () => {
  const ACC = new Set(["drawdown_guard", "auto_protect"]);
  assert.equal(noPositionNote("trailing", [], ACC), "There is no open position to protect. Open one on Phoenix, then arm an order for it here.");
  assert.equal(noPositionNote("trailing", [{ symbol: "SOL" }], ACC), null);
  assert.equal(noPositionNote("drawdown_guard", [], ACC), null);
});
