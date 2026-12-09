// API client for `pao app` (Ratchet's server). Same origin by default; `?api=<base>` points it at another server
// (for the gh-pages build); `?mock=1` swaps in the contract mock for UI work without a server.
const params = new URLSearchParams(location.search);
export const MOCK = params.get("mock") === "1";
// Only this page's own origin, a server on this machine, or Ratchet's own hosts: a link must not be able to point the
// page at someone else's server and have it present that server's transaction for signing.
function apiBase(raw) {
  if (!raw) return "";
  let u;
  try { u = new URL(raw, location.href); } catch { return null; }
  if (u.origin === location.origin) return "";
  const local = (u.protocol === "http:" || u.protocol === "https:") && ["127.0.0.1", "localhost", "[::1]"].includes(u.hostname);
  const ours = u.protocol === "https:" && (u.hostname === "ratchet.teminife.com" || u.hostname === "ratchet-app.teminife.com" || u.hostname.endsWith(".ratchet.teminife.com"));
  return local || ours ? u.origin : null;
}
const asked = apiBase(params.get("api"));
export const API_REFUSED = asked === null ? params.get("api") : null;
export const BASE = asked || "";

let mock = null;
function mockServer() {
  mock ||= import("./mock.js").then((m) => m.createMock());
  return mock;
}

async function request(method, path, body, headers = {}) {
  if (MOCK) return (await mockServer()).handle(method, path, body);
  let r;
  try {
    r = await fetch(BASE + path, {
      method,
      headers: { ...(body ? { "content-type": "application/json" } : {}), ...headers },
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch {
    throw new Error(`can't reach the server at ${BASE || location.origin}`);
  }
  let j = null;
  const text = await r.text();
  if (text) {
    try { j = JSON.parse(text); } catch { if (!r.ok) throw new Error(`${r.status} ${text.slice(0, 200)}`); }
  }
  if (!r.ok) throw new Error((j && j.error) || `${r.status} ${r.statusText}`);
  return j;
}

const enc = encodeURIComponent;

// The owner's sign-in session for a trader (`POST /api/auth/session`), kept for this tab only and sent on every request
// that arms, cancels or changes that trader's orders or alerts.
const sessionKey = (trader) => `ratchet.session.${trader}`;
export function ownerSession(trader) {
  try {
    const s = JSON.parse(sessionStorage.getItem(sessionKey(trader)));
    return s && s.token && s.expires_ms > Date.now() + 10_000 ? s : null;
  } catch { return null; }
}
export function saveOwnerSession(s) { sessionStorage.setItem(sessionKey(s.trader), JSON.stringify(s)); }
export function dropOwnerSession(trader) { sessionStorage.removeItem(sessionKey(trader)); }
export function dropOwnerSessions() {
  for (const k of Object.keys(sessionStorage)) if (k.startsWith("ratchet.session.")) sessionStorage.removeItem(k);
}
const asOwner = (trader) => { const s = trader && ownerSession(trader); return s ? { "x-ratchet-session": s.token } : {}; };

export const api = {
  health: () => request("GET", "/api/health"),
  traders: (owner) => request("GET", `/api/wallet/${enc(owner)}/traders`),
  trader: (trader) => request("GET", `/api/trader/${enc(trader)}`),
  traderHealth: (trader) => request("GET", `/api/trader/${enc(trader)}/health`),
  samples: (symbol) => request("GET", `/api/sample-traders${symbol ? `?symbol=${enc(symbol)}` : ""}`),
  delegate: (owner, trader) => request("POST", "/api/delegate", { owner, trader }),
  revoke: (owner, trader) => request("POST", "/api/revoke", { owner, trader }),
  verify: (body) => request("POST", "/api/delegate/verify", body),
  arm: (trader, symbol, kind, params, simulate = false) => request("POST", "/api/orders", { trader, symbol, kind, params, simulate }, asOwner(trader)),
  orders: (trader) => request("GET", `/api/orders?trader=${enc(trader)}`),
  events: (trader) => request("GET", `/api/events?trader=${enc(trader)}`),
  cancel: (id, trader) => request("DELETE", `/api/orders/${enc(id)}`, null, asOwner(trader)),
  challenge: (owner, trader) => request("POST", "/api/auth/challenge", { owner, trader }),
  signIn: (owner, trader, nonce, signature) => request("POST", "/api/auth/session", { owner, trader, nonce, signature }),
  signOut: (trader) => request("DELETE", "/api/auth/session", null, asOwner(trader)),
  demo: (body) => request("POST", "/api/demo", body || {}),
  fees: () => request("GET", "/api/fees"),
  templates: () => request("GET", "/api/templates"),
  feesFor: (volume, symbol) => request("GET", `/api/fees?volume=${enc(volume)}&symbol=${enc(symbol)}`),
  // `topic` carries the registration's token when this browser holds one. It goes in a header or the body, never
  // the URL, so it stays out of browser history and proxy logs.
  alerts: (topic) => request("GET", `/api/alerts?${alertWhere(topic)}`, null, alertToken(topic)),
  alertRegister: (topic, webhook_url) => request("POST", "/api/alerts", { ...topic, webhook_url }, asOwner(topic.trader)),
  alertRemove: (topic) => request("DELETE", `/api/alerts?${alertWhere(topic)}`, null, { ...alertToken(topic), ...asOwner(topic.trader) }),
  alertTest: (topic) => request("POST", "/api/alerts/test", topic, asOwner(topic.trader)),
};

// Alerts only (armed, ratcheted, fired, filled, closed, cancelled, error, test), as the webhook gets them.
function alertWhere({ token, ...where }) { return new URLSearchParams(where).toString(); }
function alertToken({ token }) { return token ? { "x-alert-token": token } : {}; }

export async function alertStream(topic, onAlert) {
  const qs = alertWhere(topic);
  const src = MOCK ? (await mockServer()).alertStream() : new EventSource(`${BASE}/api/alerts/stream?${qs}`);
  src.onmessage = (m) => { try { onAlert(JSON.parse(m.data)); } catch { /* not an alert */ } };
  return () => src.close();
}

// Server-Sent Events: one JSON object per message. Returns a close function.
export async function stream(query, onEvent, onState) {
  const qs = new URLSearchParams(query).toString();
  const src = MOCK ? (await mockServer()).stream(qs) : new EventSource(`${BASE}/api/stream?${qs}`);
  src.onopen = () => onState && onState("open");
  src.onerror = () => onState && onState(src.readyState === 2 ? "closed" : "retrying");
  src.onmessage = (m) => {
    let e;
    try { e = JSON.parse(m.data); } catch { return; }
    onEvent(e);
  };
  return () => src.close();
}
