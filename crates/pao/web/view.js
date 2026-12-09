// What the trader page shows, kept free of the DOM so it can be tested on its own.

// A position's stops on Phoenix as labelled legs, highest price first, the way the chart
// stacks them: a long's take-profit sits above its stop, a short's stop above its take-profit.
export function tpslLegs(stops) {
  const label = { take_profit: "TP", stop_loss: "SL" };
  const seen = new Set();
  return stops
    .filter((s) => label[s.kind] && !seen.has(`${s.kind}:${s.trigger_price}`) && seen.add(`${s.kind}:${s.trigger_price}`))
    .map((s) => ({ label: label[s.kind], price: s.trigger_price }))
    .sort((a, b) => b.price - a.price);
}

// A live send that reached the chain (landed, or landed and failed): what's on Phoenix changed.
export function landed(e) {
  return e.type === "sim" && e.live === true && ["confirmed", "finalized", "failed"].includes(e.status);
}

// Ratchet's stop line for a symbol: the stops seen move live, or else the last stop each armed
// order on it reported (a reloaded page learns those from the event history).
export function ratchetLine(seen, armed, lastStop, firstSlot) {
  if (seen.length) return seen;
  return armed
    .map((o) => lastStop[o.order_id])
    .filter((p) => p != null)
    .map((price) => ({ slot: firstSlot, price }));
}

// What closing a position is called for each order type.
const CLOSED = {
  trailing: "Stop hit", bracket: "Stop hit", auto_protect: "Stop hit", breakeven: "Stop hit",
  time_exit: "Time exit", drawdown_guard: "Loss cap hit", scale_out: "Took profit",
  cross: "Cross triggered", liquidation_buffer: "Liquidation buffer hit", funding_guard: "Funding guard hit",
};

// A transaction row for an order's sim event, in plain words, or null for one not to show:
// a simulation of an order that wasn't armed with Simulate (the check before a live send).
// `o`: the order (kind, label, simulate); `prevStop`: its stop before this event; `held`: the
// position's size as text; `filled`: the fill's size as text; `price`: formats a price.
export function simRow(e, { o, demo, prevStop, held, filled, price }) {
  if (e.simulated && !demo && !o?.simulate) return null;
  const name = `${o?.label || "Order"}${e.simulated && !demo ? " (simulated)" : ""}`;
  if (e.fill) {
    const what = CLOSED[o?.kind] ? `${CLOSED[o.kind]}${e.simulated && !demo ? " (simulated)" : ""}` : name;
    return { kind: "fills", text: `${what}, closed ${filled} at ${price(e.fill.avg_price)}`, size: filled, price: e.fill.avg_price, fee: e.fill.phoenix_fee_usdc, bfee: e.fill.builder_fee_usdc };
  }
  if (e.ok && e.stop_after != null) {
    const verb = prevStop == null ? "placed at" : e.stop_after === prevStop ? "kept at" : "moved to";
    return { kind: "orders", text: `${name} ${verb} ${price(e.stop_after)}`, size: held, price: e.stop_after, fee: 0, bfee: 0 };
  }
  if (e.ok) return { kind: "orders", text: `${name}: transaction succeeded` };
  return { kind: "orders", bad: true, text: `${name}: transaction failed, ${e.error || "unknown"}` };
}

// Open orders are the ones still working; the rest ended. A dismissed ended order stays findable, set apart.
export const OPEN_STATES = new Set(["placing", "armed", "fired"]);
export const isStopped = (o) => o.state === "error" && /^stopped:/.test(o.detail || "");
export function splitOrders(orders, dismissed = new Set()) {
  const byNew = (a, b) => (b.created_ms || 0) - (a.created_ms || 0);
  const all = [...orders].sort(byNew);
  const ended = all.filter((o) => !OPEN_STATES.has(o.state));
  return {
    open: all.filter((o) => OPEN_STATES.has(o.state)),
    ended: ended.filter((o) => !dismissed.has(o.order_id)),
    dismissed: ended.filter((o) => dismissed.has(o.order_id)),
  };
}
