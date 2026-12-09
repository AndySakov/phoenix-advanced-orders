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
