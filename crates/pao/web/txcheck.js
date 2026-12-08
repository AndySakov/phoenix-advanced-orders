// Decode the transaction the server hands us and check it before the wallet sees it, so a
// Review can't describe one transaction while the bytes do something else.
import { bs58 } from "./wallet.js";

export const PHOENIX = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";
const LOG_AUTHORITY = "GdxfTLSsdSY37G6fZoYtdGDSfgFnbT2EmRpuePZxWShS";
const GLOBAL_CONFIGURATION = "2zskx2iyCvb6Stg7RBZkt1f6MrF4dpYtMG3yMvKwqtUZ";
const DELEGATE_TRADER = [0x03, 0xa4, 0xc0, 0x6a, 0x77, 0x5b, 0x7a, 0xe0];
const UPDATE_TRADER_PREFERENCE_BITS = [0x03, 0xf9, 0x75, 0x9e, 0xed, 0x1f, 0x5a, 0x99];
const DISABLE_SWAP_TOGGLES = [1, 0, 0, 0, 1, 0];

function reader(bytes) {
  let i = 0;
  return {
    u8() { if (i >= bytes.length) throw new Error("transaction ends early"); return bytes[i++]; },
    take(n) { if (i + n > bytes.length) throw new Error("transaction ends early"); const s = bytes.subarray(i, i + n); i += n; return s; },
    shortvec() { let len = 0, shift = 0; for (;;) { const b = this.u8(); len |= (b & 0x7f) << shift; if (!(b & 0x80)) return len; shift += 7; if (shift > 14) throw new Error("bad length"); } },
    rest() { return bytes.length - i; },
  };
}

export function decode(txBase64) {
  const bytes = Uint8Array.from(atob(txBase64), (c) => c.charCodeAt(0));
  const r = reader(bytes);
  const nsig = r.shortvec();
  r.take(64 * nsig);
  let version = "legacy";
  let first = r.u8();
  if (first & 0x80) { version = first & 0x7f; first = r.u8(); }
  const header = { required: first, roSigned: r.u8(), roUnsigned: r.u8() };
  const keys = [];
  for (let n = r.shortvec(); n > 0; n--) keys.push(bs58(r.take(32)));
  r.take(32); // recent blockhash
  const ixs = [];
  for (let n = r.shortvec(); n > 0; n--) {
    const program = keys[r.u8()];
    const accounts = [];
    for (let m = r.shortvec(); m > 0; m--) accounts.push(keys[r.u8()]);
    const data = r.take(r.shortvec());
    ixs.push({ program, accounts, data });
  }
  let lookups = 0;
  if (version !== "legacy") { lookups = r.shortvec(); for (let n = lookups; n > 0; n--) { r.take(32); r.take(r.shortvec()); r.take(r.shortvec()); } }
  return { version, header, keys, ixs, lookups, trailing: r.rest() };
}

const eq = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);

// The exact instructions the delegation module pins: DelegateTrader, plus UpdateTraderPreferenceBits
// turning position-authority swaps off on a delegate. Nothing else, no ComputeBudget: the wallet
// adds its own priority fee and shows it.
export function expected({ payer, trader, appKey, which }) {
  const head = [PHOENIX, LOG_AUTHORITY, GLOBAL_CONFIGURATION, payer];
  const out = [{ name: "delegate_trader", accounts: [...head, trader, which === "delegate" ? appKey : payer], data: DELEGATE_TRADER }];
  if (which === "delegate") out.push({ name: "update_trader_preference_bits (swaps off)", accounts: [...head, payer, trader], data: [...UPDATE_TRADER_PREFERENCE_BITS, ...DISABLE_SWAP_TOGGLES] });
  return out;
}

// Returns [{ name, ok, detail }] checked by this page, independent of the server's checks.
export function check(txBase64, want) {
  const out = [];
  let tx;
  try { tx = decode(txBase64); } catch (e) { return [{ name: "decodes", ok: false, detail: e.message }]; }
  out.push({ name: "nothing after the message", ok: tx.trailing === 0, detail: tx.trailing ? `${tx.trailing} extra bytes` : "exact length" });
  out.push({ name: "legacy, no lookup tables", ok: tx.version === "legacy" && tx.lookups === 0, detail: `version ${tx.version}, ${tx.lookups} lookup tables` });
  out.push({ name: "your wallet is the only signer and pays", ok: tx.keys[0] === want.payer && tx.header.required === 1, detail: `fee payer ${tx.keys[0]}, ${tx.header.required} signer(s)` });
  if (want.which === "delegate") out.push({ name: "app key known", ok: !!want.appKey, detail: want.appKey ? `the key that will trade: ${want.appKey}` : "the server gave no app key" });
  const exp = expected(want);
  out.push({ name: `exactly ${exp.length} instruction(s)`, ok: tx.ixs.length === exp.length, detail: tx.ixs.map((i) => i.program).join(", ") || "none" });
  exp.forEach((e, k) => {
    const got = tx.ixs[k];
    const ok = !!got && got.program === PHOENIX && eq(got.accounts, e.accounts) && eq([...got.data], e.data);
    let detail = "program, accounts and data match";
    if (!got) detail = "missing";
    else if (got.program !== PHOENIX) detail = `calls ${got.program}`;
    else if (!eq([...got.data], e.data)) detail = "instruction data differs";
    else if (!eq(got.accounts, e.accounts)) detail = `accounts differ: ${got.accounts.join(", ")}`;
    out.push({ name: `Phoenix ${e.name}`, ok, detail });
  });
  return out;
}
