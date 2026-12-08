// Mark line, our stop as a staircase, and native stops as dashed rules, drawn as SVG by slot.
const NS = "http://www.w3.org/2000/svg";
const s = (tag, attrs) => {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v);
  return e;
};

export function chart(el, { marks, stops, native, symbol }) {
  const W = el.clientWidth || 640, H = Math.max(220, Math.min(320, Math.round(W * 0.42)));
  const pad = { l: 8, r: 64, t: 12, b: 22 };
  if (!marks.length) {
    el.replaceChildren(Object.assign(document.createElement("p"), { className: "empty", textContent: symbol ? `Waiting for the first ${symbol} mark...` : "No market to show yet." }));
    return;
  }
  const x0 = marks[0].slot, x1 = Math.max(marks[marks.length - 1].slot, x0 + 1);
  const visibleStops = stops.filter((p) => p.slot >= x0 - 1e9);
  const core = [...marks.map((m) => m.price), ...visibleStops.map((p) => p.price)];
  const cLo = Math.min(...core), cHi = Math.max(...core);
  const reach = Math.max(cHi - cLo, Math.abs(cHi) * 0.004) * 1.5;
  const near = native.filter((p) => p >= cLo - reach && p <= cHi + reach);
  const far = native.filter((p) => !near.includes(p));
  const ys = [...core, ...near];
  let lo = Math.min(...ys), hi = Math.max(...ys);
  const span = Math.max(hi - lo, Math.abs(hi) * 0.002);
  lo -= span * 0.08; hi += span * 0.08;
  const X = (slot) => pad.l + ((slot - x0) / (x1 - x0)) * (W - pad.l - pad.r);
  const Y = (p) => pad.t + (1 - (p - lo) / (hi - lo)) * (H - pad.t - pad.b);

  const svg = s("svg", { viewBox: `0 0 ${W} ${H}`, width: W, height: H, role: "img", "aria-label": `${symbol} mark and stop by slot` });
  const dp = Math.min(6, Math.max(2, Math.ceil(-Math.log10((hi - lo) / 4)) + 1));
  for (let i = 0; i <= 4; i++) {
    const p = lo + ((hi - lo) * i) / 4, y = Y(p);
    svg.append(s("line", { x1: pad.l, x2: W - pad.r, y1: y, y2: y, class: "gridline" }));
    const t = s("text", { x: W - pad.r + 6, y: y + 4, class: "axis" });
    t.textContent = p.toLocaleString("en-US", { minimumFractionDigits: dp, maximumFractionDigits: dp });
    svg.append(t);
  }
  const sl = s("text", { x: pad.l, y: H - 6, class: "axis" });
  sl.textContent = `slot ${x0.toLocaleString("en-US")} to ${marks[marks.length - 1].slot.toLocaleString("en-US")}`;
  svg.append(sl);

  for (const p of near) {
    const y = Y(p);
    svg.append(s("line", { x1: pad.l, x2: W - pad.r, y1: y, y2: y, class: "native" }));
  }
  far.forEach((p, i) => {
    const below = p < lo;
    const t = s("text", { x: pad.l + 4, y: below ? H - pad.b - 6 - i * 14 : pad.t + 12 + i * 14, class: "tag-native" });
    t.textContent = `native stop ${p.toLocaleString("en-US", { maximumFractionDigits: 2 })}, ${below ? "below" : "above"} this range`;
    svg.append(t);
  });

  if (visibleStops.length) {
    let d = "";
    visibleStops.forEach((p, i) => {
      const x = X(Math.max(p.slot, x0)), y = Y(p.price);
      d += i ? `H${x.toFixed(1)}V${y.toFixed(1)}` : `M${x.toFixed(1)},${y.toFixed(1)}`;
    });
    d += `H${X(x1).toFixed(1)}`;
    svg.append(s("path", { d, class: "stopline" }));
    const last = visibleStops[visibleStops.length - 1];
    const tag = s("text", { x: W - pad.r + 6, y: Y(last.price) + 4, class: "tag-stop" });
    tag.textContent = last.price.toFixed(2);
    svg.append(tag);
  }

  let d = "";
  marks.forEach((m, i) => { d += `${i ? "L" : "M"}${X(m.slot).toFixed(1)},${Y(m.price).toFixed(1)}`; });
  svg.append(s("path", { d, class: "markline" }));
  const lm = marks[marks.length - 1];
  svg.append(s("circle", { cx: X(lm.slot), cy: Y(lm.price), r: 3.5, class: "markdot" }));
  el.replaceChildren(svg);
}
