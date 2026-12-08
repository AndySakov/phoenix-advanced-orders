globalThis.window = { addEventListener() {}, dispatchEvent() {} };
globalThis.CustomEvent = class { constructor(n, o) { this.detail = o?.detail; } };
import test from "node:test";
import assert from "node:assert/strict";
const { check } = await import("../web/txcheck.js");
const A = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
const dec = (s) => { let n = 0n; for (const c of s) n = n * 58n + BigInt(A.indexOf(c)); const out = []; while (n > 0n) { out.unshift(Number(n & 255n)); n >>= 8n; } for (const c of s) { if (c === "1") out.unshift(0); else break; } while (out.length < 32) out.unshift(0); return out; };
const PHX = "EtrnLzgbS7nMMy5fbD42kXiUzGg8XQzJ972Xtk1cjWih";
const payer = "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8", trader = "2zskx2iyCvb6Stg7RBZkt1f6MrF4dpYtMG3yMvKwqtUZ", app = "GdxfTLSsdSY37G6fZoYtdGDSfgFnbT2EmRpuePZxWShS", log = "8nccjm9jfLCCLvwEsuWy9N6Afanv32FkCBSvryuZeQc5", cfg = "L2TExMFKdjpN9kozasaurPirfHy9P8sbXoAN1qA3S95";
function tx(newAuth, extraProgram) {
  const keys = [payer, trader, PHX, log, cfg, newAuth, ...(extraProgram ? [extraProgram] : [])];
  const b = [1, ...Array(64).fill(0), 1, 0, keys.length - 2, keys.length, ...keys.flatMap(dec), ...Array(32).fill(7)];
  const ixs = [[2, [2, 3, 4, 0, 1, 5], [0x03, 0xa4, 0xc0, 0x6a, 0x77, 0x5b, 0x7a, 0xe0]]];
  if (extraProgram) ixs.push([6, [0], [1]]);
  b.push(ixs.length);
  for (const [p, a, d] of ixs) b.push(p, a.length, ...a, d.length, ...d);
  return Buffer.from(b).toString("base64");
}
const failed = (r) => r.filter((c) => !c.ok).map((c) => c.name);

test("a delegate to the app key passes every check", () => {
  assert.deepEqual(failed(check(tx(app), { payer, trader, appKey: app, which: "delegate" })), []);
});
test("a revoke back to the owner passes every check", () => {
  assert.deepEqual(failed(check(tx(payer), { payer, trader, appKey: app, which: "revoke" })), []);
});
test("a delegate to any other key fails", () => {
  assert.deepEqual(failed(check(tx(log), { payer, trader, appKey: app, which: "delegate" })), ["sets the position authority to the app key"]);
});
test("a call to another program fails", () => {
  assert.deepEqual(failed(check(tx(app, "11111111111111111111111111111111"), { payer, trader, appKey: app, which: "delegate" })), ["only Phoenix and ComputeBudget"]);
});
test("a transaction another wallet pays for fails", () => {
  assert.deepEqual(failed(check(tx(app), { payer: app, trader, appKey: app, which: "delegate" })), ["your wallet pays and signs"]);
});
test("bytes that don't decode fail", () => {
  assert.deepEqual(failed(check("AAAA", { payer, trader, appKey: app, which: "delegate" })), ["decodes"]);
});
