// Wallet Standard discovery and signing, as in `pao register-page`. Phantom and Solflare both
// register this way. The page never sees a key: the wallet shows the transaction, the user
// approves it there, and the wallet signs and sends it.
export const CHAIN = "solana:mainnet";
const wallets = new Map();
const subscribers = new Set();

function add(w) {
  const f = w.features || {};
  if (!f["standard:connect"] || !f["solana:signAndSendTransaction"]) return;
  if (!(w.chains || []).includes(CHAIN)) return;
  wallets.set(w.name, w);
  for (const s of subscribers) s([...wallets.values()]);
}
const registry = Object.freeze({ register: (...ws) => { ws.forEach(add); return () => {}; } });
window.addEventListener("wallet-standard:register-wallet", (e) => e.detail(registry));
window.dispatchEvent(new CustomEvent("wallet-standard:app-ready", { detail: registry }));

export function onWallets(fn) {
  subscribers.add(fn);
  fn([...wallets.values()]);
  return () => subscribers.delete(fn);
}

export async function connect(w) {
  const { accounts } = await w.features["standard:connect"].connect();
  const account = accounts.find((a) => (a.chains || [CHAIN]).includes(CHAIN));
  if (!account) throw new Error("the wallet returned no mainnet account");
  return { wallet: w, account };
}

// After a reload, while the browser still holds a sign-in: asks each wallet, once, as it registers, to connect
// silently (no prompt; it succeeds only if the wallet already trusts this site). The first account that is the
// signed-in owner becomes the session. Signed out, no wallet is asked. Returns the sign-in, or null.
export async function restore(signedIn, subscribe, onSession) {
  const s = await signedIn().catch(() => null);
  if (!s || !s.owner || !(s.expires_ms > Date.now())) return null;
  const tried = new Set();
  let done = false;
  subscribe((ws) => {
    for (const w of ws) {
      if (done || tried.has(w)) continue;
      tried.add(w);
      silent(w, s.owner).then((session) => {
        if (session && !done) { done = true; onSession(session); }
      }, () => { /* not trusted yet: stay disconnected */ });
    }
  });
  return s;
}

async function silent(w, owner) {
  const { accounts } = await w.features["standard:connect"].connect({ silent: true });
  const account = (accounts || []).find((a) => a.address === owner && (a.chains || [CHAIN]).includes(CHAIN));
  return account ? { wallet: w, account } : null;
}

export async function disconnect(session) {
  const f = session && session.wallet.features["standard:disconnect"];
  if (f) { try { await f.disconnect(); } catch { /* the wallet may already be gone */ } }
}

export async function signAndSend(session, txBase64) {
  const tx = Uint8Array.from(atob(txBase64), (c) => c.charCodeAt(0));
  const [out] = await session.wallet.features["solana:signAndSendTransaction"].signAndSendTransaction({
    account: session.account, chain: CHAIN, transaction: tx, options: { preflightCommitment: "confirmed" },
  });
  return bs58(out.signature);
}

// Signs `text` (UTF-8) with the connected account: a sign-in message, not a transaction. Returns the signature, base58.
export async function signMessage(session, text) {
  const f = session.wallet.features["solana:signMessage"];
  if (!f) throw new Error(`${session.wallet.name} can't sign messages, so it can't sign in here`);
  const [out] = await f.signMessage({ account: session.account, message: new TextEncoder().encode(text) });
  return bs58(out.signature);
}

const ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
export function bs58(bytes) {
  const digits = [0];
  for (const b of bytes) {
    let carry = b;
    for (let i = 0; i < digits.length; i++) { carry += digits[i] << 8; digits[i] = carry % 58; carry = (carry / 58) | 0; }
    while (carry) { digits.push(carry % 58); carry = (carry / 58) | 0; }
  }
  let out = "";
  for (const b of bytes) { if (b === 0) out += "1"; else break; }
  for (let i = digits.length - 1; i >= 0; i--) out += ALPHABET[digits[i]];
  return out;
}
