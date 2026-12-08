// API client for `pao app`. Same origin by default; `?api=<base>` points it at another server
// (for the gh-pages build); `?mock=1` swaps in the contract mock for UI work without a server.
const params = new URLSearchParams(location.search);
export const MOCK = params.get("mock") === "1";
export const BASE = (params.get("api") || "").replace(/\/+$/, "");

let mock = null;
async function mockServer() {
  if (!mock) mock = (await import("./mock.js")).createMock();
  return mock;
}

async function request(method, path, body) {
  if (MOCK) return (await mockServer()).handle(method, path, body);
  let r;
  try {
    r = await fetch(BASE + path, {
      method,
      headers: body ? { "content-type": "application/json" } : {},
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
  samples: (symbol) => request("GET", `/api/sample-traders${symbol ? `?symbol=${enc(symbol)}` : ""}`),
  delegate: (owner, trader) => request("POST", "/api/delegate", { owner, trader }),
  revoke: (owner, trader) => request("POST", "/api/revoke", { owner, trader }),
  arm: (trader, symbol, kind, params) => request("POST", "/api/orders", { trader, symbol, kind, params }),
  orders: (trader) => request("GET", `/api/orders?trader=${enc(trader)}`),
  cancel: (id) => request("DELETE", `/api/orders/${enc(id)}`),
  demo: (body) => request("POST", "/api/demo", body || {}),
  fees: () => request("GET", "/api/fees"),
};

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
