// Alerts panel: browser notifications from the server's alert stream, a webhook per trader or replay, and a test
// alert. Self-contained: reads the route from location.hash and talks to /api/alerts* itself.
import { BASE, MOCK } from "./api.js";

const css = document.createElement("link");
css.rel = "stylesheet";
css.href = "alerts.css";
document.head.append(css);

const S = { status: null, topic: null, src: null, recent: [], reg: null, ratchets: localStorage.getItem("ratchet.alerts.ratchets") === "1" };

function el(tag, attrs = {}, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (k === "checked" || k === "disabled" || k === "hidden") e[k] = !!v;
    else e.setAttribute(k, v);
  }
  for (const k of kids.flat()) if (k != null && k !== false) e.append(k instanceof Node ? k : String(k));
  return e;
}

async function req(method, path, body) {
  let r;
  try {
    r = await fetch(BASE + path, { method, headers: body ? { "content-type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined });
  } catch {
    throw new Error("can't reach the server");
  }
  const text = await r.text();
  let j = null;
  try { j = text ? JSON.parse(text) : null; } catch { /* not json */ }
  if (!r.ok) throw new Error((j && j.error) || `${r.status} ${r.statusText}`);
  return j;
}

function topicFromHash() {
  const [path, query] = location.hash.split("?");
  const [, view, arg] = path.split("/");
  if (!arg) return null;
  const v = decodeURIComponent(arg);
  if (view === "trader") return { trader: v };
  if (view === "demo") return { session: v, trader: new URLSearchParams(query || "").get("trader") };
  return null;
}

// The server returns a registration's token once; only this browser can then read, change or remove it.
const tokenKey = (t) => `ratchet.alerts.token.${t.session ? `s:${t.session}` : `t:${t.trader}`}`;
const token = (t) => localStorage.getItem(tokenKey(t));
const body = (t) => ({ ...(t.session ? { session: t.session } : { trader: t.trader }), token: token(t) });
const qs = (t, withToken = true) => {
  const p = new URLSearchParams(t.session ? { session: t.session } : { trader: t.trader });
  if (withToken && token(t)) p.set("token", token(t));
  return p.toString();
};

const toggle = el("button", { type: "button", class: "al-toggle", "aria-expanded": "false", "aria-controls": "al-panel", onclick: () => setOpen(panel.hidden) }, "Alerts");
const badge = el("span", { class: "al-badge", hidden: true });
toggle.append(badge);
const panel = el("section", { id: "al-panel", class: "al-panel", hidden: true, "aria-label": "Alerts" });
const wrap = el("div", { class: "al-wrap", hidden: true }, panel, toggle);
let unseen = 0;

function setOpen(open) {
  panel.hidden = !open;
  toggle.setAttribute("aria-expanded", String(open));
  if (open) { unseen = 0; badge.hidden = true; render(); }
}

function permission() {
  if (!("Notification" in window)) return "unsupported";
  return Notification.permission;
}

function notifyText(p) {
  return {
    granted: "on in this browser",
    denied: "blocked in this browser's site settings",
    default: "off",
    unsupported: "not supported by this browser",
  }[p];
}

function fmtOutcome(o) {
  if (!o) return "not sent";
  if (o.ok) return `delivered (HTTP ${o.status}, ${o.attempts} attempt${o.attempts === 1 ? "" : "s"})`;
  return `failed after ${o.attempts} attempt${o.attempts === 1 ? "" : "s"}: ${o.error}`;
}

function render() {
  if (!S.topic) return;
  const what = S.topic.session ? "this replay" : "this trader";
  const p = permission();
  const status = el("p", { class: S.status?.cls || "small muted", "aria-live": "polite" }, S.status?.text || "");
  const say = (text, cls) => { S.status = { text, cls }; status.textContent = text; status.className = cls; };
  const url = el("input", { type: "url", class: "al-url", placeholder: "https://…", value: S.reg?.webhook_url || "", "aria-label": "Webhook URL" });
  const save = el("button", { type: "button", class: "plate plate-sm", onclick: async () => {
    save.disabled = true;
    try {
      S.reg = await req("POST", "/api/alerts", { ...body(S.topic), webhook_url: url.value.trim() || null });
      if (S.reg?.token) localStorage.setItem(tokenKey(S.topic), S.reg.token);
      render();
    } catch (e) { say(`Not saved: ${e.message}`, "small bad"); save.disabled = false; }
  } }, S.reg ? "Update" : "Save");
  const remove = S.reg && el("button", { type: "button", class: "plate plate-sm plate-line", onclick: async () => {
    try { await req("DELETE", `/api/alerts?${qs(S.topic)}`); localStorage.removeItem(tokenKey(S.topic)); S.reg = null; render(); } catch (e) { say(e.message, "small bad"); }
  } }, "Remove");
  const test = el("button", { type: "button", class: "plate plate-sm plate-red", onclick: async () => {
    test.disabled = true;
    say("Sending a test alert...", "small muted");
    try {
      const r = await req("POST", "/api/alerts/test", body(S.topic));
      const parts = [`Browser: ${permission() === "granted" ? "notification shown" : `notifications ${notifyText(permission())}`}`];
      if (S.reg?.webhook_url) parts.push(`webhook ${fmtOutcome(r.webhook)}`);
      if (S.reg?.telegram_chat_id) parts.push(`Telegram ${fmtOutcome(r.telegram)}`);
      say(`${parts.join(". ")}.`, r.webhook && !r.webhook.ok ? "small bad" : "small ok");
      refresh();
    } catch (e) { say(`Test failed: ${e.message}`, "small bad"); }
    setTimeout(() => { test.disabled = false; }, 3000);
  } }, "Send test alert");
  const w = S.reg?.webhook;
  panel.replaceChildren(...[
    el("h2", {}, "Alerts"),
    el("p", { class: "small muted" }, `Order events on ${what}: armed, stop ratcheted, fired, simulated fill, done, cancelled, errors. Shadow mode: these describe simulations; nothing is sent on chain.`),
    el("div", { class: "al-row" },
      el("span", {}, "Browser notifications: ", el("strong", {}, notifyText(p))),
      p === "default" && el("button", { type: "button", class: "plate plate-sm", onclick: async () => { await Notification.requestPermission(); render(); } }, "Turn on")),
    el("label", { class: "al-row small" },
      el("input", { type: "checkbox", checked: S.ratchets, onchange: (e) => { S.ratchets = e.target.checked; localStorage.setItem("ratchet.alerts.ratchets", S.ratchets ? "1" : "0"); } }),
      " Also notify on every stop ratchet"),
    S.foreign && el("p", { class: "small muted" }, "A webhook for this was set up from another browser. Browser notifications here still work."),
    el("label", { class: "al-label small", for: "al-url" }, "Webhook (POSTs each alert as JSON; https, public hosts only)"),
    el("div", { class: "al-row" }, Object.assign(url, { id: "al-url" }), save, remove),
    w && S.reg.webhook_url && el("p", { class: "small muted" }, `Webhook: ${w.delivered} delivered, ${w.failed} failed${w.dropped ? `, ${w.dropped} dropped` : ""}${w.last ? `. Last: ${fmtOutcome(w.last)}` : ""}`),
    el("div", { class: "al-row" }, test),
    status,
    el("h3", {}, "Recent"),
    S.recent.length
      ? el("ol", { class: "al-list" }, S.recent.map((a) => el("li", { class: `al-${a.event}` },
        el("time", {}, new Date(a.ts_ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })), " ",
        el("strong", {}, a.title), a.detail ? el("span", { class: "muted" }, ` ${a.detail}`) : null)))
      : el("p", { class: "small muted" }, "None yet. Arm an order, or send a test alert."),
  ].filter(Boolean));
}

async function refresh() {
  if (!S.topic) return;
  S.foreign = false;
  try { S.reg = await req("GET", `/api/alerts?${qs(S.topic)}`); } catch (e) { S.reg = null; S.foreign = /another browser/.test(e.message); }
  if (!panel.hidden) render();
}

function onAlert(a) {
  S.recent.unshift(a);
  S.recent.length = Math.min(S.recent.length, 8);
  if (panel.hidden) { unseen += 1; badge.textContent = String(unseen); badge.hidden = false; } else render();
  if (a.event === "ratcheted" && !S.ratchets) return;
  if (permission() === "granted") {
    try {
      new Notification(`Ratchet: ${a.title}`, { body: `${a.detail ? `${a.detail}\n` : ""}Shadow mode: simulated, nothing sent.`, tag: a.order_id || `test-${a.ts_ms}`, icon: "favicon.svg" });
    } catch { /* some browsers only allow notifications from a service worker */ }
  }
}

function follow() {
  const t = MOCK ? null : topicFromHash();
  const same = t && S.topic && t.trader === S.topic.trader && t.session === S.topic.session;
  if (same) return;
  if (S.src) { S.src.close(); S.src = null; }
  S.topic = t;
  S.recent = [];
  S.reg = null;
  S.status = null;
  unseen = 0;
  badge.hidden = true;
  wrap.hidden = !t;
  if (!t) { setOpen(false); return; }
  S.src = new EventSource(`${BASE}/api/alerts/stream?${qs(t, false)}`);
  S.src.onmessage = (m) => { try { onAlert(JSON.parse(m.data)); } catch { /* skip */ } };
  refresh();
  render();
}

document.body.append(wrap);
window.addEventListener("hashchange", follow);
follow();
