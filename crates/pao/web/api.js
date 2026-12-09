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
// The sign-in is a SameSite cookie on the server's host, so it only reaches pages on the same site (the last two labels
// of the name; github.io pages are each their own site). A page on another site hands signing in to the app itself.
const site = (host) => host.split(".").slice(-2).join(".");
export const SIGN_IN_AT = BASE && site(new URL(BASE).hostname) !== site(location.hostname) ? BASE : null;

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
      // The owner's sign-in is an httpOnly cookie: the page never holds it, the browser sends it.
      credentials: "include",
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

export const api = {
  health: () => request("GET", "/api/health"),
  traders: (owner) => request("GET", `/api/wallet/${enc(owner)}/traders`),
  trader: (trader) => request("GET", `/api/trader/${enc(trader)}`),
  traderHealth: (trader) => request("GET", `/api/trader/${enc(trader)}/health`),
  // The owner's page settings, kept on the server (owner-only).
  prefs: (trader) => request("GET", `/api/trader/${enc(trader)}/prefs`),
  savePrefs: (trader, prefs) => request("PUT", `/api/trader/${enc(trader)}/prefs`, prefs),
  samples: (symbol) => request("GET", `/api/sample-traders${symbol ? `?symbol=${enc(symbol)}` : ""}`),
  delegate: (owner, trader) => request("POST", "/api/delegate", { owner, trader }),
  revoke: (owner, trader) => request("POST", "/api/revoke", { owner, trader }),
  verify: (body) => request("POST", "/api/delegate/verify", body),
  arm: (trader, symbol, kind, params, simulate = false) => request("POST", "/api/orders", { trader, symbol, kind, params, simulate }),
  demoArm: (session, symbol, kind, params) => request("POST", `/api/demo/${enc(session)}/orders`, { symbol, kind, params }),
  orders: (trader) => request("GET", `/api/orders?trader=${enc(trader)}`),
  events: (trader) => request("GET", `/api/events?trader=${enc(trader)}`),
  cancel: (id) => request("DELETE", `/api/orders/${enc(id)}`),
  challenge: (owner) => request("POST", "/api/auth/challenge", { owner }),
  signIn: (message, mac, signature) => request("POST", "/api/auth/session", { message, mac, signature }),
  signedIn: () => request("GET", "/api/auth/session"),
  signOut: () => request("DELETE", "/api/auth/session"),
  demo: (body) => request("POST", "/api/demo", body || {}),
  fees: () => request("GET", "/api/fees"),
  templates: () => request("GET", "/api/templates"),
  feesFor: (volume, symbol) => request("GET", `/api/fees?volume=${enc(volume)}&symbol=${enc(symbol)}`),
  // `topic` carries the registration's token when this browser holds one. It goes in a header or the body, never
  // the URL, so it stays out of browser history and proxy logs.
  alerts: (topic) => request("GET", `/api/alerts?${alertWhere(topic)}`, null, alertToken(topic)),
  alertRegister: (topic, webhook_url) => request("POST", "/api/alerts", { ...topic, webhook_url }),
  alertRemove: (topic) => request("DELETE", `/api/alerts?${alertWhere(topic)}`, null, alertToken(topic)),
  alertTest: (topic) => request("POST", "/api/alerts/test", topic),
};

// Alerts only (armed, ratcheted, fired, filled, closed, cancelled, error, test), as the webhook gets them.
function alertWhere({ token, ...where }) { return new URLSearchParams(where).toString(); }
function alertToken({ token }) { return token ? { "x-alert-token": token } : {}; }

export async function alertStream(topic, onAlert) {
  const qs = alertWhere(topic);
  const src = MOCK ? (await mockServer()).alertStream() : new EventSource(`${BASE}/api/alerts/stream?${qs}`, { withCredentials: true });
  src.onmessage = (m) => { try { onAlert(JSON.parse(m.data)); } catch { /* not an alert */ } };
  return () => src.close();
}

// Server-Sent Events: one JSON object per message. Returns a close function.
export async function stream(query, onEvent, onState) {
  const qs = new URLSearchParams(query).toString();
  const src = MOCK ? (await mockServer()).stream(qs) : new EventSource(`${BASE}/api/stream?${qs}`, { withCredentials: true });
  src.onopen = () => onState && onState("open");
  src.onerror = () => onState && onState(src.readyState === 2 ? "closed" : "retrying");
  src.onmessage = (m) => {
    let e;
    try { e = JSON.parse(m.data); } catch { return; }
    onEvent(e);
  };
  return () => src.close();
}
