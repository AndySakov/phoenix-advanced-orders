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
