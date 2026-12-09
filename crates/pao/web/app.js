import { api, stream, alertStream, MOCK, BASE, API_REFUSED, SIGN_IN_AT } from "./api.js";
import { check as checkTx } from "./txcheck.js";
import * as W from "./wallet.js";
import { chart } from "./chart.js";
import { tpslLegs, landed, ratchetLine, simRow, splitOrders, isStopped, triggerRefusal, emptyOrdersNote, noPositionNote } from "./view.js";

const $ = (s, root = document) => root.querySelector(s);
const main = $("#main");

// h("div.cls#id", { attr }, ...children): small DOM builder; text is always set as text.
function h(spec, attrs, ...kids) {
  const [tag, ...rest] = spec.split(/(?=[.#])/);
  const e = document.createElement(tag || "div");
  for (const r of rest) r[0] === "." ? e.classList.add(r.slice(1)) : (e.id = r.slice(1));
  if (attrs && (typeof attrs !== "object" || attrs instanceof Node || Array.isArray(attrs))) { kids.unshift(attrs); attrs = null; }
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (k === "hidden" || k === "disabled" || k === "checked" || k === "selected") e[k] = !!v;
    else if (k === "style") e.style.cssText = v;
    else e.setAttribute(k, v === true ? "" : v);
  }
  for (const k of kids.flat(Infinity)) if (k != null && k !== false) e.append(k instanceof Node ? k : String(k));
  return e;
}

const fmt = {
  price: (p) => p == null ? "–" : Number(p).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: Math.abs(p) < 1 ? 6 : 2 }),
  usd: (n) => n == null ? "–" : `${n < 0 ? "−" : ""}${Math.abs(n).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`,
  usd6: (n) => n == null ? "–" : Number(n).toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 6 }),
  num: (n) => n == null ? "–" : Number(n).toLocaleString("en-US", { maximumFractionDigits: 6 }),
  short: (a) => a ? `${a.slice(0, 4)}…${a.slice(-4)}` : "–",
  time: (ms) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" }),
  pct: (bps) => `${(bps / 100).toFixed(2)}%`,
};

// Server-written details (order and step text) carry runtime terms; say them the way a trader would.
const PLAIN = [
  [/^not placed: ([\s\S]+)$/, (m, why) => `not placed. ${refusedText(why)}`],
  [/^stopped: a later send wasn't placed: ([\s\S]+?)\. What it placed before stays on Phoenix$/, (m, why) => `stopped: a later send wasn't placed. ${refusedText(why)} What it placed before stays on Phoenix.`],
  [/(?:Live: )?not sent: ([\s\S]+)$/, (m, why) => `not sent. ${refusedText(why)}`],
  [/Phoenix's keeper fires the native stop/g, "Phoenix would fill the stop"],
  [/Phoenix's keeper fires it and retires/g, "Phoenix would fill it and retire"],
  [/Phoenix's keeper fires it/g, "Phoenix would fill it"],
  [/Phoenix's keeper would fill the native leg/g, "Phoenix would fill the take-profit order"],
  [/\bthe backstop closed (\d+) times/g, "Ratchet tried closing it $1 times"],
  [/\s*\((?:shadow mode[^)]*|the trader's own)\)/g, ""],
  [/[;,]?\s*backstop due at slot \d+/g, ""],
  [/\s*(?:at|@) slot \d+/g, ""],
  [/\bslot \d+/g, ""],
  [/\b\d+ slots? (?:after|later)\b/g, "shortly after"],
  [/\b\d+ slots? apart\b/g, "a few seconds apart"],
  [/\s*\bin simulation\b/g, ""],
  [/[;,]\s*nothing sent\b/g, ""],
  [/\blive, /g, ""],
  [/Phoenix's keeper/g, "Phoenix"],
  [/\bthe engine\b/g, "Ratchet"],
  [/\bthe backstop\b/g, "Ratchet's follow-up close"],
  [/\bnative stop #\d+/g, "your stop"],
  [/\bnative take-profit leg(\(s\)|s)?/g, (m, pl) => `take-profit order${pl || ""}`],
  [/\bnative (?:order|leg)\b/g, "order on Phoenix"],
  [/\bnative stops?\b/g, (m) => (m.endsWith("s") ? "stops on Phoenix" : "stop on Phoenix")],
  [/\bnative\s+/g, ""],
  [/\bbackstop\b/g, "follow-up close"],
  [/\b[\w./-]+\.(?:det|json|jsonl)\b/g, ""],
  [/\(\s*\)/g, ""],
  [/\s{2,}/g, " "],
  [/\s+([,;:.])/g, "$1"],
];
const plain = (t) => (t == null ? t : PLAIN.reduce((a, [re, to]) => a.replace(re, to), String(t)).trim());
// A trader in RATCHET_LIVE_TRADERS: Ratchet sends its orders. Anyone else's are only simulated.
const isLive = (t) => !!t && (t.live === true || (S.health?.live_traders || []).includes(t.trader));
// A live trader's sim event: `live`, then `signature` and `status` once sent, or `refused` when a guard stopped it.
// A refused or failed send also comes with ok: false and an `error` that starts "Live: ".
function liveOf(e) {
  if (e.live !== true) return null;
  const why = e.refused || null;
  const err = !why && e.ok === false ? String(e.error || "").replace(/^Live:\s*/, "") || null : null;
  return { sig: e.signature || null, status: why ? "refused" : e.status || null, why, err };
}
const SEND_STATUS = { sent: "Sent, not confirmed yet", confirmed: "Confirmed", finalized: "Final", failed: "Failed", refused: "Not sent" };
const REFUSED = [
  [/notional cap: could fill ([\d.]+) USDC, the cap is ([\d.]+)/, (m) => `It could have been worth ${m[1]} USDC, over the ${+m[2]} USDC limit for one live order.`],
  [/notional cap: .*?([\d.]+) USDC, the cap is ([\d.]+)/, (m) => `The test run filled ${m[1]} USDC, over the ${+m[2]} USDC limit for one live order.`],
  [/reduce-only/, () => "It could have opened or grown a position. Live orders may only shrink or close one."],
  [/(\w+) is not a live market \(only ([^)]+)\)/, (m) => `${m[1]} can't be traded live. Live mode trades ${m[2]} only.`],
  [/an earlier send .* may still land/, () => "An earlier live send may still land. Ratchet sends nothing else on this account until it lands or expires."],
  [/has no status yet and may still land/, () => "The network hasn't confirmed it yet. Ratchet won't send it again. Check Solscan."],
  [/already in flight/, () => "Another live order on this account was still going through. Ratchet sends one at a time."],
  [/is not a live trader/, () => "Live mode is off for this account."],
  [/no \w+ position to reduce/, () => "There was no position left to close."],
  [/the order is for a \w+ position but the account holds/, () => "The position on the account no longer matches the order."],
  [/didn't return the position after/, () => "The test run didn't show the position afterwards, so Ratchet didn't send it."],
  // The check before sending: Phoenix is named only when the server read its program log failing.
  [/shadow simulation failed: Phoenix rejected it: ([\s\S]+)$/, (m) => `Phoenix rejected it in the check before sending (${m[1]}), so Ratchet didn't send it.`],
  [/shadow simulation failed: ([\s\S]+)$/, (m) => `The check before sending failed: ${m[1]}${/[.!?]$/.test(m[1]) ? "" : "."} Ratchet didn't send it.`],
  [/shadow simulation failed/, () => "The check before sending failed, so Ratchet didn't send it."],
  [/simulation failed/, () => "The test run failed, so Ratchet didn't send it."],
  [/exactly one signer|order packet|option tag|bad side|trailing bytes/, () => "Ratchet couldn't verify the transaction it built, so it didn't send it."],
  [/no Privy wallet/, () => "This account has no Ratchet signing wallet yet."],
  [/position authority .* isn't the trader's Privy wallet/, () => "Ratchet's signing wallet can't trade this account right now. Turn trading on again."],
  [/Privy/, () => "The signing service wouldn't sign it."],
  [/blockhash|couldn't simulate/, () => "Ratchet couldn't reach the network to check it first."],
  [/landed and failed/, () => "It reached the network but failed there."],
  [/not confirmed/, () => "The network hasn't confirmed it. Check Solscan before trying again."],
];
function refusedText(raw) {
  const trigger = triggerRefusal(raw);
  if (trigger) return trigger;
  for (const [re, say] of REFUSED) { const m = re.exec(raw || ""); if (m) return say(m); }
  const t = plain(raw) || "a safety check stopped it";
  return t[0].toUpperCase() + t.slice(1) + (/[.!?]$/.test(t) ? "" : ".");
}
const sol = (lamports) => (lamports == null ? "unknown" : `${(lamports / 1e9).toFixed(6)} SOL`);

function addr(a, label) {
  const b = h("button.addr", { type: "button", title: `${a}\nClick to copy`, onclick: async () => {
    try { await navigator.clipboard.writeText(a); b.dataset.copied = "1"; setTimeout(() => delete b.dataset.copied, 1200); } catch { /* clipboard denied */ }
  } }, label || fmt.short(a));
  return b;
}
const tw = (...a) => h("div.tablewrap", h(...a));
function chip(state) { return h(`span.chip.s-${state}`, state); }
function errorBox(msg, retry) {
  return h("div.error", { role: "alert" }, h("p", msg), retry && h("button.plate.plate-sm", { type: "button", onclick: retry }, "Try again"));
}
function panel(title, ...kids) {
  const cls = typeof kids[kids.length - 1] === "string" && kids[kids.length - 1].startsWith(".") ? kids.pop() : "";
  return h(`section.panel${cls}`, h("h2", title), ...kids);
}

// ---------- state ----------
const S = {
  health: null,
  session: null, // { wallet, account }
  walletList: [],
  close: null, // closes the open event stream
};

// ---------- header: health, wallet ----------
let healthReady = null;
function loadHealth() { return (healthReady = readHealth()); }
async function readHealth() {
  $("#mockflag").hidden = !MOCK;
  try {
    S.health = await api.health();
    const hb = S.health;
    const stubs = hb.stubs || [];
    $("#health").replaceChildren(...[
      API_REFUSED ? h("span.bad", `Ignored ?api=${API_REFUSED}: this page only talks to its own server, one on this machine, or Ratchet's hosts. `) : null,
      h("span", MOCK ? "Showing invented data." : `Connected to ${BASE || location.host}.`),
      stubs.length ? h("span.stubnote", " Some figures are placeholders.") : null,
    ].filter(Boolean));
  } catch (e) {
    S.health = null;
    $("#health").replaceChildren(h("span.bad", `Can't reach Ratchet (${e.message}). Reload in a moment.`));
  }
}

function renderWallet() {
  const box = $("#walletbox");
  if (S.session) {
    const a = S.session.account.address;
    box.replaceChildren(
      addr(a),
      h("button.plate.plate-sm.plate-line", { type: "button", onclick: async () => { await W.disconnect(S.session); S.session = null; S.signedIn = null; api.signOut().catch(() => {}); renderWallet(); route(); } }, "Disconnect"),
    );
  } else if (S.walletList.length) {
    box.replaceChildren(...connectButtons("plate-sm"));
  } else {
    box.replaceChildren(h("span.muted.small", "No Solana wallet found"));
  }
}

// One button per installed wallet, told apart by the wallet's own icon, never its name.
function connectButtons(cls) {
  const n = S.walletList.length;
  return S.walletList.map((w, i) => h(`button.plate.${cls}`, { type: "button", onclick: () => doConnect(w), "aria-label": n > 1 ? `Connect wallet ${i + 1} of ${n}` : "Connect wallet" },
    w.icon ? h("img", { src: w.icon, alt: "", width: 18, height: 18 }) : null, "Connect wallet"));
}

async function doConnect(w) {
  try {
    S.session = await W.connect(w);
    renderWallet();
    location.hash = "#/";
    route();
  } catch (e) {
    toast(`Couldn't connect the wallet: ${e.message || e}`);
  }
}

// Signs in as `t`'s owner unless the browser already holds a live sign-in of that wallet (an httpOnly cookie the page
// never sees). The connected wallet must own the trader; it signs the server's message, not a transaction. One sign-in
// covers every trader the wallet owns.
async function signInAsOwner(t) {
  if (MOCK) return;
  if (!t) throw new Error("the trader account hasn't loaded yet");
  const live = () => S.signedIn && S.signedIn.owner === t.owner && S.signedIn.expires_ms > Date.now() + 10_000;
  if (S.signedIn === undefined) S.signedIn = await api.signedIn().catch(() => null);
  if (live()) return;
  if (SIGN_IN_AT) {
    location.assign(`${SIGN_IN_AT}/${location.hash}`);
    throw new Error(`signing in happens on the app: opening ${SIGN_IN_AT}`);
  }
  if (!S.session) throw new Error("connect the wallet that owns this account first");
  const me = S.session.account.address;
  if (me !== t.owner) throw new Error(`only this account's owner wallet (${fmt.short(t.owner)}) can do this; ${fmt.short(me)} is connected`);
  const c = await api.challenge(me);
  toast("Sign the message in your wallet to prove you own this account. It isn't a transaction and costs nothing.");
  S.signedIn = await api.signIn(c.message, c.mac, await W.signMessage(S.session, c.message));
  // What the page read before the sign-in was the public view: read the owner's again.
  window.dispatchEvent(new CustomEvent("ratchet:signed-in"));
}
// `fn` as `t`'s owner; signs in again once if the server says the sign-in ended.
async function withOwner(t, fn) {
  await signInAsOwner(t);
  try { return await fn(); } catch (e) {
    if (MOCK || !/sign in/i.test(e.message)) throw e;
    S.signedIn = null;
    await signInAsOwner(t);
    return fn();
  }
}

function toast(msg) {
  const t = h("div.toast", { role: "status" }, msg);
  document.body.append(t);
  setTimeout(() => t.remove(), 5000);
}

// ---------- routing ----------
function route() {
  if (S.close) { S.close(); S.close = null; }
  if (S.closeAlerts) { S.closeAlerts(); S.closeAlerts = null; }
  const [, view, arg] = location.hash.split("/");
  const q = new URLSearchParams(location.hash.split("?")[1] || "");
  const crumbs = $("#crumbs");
  if (view === "trader" && arg) {
    const t = decodeURIComponent(arg.split("?")[0]);
    crumbs.replaceChildren(h("a", { href: "#/" }, "Accounts"), h("span", "/"), h("span.mono", fmt.short(t)));
    return traderView(t, null);
  }
  if (view === "demo" && arg) {
    const sid = decodeURIComponent(arg.split("?")[0]);
    crumbs.replaceChildren(h("a", { href: "#/" }, "Accounts"), h("span", "/"), h("span", "Demo"));
    return traderView(q.get("trader"), sid);
  }
  crumbs.replaceChildren();
  startView();
}

// ---------- start: your accounts, public traders, replay ----------
const MARKETS = ["SOL", "BTC", "ETH", "SUI", "BNB", "ZEC", "LINK"];
// Each market's list as last asked for, and when: shown at once, asked for again once SAMPLE_MS old. The server drops
// traders whose position closed at most every 30 s.
const sampleCache = new Map();
const SAMPLE_MS = 30_000;
function startView() {
  const mine = h("div.stack");
  const samples = h("div.stack");
  const markets = new Set(MARKETS);
  let market = "SOL";
  const chips = h("div.filters.market-chips", { role: "group", "aria-label": "Market" });
  function renderChips() {
    chips.replaceChildren(...[...markets].map((m) => h("button.fchip", {
      type: "button", "aria-pressed": String(m === market), onclick: () => loadSamples(m),
    }, m)));
  }
  function loadSamples(sym) {
    market = sym; markets.add(sym); renderChips();
    const hit = sampleCache.get(sym);
    if (!hit) samples.replaceChildren(h("p.muted.loading", `Looking for traders with an open ${sym} position. This can take a minute.`));
    const req = hit && Date.now() - hit.at < SAMPLE_MS ? hit.req : api.samples(sym);
    if (req !== hit?.req) sampleCache.set(sym, { at: Date.now(), req });
    req.then((list) => {
      if (market !== sym || !samples.isConnected) return;
      if (!list.length) { samples.replaceChildren(h("p.muted", `No traders with an open ${sym} position right now. Pick another market or paste an address.`)); return; }
      samples.replaceChildren(tw("table.grid",
        h("thead", h("tr", h("th", "Trader"), h("th", "Market"), h("th", "Side"), h("th.r", "Size"), h("th", "Stop on Phoenix"), h("th", ""))),
        h("tbody", list.map((x) => h("tr",
          h("td", addr(x.trader)), h("td", x.symbol), h("td", h(`span.side.${x.side}`, x.side)), h("td.r.mono", `${fmt.num(x.size)} ${x.symbol}`),
          h("td", x.has_stop ? "yes" : h("span.muted", "none"), x.stub ? h("span.stubflag", "placeholder") : null),
          h("td.r", h("a.plate.plate-sm.plate-line", { href: `#/trader/${encodeURIComponent(x.trader)}` }, "Watch")),
        ))),
      ));
    }).catch((e) => {
      if (sampleCache.get(sym)?.req === req) sampleCache.delete(sym);
      if (market === sym) samples.replaceChildren(errorBox(`Couldn't load ${sym} traders: ${e.message}`, () => loadSamples(sym)));
    });
  }
  const pasteInput = h("input#paste", { type: "text", placeholder: "Trader account address", autocomplete: "off", spellcheck: "false", "aria-label": "Trader account address" });
  const pasteErr = h("p.bad.small", { hidden: true });

  main.replaceChildren(h("div.start",
    panel("Your accounts", mine, ".s-accounts"),
    panel("Play the demo",
      h("p", "Ten minutes of recorded Phoenix mainnet marks, played against a sample trader with a trailing stop and a BTC cross order."),
      h("button.plate.plate-primary.demo-go", { type: "button", onclick: startDemo }, "Play the demo"),
      ".s-replay"),
    panel("Watch a public trader",
      h("p.muted", "See any trader's positions and stops, and try Ratchet's orders on them. You can only sign for your own account."),
      chips,
      samples,
      h("form.paste", { onsubmit: (ev) => {
        ev.preventDefault();
        const v = pasteInput.value.trim();
        if (!/^[1-9A-HJ-NP-Za-km-z]{32,48}$/.test(v)) { pasteErr.textContent = "That isn't a Solana address (base58, 32 to 44 characters)."; pasteErr.hidden = false; return; }
        location.hash = `#/trader/${encodeURIComponent(v)}`;
      } }, pasteInput, h("button.plate", { type: "submit" }, "Open")),
      pasteErr,
      ".s-watch"),
  ));

  if (!S.session) {
    mine.replaceChildren(
      h("p", "Connect a wallet to see your Phoenix accounts, then let Ratchet manage your stops after one transaction you review and sign."),
      h("div.row", S.walletList.length
        ? connectButtons("plate-primary")
        : h("p.muted", "No Solana wallet found in this browser. Install or unlock a wallet and reload, or watch a public trader.")),
    );
  } else {
    mine.replaceChildren(h("p.muted.loading", "Reading your Phoenix accounts. This takes a few seconds..."));
    const owner = S.session.account.address;
    api.traders(owner).then((list) => {
      if (!list.length) {
        mine.replaceChildren(
          h("p", "This wallet has no Phoenix trader account."),
          h("p.muted", "Open one at Phoenix to arm orders on your own positions. Meanwhile, watch a public trader or play the demo."),
        );
        return;
      }
      for (const t of list) for (const p of t.positions) markets.add(p.symbol);
      renderChips();
      mine.replaceChildren(tw("table.grid",
        h("thead", h("tr", h("th", "Trader"), h("th", "Sub"), h("th.r", "Collateral USDC"), h("th", "Positions"), h("th", "Trading"), h("th", ""))),
        h("tbody", list.map((t) => h("tr",
          h("td", addr(t.trader)), h("td.mono", t.subaccount), h("td.r.mono", fmt.usd(t.collateral_usdc)),
          h("td", t.positions.length ? t.positions.map((p) => `${p.symbol} ${p.side}`).join(", ") : h("span.muted", "none")),
          h("td", t.delegated_to_app ? h("span.chip.s-armed", "enabled") : h("span.muted", "off")),
          h("td.r", h("a.plate.plate-sm", { href: `#/trader/${encodeURIComponent(t.trader)}` }, "Open")),
        ))),
      ));
    }).catch((e) => mine.replaceChildren(errorBox(`Couldn't read this wallet's traders: ${e.message}`, startView)));
  }

  loadSamples(market);
  const refresh = setInterval(() => (samples.isConnected ? loadSamples(market) : clearInterval(refresh)), SAMPLE_MS);
}

async function startDemo(ev) {
  const b = ev.currentTarget;
  b.disabled = true;
  try {
    let trader = null;
    try { trader = (await api.samples("SOL"))[0]?.trader || null; } catch { /* the server picks one */ }
    const r = await api.demo(trader ? { trader } : {});
    const shown = r.trader || trader;
    location.hash = `#/demo/${encodeURIComponent(r.session_id)}${shown ? `?trader=${encodeURIComponent(shown)}` : ""}`;
  } catch (e) {
    b.disabled = false;
    toast(`Couldn't start the demo: ${e.message}`);
  }
}

// ---------- trader view ----------
function traderView(traderAddr, sessionId) {
  const V = {
    trader: null, sessionId, orders: new Map(), marks: {}, series: {}, stops: {}, lastStop: {}, feed: [],
    symbol: null, kind: "trailing", health: null, healthError: null,
    // `#/trader/<addr>?tab=orders` (or tx, alerts) opens that tab.
    tab: ["orders", "alerts", "tx"].find((k) => k === new URLSearchParams(location.hash.split("?")[1] || "").get("tab")) || "positions",
  };
  const els = {
    head: h("div.thead"), summary: h("div.summary", { "aria-label": "Account summary" }), note: h("div"), review: h("div"),
    positions: h("div"), orders: h("div"), tx: h("div"), ticket: h("div"),
    chart: h("div.chartwrap"), streamState: h("span.small.muted", "connecting..."),
    tabs: h("div.tabs", { role: "tablist", "aria-label": "Market" }),
    acctTabs: h("div.acct-tabs", { role: "tablist", "aria-label": "Account" }),
  };
  const alertUi = alertsPanel(sessionId ? { session: sessionId } : { trader: traderAddr }, {
    asOwner: sessionId ? null : () => signInAsOwner(V.trader),
    symbols: () => symbols(), mark: (s) => V.marks[s], onCount: (n) => { V.alertCount = n; if (els.acctTabs.isConnected) renderAcctTabs(); },
  });
  const alerts = h("div.alerts-wrap", alertUi);
  const bodies = { positions: els.positions, orders: els.orders, alerts, tx: els.tx };
  for (const [k, b] of Object.entries(bodies)) { b.id = `acct-${k}`; b.setAttribute("role", "tabpanel"); }
  main.replaceChildren(h("div.trader",
    els.head, els.summary, els.note, els.review,
    h("div.cols",
      h("div.colmain",
      h("section.panel.live.p-live",
        h("div.panelhead", h("h2", "Prices"), els.tabs, els.streamState),
        els.chart,
        h("p.legend.small", h("span", h("span.key.k-mark"), "price"), h("span", h("span.key.k-stop"), "Ratchet's stop"), h("span", h("span.key.k-native"), "stop on Phoenix")),
      ),
      h("section.panel.acct.p-acct", els.acctTabs, ...Object.values(bodies)),
      ),
      panel("Arm an order", els.ticket, ".p-ticket"),
    ),
  ));

  const isOwner = () => S.session && V.trader && S.session.account.address === V.trader.owner;
  const markOf = (p) => V.marks[p.symbol] ?? p.mark;
  const pnlOf = (p) => {
    const m = markOf(p);
    return p.entry_price != null && m != null ? (p.side === "long" ? 1 : -1) * (m - p.entry_price) * p.size : p.unrealized_pnl_usdc;
  };
  const armed = () => [...V.orders.values()].filter((o) => o.state === "armed");
  const notPlaced = isStopped;
  // Dismissed orders are the owner's settings on the server, not this browser's.
  const prefs = prefsOf(sessionId ? null : traderAddr);
  const dismissed = () => new Set(prefs.doc.dismissed || []);
  const dismiss = (id) => { prefs.doc.dismissed = [...dismissed(), id].slice(-200); prefs.save(); renderOrders(); };
  prefs.ready.then(() => renderOrders());
  const split = () => splitOrders(V.orders.values(), dismissed());
  const listed = () => split().open;
  const sign = (n) => (n > 0 ? "pos" : n < 0 ? "neg" : "");

  function renderHead() {
    const t = V.trader;
    if (!t) return;
    let control;
    if (sessionId) control = null;
    else if (isOwner() && !t.delegated_to_app) control = h("button.plate.plate-primary", { type: "button", onclick: () => doReview("delegate") }, "Enable trading");
    else if (isOwner()) {
      control = h("details.menu",
        h("summary.hstate.on", "Trading enabled"),
        h("div.menu-pop", h("button.menu-item", { type: "button", onclick: (ev) => { ev.currentTarget.closest("details").open = false; doReview("revoke"); } }, "Revoke")));
    } else control = h("span.hstate", { title: "Connect the owner wallet to enable trading." }, "Viewing read-only");
    els.head.replaceChildren(
      h("div.ident",
        h("h1", sessionId ? "Demo" : "Trader"),
        sessionId ? null : addr(t.trader, fmt.short(t.trader)),
        sessionId ? null : h("span.small.muted", { title: `Owner ${t.owner}` }, "Owner ", addr(t.owner)),
        t.stub ? h("span.stubflag", "placeholder data") : null,
      ),
      control || "",
    );
    // The trading wallet pays for every live send: tell its owner before it runs dry.
    const w = t.fee_wallet;
    const warn = !sessionId && w && w.low && (isOwner() || MOCK);
    if (warn) {
      els.note.replaceChildren(h("p.note.lowsol", { role: "alert" },
        h("strong", `Your trading wallet has ${w.sol.toFixed(4)} SOL left for network fees.`),
        " Send SOL to ", addr(w.address), " so Ratchet can keep placing and moving your stops.",
        w.can_send ? "" : " Until then Ratchet won't arm a live order: it can't pay for one more send."));
    } else if (els.note.querySelector(".lowsol")) els.note.replaceChildren();
  }

  function stat(label, tip, value, cls = "") {
    return h("div.stat", h("span.stat-k", { title: tip }, label), h(`span.stat-v${cls}`, value));
  }
  function renderSummary() {
    const t = V.trader, x = V.health;
    if (!t) { els.summary.replaceChildren(...["Equity", "Unrealized PnL", "Margin ratio", "Available", "Funding"].map((k) => stat(k, null, h("span.skel")))); return; }
    const upnl = t.positions.reduce((a, p) => a + (pnlOf(p) ?? 0), 0);
    const ratio = x?.margin_ratio;
    const need = sessionId ? "–" : V.healthError ? h("span.muted", { title: V.healthError }, "unavailable") : h("span.skel");
    const bar = ratio == null ? null : h("span.hbar", { class: `hbar ${ratio < 1.2 ? "low" : ""}`, title: `${ratio.toFixed(2)}×` },
      h("span", { style: `width:${Math.max(4, Math.min(100, ((ratio - 1) / 4) * 100)).toFixed(0)}%` }));
    const funding = x ? x.positions.reduce((a, p) => a + p.unsettled_funding_usdc, 0) : null;
    els.summary.replaceChildren(
      stat("Equity", "Effective collateral, as Phoenix computes it (USDC).", x ? fmt.usd(x.effective_collateral_usdc) : need),
      stat("Unrealized PnL", "Across open positions at the latest marks (USDC).", t.positions.length ? `${upnl > 0 ? "+" : ""}${fmt.usd(upnl)}` : "0.00", t.positions.length ? `.${sign(upnl) || "flat"}` : ""),
      stat("Margin ratio", "Effective collateral / maintenance margin. Phoenix can liquidate under 1.00×.",
        x ? h("span.ratio", ratio == null ? "–" : `${ratio.toFixed(2)}×`, bar) : need, ratio != null && ratio < 1.2 ? ".neg" : ""),
      stat("Available", "Effective collateral minus initial margin (USDC).", x ? fmt.usd(x.effective_collateral_usdc - x.initial_margin_usdc) : need),
      stat("Funding", "Unsettled funding across positions (USDC).", x ? fmt.usd(funding) : need, ".quiet"),
    );
  }

  function renderAcctTabs() {
    const n = { positions: V.trader?.positions.length, orders: listed().length + orphanStops().length, alerts: V.alertCount, tx: V.feed.length };
    const labels = { positions: "Positions", orders: "Open orders", alerts: "Alerts", tx: "Transactions" };
    els.acctTabs.replaceChildren(...Object.keys(labels).map((k) => h("button.acct-tab", {
      type: "button", role: "tab", id: `tab-${k}`, "aria-controls": `acct-${k}`, "aria-selected": String(V.tab === k), tabindex: V.tab === k ? "0" : "-1",
      onclick: () => { V.tab = k; renderAcctTabs(); },
      onkeydown: (ev) => {
        const ks = Object.keys(labels), i = ks.indexOf(k);
        const j = ev.key === "ArrowRight" ? (i + 1) % ks.length : ev.key === "ArrowLeft" ? (i - 1 + ks.length) % ks.length : -1;
        if (j < 0) return;
        ev.preventDefault(); V.tab = ks[j]; renderAcctTabs(); $(`#tab-${ks[j]}`).focus();
      },
    }, labels[k], n[k] ? h("span.count", String(n[k])) : null)));
    for (const [k, b] of Object.entries(bodies)) { b.hidden = V.tab !== k; b.setAttribute("aria-labelledby", `tab-${k}`); }
  }

  const skeletonRows = (cols) => h("tbody", [0, 1].map(() => h("tr.skelrow", Array.from({ length: cols }, () => h("td", h("span.skel"))))));
  const th = (label, tip, cls = "") => h(`th${cls}`, tip ? { title: tip } : null, label);
  const td = (label, cls, ...kids) => h(`td${cls}`, { "data-label": label }, ...kids);

  function orderChip(o) {
    const p = o.params || {};
    const stop = V.stops[o.symbol]?.at(-1)?.price ?? V.lastStop[o.order_id];
    let text = KIND_LABEL[o.kind] || o.kind;
    if (o.kind === "trailing") text = `Trail ${fmt.pct(p.trail_bps)}${stop != null ? ` · ${fmt.price(stop)}` : ""}`;
    else if (o.kind === "auto_protect") text = `Protect ${fmt.pct(p.trail_bps)}${stop != null ? ` · ${fmt.price(stop)}` : ""}`;
    else if (o.kind === "bracket") text = `Bracket ${fmt.pct(p.trail_bps)} · TP ${fmt.price(p.take_profit_price)}`;
    return h("span.ochip", { title: `${KIND_LABEL[o.kind] || o.kind}: ${describeParams(o)}${o.detail ? `\n${plain(o.detail)}` : ""}` }, text);
  }
  function orphanStops() {
    const held = new Set((V.trader?.positions || []).map((p) => p.symbol));
    return (V.trader?.stops || []).filter((s) => !held.has(s.symbol) || s.kind.startsWith("trigger_"));
  }
  function aim(kind, sym) {
    V.kind = kind; V.symbol = sym; V.userPickedSymbol = true;
    renderTabs(); drawChart(); renderTicket();
    els.ticket.closest(".panel").scrollIntoView({ behavior: "smooth", block: "nearest" });
    $("input:not([type=radio]), select", els.ticket.querySelector(".fields") || els.ticket)?.focus({ preventScroll: true });
  }

  function renderPositions() {
    const t = V.trader;
    const head = h("thead", h("tr",
      th("Market"), th("Side"), th("Size", null, ".r"), th("Entry", "Average entry price.", ".r"), th("Mark", "Latest mark price.", ".r"),
      th("uPnL", "Unrealized PnL at the mark, USDC and % of entry value.", ".r"),
      sessionId ? null : th("Funding", "Phoenix's projected funding for the next hour; positive means this position pays.", ".r"),
      th("TP / SL", "Take profit / stop loss on Phoenix, then Ratchet's orders on this market."), th("", null, ".r")));
    if (!t && V.traderError) { els.positions.replaceChildren(h("p.empty", "Positions unavailable.")); els.summary.replaceChildren(); return; }
    if (!t) { els.positions.replaceChildren(tw("table.grid.acct-grid", head, skeletonRows(sessionId ? 8 : 9))); renderSummary(); return; }
    if (!t.positions.length) { els.positions.replaceChildren(h("p.empty", "No open positions.")); renderSummary(); renderAcctTabs(); return; }
    const fund = Object.fromEntries((V.health?.positions || []).map((f) => [f.symbol, f]));
    els.positions.replaceChildren(tw("table.grid.acct-grid", head, h("tbody", t.positions.map((p) => {
      const m = markOf(p), pnl = pnlOf(p), f = fund[p.symbol];
      const pct = pnl != null && p.entry_price ? (pnl / (p.entry_price * p.size)) * 100 : null;
      const legs = tpslLegs((t.stops || []).filter((s) => s.symbol === p.symbol));
      const chips = armed().filter((o) => o.symbol === p.symbol || (o.kind === "auto_protect" && !(o.params?.symbols?.length) ) || o.params?.symbols?.includes?.(p.symbol));
      return h("tr",
        td("Market", ".sym", p.symbol),
        td("Side", "", h(`span.pill.${p.side}`, p.side === "long" ? "Long" : "Short")),
        td("Size", ".r.mono", `${fmt.num(p.size)} ${p.symbol}`),
        td("Entry", ".r.mono", p.entry_price == null ? h("span.muted", "–") : fmt.price(p.entry_price)),
        td("Mark", ".r.mono", m == null ? h("span.muted", "–") : fmt.price(m)),
        td("uPnL", `.r.mono.${sign(pnl) || "flat"}`, pnl == null ? "–" : `${pnl > 0 ? "+" : ""}${fmt.usd(pnl)}`, pct == null ? null : h("span.sub", ` ${pct > 0 ? "+" : ""}${pct.toFixed(2)}%`)),
        sessionId ? null : td("Funding", `.r.mono${f && f.cost_bps_per_hour > 0 ? ".neg" : ""}`, f ? `${f.cost_bps_per_hour.toFixed(4)} bps/h` : h("span.muted", "–")),
        td("TP / SL", ".tpsl", h("span.mono", legs.length
          ? legs.flatMap((l, i) => [i ? h("span.muted", " / ") : null, h("span.muted", `${l.label} `), fmt.price(l.price)])
          : [h("span.muted", "–"), h("span.muted", " / "), h("span.muted", "–")]), ...chips.map(orderChip)),
        td("", ".r.acts",
          h("button.textbtn", { type: "button", onclick: () => aim("bracket", p.symbol), "aria-label": `Set TP/SL on ${p.symbol}` }, "TP/SL"),
          h("button.textbtn", { type: "button", onclick: () => aim("trailing", p.symbol), "aria-label": `Trail ${p.symbol}` }, "Trail")),
      );
    }))));
    renderSummary(); renderAcctTabs();
  }

  function renderOrders() {
    const { open: list, ended, dismissed: gone } = split();
    const natives = orphanStops();
    const prompt = V.needSignIn ? signInPrompt() : "";
    // Until the server answers, say so: never an empty list it didn't return.
    if (!V.ordersLoaded && !sessionId) { els.orders.replaceChildren(h("p.empty", "Loading open orders...")); return; }
    const history = endedSection(ended, gone);
    if (!list.length && !natives.length) {
      const note = emptyOrdersNote({ ownerView: V.ownerView, needSignIn: V.needSignIn });
      els.orders.replaceChildren(prompt, note.text ? h("p.empty", note.text) : "", history);
      renderAcctTabs(); return;
    }
    els.orders.replaceChildren(prompt, tw("table.grid.acct-grid",
      h("thead", h("tr", th("Market"), th("Type"), th("Trigger"), th("Status"), th("Created", null, ".r"), th("", null, ".r"))),
      h("tbody",
        list.map((o) => h("tr",
          td("Market", ".sym", o.symbol),
          td("Type", "", KIND_LABEL[o.kind] || o.kind, o.simulate ? h("span.sub", " simulated") : null),
          td("Trigger", ".trig", h("span", describeParams(o)), o.detail ? h("span.sub", ` ${plain(o.detail)}`) : null),
          td("Status", "", chip(o.state)),
          td("Created", ".r.mono.muted", o.created_ms ? fmt.time(o.created_ms) : "–"),
          td("", ".r", h("button.textbtn.always", { type: "button", onclick: async (ev) => {
            const b = ev.currentTarget;
            b.disabled = true;
            try { await withOwner(V.trader, () => api.cancel(o.order_id)); } catch (e) { toast(`Couldn't cancel: ${e.message}`); b.disabled = false; }
            await loadOrders();
          } }, "Cancel")),
        )),
        natives.map((s) => h("tr",
          td("Market", ".sym", s.symbol),
          td("Type", "", `${STOP_KIND[s.kind] || s.kind} on Phoenix`),
          td("Trigger", ".trig.mono", fmt.price(s.trigger_price)),
          td("Status", "", h("span.chip", "on account")),
          td("Created", ".r.muted", "–"), td("", ".r", ""),
        )),
      ),
    ), history);
    renderAcctTabs();
  }
  // Orders that ended (done, cancelled, failed, stopped, never placed), each with its reason. Opens by itself while a
  // stopped order hasn't been dismissed; dismissing sets an order apart here, it doesn't hide it.
  function endedSection(ended, gone) {
    if (!ended.length && !gone.length) return "";
    const row = (o, canDismiss) => h("tr",
      td("Market", ".sym", o.symbol),
      td("Type", "", KIND_LABEL[o.kind] || o.kind, o.simulate ? h("span.sub", " simulated") : null),
      td("Trigger", ".trig", h("span", describeParams(o)), o.detail ? h("span.sub", ` ${plain(o.detail)}`) : null),
      td("Status", "", notPlaced(o) ? h("span.chip.s-error", "stopped") : o.state === "not_placed" ? h("span.chip.s-error", "not placed") : chip(o.state)),
      td("Created", ".r.mono.muted", o.created_ms ? fmt.time(o.created_ms) : "–"),
      td("", ".r", canDismiss ? h("button.textbtn.always", { type: "button", onclick: () => dismiss(o.order_id) }, "Dismiss") : ""));
    const table = (rows, canDismiss) => tw("table.grid.acct-grid",
      h("thead", h("tr", th("Market"), th("Type"), th("Trigger"), th("Status"), th("Created", null, ".r"), th("", null, ".r"))),
      h("tbody", rows.map((o) => row(o, canDismiss))));
    return h("details.ended", { open: V.endedOpen ?? ended.some(notPlaced), ontoggle: (e) => { V.endedOpen = e.currentTarget.open; } },
      h("summary", `Ended (${ended.length})`),
      ended.length ? table(ended, true) : h("p.empty.small", "Nothing else ended."),
      gone.length ? h("details.dismissed", h("summary.small.muted", `Dismissed (${gone.length})`), table(gone, false)) : null);
  }

  function lotsToSize(sym, lots) {
    const p = V.trader?.positions.find((x) => x.symbol === sym);
    return p && p.base_lots ? `${fmt.num((lots * p.size) / p.base_lots)} ${sym}` : `${fmt.num(lots)} lots`;
  }
  const TX_FILTERS = [["all", "All"], ["fills", "Fills"], ["orders", "Orders"], ["system", "System"]];
  function renderTx() {
    const prompt = V.needSignIn ? signInPrompt() : "";
    if (!V.historyLoaded && !sessionId && !V.needSignIn) { els.tx.replaceChildren(h("p.empty", "Loading transactions...")); return; }
    if (!V.feed.length) { els.tx.replaceChildren(prompt, V.needSignIn ? "" : h("p.empty", "No transactions yet.")); renderAcctTabs(); return; }
    const f = V.txFilter || "all";
    const rows = f === "all" ? V.feed : V.feed.filter((e) => e.kind === f);
    const chips = h("div.filters", { role: "group", "aria-label": "Show" }, TX_FILTERS.map(([k, l]) => h("button.fchip", {
      type: "button", "aria-pressed": String(f === k), onclick: () => { V.txFilter = k; renderTx(); },
    }, l, h("span.count", String(k === "all" ? V.feed.length : V.feed.filter((e) => e.kind === k).length)))));
    if (!rows.length) { els.tx.replaceChildren(prompt, chips, h("p.empty", `No ${f === "fills" ? "fills" : f === "orders" ? "order activity" : "system events"} yet.`)); renderAcctTabs(); return; }
    els.tx.replaceChildren(prompt, chips, h("div.scroll", h("table.grid.acct-grid",
      h("thead", h("tr", th("Time"), th("What happened"), th("Market"), th("Size", null, ".r"), th("Price", null, ".r"),
        th("Fee", "Phoenix's taker fee, USDC.", ".r"), th("Builder fee", "Ratchet's builder fee, USDC.", ".r"))),
      h("tbody", rows.slice(0, 150).map((e) => h("tr", { class: `k-${e.kind}` },
        td("Time", ".mono.muted", fmt.time(e.t)),
        td("What", `.what${e.bad ? ".neg" : ""}`, e.text, e.live ? sendLine(e.live) : null),
        td("Market", ".sym", e.symbol || h("span.muted", "–")),
        td("Size", ".r.mono", e.size || h("span.muted", "–")),
        td("Price", ".r.mono", e.price != null ? fmt.price(e.price) : h("span.muted", "–")),
        td("Fee", ".r.mono", e.fee != null ? fmt.usd6(e.fee) : h("span.muted", "–")),
        td("Builder fee", ".r.mono", e.bfee != null ? fmt.usd6(e.bfee) : h("span.muted", "–")),
      ))),
    )));
    renderAcctTabs();
  }
  function sendLine(l) {
    if (!l.status && !l.sig && !l.err) return null;
    const ok = l.status === "confirmed" || l.status === "finalized";
    const bad = l.status === "failed" || l.status === "refused";
    return h("div.sendline",
      h(`span.st${ok ? ".ok" : bad ? ".bad" : ""}`, SEND_STATUS[l.status] || "Sent, not confirmed yet"),
      l.why ? h("span.why", { title: l.why }, refusedText(l.why)) : null,
      !l.why && l.err ? h("span.why", { title: l.err }, refusedText(l.err)) : null,
      l.sig ? h("a", { href: `https://solscan.io/tx/${l.sig}`, target: "_blank", rel: "noopener noreferrer", title: l.sig }, "View on Solscan") : null);
  }
  // Set while replaying the server's recent events for this trader: when each happened.
  let replayAt = null;
  function pushFeed(e) {
    V.feed.unshift({ t: replayAt ?? Date.now(), ...e });
    if (V.feed.length > 300) V.feed.length = 300;
    throttle("tx", renderTx, 250);
  }

  // ----- chart -----
  function symbols() {
    const s = new Set((V.trader?.positions || []).map((p) => p.symbol));
    for (const o of V.orders.values()) { s.add(o.symbol); if (o.params?.ref_symbol) s.add(o.params.ref_symbol); }
    for (const k of Object.keys(V.series)) s.add(k);
    return [...s];
  }
  function renderTabs() {
    const syms = symbols();
    if (!V.symbol || !syms.includes(V.symbol)) V.symbol = V.trader?.positions[0]?.symbol || syms[0] || null;
    els.tabs.replaceChildren(...syms.map((s) => h("button.tab", { type: "button", role: "tab", "aria-selected": String(s === V.symbol), onclick: () => { V.symbol = s; V.userPickedSymbol = true; renderTabs(); drawChart(); } },
      s, h("span.mono", V.marks[s] != null ? ` ${fmt.price(V.marks[s])}` : ""))));
  }
  let raf = 0;
  function drawChart() {
    cancelAnimationFrame(raf);
    raf = requestAnimationFrame(() => {
      const s = V.symbol;
      const native = (V.trader?.stops || []).filter((x) => x.symbol === s).map((x) => x.trigger_price);
      const marks = V.series[s] || [];
      const stops = ratchetLine(V.stops[s] || [], armed().filter((o) => o.symbol === s), V.lastStop, marks[0]?.slot ?? 0);
      chart(els.chart, { marks, stops, native, symbol: s });
    });
  }

  // ----- ticket -----
  function renderTicket() {
    els.ticket.replaceChildren(ticket(V, { onArmed: loadOrders, isReplay: !!sessionId }));
  }

  // ----- review (delegate / revoke) -----
  async function doReview(which) {
    const owner = S.session.account.address;
    els.review.replaceChildren(h("section.panel.review", h("h2", which === "delegate" ? "Review: enable trading" : "Review: turn off trading"), h("p.muted", "Building the transaction for your wallet...")));
    let r;
    try { r = await (which === "delegate" ? api.delegate(owner, V.trader.trader) : api.revoke(owner, V.trader.trader)); }
    catch (e) { els.review.replaceChildren(h("section.panel.review", h("h2", "Review"), errorBox(`Couldn't build it: ${e.message}`, () => doReview(which)))); return; }
    els.review.replaceChildren(reviewPanel(r, which, V.trader.trader, {
      onRebuild: () => doReview(which),
      onClose: () => els.review.replaceChildren(),
      onSent: (sig) => watchDelegation(sig, which, r.lamports_out),
    }));
  }

  async function watchDelegation(sig, which, reviewedOut) {
    const want = which === "delegate";
    const st = () => $(".sigstatus", els.review);
    const landed = () => $(".landed", els.review);
    const say = (cls, text) => { const e = st(); if (e) { e.className = `sigstatus ${cls}`; e.textContent = text; } };
    let verify = true;
    for (let i = 0; i < 40; i++) {
      await new Promise((r) => setTimeout(r, 3000));
      if (verify) {
        let v;
        try {
          v = await api.verify({ owner: S.session.account.address, trader: V.trader.trader, action: which, signature: sig, reviewed_lamports_out: reviewedOut });
        } catch (e) {
          if (/^(404|405)\b/.test(e.message)) { verify = false; } else { say("muted", `Checking failed (${e.message}), retrying...`); }
          continue;
        }
        if (v.err) { say("bad", `The transaction failed on chain: ${typeof v.err === "string" ? v.err : JSON.stringify(v.err)}`); return; }
        if (v.done) {
          await loadTrader();
          els.review.replaceChildren(landedPanel(v, sig, want, reviewedOut, () => els.review.replaceChildren()));
          return;
        }
        const l = landed();
        if (l && v.confirmation && (v.warnings || []).length) l.replaceChildren(landedExtras(v, reviewedOut));
        if (v.confirmation) say("muted", "Confirmed. Waiting for the account to show it...");
        continue;
      }
      try {
        const t = await api.trader(V.trader.trader);
        if (t.delegated_to_app === want) {
          V.trader = t; renderHead(); renderPositions();
          say("ok", want ? "Done: Ratchet can now place and move stops on this account." : "Done: trading is off. Only your wallet can trade this account.");
          return;
        }
      } catch { /* keep polling */ }
    }
    say("bad", "Not reflected after 2 minutes. Check the Solscan link before trying again.");
  }

  // ----- data -----
  async function loadTrader() {
    if (!traderAddr) return;
    try {
      V.trader = await api.trader(traderAddr);
      V.traderError = null;
      for (const p of V.trader.positions) if (p.mark != null && V.marks[p.symbol] == null) V.marks[p.symbol] = p.mark;
      if (!V.userPickedSymbol && V.trader.positions.length && !V.trader.positions.some((p) => p.symbol === V.symbol)) V.symbol = V.trader.positions[0].symbol;
      renderHead(); renderPositions(); renderOrders(); renderTabs(); renderTicket(); drawChart();
      loadHealth();
    } catch (e) {
      els.head.replaceChildren(errorBox(`Couldn't read trader ${traderAddr}: ${e.message}`, loadTrader));
      V.traderError = e.message; renderPositions();
    }
  }
  async function loadHealth() {
    if (!traderAddr || sessionId) return;
    try {
      V.health = await api.traderHealth(traderAddr);
      V.healthError = null;
    } catch (e) {
      V.healthError = e.message;
    }
    renderPositions();
  }
  async function loadOrders() {
    if (!traderAddr) return;
    try {
      const list = await api.orders(traderAddr);
      if (V.traderLoaded) await V.traderLoaded;
      // The owner's wallet is connected but holds no live sign-in: the server lists it nothing, so ask.
      const ownerNowSignedIn = !!sessionId || (await ownerNow());
      V.needSignIn = !sessionId && (isOwner() || MOCK) && !ownerNowSignedIn;
      // The server lists orders only to the owner's sign-in: any order means this is the owner's view.
      V.ownerView = ownerNowSignedIn || list.length > 0;
      V.orders = new Map(list.map((o) => [o.order_id, o]));
      V.ordersLoaded = true;
      renderOrders(); renderTabs(); renderTx();
    } catch (e) {
      V.ordersLoaded = true;
      if (/sign in|signed out/i.test(e.message)) { V.needSignIn = true; renderOrders(); renderTx(); return; }
      els.orders.replaceChildren(errorBox(`Couldn't list orders: ${e.message}`, loadOrders));
    }
  }
  // Whether the browser holds a live sign-in of this trader's owner (an httpOnly cookie the page never sees).
  async function ownerNow() {
    if (sessionId || !V.trader) return false;
    if (S.signedIn === undefined) S.signedIn = await api.signedIn().catch(() => null);
    return !!S.signedIn && S.signedIn.owner === V.trader.owner && S.signedIn.expires_ms > Date.now();
  }
  function signInPrompt() {
    return h("div.note.signin", { role: "alert" },
      h("strong", "Your sign-in ended."),
      " Sign in again to see this account's orders and transactions and to change them. ",
      h("button.plate.plate-sm.plate-primary", { type: "button", onclick: signInAgain }, "Sign in again"));
  }
  async function signInAgain(ev) {
    const b = ev.currentTarget; b.disabled = true;
    try {
      S.signedIn = null;
      await signInAsOwner(V.trader);
      S.signedIn = undefined;
      await loadOrders();
      await replayHistory();
    } catch (e) { toast(`Not signed in: ${e.message}`); } finally { b.disabled = false; }
  }

  function onEvent(e) {
    if (e.type === "mark") {
      V.marks[e.symbol] = e.price;
      alertUi.mark(e.symbol, e.price);
      const arr = (V.series[e.symbol] ||= []);
      arr.push({ slot: e.slot, price: e.price, ts: e.ts });
      if (arr.length > 1500) arr.splice(0, arr.length - 1500);
      if (e.symbol === V.symbol) drawChart();
      throttle("tabs", renderTabs, 500);
      throttle("pos", renderPositions, 1000);
      throttle("ticketPreview", () => els.ticket.firstChild && els.ticket.firstChild.dispatchEvent(new Event("marks")), 500);
    } else if (e.type === "step") {
      if (e.kind === "demo") {
        const d = /recorded on (\d{4})-(\d{2})-(\d{2})/.exec(e.detail || "");
        const day = d ? ` from ${new Date(Date.UTC(+d[1], +d[2] - 1, +d[3])).toLocaleDateString("en-GB", { day: "numeric", month: "short", timeZone: "UTC" })}` : "";
        const line = `Demo: ten minutes of real Phoenix prices${day}, shifted to today's prices.`;
        if (e.step === "source" || !els.note.firstChild) els.note.replaceChildren(h("p.note", { role: "status" }, line));
        if (e.step === "source") pushFeed({ kind: "system", text: line });
        return;
      }
      // The transaction that follows says these in plain words ("Trailing stop moved to 60.06").
      if (["ratchet", "ratcheted", "sending"].includes(e.step) || (e.step === "armed" && ["trailing", "bracket", "auto_protect"].includes(e.kind))) return;
      pushFeed({ kind: "orders", text: `${KIND_LABEL[e.kind] || e.kind} ${e.order_id}: ${plain(e.step)}${e.detail ? `, ${plain(e.detail)}` : ""}`, symbol: V.orders.get(e.order_id)?.symbol });
    } else if (e.type === "sim") {
      const o = V.orders.get(e.order_id);
      const sym = o?.symbol || V.symbol;
      // Signed out, the server sends this page sims without their order: the cached rows stay.
      if (V.needSignIn) return;
      const prevStop = V.lastStop[e.order_id];
      if (e.stop_after != null) V.lastStop[e.order_id] = e.stop_after;
      // What's on Phoenix changed: read the trader again for its stops.
      if (landed(e) && replayAt == null && !sessionId) throttle("reread", loadTrader, 800);
      const row = simRow(e, {
        o: o && { kind: o.kind, label: KIND_LABEL[o.kind] || o.kind, simulate: o.simulate },
        demo: !!sessionId, prevStop, price: fmt.price,
        held: (() => { const p = V.trader?.positions.find((x) => x.symbol === sym); return p ? `${fmt.num(p.size)} ${sym}` : null; })(),
        filled: e.fill ? lotsToSize(sym, e.fill.lots) : null,
      });
      if (!row) return;
      if (e.stop_after != null && sym && replayAt == null) {
        const series = V.series[sym] || [];
        (V.stops[sym] ||= []).push({ slot: series.length ? series[series.length - 1].slot : 0, price: e.stop_after });
        if (sym === V.symbol) drawChart();
      }
      const live = liveOf(e);
      if (live && !e.ok) { pushFeed({ kind: "orders", bad: live.status !== "sent", live, text: `${o ? KIND_LABEL[o.kind] || o.kind : "Order"}: ${{ refused: "not sent", sent: "sent, not confirmed yet", failed: "failed on the network" }[live.status] || "not placed"}`, symbol: sym }); return; }
      pushFeed(live ? { ...row, symbol: sym, live } : { ...row, symbol: sym });
    } else if (e.type === "order") {
      if (replayAt == null) V.orders.set(e.order.order_id, e.order);
      pushFeed({ kind: "orders", bad: e.order.state === "error", text: `${KIND_LABEL[e.order.kind] || e.order.kind}${e.order.simulate && !sessionId ? " (simulated)" : ""} ${e.order.order_id} ${e.order.state}${e.order.detail ? `: ${plain(e.order.detail)}` : ""}`, symbol: e.order.symbol });
      renderOrders(); renderPositions(); renderTabs();
    }
  }
  const timers = {};
  function throttle(k, fn, ms) { if (timers[k]) return; timers[k] = setTimeout(() => { timers[k] = 0; fn(); }, ms); }

  els.head.replaceChildren(h("div.ident", h("h1", sessionId ? "Demo" : "Trader"), h("span.skel.w8")));
  renderPositions(); renderOrders(); renderTx(); renderAcctTabs(); renderTicket();
  V.traderLoaded = loadTrader();
  const onSignedIn = () => {
    if (!els.orders.isConnected) { window.removeEventListener("ratchet:signed-in", onSignedIn); return; }
    loadOrders(); replayHistory();
  };
  window.addEventListener("ratchet:signed-in", onSignedIn);
  const ordersLoaded = loadOrders();
  api.templates().then((ts) => { V.templates = Array.isArray(ts) ? ts : []; renderTicket(); }).catch(() => { V.templates = []; });
  let opened = false;
  let lastState = null;
  // What already happened on this account, as the server keeps it (the last 200 events). Signed out, the server
  // hides which order each was: the prompt shows instead.
  async function replayHistory() {
    if (V.needSignIn) return;
    try {
      const evs = await api.events(traderAddr);
      V.feed = [];
      for (const e of Array.isArray(evs) ? evs : []) { replayAt = e.at_ms || Date.now(); onEvent(e); }
    } catch { /* live rows still arrive */ }
    replayAt = null;
    V.historyLoaded = true;
    renderTx();
  }
  const history = traderAddr && !sessionId ? ordersLoaded.then(replayHistory) : Promise.resolve();
  history.then(() => stream(sessionId ? { session: sessionId } : { trader: traderAddr }, onEvent, (st) => {
    if (st !== lastState) { pushFeed({ kind: "system", text: st === "open" ? (lastState ? "Reconnected to live prices" : "Connected to live prices") : st === "retrying" ? "Lost live prices, reconnecting" : "Disconnected" }); lastState = st; }
    // A reconnect usually means the server restarted and forgot its orders: show what it has now.
    if (st === "open") { if (opened) { loadOrders(); if (!sessionId) loadTrader(); } opened = true; }
    els.streamState.textContent = st === "open" ? (sessionId ? "playing" : "updating") : st === "retrying" ? "reconnecting..." : "disconnected";
    els.streamState.className = `small ${st === "open" ? "ok" : "muted"}`;
  })).then((close) => { S.close = close; }).catch((e) => { els.streamState.textContent = `offline: ${e.message}`; });
}

// ---------- alerts ----------
// A trader owner's page settings, kept on the server and readable only by the owner; held here
// in memory, never in browser storage. Without a trader (the demo) they live only in this page.
const PREFS = new Map();
function prefsOf(trader) {
  const local = () => ({ doc: {}, ready: Promise.resolve(), save() {} });
  if (!trader || MOCK) return trader ? (PREFS.get(trader) || PREFS.set(trader, local()).get(trader)) : local();
  let p = PREFS.get(trader);
  if (!p) {
    p = { doc: {}, timer: 0 };
    p.ready = api.prefs(trader).then((d) => { p.doc = { ...d, ...p.doc }; }).catch(() => {});
    p.save = () => { clearTimeout(p.timer); p.timer = setTimeout(() => api.savePrefs(trader, p.doc).catch(() => {}), 400); };
    PREFS.set(trader, p);
  }
  return p;
}
const NOTIFY_KEY = "ratchet.notify";
const RATCHET_KEY = "ratchet.notify.ratchets";
function alertsPanel(where, live = {}) {
  // The owner's alert settings live on the server (owner-only); a demo's only in this page.
  const store = prefsOf(where.trader || null);
  const topic = () => { const token = store.doc.alert_token; return token ? { ...where, token } : { ...where }; };
  const supported = "Notification" in window;
  // NOTIFY_KEY / RATCHET_KEY: "1" on, "0" created but off, absent not created.
  const flag = (k) => store.doc.flags?.[k] ?? null;
  const setFlag = (k, v) => { const f = { ...store.doc.flags }; if (v == null) delete f[k]; else f[k] = v; store.doc.flags = f; store.save(); };
  let prices = [];
  const last = {};
  let hook = null, hookNote = null;
  const seen = {};
  const root = h("div.alerts");
  const list = h("div");
  const sheet = h("div.sheet", { hidden: true });
  const err = h("p.bad.small", { hidden: true });
  const fail = (e) => { err.textContent = e.message || String(e); err.hidden = false; };
  const savePrices = () => { store.doc.price_alerts = prices; store.save(); };
  const fired = (k) => { last[k] = Date.now(); store.doc.alert_fired = { ...last }; store.save(); };
  store.ready.then(() => { prices = store.doc.price_alerts || []; Object.assign(last, store.doc.alert_fired || {}); renderList(); });
  const when = (ms) => (ms ? h("span.mono", fmt.time(ms)) : h("span.muted", "never"));

  async function permit() {
    if (!supported) return false;
    if (Notification.permission === "granted") return true;
    return (await Notification.requestPermission()) === "granted";
  }
  function notify(title, body, tag) {
    if (supported && Notification.permission === "granted") { try { new Notification(title, { body, tag }); return; } catch { /* some browsers only notify from a service worker */ } }
    toast(body ? `${title}: ${body}` : title);
  }
  function toggle(on, label, onclick) {
    return h("button.switch", { type: "button", role: "switch", "aria-checked": String(on), "aria-label": label, onclick }, h("span"));
  }
  const count = () => (flag(NOTIFY_KEY) === "1") + (flag(RATCHET_KEY) === "1") + (hook ? 1 : 0) + prices.filter((p) => p.on).length;
  const blocked = () => fail(new Error("Notifications are blocked for this site in the browser's settings."));

  function flagRow(key, text, label, lastAt) {
    return h("tr",
      h("td.what", { "data-label": "When" }, text),
      h("td", { "data-label": "Notify" }, "This browser"), h("td", { "data-label": "Last fired" }, when(lastAt)),
      h("td.r", { "data-label": "" }, toggle(flag(key) === "1", label, async () => {
        if (flag(key) !== "1" && !(await permit())) return blocked();
        setFlag(key, flag(key) === "1" ? "0" : "1"); renderList();
      })),
      h("td.r.acts", { "data-label": "" }, h("button.textbtn", { type: "button", onclick: () => { setFlag(key, null); renderList(); } }, "Delete")));
  }

  function renderList() {
    const rows = [];
    if (flag(NOTIFY_KEY) != null) rows.push(flagRow(NOTIFY_KEY, "A Ratchet order is armed, fires, fills, closes, is cancelled or fails", "Order alerts in this browser", last.orders));
    if (flag(RATCHET_KEY) != null) rows.push(flagRow(RATCHET_KEY, "A Ratchet stop moves", "Stop moves in this browser", last.ratchet));
    if (hook) {
      const d = hook.webhook || {};
      let host = "";
      try { host = new URL(hook.webhook_url).host; } catch { /* shown in the title */ }
      rows.push(h("tr",
        h("td.what", { "data-label": "When" }, "Any Ratchet order changes or its stop moves"),
        h("td", { "data-label": "Notify" }, h("span", { title: hook.webhook_url }, `Webhook ${host}`)),
        h("td", { "data-label": "Last fired" }, h("span", { title: d.last ? (d.last.ok ? `HTTP ${d.last.status}` : d.last.error || `HTTP ${d.last.status}`) : "" },
          `${fmt.num(d.delivered || 0)} sent${d.failed ? `, ${fmt.num(d.failed)} failed` : ""}`)),
        h("td.r", { "data-label": "" }, ""),
        h("td.r.acts", { "data-label": "" },
          h("button.textbtn", { type: "button", onclick: sendTest }, "Test"),
          h("button.textbtn", { type: "button", onclick: async () => {
            try { await asOwner?.(); await api.alertRemove(topic()); delete store.doc.alert_token; store.save(); hook = null; renderList(); } catch (e) { fail(e); }
          } }, "Delete"))));
    } else if (hookNote) rows.push(h("tr", h("td.what.muted", { "data-label": "", colspan: "5" }, hookNote)));
    for (const p of prices) rows.push(h("tr",
      h("td.what", { "data-label": "When" }, `${p.symbol} mark crosses ${p.dir} `, h("span.mono", fmt.price(p.level))),
      h("td", { "data-label": "Notify" }, "This browser"), h("td", { "data-label": "Last fired" }, when(p.fired)),
      h("td.r", { "data-label": "" }, toggle(p.on, `${p.symbol} crosses ${p.dir} ${p.level}`, () => { p.on = !p.on; savePrices(); renderList(); })),
      h("td.r.acts", { "data-label": "" }, h("button.textbtn", { type: "button", onclick: () => { prices = prices.filter((x) => x !== p); savePrices(); renderList(); } }, "Delete"))));
    const add = sheet.hidden ? h("button.plate.plate-sm", { type: "button", onclick: openSheet }, "New alert") : null;
    list.replaceChildren(rows.length
      ? h("div.stack", h("div.tablewrap", h("table.grid.acct-grid.alert-grid",
          h("thead", h("tr", h("th", "When"), h("th", "Notify"), h("th", "Last fired"), h("th.r", "On"), h("th", ""))),
          h("tbody", rows))), add)
      : sheet.hidden ? h("div.empty", h("p", "No alerts yet. Get told when a price crosses a level or an order fires."), add) : "");
    live.onCount?.(count());
  }

  function openSheet() {
    err.hidden = true;
    const syms = (live.symbols?.() || []).filter(Boolean);
    const subject = h("select", { "aria-label": "Alert on" }, syms.map((s) => h("option", { value: s }, s)), h("option", { value: "@order" }, "a Ratchet order"));
    const cond = h("select", { "aria-label": "Condition" });
    const level = h("input.lvl", { type: "number", step: "any", min: 0, inputmode: "decimal", "aria-label": "Price" });
    const channel = h("select", { "aria-label": "Notify by" });
    const url = h("input.url", { type: "url", placeholder: "https://your-webhook", "aria-label": "Webhook URL", autocomplete: "off", spellcheck: "false" });
    const word = h("span");
    const opts = (sel, xs) => sel.replaceChildren(...xs.map(([v, l]) => h("option", { value: v }, l)));
    function shape() {
      const isOrder = subject.value === "@order";
      if (isOrder && cond.options[0]?.value !== "changes") opts(cond, [["changes", "is armed, fires, fills, closes or fails"], ["moves", "moves its stop"]]);
      if (!isOrder && cond.options[0]?.value !== "above") opts(cond, [["above", "crosses above"], ["below", "crosses below"]]);
      word.textContent = isOrder ? "" : "mark";
      word.hidden = isOrder;
      level.hidden = isOrder;
      if (!isOrder && !level.value) { const m = live.mark?.(subject.value); if (m != null) level.value = String(Number(m.toPrecision(5))); }
      const hooks = isOrder && cond.value === "changes" && !hook && !hookNote;
      const keep = channel.value;
      opts(channel, hooks ? [["browser", "this browser"], ["webhook", "a webhook"]] : [["browser", "this browser"]]);
      if ([...channel.options].some((o) => o.value === keep)) channel.value = keep;
      url.hidden = channel.value !== "webhook";
    }
    subject.onchange = () => { level.value = ""; shape(); };
    cond.onchange = shape; channel.onchange = shape;
    shape();
    const create = h("button.plate.plate-sm", { type: "submit" }, "Create alert");
    sheet.replaceChildren(h("form.sentence", { onsubmit: async (ev) => {
      ev.preventDefault(); err.hidden = true; create.disabled = true;
      try {
        if (subject.value !== "@order") {
          const lv = Number(level.value);
          if (!(lv > 0)) throw new Error("Enter a price above zero.");
          if (!(await permit())) toast("Browser notifications are blocked, so this alert shows on the page instead.");
          prices.push({ id: Date.now(), symbol: subject.value, dir: cond.value, level: lv, on: true, fired: null, from: live.mark?.(subject.value) ?? null });
          savePrices();
        } else if (channel.value === "webhook") {
          const v = url.value.trim();
          if (!/^https:\/\//.test(v)) throw new Error("The webhook must be an https:// address.");
          await asOwner?.(); const r = await api.alertRegister(topic(), v);
          if (r.token) { store.doc.alert_token = r.token; store.save(); }
          hook = r;
        } else {
          if (!(await permit())) throw new Error("Notifications are blocked for this site in the browser's settings.");
          setFlag(cond.value === "moves" ? RATCHET_KEY : NOTIFY_KEY, "1");
        }
        sheet.hidden = true; renderList();
      } catch (e) { fail(e); } finally { create.disabled = false; }
    } },
      h("div.sentence-line", h("span", "When"), subject, word, cond, level, h("span", "notify"), channel, url),
      h("div.row", create, h("button.textbtn.always", { type: "button", onclick: () => { sheet.hidden = true; err.hidden = true; renderList(); } }, "Cancel")),
      h("p.small.muted", "Price alerts run in this page, so keep it open."),
    ));
    sheet.hidden = false; renderList();
    subject.focus();
  }

  async function sendTest() {
    err.hidden = true;
    try {
      await asOwner?.(); const o = (await api.alertTest(topic())).webhook;
      toast(o ? (o.ok ? `Test alert delivered: HTTP ${o.status}.` : `Test alert didn't arrive: ${o.error || `HTTP ${o.status}`}.`) : "Test alert sent.");
      await loadHook();
    } catch (e) { fail(e); }
  }
  async function loadHook() {
    try { const r = await api.alerts(topic()); hook = r && r.webhook_url ? r : null; hookNote = null; } catch (e) {
      hook = null;
      hookNote = /another browser|token|403/i.test(e.message) ? "A webhook for this trader was set up from another browser; only that browser can see or change it." : null;
    }
    renderList();
  }

  root.mark = (sym, price) => {
    const prev = seen[sym]; seen[sym] = price;
    let changed = false;
    for (const p of prices) {
      if (!p.on || p.symbol !== sym) continue;
      const from = prev ?? p.from;
      if (from == null) continue;
      const crossed = p.dir === "above" ? from < p.level && price >= p.level : from > p.level && price <= p.level;
      if (!crossed) continue;
      p.on = false; p.fired = Date.now(); changed = true;
      notify(`${sym} crossed ${p.dir} ${fmt.price(p.level)}`, `Mark ${fmt.price(price)}`, `price-${p.id}`);
    }
    if (changed) { savePrices(); renderList(); }
  };

  // A trader's alert feed is its owner's: it opens once the owner is signed in, and again after each sign-in here.
  let refresh = 0;
  const openFeed = () => alertStream(where, (a) => {
    const stop = a.event === "ratcheted";
    if (a.event !== "test" && flag(stop ? RATCHET_KEY : NOTIFY_KEY) === "1") { notify(plain(a.title), plain(a.detail), a.order_id || a.event); fired(stop ? "ratchet" : "orders"); renderList(); }
    clearTimeout(refresh); refresh = setTimeout(loadHook, 1500);
  }).then((close) => {
    if (!root.isConnected) return close();
    if (S.closeAlerts) S.closeAlerts();
    S.closeAlerts = () => { clearTimeout(refresh); close(); };
  }).catch(() => {});
  const asOwner = live.asOwner && (async () => { await live.asOwner(); openFeed(); });
  openFeed();

  renderList(); loadHook();
  root.append(list, sheet, err);
  return root;
}

// ---------- order ticket ----------
const STOP_KIND = { stop_loss: "Stop loss", take_profit: "Take profit", trigger_below: "Trigger below, no position", trigger_above: "Trigger above, no position" };
const KIND_LABEL = { trailing: "Trailing stop", cross: "Cross-market", bracket: "Bracket", time_exit: "Time exit", scale_out: "Scale out", breakeven: "Breakeven", drawdown_guard: "Drawdown guard", auto_protect: "Auto-protect", liquidation_buffer: "Liquidation buffer", funding_guard: "Funding guard" };
const ACCOUNT_KINDS = new Set(["drawdown_guard", "auto_protect"]);

const TICK = 0.01;

function describeParams(o) {
  const p = o.params || {};
  switch (o.kind) {
    case "trailing": return `${fmt.pct(p.trail_bps)} behind the best mark`;
    case "cross": return `${p.ref_symbol} ${p.direction} ${fmt.price(p.level)}: ${p.action?.close_pct != null ? `close ${p.action.close_pct}%` : `stop at ${fmt.price(p.action?.stop_price)}`}`;
    case "bracket": return `trail ${fmt.pct(p.trail_bps)}, take profit ${fmt.price(p.take_profit_price)}`;
    case "time_exit": return `close ${p.close_pct ?? 100}% at ${new Date(p.at_unix_ms).toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" })}`;
    case "drawdown_guard": return `close all at a ${fmt.usd(p.max_loss_usdc)} USDC loss`;
    case "liquidation_buffer": return `trim ${p.trim_pct}% while margin ratio < ${p.min_margin_ratio}×`;
    case "funding_guard": return `close ${p.close_pct}% after ${p.sustain_minutes} min paying > ${p.max_funding_bps_per_hour} bps/h`;
    case "breakeven": return `stop to entry after +${p.trigger_profit_pct}%`;
    case "auto_protect": return `${fmt.pct(p.trail_bps)} trail on ${p.symbols?.length ? p.symbols.join(", ") : "every position"}`;
    case "scale_out": return (p.levels || []).map((l) => `${l.pct}% at ${fmt.price(l.price)}`).join(", ");
    default: return "";
  }
}

function trailStop(mark, bps, long) {
  const t = Math.round(mark / TICK);
  return (long ? Math.floor((t * (10000 - bps)) / 10000) : Math.ceil((t * (10000 + bps)) / 10000)) * TICK;
}

function ticket(V, { onArmed, isReplay }) {
  const t = V.trader;
  const wrap = h("form.ticket", { novalidate: true });
  if (!t) { wrap.append(h("p.muted", "Waiting for the trader account...")); return wrap; }
  const positions = t.positions;
  // The server learns breakeven and auto_protect in the same change that serves /api/templates.
  const kinds = Object.keys(KIND_LABEL).filter((k) => !["breakeven", "auto_protect"].includes(k) || V.templates?.length || V.kind === k);
  const pos = () => positions.find((p) => p.symbol === V.ticketSymbol) || positions[0];
  if (!V.ticketSymbol || !positions.some((p) => p.symbol === V.ticketSymbol)) V.ticketSymbol = positions[0]?.symbol;
  const mark = (s) => V.marks[s] ?? positions.find((p) => p.symbol === s)?.mark;
  const isLong = () => (pos()?.side || "long") === "long";

  const seg = h("div.seg", { role: "radiogroup", "aria-label": "Order kind" }, kinds.map((k) => h("label",
    h("input", { type: "radio", name: "kind", value: k, checked: V.kind === k, onchange: () => { V.kind = k; rebuild(); } }), h("span", KIND_LABEL[k]))));
  const symSel = h("select#tsym", { onchange: () => { V.ticketSymbol = symSel.value; rebuild(); } },
    positions.map((p) => h("option", { value: p.symbol, selected: p.symbol === V.ticketSymbol }, `${p.symbol} ${p.side} ${fmt.num(p.size)}`)));
  const fields = h("div.fields");
  const preview = h("p.preview", { "aria-live": "polite" });
  const err = h("p.bad.small", { hidden: true });
  // Why the last arm wasn't accepted: stays until the inputs change or the next arm.
  const refused = h("p.bad.small", { role: "alert", hidden: true });
  // Simulate: built and simulated exactly like a live order, never sent. Until live trading opens for an account
  // (outside RATCHET_LIVE_TRADERS, and RATCHET_LIVE_ALL off) it is on and locked.
  const forced = !isReplay && !isLive(t);
  const simBox = h("input", { type: "checkbox", checked: forced || !!V.simulate, disabled: forced, onchange: () => { V.simulate = simBox.checked; } });
  const simRow = isReplay ? null : h("div.simrow",
    h("label.check", { title: "Runs exactly like a live order and shows every transaction, without sending any." }, simBox, h("span", "Simulate")),
    forced ? h("p.small.muted", "Live trading is opening soon. Orders here are simulated.") : null);
  const armLabel = "Arm order";
  const submit = h("button.plate.plate-primary", { type: "submit" }, armLabel);
  // Only the owner's wallet arms orders (it signs a message once a session). Viewing stays open.
  const owns = MOCK || isReplay || (S.session && S.session.account.address === t.owner);
  const ownerNote = owns ? null : h("p.small.muted", S.session
    ? `Only this account's owner wallet (${fmt.short(t.owner)}) can arm orders here. You're connected as ${fmt.short(S.session.account.address)}.`
    : "Only this account's owner can arm orders here. Connect its wallet; you'll sign a message once to prove it's yours.");
  const presets = (V.templates || []).filter((tp) => KIND_LABEL[tp.kind]);
  const presetRow = presets.length ? h("div.presets", h("span.small.muted", "Presets"), h("div.row", presets.map((tp) =>
    h("button.plate.plate-sm.plate-line", { type: "button", title: tp.description, onclick: () => { V.kind = tp.kind; V.preset = tp; rebuild(); } }, tp.name)))) : null;
  wrap.append(...[presetRow, seg,
    ACCOUNT_KINDS.has(V.kind) ? null : h("label.field", h("span", "Position"), positions.length ? symSel : h("span.muted", "no open positions")),
    fields, preview, simRow, err, refused, submit, ownerNote,
    isReplay ? h("p.small.muted", "In the demo, your orders run against the recorded marks, simulated, and only you see them.") : null].filter(Boolean));

  const inputs = {};
  function num(name, label, value, attrs = {}) {
    const i = h("input", { type: "number", name, value, step: "any", inputmode: "decimal", ...attrs, oninput: update });
    inputs[name] = i;
    return h("label.field", h("span", label), i);
  }
  function sel(name, label, options, value) {
    const s = h("select", { name, onchange: update }, options.map(([v, l]) => h("option", { value: v, selected: v === value }, l)));
    inputs[name] = s;
    return h("label.field", h("span", label), s);
  }
  const v = (n) => inputs[n] && inputs[n].value;
  const n = (n_) => Number(v(n_));

  function rebuild() {
    for (const k of Object.keys(inputs)) delete inputs[k];
    const s = V.ticketSymbol, m = mark(s) ?? 0, long = isLong();
    const others = [...new Set(["BTC", "SOL", "ETH", ...Object.keys(V.marks)])].filter((x) => x !== s);
    const nice = (x) => Math.round(x / (x > 1000 ? 50 : x > 100 ? 0.5 : TICK)) * (x > 1000 ? 50 : x > 100 ? 0.5 : TICK);
    let f = [];
    switch (V.kind) {
      case "trailing":
        f = [num("trail_bps", "Trail (bps)", 80, { min: 10, max: 5000, step: 1 }),
          h("details.more", h("summary", "Advanced"),
            num("min_step_ticks", "Smallest stop move (ticks)", 5, { min: 1, step: 1 }),
            num("min_interval_slots", "Wait between moves (blocks)", 25, { min: 0, step: 1 }),
            num("backstop_slots", "Close what's left after (blocks)", 20, { min: 0, step: 1 }))];
        break;
      case "cross": {
        const ref = others[0];
        f = [sel("ref_symbol", "When market", others.map((o) => [o, o]), ref),
          sel("direction", "Goes", [["below", "below"], ["above", "above"]], long ? "below" : "above"),
          num("level", "Level", mark(ref) ? nice(mark(ref) * (long ? 0.99 : 1.01)) : "", { min: 0 }),
          sel("action", "Then", [["close", "close a share of the position"], ["stop", "place a stop"]], "close"),
          num("close_pct", "Close (%)", 50, { min: 1, max: 100, step: 1 }),
          num("stop_price", "Stop price", m ? nice(m * (long ? 0.98 : 1.02)) : "", { min: 0 })];
        break;
      }
      case "bracket":
        f = [num("trail_bps", "Trail (bps)", 80, { min: 10, max: 5000, step: 1 }),
          num("take_profit_price", "Take profit at", m ? nice(m * (long ? 1.03 : 0.97)) : "", { min: 0 })];
        break;
      case "time_exit": {
        const d = new Date(Date.now() + 3600e3);
        d.setSeconds(0, 0);
        const local = new Date(d.getTime() - d.getTimezoneOffset() * 60e3).toISOString().slice(0, 16);
        const i = h("input", { type: "datetime-local", name: "at", value: local, oninput: update });
        inputs.at = i;
        f = [h("label.field", h("span", "Close at (your time)"), i), num("close_pct", "Close (%)", 100, { min: 1, max: 100, step: 1 })];
        break;
      }
      case "drawdown_guard":
        f = [num("max_loss_usdc", "Max loss (USDC)", 100, { min: 0.01 })];
        break;
      case "liquidation_buffer":
        f = [num("min_margin_ratio", "Keep margin ratio above (×)", 1.5, { min: 1.01, max: 100 }),
          num("trim_pct", "Trim each step (%)", 25, { min: 1, max: 100, step: 1 })];
        break;
      case "funding_guard":
        f = [num("max_funding_bps_per_hour", "Max funding paid (bps/h)", 1, { min: 0.0001 }),
          num("sustain_minutes", "For at least (min)", 30, { min: 0, max: 10080, step: 1 }),
          num("close_pct", "Then close (%)", 50, { min: 1, max: 100, step: 1 })];
        break;
      case "breakeven":
        f = [num("trigger_profit_pct", "Move stop to entry after (%)", 2, { min: 0.01, max: 99.99, step: 0.1 })];
        break;
      case "auto_protect":
        f = [num("trail_bps", "Trail (bps)", 150, { min: 10, max: 5000, step: 1 }),
          sel("cover", "Cover", [["all", "all, incl. later"], ["held", positions.length ? `held now: ${positions.map((x) => x.symbol).join(", ")}` : "held now"]], "all")];
        break;
      case "scale_out": {
        const steps = [[0.02, 30], [0.04, 30], [0.06, 40], [null, null]];
        f = steps.flatMap(([d, pct], k) => [
          num(`lvl_price_${k}`, `Level ${k + 1} price`, d != null && m ? nice(m * (long ? 1 + d : 1 - d)) : "", { min: 0 }),
          num(`lvl_pct_${k}`, `Level ${k + 1} close (%)`, pct ?? "", { min: 1, max: 100, step: 1 }),
        ]);
        break;
      }
    }
    if (V.preset && V.preset.kind === V.kind) {
      for (const [k, val] of Object.entries(V.preset.params || {})) if (inputs[k]) inputs[k].value = val;
      if (inputs.cover && V.preset.params?.symbols?.length) inputs.cover.value = "held";
    }
    V.preset = null;
    fields.replaceChildren(...f);
    // keep the kind radio and position select in sync after a rebuild
    for (const r of seg.querySelectorAll("input")) r.checked = r.value === V.kind;
    const posField = wrap.querySelector("#tsym")?.closest(".field");
    if (posField) posField.hidden = ACCOUNT_KINDS.has(V.kind);
    update();
  }

  function build() {
    const s = V.ticketSymbol;
    switch (V.kind) {
      case "trailing": {
        const p = { trail_bps: Math.round(n("trail_bps")) };
        for (const k of ["min_step_ticks", "min_interval_slots", "backstop_slots"]) if (v(k) !== "") p[k] = Math.round(n(k));
        if (!(p.trail_bps >= 10 && p.trail_bps <= 5000)) return { error: "Trail must be 10 to 5,000 bps: a live stop must sit at least 0.1% from the mark." };
        return { symbol: s, params: p };
      }
      case "cross": {
        const level = n("level");
        if (!(level > 0)) return { error: mark(v("ref_symbol")) == null ? `Set a level: ${v("ref_symbol")} has no mark yet, so there's no default.` : "Set a level above zero." };
        const action = v("action") === "close" ? { close_pct: Math.round(n("close_pct")) } : { stop_price: n("stop_price") };
        if (action.close_pct != null && !(action.close_pct >= 1 && action.close_pct <= 100)) return { error: "Close 1 to 100%." };
        if (action.stop_price != null && !(action.stop_price > 0)) return { error: "Set a stop price above zero." };
        return { symbol: s, params: { ref_symbol: v("ref_symbol"), direction: v("direction"), level, action } };
      }
      case "bracket": {
        const p = { trail_bps: Math.round(n("trail_bps")), take_profit_price: n("take_profit_price") };
        if (!(p.trail_bps >= 10 && p.trail_bps <= 5000)) return { error: "Trail must be 10 to 5,000 bps: a live stop must sit at least 0.1% from the mark." };
        if (!(p.take_profit_price > 0)) return { error: "Set a take-profit price." };
        const m = mark(s);
        if (m && (isLong() ? p.take_profit_price <= m : p.take_profit_price >= m)) return { error: `Take profit must be ${isLong() ? "above" : "below"} the mark (${fmt.price(m)}) for a ${pos().side}.` };
        return { symbol: s, params: p };
      }
      case "time_exit": {
        const at = new Date(v("at")).getTime();
        if (!(at > Date.now())) return { error: "Pick a time in the future." };
        const close_pct = Math.round(n("close_pct"));
        if (!(close_pct >= 1 && close_pct <= 100)) return { error: "Close 1 to 100%." };
        return { symbol: s, params: { at_unix_ms: at, close_pct } };
      }
      case "scale_out": {
        const levels = [];
        for (let k = 0; k < 4; k++) {
          const pr = v(`lvl_price_${k}`), pc = v(`lvl_pct_${k}`);
          if (pr === "" && pc === "") continue;
          const price = Number(pr), pct = Math.round(Number(pc));
          if (!(price > 0)) return { error: `Level ${k + 1}: set a price above zero.` };
          if (!(pct >= 1 && pct <= 100)) return { error: `Level ${k + 1}: close 1 to 100%.` };
          levels.push({ price, pct });
        }
        if (!levels.length) return { error: "Add at least one level." };
        if (new Set(levels.map((l) => l.price)).size !== levels.length) return { error: "Two levels have the same price." };
        const total = levels.reduce((a, l) => a + l.pct, 0);
        if (total > 100) return { error: `The levels close ${total}% in total; at most 100%.` };
        return { symbol: s, params: { levels } };
      }
      case "drawdown_guard": {
        const max = n("max_loss_usdc");
        if (!(max > 0)) return { error: "Set a loss above zero." };
        return { symbol: s || positions[0]?.symbol || "", params: { max_loss_usdc: max } };
      }
      case "liquidation_buffer": {
        const p = { min_margin_ratio: n("min_margin_ratio"), trim_pct: Math.round(n("trim_pct")) };
        if (!(p.min_margin_ratio > 1 && p.min_margin_ratio <= 100)) return { error: "The floor must be above 1.00×: Phoenix can liquidate under 1.00×." };
        if (!(p.trim_pct >= 1 && p.trim_pct <= 100)) return { error: "Trim 1 to 100%." };
        return { symbol: s, params: p };
      }
      case "funding_guard": {
        const p = { max_funding_bps_per_hour: n("max_funding_bps_per_hour"), sustain_minutes: Math.round(n("sustain_minutes")), close_pct: Math.round(n("close_pct")) };
        if (!(p.max_funding_bps_per_hour > 0)) return { error: "Set a funding threshold above zero." };
        if (!(p.sustain_minutes >= 0 && p.sustain_minutes <= 10080)) return { error: "Sustain 0 to 10,080 minutes (a week)." };
        if (!(p.close_pct >= 1 && p.close_pct <= 100)) return { error: "Close 1 to 100%." };
        return { symbol: s, params: p };
      }
      case "breakeven": {
        const x = n("trigger_profit_pct");
        if (!(x > 0 && x < 100)) return { error: "The trigger must be over 0 and under 100%." };
        return { symbol: s, params: { trigger_profit_pct: x } };
      }
      case "auto_protect": {
        const p = { trail_bps: Math.round(n("trail_bps")) };
        if (!(p.trail_bps >= 10 && p.trail_bps <= 5000)) return { error: "Trail must be 10 to 5,000 bps: a live stop must sit at least 0.1% from the mark." };
        if (v("cover") === "held") {
          if (!positions.length) return { error: "No positions are held now: cover every market instead." };
          p.symbols = positions.map((x) => x.symbol);
        }
        return { symbol: s || positions[0]?.symbol || "SOL", params: p };
      }
    }
    return { error: "unknown kind" };
  }

  function sentence() {
    const none = noPositionNote(V.kind, positions, ACCOUNT_KINDS);
    if (none) return none;
    const s = V.ticketSymbol, m = mark(s), p = pos(), long = isLong();
    const side = p ? `${p.symbol} ${p.side}` : "position";
    const now = m != null ? `${s} mark now ${fmt.price(m)}` : `no ${s} mark yet`;
    switch (V.kind) {
      case "trailing": {
        const bps = n("trail_bps");
        const stop = m != null && bps >= 10 && bps <= 5000 ? trailStop(m, bps, long) : null;
        return `A stop on Phoenix follows ${fmt.pct(bps)} ${long ? "below the highest" : "above the lowest"} price and never loosens. ${now}${stop != null ? `, so it would start at ${fmt.price(stop)}` : ""}. If the stop only partly fills, Ratchet closes the rest right after.`;
      }
      case "cross": {
        const ref = v("ref_symbol"), rm = mark(ref);
        const act = v("action") === "close" ? `close ${v("close_pct") || "?"}% of your ${side} with a reduce-only market order` : `place a stop at ${fmt.price(n("stop_price"))} on your ${side}`;
        if (inputs.close_pct) inputs.close_pct.closest(".field").hidden = v("action") !== "close";
        if (inputs.stop_price) inputs.stop_price.closest(".field").hidden = v("action") === "close";
        return `When ${ref} goes ${v("direction")} ${fmt.price(n("level"))}, ${act}. Fires once. ${ref} now ${rm != null ? fmt.price(rm) : "has no mark yet"}.`;
      }
      case "bracket": {
        const bps = n("trail_bps");
        const stop = m != null && bps >= 10 && bps <= 5000 ? trailStop(m, bps, long) : null;
        return `Trailing stop ${fmt.pct(bps)} behind the best mark${stop != null ? ` (starts at ${fmt.price(stop)})` : ""}, and take profit at ${fmt.price(n("take_profit_price"))}. Whichever comes first closes the ${side}; the other is cancelled. ${now}.`;
      }
      case "time_exit": {
        const at = new Date(v("at"));
        const mins = Math.round((at - Date.now()) / 60e3);
        const rel = mins > 0 ? (mins >= 120 ? `in ${Math.floor(mins / 60)} h ${mins % 60} min` : `in ${mins} min`) : "in the past";
        return `At ${isNaN(at) ? "?" : at.toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" })} (${rel}), close ${v("close_pct") || "?"}% of the ${side} with a reduce-only market order.`;
      }
      case "scale_out": {
        const b = build();
        if (b.error) return `Close the ${side} in pieces as the mark reaches each level, each level once. ${now}.`;
        const lv = [...b.params.levels].sort((a, c) => (long ? a.price - c.price : c.price - a.price));
        const total = lv.reduce((a, l) => a + l.pct, 0);
        const already = m != null ? lv.filter((l) => (long ? m >= l.price : m <= l.price)) : [];
        return `Close ${lv.map((l) => `${l.pct}% at ${fmt.price(l.price)}`).join(", ")} of the ${side}, each level once${total < 100 ? `; ${100 - total}% stays open` : ""}. Each level is placed as a take-profit order on Phoenix; if one only partly fills, Ratchet closes the rest of that level right after. ${now}.${already.length ? ` ${already.length === 1 ? "One level is" : `${already.length} levels are`} already reached and would close at once.` : ""}`;
      }
      case "drawdown_guard": {
        const pnl = (V.trader?.positions || []).reduce((a, x) => a + (x.unrealized_pnl_usdc ?? 0), 0);
        const known = (V.trader?.positions || []).some((x) => x.unrealized_pnl_usdc != null);
        return `If this trader's unrealized loss reaches ${fmt.usd(n("max_loss_usdc"))} USDC, close every position, reduce-only. ${known ? `Unrealized now ${fmt.usd(pnl)} USDC.` : "Unrealized PnL isn't known yet."}`;
      }
      case "liquidation_buffer": {
        const r = V.health?.margin_ratio;
        return `While this account's margin ratio is under ${n("min_margin_ratio")}×, trim ${v("trim_pct") || "?"}% of the ${side} with a reduce-only market order, one step at a time, checking again after each. ${r != null ? `Ratio now ${r.toFixed(2)}×.` : "Ratio not known yet."}`;
      }
      case "funding_guard": {
        const f = V.health?.positions.find((x) => x.symbol === s);
        return `If the ${side} pays more than ${n("max_funding_bps_per_hour")} bps/h in funding for ${v("sustain_minutes") || 0} min straight, close ${v("close_pct") || "?"}% of it once, reduce-only. ${f ? `It pays ${f.cost_bps_per_hour.toFixed(4)} bps/h now (Phoenix's projected rate).` : "Funding not read yet."}`;
      }
      case "breakeven": {
        const x = n("trigger_profit_pct"), entry = p?.entry_price;
        const trig = entry != null && x > 0 && x < 100 ? entry * (long ? 1 + x / 100 : 1 - x / 100) : null;
        return `Once ${s} moves ${x || "?"}% in your favour from entry ${entry != null ? fmt.price(entry) : "(unknown)"}${trig != null ? `, to ${fmt.price(trig)}` : ""}, move the ${side}'s stop to the entry price. Fires once, and never loosens a stop already past entry. ${now}${trig != null && m != null && (long ? m >= trig : m <= trig) ? `: already past the trigger, so the stop moves at the next mark` : ""}.`;
      }
      case "auto_protect": {
        const held = (V.trader?.positions || []).map((x) => x.symbol);
        const scope = v("cover") === "held" ? `every position held now (${held.join(", ") || "none"})` : `every position on this trader${held.length ? ` (now ${held.join(", ")})` : ""}, and on any opened later`;
        return `A stop on Phoenix ${fmt.pct(n("trail_bps"))} behind the best price on ${scope}. Each stop only moves in your favour.`;
      }
    }
    return "";
  }

  function update() {
    preview.textContent = sentence();
    const b = build();
    err.hidden = !b.error;
    err.textContent = b.error || "";
    submit.disabled = !!b.error || (!ACCOUNT_KINDS.has(V.kind) && !positions.length) || !owns;
  }

  wrap.addEventListener("marks", update);
  wrap.addEventListener("input", () => { refused.hidden = true; });
  wrap.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const b = build();
    if (b.error) return;
    submit.disabled = true;
    refused.hidden = true;
    // A live order's first send goes out now; the order opens only once it lands.
    submit.textContent = isLive(t) && !(forced || simBox.checked) && !isReplay ? "Placing..." : "Arming...";
    try {
      // In the demo the order is the visitor's own, simulated in their session and seen by nobody else.
      const r = isReplay
        ? await api.demoArm(V.sessionId, b.symbol, V.kind, b.params)
        : await withOwner(t, () => api.arm(t.trader, b.symbol, V.kind, b.params, forced || simBox.checked));
      toast(r.placing
        ? `${KIND_LABEL[V.kind]} ${r.order_id} is still being placed. It shows in Open orders once Phoenix confirms it.`
        : `Armed ${KIND_LABEL[V.kind].toLowerCase()} ${r.order_id}${r.simulate ? ", simulated" : ""}.`);
      onArmed();
    } catch (e) {
      // Not accepted: it never joins Open orders; the inputs stay, the attempt is in Transactions.
      const m = /^couldn't place it: ([\s\S]+)$/.exec(e.message);
      refused.textContent = m ? `Couldn't place it. ${refusedText(m[1])}` : `Not armed: ${e.message}`;
      refused.hidden = false;
    } finally {
      submit.textContent = armLabel;
      submit.disabled = false;
    }
  });
  rebuild();
  return wrap;
}

// ---------- review panel for delegate / revoke ----------
function checkLine(c) {
  return h("div", h(c.ok ? "span.ok" : "span.bad", c.ok ? "pass " : "fail "), h("strong", c.name), c.detail ? h("span.muted", ` ${c.detail}`) : null);
}
const ENFORCED = {
  privy_program: "Privy checks the program",
  privy_instruction: "Privy checks the program and instruction",
  privy_program_ratchet_instruction: "Privy checks the program; Ratchet checks the instruction before asking Privy",
};
function privyLines(p) {
  return [
    h("div", "This trader's own Privy server wallet ", h("code", p.address), h("span.muted.small", ` (wallet ${p.wallet_id}). It holds no SOL.`)),
    h("div.small", "Policy ", h("code", p.policy_id), ": Privy refuses to sign anything else."),
    ...(p.rules || []).map((r) => h("div.small", h("strong", r.name), " ", h("span.mono.muted", short(r.program)),
      `: ${(r.instructions || []).length ? r.instructions.map((i) => i.name).join(", ") : "any instruction"}`,
      h("span.muted", `. ${ENFORCED[r.enforced] || r.enforced}`))),
  ];
}
function short(a) { return a && a.length > 12 ? `${a.slice(0, 4)}…${a.slice(-4)}` : a; }
// Wallets add a priority fee and their own guard; those are expected. Anything else is not.
function landedExtras(v, reviewedOut) {
  const added = [], odd = [];
  let fee = false;
  for (const w of v.warnings || []) {
    if (/ComputeBudget/.test(w)) added.push("a priority fee");
    else if (/Lighthouse/.test(w)) added.push("its own safety check");
    else if (/lamports left the wallet/.test(w)) fee = true;
    else if (/also called (\w+)/.test(w)) odd.push(`Your wallet also ran a program this review didn't include (${/also called (\w+)/.exec(w)[1]}). Check it on Solscan.`);
    else if (/wasn't paid by/.test(w)) odd.push("The transaction was paid by a different wallet than the one connected.");
    else odd.push(plain(w));
  }
  const extra = v.lamports_out != null && reviewedOut != null && v.lamports_out > reviewedOut ? v.lamports_out - reviewedOut : null;
  if (fee && !added.length && !odd.length) added.push("fees");
  if (odd.length && extra != null) odd.push(`${sol(extra)} more left your wallet than this review showed.`);
  const known = added.length
    ? h("p.small.muted", `Your wallet added ${added.join(" and ")}${extra != null && !odd.length ? ` (${sol(extra)})` : ""}. That's normal.`)
    : null;
  return h("div", known, odd.map((o) => h("p.bad", o)));
}

function landedPanel(v, sig, want, reviewedOut, onClose) {
  const odd = (v.warnings || []).some((w) => !/ComputeBudget|Lighthouse|lamports left the wallet/.test(w));
  return h("section.panel.review.landed-ok",
    h("div.panelhead", h("h2.ok", want ? "Trading enabled" : "Trading turned off"),
      h("button.plate.plate-sm.plate-line", { type: "button", onclick: onClose }, "Close")),
    h("p", want ? "Ratchet can place and move stops on this account. It can't withdraw." : "Only your wallet can trade this account now."),
    h("table.kv",
      want && v.position_authority ? h("tr", h("th", "Trading wallet"), h("td", addr(v.position_authority))) : null,
      v.lamports_out != null ? h("tr", h("th", "Left your wallet"), h("td", `${sol(v.lamports_out)} in total${odd ? "" : ", all of it fees"}`)) : null,
    ),
    landedExtras(v, reviewedOut),
    h("a", { href: `https://solscan.io/tx/${sig}`, target: "_blank", rel: "noopener noreferrer", title: sig }, "View on Solscan"),
  );
}

function reviewPanel(r, which, trader, { onRebuild, onClose, onSent }) {
  const sim = r.simulation || {};
  const failed = (r.checks || []).filter((c) => !c.ok);
  const mine = r.tx_base64 && S.session
    ? checkTx(r.tx_base64, { payer: S.session.account.address, trader, appKey: r.privy ? r.privy.address : S.health && S.health.app_key, which })
    : [];
  const mineFailed = mine.filter((c) => !c.ok);
  const canSign = !!(r.signable && r.tx_base64 && !failed.length && !mineFailed.length && sim.ok && S.session);
  const checks = (r.checks || []).length + mine.length;
  const problems = [
    ...failed.map((c) => `${c.name}${c.detail ? `: ${c.detail}` : ""}`),
    ...mineFailed.map((c) => `This page: ${c.name}${c.detail ? `: ${c.detail}` : ""}`),
    ...(sim.ok ? [] : [`The test run of this transaction failed${sim.error ? `: ${sim.error}` : ""}.`]),
  ];
  const swaps = (r.instructions || []).some((i) => /preference/.test(i.name || ""));
  const does = which === "delegate"
    ? ["Lets Ratchet place, move and cancel stops and closes on this account. It can't withdraw.",
      swaps ? "Turns off swaps made by Ratchet's key." : null,
      r.privy ? "Ratchet trades through a wallet made only for this account, which can sign nothing else." : null].filter(Boolean)
    : ["Takes trading back: only your wallet can trade this account again."];
  const note = h("p.small.muted", "Your wallet shows the transaction again before you approve. It may add a priority fee or its own safety check; anything else is not part of this review. If you wait more than a minute, the wallet may say it expired: rebuild it.");
  const status = h("div");
  const sign = h("button.plate.plate-primary", { type: "button", hidden: !canSign, onclick: async () => {
    sign.disabled = true;
    try {
      const sig = await W.signAndSend(S.session, r.tx_base64);
      sign.closest(".review")?.querySelectorAll(":scope > table.kv, :scope > details, :scope > .row, :scope > p.small.muted").forEach((e) => { e.hidden = true; });
      status.replaceChildren(h("p", "Sent by your wallet. ", h("a", { href: `https://solscan.io/tx/${sig}`, target: "_blank", rel: "noopener noreferrer", title: sig }, "View on Solscan")),
        h("p.sigstatus.muted", "Waiting for confirmation..."), h("div.landed"));
      onSent(sig);
    } catch (e) {
      status.replaceChildren(h("p.bad", `The wallet didn't send it: ${e.message || e}`));
      sign.disabled = false;
    }
  } }, "Sign and send with your wallet");
  return h("section.panel.review",
    h("div.panelhead", h("h2", which === "delegate" ? "Review: enable trading" : "Review: turn off trading"),
      h("button.plate.plate-sm.plate-line", { type: "button", onclick: onClose }, "Close")),
    h("table.kv",
      h("tr", h("th", "What it does"), h("td", does.map((d) => h("div", d)))),
      h("tr", h("th", "Checks"), h("td", problems.length
        ? problems.map((p) => h("div.bad", p))
        : h("span.ok", mine.length ? `All ${checks} checks passed, including this page's own reading of the transaction.` : `All ${checks} of Ratchet's checks passed.`),
        !mine.length && r.tx_base64 && !S.session ? h("div.small.muted", "Connect the owner wallet and this page checks the transaction too.") : null)),
      h("tr", h("th", "Leaves your wallet"), h("td", h("span.mono", sol(r.lamports_out)), r.network_fee != null ? h("span.muted.small", `, of which network fee ${sol(r.network_fee)}`) : null)),
    ),
    h("details", h("summary.small.muted", "Technical details"),
      h("table.kv",
        h("tr", h("th", "Instructions"), h("td", (r.instructions || []).map((i) => h("div", h("strong", i.program), ` ${i.name}`, i.detail ? h("span.muted", `: ${i.detail}`) : null)))),
        r.privy ? h("tr", h("th", "Trading wallet"), h("td", privyLines(r.privy))) : null,
        h("tr", h("th", "Server checks"), h("td", (r.checks || []).map(checkLine))),
        h("tr", h("th", "This page's checks"), h("td", mine.length ? mine.map(checkLine) : h("span.muted", "none yet"))),
        h("tr", h("th", "Test run"), h("td", sim.ok ? "succeeded" : `failed: ${sim.error || "unknown"}`, sim.units != null ? h("span.muted", `, ${fmt.num(sim.units)} compute units`) : null)),
      ),
      h("pre", (sim.logs || []).join("\n"))),
    r.stub ? h("p.bad", "This is a sample review: there is nothing real to sign.") : null,
    canSign ? null : h("p.bad", !S.session ? "Connect the owner wallet to sign." : "You can't sign this: one of the checks failed."),
    h("div.row", sign, h("button.plate.plate-line", { type: "button", onclick: onRebuild }, "Rebuild")),
    canSign ? note : null,
    status,
  );
}

// ---------- boot ----------
loadHealth();
W.onWallets((list) => { S.walletList = list; renderWallet(); if (!location.hash || location.hash === "#/") route(); });
// A reload keeps the sign-in (an httpOnly cookie) but not the wallet: reconnect the owner's wallet without a prompt.
W.restore(() => api.signedIn(), W.onWallets, (session) => {
  if (S.session) return;
  S.session = session; renderWallet(); route();
}).then((s) => { if (s && S.signedIn === undefined) S.signedIn = s; });
window.addEventListener("hashchange", route);
renderWallet();
route();
