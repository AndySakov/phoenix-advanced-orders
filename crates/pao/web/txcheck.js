// Decode the transaction the server hands us and check it before the wallet sees it, so a
// Review can't describe one transaction while the bytes do something else.
import { bs58 } from "./wallet.js";

export const PHOENIX = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";
export const COMPUTE_BUDGET = "ComputeBudget111111111111111111111111111111";
const DELEGATE_TRADER = [0x03, 0xa4, 0xc0, 0x6a, 0x77, 0x5b, 0x7a, 0xe0];

function reader(bytes) {
  let i = 0;
  return {
    u8() { if (i >= bytes.length) throw new Error("transaction ends early"); return bytes[i++]; },
    take(n) { if (i + n > bytes.length) throw new Error("transaction ends early"); const s = bytes.subarray(i, i + n); i += n; return s; },
    shortvec() { let len = 0, shift = 0; for (;;) { const b = this.u8(); len |= (b & 0x7f) << shift; if (!(b & 0x80)) return len; shift += 7; if (shift > 14) throw new Error("bad length"); } },
    done() { return i === bytes.length; },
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
  if (version !== "legacy") lookups = r.shortvec();
  return { version, header, keys, ixs, lookups };
}

// Returns [{ name, ok, detail }] checked by this page, independent of the server's checks.
export function check(txBase64, { payer, trader, appKey, which }) {
  const out = [];
  let tx;
  try { tx = decode(txBase64); } catch (e) { return [{ name: "decodes", ok: false, detail: e.message }]; }
  out.push({ name: "no address lookup tables", ok: tx.lookups === 0, detail: tx.lookups ? `${tx.lookups} lookup tables this page can't resolve` : "every account is listed" });
  out.push({ name: "your wallet pays and signs", ok: tx.keys[0] === payer && tx.header.required === 1, detail: `fee payer ${tx.keys[0]}, ${tx.header.required} signer(s)` });
  const programs = [...new Set(tx.ixs.map((i) => i.program))];
  const stray = programs.filter((p) => p !== PHOENIX && p !== COMPUTE_BUDGET);
  out.push({ name: "only Phoenix and ComputeBudget", ok: !stray.length, detail: stray.length ? `also calls ${stray.join(", ")}` : programs.join(", ") });
  const phx = tx.ixs.filter((i) => i.program === PHOENIX);
  out.push({ name: "every Phoenix instruction acts on this trader", ok: phx.length > 0 && phx.every((i) => i.accounts.includes(trader)), detail: `${phx.length} Phoenix instruction(s), trader ${trader}` });
  const del = phx.filter((i) => DELEGATE_TRADER.every((b, k) => i.data[k] === b));
  const want = which === "delegate" ? appKey : payer;
  const got = del.length === 1 ? del[0].accounts[5] : null;
  out.push({
    name: which === "delegate" ? "sets the position authority to the app key" : "sets the position authority back to your wallet",
    ok: del.length === 1 && !!want && got === want,
    detail: del.length !== 1 ? `${del.length} delegate_trader instructions` : `new authority ${got}`,
  });
  return out;
}
