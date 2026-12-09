import { test } from "node:test";
import assert from "node:assert/strict";

globalThis.window = new EventTarget();
const { restore, CHAIN } = await import("./wallet.js");

const OWNER = "27M9AcPRL32UngegXPuCDvW72m3dx43xRK42X4S9BpUh";
const later = () => ({ owner: OWNER, expires_ms: Date.now() + 60_000 });
function wallet(name, address, calls) {
  return {
    name, chains: [CHAIN],
    features: { "standard:connect": { connect: async (opts) => { calls.push([name, opts]); return { accounts: [{ address, chains: [CHAIN] }] }; } } },
  };
}
// Hands the subscriber the wallets registered so far, then each later one, as wallet.js does.
function registry() {
  const ws = [], subs = [];
  return { subscribe: (fn) => { subs.push(fn); fn([...ws]); }, add: (w) => { ws.push(w); subs.forEach((fn) => fn([...ws])); } };
}
const tick = () => new Promise((r) => setTimeout(r, 0));

test("signed out, no wallet is asked to connect", async () => {
  const calls = [], r = registry(), got = [];
  r.add(wallet("A", OWNER, calls));
  assert.equal(await restore(async () => null, r.subscribe, (s) => got.push(s)), null);
  assert.equal(await restore(async () => { throw new Error("401: sign in"); }, r.subscribe, (s) => got.push(s)), null);
  assert.equal(await restore(async () => ({ owner: OWNER, expires_ms: Date.now() - 1 }), r.subscribe, (s) => got.push(s)), null);
  await tick();
  assert.deepEqual(calls, []);
  assert.deepEqual(got, []);
});

test("signed in, each wallet is asked once, silently, and only the owner's account is taken", async () => {
  const calls = [], r = registry(), got = [];
  r.add(wallet("Other", "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin", calls));
  assert.equal((await restore(async () => later(), r.subscribe, (s) => got.push(s))).owner, OWNER);
  await tick();
  assert.deepEqual(got, []);
  r.add(wallet("Owner", OWNER, calls));
  await tick();
  r.add(wallet("Late", OWNER, calls));
  await tick();
  assert.deepEqual(calls, [["Other", { silent: true }], ["Owner", { silent: true }]]);
  assert.equal(got.length, 1);
  assert.equal(got[0].wallet.name, "Owner");
  assert.equal(got[0].account.address, OWNER);
});

test("a wallet that refuses a silent connect leaves the page disconnected", async () => {
  const r = registry(), got = [];
  r.add({ name: "Locked", chains: [CHAIN], features: { "standard:connect": { connect: async () => { throw new Error("not trusted"); } } } });
  await restore(async () => later(), r.subscribe, (s) => got.push(s));
  await tick();
  assert.deepEqual(got, []);
});
