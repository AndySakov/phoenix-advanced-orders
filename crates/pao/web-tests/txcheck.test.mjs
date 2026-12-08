import test from "node:test";
import assert from "node:assert/strict";

globalThis.window = { addEventListener() {}, dispatchEvent() {} };
globalThis.CustomEvent = class { constructor(n, o) { this.detail = o?.detail; } };
const { check, expected, PHOENIX } = await import("../web/txcheck.js");

const A = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
function b58decode(s) {
  let n = 0n;
  for (const c of s) n = n * 58n + BigInt(A.indexOf(c));
  const out = [];
  while (n > 0n) { out.unshift(Number(n & 255n)); n >>= 8n; }
  for (const c of s) { if (c === "1") out.unshift(0); else break; }
  while (out.length < 32) out.unshift(0);
  return out;
}

const payer = "FcweyJuwZBfkPfvvwu7gGi2LzvebgJZKvCAKnDEWaUA8";
const trader = "EqnDH7VgPmY4bbtgUkCirb4cy3DzfuX41W5r3dBdTurU";
const appKey = "HSqmFVWx9YtLjgw9VSZCJB9HPD5vpMNi3Cdgqgj9WBmb";
const other = "F1ightu9cujFYo34k9CabifLrJT8qzfDVM2Q7BqhJn2W";

// A legacy transaction with one zeroed signature, payer first, from instruction specs.
function build(ixs, { signers = 1, extra = [] } = {}) {
  const keys = [payer];
  const idx = (k) => { let i = keys.indexOf(k); if (i < 0) { keys.push(k); i = keys.length - 1; } return i; };
  const enc = ixs.map((ix) => [idx(ix.program), ix.accounts.map(idx), ix.data]);
  const b = [signers, ...Array(64 * signers).fill(0), signers, 0, 0, keys.length, ...keys.flatMap(b58decode), ...Array(32).fill(7), enc.length];
  for (const [p, a, d] of enc) b.push(p, a.length, ...a, d.length, ...d);
  b.push(...extra);
  return Buffer.from(b).toString("base64");
}
const pinned = (which, auth = appKey) => expected({ payer, trader, appKey: auth, which }).map((e) => ({ program: PHOENIX, ...e }));
const failed = (r) => r.filter((c) => !c.ok).map((c) => c.name);
const want = (which) => ({ payer, trader, appKey, which });

test("the pinned delegate passes every check", () => {
  assert.deepEqual(failed(check(build(pinned("delegate")), want("delegate"))), []);
});

test("the pinned revoke passes every check", () => {
  assert.deepEqual(failed(check(build(pinned("revoke")), want("revoke"))), []);
});

test("a delegate to any other key fails", () => {
  assert.deepEqual(failed(check(build(pinned("delegate", other)), want("delegate"))), ["Phoenix delegate_trader"]);
});

test("a delegate without turning swaps off fails", () => {
  assert.deepEqual(failed(check(build(pinned("delegate").slice(0, 1)), want("delegate"))),
    ["exactly 2 instruction(s)", "Phoenix update_trader_preference_bits (swaps off)"]);
});

test("an extra instruction from another program fails", () => {
  const ixs = [...pinned("revoke"), { program: "11111111111111111111111111111111", accounts: [payer, other], data: [2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0] }];
  assert.deepEqual(failed(check(build(ixs), want("revoke"))), ["exactly 1 instruction(s)"]);
});

test("a compute-budget instruction from the server fails", () => {
  const ixs = [{ program: "ComputeBudget111111111111111111111111111111", accounts: [], data: [3, 1, 0, 0, 0, 0, 0, 0, 0] }, ...pinned("revoke")];
  assert.deepEqual(failed(check(build(ixs), want("revoke"))), ["exactly 1 instruction(s)", "Phoenix delegate_trader"]);
});

test("changed instruction data fails", () => {
  const ixs = pinned("delegate");
  ixs[1] = { ...ixs[1], data: [...ixs[1].data.slice(0, -1), 1] };
  assert.deepEqual(failed(check(build(ixs), want("delegate"))), ["Phoenix update_trader_preference_bits (swaps off)"]);
});

test("trailing bytes fail", () => {
  assert.deepEqual(failed(check(build(pinned("revoke"), { extra: [0] }), want("revoke"))), ["nothing after the message"]);
});

test("a second signer fails", () => {
  assert.deepEqual(failed(check(build(pinned("revoke"), { signers: 2 }), want("revoke"))), ["your wallet is the only signer and pays"]);
});

test("a transaction another wallet pays for fails", () => {
  assert.ok(failed(check(build(pinned("revoke")), { ...want("revoke"), payer: other })).includes("your wallet is the only signer and pays"));
});

test("bytes that don't decode fail", () => {
  assert.deepEqual(failed(check("AAAA", want("delegate"))), ["decodes"]);
});

// Built by `pao delegation delegate|revoke 4oHE…zYMZ PFaQ…pibG --app-key 1111…1112` on 2026-12-08.
import fs from "node:fs";
const fixture = (n) => fs.readFileSync(new URL(`./fixtures/${n}.b64`, import.meta.url), "utf8").trim();
const real = { payer: "4oHE2SqJ4udbdGFWodYpBPFbb9GKa9icqT92h4f3zYMZ", trader: "PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG", appKey: "11111111111111111111111111111112" };

test("the server's real delegate transaction passes", () => {
  assert.deepEqual(failed(check(fixture("delegate"), { ...real, which: "delegate" })), []);
});
test("the server's real revoke transaction passes", () => {
  assert.deepEqual(failed(check(fixture("revoke"), { ...real, which: "revoke" })), []);
});
test("the real delegate fails against a different app key", () => {
  assert.deepEqual(failed(check(fixture("delegate"), { ...real, appKey, which: "delegate" })), ["Phoenix delegate_trader"]);
});
