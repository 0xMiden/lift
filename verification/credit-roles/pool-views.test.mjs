// The lending pool at the desks, rendered by the production frontend against state fixtures.
// Build @lift/credit in frontends first. Run with
// node --test verification/credit-roles/pool-views.test.mjs.
import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { test } from "node:test";
import { offences } from "./banned-terms.mjs";

const visible = (html) => html.replace(/<[^>]+>/g, " ").replaceAll("&#x27;", "'").replace(/\s+/g, " ");

// One desk of the split layout, with a backend that answers `state`.
async function desk(t, name, state) {
  const backend = createServer((_, response) => {
    response.setHeader("Content-Type", "application/json");
    response.end(JSON.stringify(state));
  });
  backend.listen(0, "127.0.0.1");
  await once(backend, "listening");
  t.after(() => new Promise((resolve) => backend.close(resolve)));
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^(CREDIT_|PARTICIPANT_API_)/.test(key)));
  env.PARTICIPANT_API_URL = `http://127.0.0.1:${backend.address().port}`;
  env.CREDIT_DESK = name;
  const app = fork(new URL("../credit-web/serve-test-app.mjs", import.meta.url), [], {
    env,
    execArgv: [],
    stdio: ["ignore", "ignore", "pipe", "ipc"],
  });
  let output = "";
  app.stderr.on("data", (chunk) => { output = (output + chunk).slice(-4096); });
  const closed = new Promise((resolve) => app.once("close", resolve));
  t.after(async () => {
    app.kill();
    await closed;
  });
  let timer;
  const base = await new Promise((resolve, reject) => {
    timer = setTimeout(() => reject(new Error(`Next did not start:\n${output}`)), 15_000);
    app.once("message", resolve);
    app.once("error", reject);
    closed.then((code) => reject(new Error(`Next exited with code ${code}:\n${output}`)));
  }).finally(() => clearTimeout(timer));
  return async (view) => {
    const response = await fetch(`${base}/?view=${view}`, { signal: AbortSignal.timeout(15_000) });
    const markup = (await response.text()).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
    assert.equal(response.status, 200, output);
    return { markup, text: visible(markup) };
  };
}

const account = (digit) => "0x" + String(digit).repeat(30);
const loanId = "0x" + "ab".repeat(32);
const state = (role, view) => ({
  service: "credit-role", role, phase: "ready", error: null, block: 120, running: null, lastResult: null,
  results: [], roles: { [role]: view }, roleSync: { [role]: { block: 120, observed: true, error: null } },
  undelivered: 0, log: [],
});
const poolTerms = { account: account(9), balance: 200, term: 20, fee: 200, maxLoan: 900, block: 120, blockSeconds: 12 };
const loan = (extra) => ({
  id: loanId, principal: 1000, interestPercent: 5, interest: 50, repayment: 1050, creditor: account(2),
  status: "backend prose with a note in block 7", statusCode: "funded", stage: "open", holdsBond: true,
  actions: [], sale: null, ...extra,
});
const fund = (loans) => ({
  role: "creditor", account: account(2), balance: 800, availableBalance: "800", frozenAmount: "0", confiscatedAmount: "0",
  autoClaim: true, unclaimed: [], sync: { block: 120, observed: true, error: null }, pool: poolTerms, loans,
  actions: ["pay", "claim", "auto-claim", "manual-claim"].map((name) => ({ name, available: true })),
});
const clean = (text, what) => assert.deepEqual(offences(text), [], `${what} uses the ledger's words`);

test("the pool's desk shows its public state and has nothing to press", async (t) => {
  const deals = [
    { bond: "0x" + "c".repeat(64), depositor: account(2), depositorRole: "creditor", loan: 800, redemption: 816,
      deadline: 140, deadlinePassed: false, secondsLeft: 240, seen: 118, closed: null },
    { bond: "0x" + "d".repeat(64), depositor: account(3), depositorRole: "investor", loan: 500, redemption: 510,
      deadline: 110, deadlinePassed: true, secondsLeft: 0, seen: 90, closed: null },
  ];
  const closedDeals = [{ ...deals[0], bond: "0x" + "e".repeat(64), deadline: 80, deadlinePassed: false, closed: 70 }];
  const page = await desk(t, "pool", state("pool", {
    role: "pool", name: "Lending pool", account: account(9), stablecoin: account(7), collateral: account(1),
    balance: 200, term: 20, fee: 200, maxLoan: 900, block: 120, blockSeconds: 12, termSeconds: 240,
    deals, closedDeals, actions: [], loans: null, sync: { block: 120, observed: true, error: null },
  }));

  const business = await page("business");
  clean(business.text, "the pool desk's business view");
  for (const expected of [
    "Lending pool", "Available to lend", "200", "900 per CCB", "2% of the loan", "about 4 minutes",
    "no operator", "fixed rules that nobody can change", "FIDC 1 (first fund)", "816", "in about 4 minutes",
    "passed", "Anyone who pays gets it", "Only FIDC 1 (first fund) can redeem", "public",
    "Left the pool before its deadline",
  ]) {
    assert.ok(business.text.includes(expected), `the business view lacks "${expected}"`);
  }
  // nobody operates the pool: no step, no form, no payment
  for (const view of [business, await page("advanced")]) {
    assert.doesNotMatch(view.markup, /class="operation/);
    assert.doesNotMatch(view.markup, /name="\$action"/);
    assert.doesNotMatch(view.markup, /<input\b(?![^>]*type="hidden")/);
  }
  const advanced = await page("advanced");
  for (const expected of ["20 blocks", "200 basis points", "deadline block 140", "Collateral faucet", "Open deals"]) {
    assert.ok(advanced.text.includes(expected), `the advanced view lacks "${expected}"`);
  }
});

test("a fund borrows against a CCB after reading the pool's terms", async (t) => {
  const page = await desk(t, "fund", state("creditor", fund([loan({ actions: ["offer-sale", "pledge-bond"] })])));
  const business = await page("business");
  clean(business.text, "the fund's business view");
  assert.ok(business.text.includes("Borrow against the CCB"));
  // the form asks for the amount only, and defaults to 80 % of the principal
  const form = business.markup.match(/<form[^>]*>(?:(?!<\/form>)[\s\S])*value="pledge-bond"[\s\S]*?<\/form>/)?.[0];
  assert.ok(form, "missing the pledge form");
  const inputs = Array.from(form.matchAll(/<input\b[^>]*>/g), ([input]) => input).filter((input) => !/type="hidden"/.test(input));
  assert.equal(inputs.length, 1);
  assert.match(inputs[0], /name="amount"/);
  assert.match(inputs[0], /value="800"/);
  assert.match(inputs[0], /max="900"/);
  for (const expected of [
    "lends up to 900 against one CCB", "has 200 to lend", "2% of the loan", "pays back 816", "about 4 minutes",
    "no operator", "fixed rules that nobody can change", "publicly visible",
  ]) {
    assert.ok(visible(form).includes(expected), `the terms lack "${expected}"`);
  }
  const advanced = await page("advanced");
  assert.ok(advanced.text.includes("Borrow against the bond"));
  assert.ok(advanced.text.includes("20 blocks"));
});

test("a pledged CCB shows the loan, what redeems it and the deadline as time", async (t) => {
  const pledged = { state: "pledged", mine: true, loan: 800, redemption: 816, deadline: 140, deadlinePassed: false,
    secondsLeft: 240, loanToClaim: false, next: null };
  const cases = [
    [loan({ statusCode: "pledged", holdsBond: false, pool: pledged, actions: ["redeem-bond"] }),
      ["Pledged to the lending pool.", "Loan received", "800", "To redeem", "816", "Redeem by", "in about 4 minutes", "Redeem the CCB", "publicly visible"]],
    [loan({ statusCode: "pledged", holdsBond: false, pool: { ...pledged, deadlinePassed: true, secondsLeft: 0 } }),
      ["Redeem by", "passed", "whoever pays the amount to redeem now gets the CCB"]],
    [loan({ statusCode: "pool-held", holdsBond: false, pool: { ...pledged, mine: false, loan: null, deadlinePassed: true, secondsLeft: 0 }, actions: ["buy-from-pool"] }),
      ["Pledged by FIDC 2 (second fund)", "Price at the pool", "816", "Buy the CCB from the pool", "collects its repayment"]],
    [loan({ statusCode: "pledge-refused", holdsBond: false, pool: { state: "pledge-refused", mine: true, loan: 800,
      reasonCode: "account-blocked", reason: "backend prose", detail: "transaction failed in block 9 with a note", returnsAt: 131, returnsInSeconds: 132 } }),
      ["has not lent", "has blocked the lending pool", "comes back to this fund in about 2 minutes"]],
    [loan({ statusCode: "pool-paying", holdsBond: false, pool: { ...pledged, state: "paying", returnsAt: 135, returnsInSeconds: 180 } }),
      ["Payment sent to the lending pool", "hands the CCB over by itself"]],
  ];
  for (const [fixture, expected] of cases) {
    const page = await desk(t, "fund", state("creditor", fund([fixture])));
    const business = await page("business");
    clean(business.text, `the fund's business view (${fixture.statusCode})`);
    for (const text of expected) assert.ok(business.text.includes(text), `${fixture.statusCode} lacks "${text}"`);
    assert.ok(!business.text.includes("backend prose"));
  }
  // the advanced view names the blocks and the network's own error
  const page = await desk(t, "fund", state("creditor", fund([cases[3][0]])));
  const advanced = await page("advanced");
  assert.ok(advanced.text.includes("Block 131"));
  assert.ok(advanced.text.includes("transaction failed in block 9"));
});

test("the originator names the pool as holder and the issuer lists it", async (t) => {
  const bond = { state: "held", account: account(9), role: null, pool: true, block: 118 };
  const originator = await desk(t, "originator", state("originator", {
    role: "originator", account: account(1), nftFaucet: account(1), stablecoin: account(7),
    sync: { block: 120, observed: true, target: 120, error: null },
    loans: [loan({ statusCode: "pledged", stage: "issued", accepted: true, bondStatus: "issued", bond, borrower: account(4) })],
    unclaimed: [], autoClaim: null,
    actions: [{ name: "propose-loan", available: true }],
  }));
  const business = await originator("business");
  clean(business.text, "the originator's business view");
  assert.ok(business.text.includes("Lending pool, as security for a loan"));
  assert.ok(business.text.includes("The bond is pledged to the lending pool."));
  assert.ok((await originator("advanced")).text.includes("Lending pool"));

  const row = (role, extra) => ({
    role, account: account(role === "pool" ? 9 : 5), publicBalance: 200, blocked: false, frozen: 0, confiscated: 0,
    balance: 200, inTransit: 0, heldAmount: "200", inTransitAmount: "0", frozenAmount: "0", confiscatedAmount: "0",
    actions: ["block", "freeze"], ...extra,
  });
  const authority = await desk(t, "authority", state("authority", {
    role: "authority", account: account(6), faucet: account(7), supply: 400, supplyAmount: "400",
    customers: [row("holder"), row("pool", { blocked: true, actions: ["unblock"] })], others: [], pendingRemint: 0, minted: [],
    tracking: { decrypting: true, readFrom: 1, readThrough: 120, caughtUp: true, privateNotes: 3, opened: 3, notOurs: 0 },
    totals: { held: 400, inTransit: 0, inTransitUnnamed: 0, confiscated: 0, minted: 400, burned: 0, matchesSupply: true,
      heldAmount: "400", inTransitAmount: "0", inTransitUnnamedAmount: "0", confiscatedAmount: "0" },
    movements: [], loans: null, sync: { block: 120, observed: true, target: 120, error: null },
    actions: ["mint", "remint", "decrypt", "stop-decrypting"].map((name) => ({ name, available: true })),
  }));
  const treasury = await authority("business");
  clean(treasury.text, "the issuer's business view");
  assert.ok(treasury.text.includes("Lending pool"));
  assert.ok(treasury.text.includes("Adds up"));
  // the pool can be blocked and unblocked, and nothing is issued to it
  assert.match(treasury.markup, /name="target" value="pool"/);
  assert.doesNotMatch(treasury.markup, /<option[^>]*value="pool"/);
});
