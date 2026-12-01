import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

// Build @lift/credit in frontends first. Run with node --test verification/credit-web/transaction-views.test.mjs.
const frontends = new URL("../../frontends/", import.meta.url);
const require = createRequire(new URL("package.json", frontends));
const next = require("next");

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return `http://127.0.0.1:${server.address().port}`;
}

function visible(html) {
  return html.replace(/<[^>]+>/g, " ").replace(/\s+/g, " ");
}

test("the credit desks render the reported transaction history", async (t) => {
  const payment = { role: "creditor", action: "pay", label: "Send stablecoins", message: "Payment accepted by the fund.", outcome: "confirmed", startedAt: 1, finishedAt: 2 };
  const desk = {
    account: "0x" + "1".repeat(30), balance: 7, autoClaim: false, sync: { block: 42 }, loans: [], unclaimed: [],
    actions: ["pay", "claim", "auto-claim", "manual-claim"].map((name) => ({ name, available: true })),
  };
  const state = { service: "credit-demo", phase: "ready", roles: { creditor: desk }, running: null, results: [payment], log: [] };
  const backend = createServer((_request, response) => {
    response.setHeader("Content-Type", "application/json");
    response.end(JSON.stringify(state));
  });
  const apiUrl = await listen(backend);
  t.after(() => new Promise((resolve) => backend.close(resolve)));
  const old = Object.entries(process.env).filter(([key]) => /^(CREDIT_|PARTICIPANT_API_)/.test(key));
  for (const [key] of old) delete process.env[key];
  process.env.PARTICIPANT_API_URL = apiUrl;
  t.after(() => {
    delete process.env.PARTICIPANT_API_URL;
    Object.assign(process.env, Object.fromEntries(old));
  });

  const app = next({ dev: false, dir: fileURLToPath(new URL("apps/credit/", frontends)) });
  await app.prepare();
  t.after(() => app.close());
  const server = createServer(app.getRequestHandler());
  const base = await listen(server);
  t.after(() => new Promise((resolve) => server.close(resolve)));

  async function page(path = "/fund?view=advanced") {
    const response = await fetch(base + path);
    assert.equal(response.status, 200);
    const markup = (await response.text()).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
    const settlement = markup.match(/<span class="settled">([^<]*)<\/span>/)?.[1];
    return { markup, text: visible(markup), hasBadge: markup.includes('class="pill tx-shape '), settlement };
  }
  const legacy = await page();
  assert.match(legacy.text, /Payment accepted by the fund/);
  assert.equal(legacy.hasBadge, false, "older backend omitted the count");
  Object.assign(payment, { id: 8, code: "pay.confirmed", facts: {}, shape: {} });
  desk.transactions = [];
  assert.equal((await page()).hasBadge, false, "newer snapshot omitted the count");

  for (const [shape, expected] of [
    [{ transactions: 0, kinds: [] }, /No transaction/],
    [{ transactions: 0, kinds: [], rejected: 1 }, /nothing was submitted/i],
    [{ transactions: 1, kinds: ["own"] }, /1 transaction · atomic/],
    [{ transactions: 1, kinds: ["network"] }, /executed by the network/i],
    [{ transactions: 2, kinds: ["own", "network"], second: "network" }, /2 transactions/i],
  ]) {
    payment.shape = shape;
    assert.match((await page()).text, expected);
  }

  await t.test("a registry-only retry refers back to the earlier request", async () => {
    state.roles.originator = { loans: [], actions: [{ name: "propose-loan", available: true }], sync: { block: 42 } };
    for (const [action, role, path] of [
      ["issue-bond", "originator", "/originator?view=business"],
      ["accept-repayment", "creditor", "/fund?view=business"],
    ]) {
      state.results = [{ ...payment, role, action, code: action + ".confirmed", shape: { transactions: 1, kinds: ["network"] } }];
      const { text, settlement } = await page(path);
      assert.match(settlement, /earlier|previous|already/i, action);
      assert.doesNotMatch(settlement, /indivisible/i);
      assert.doesNotMatch(text, /Repayment collected, with interest\./);
    }
    state.results = [{ ...payment, action: "fund-loan", code: "fund-loan.confirmed", shape: { transactions: 1, kinds: ["own"] } }];
    assert.match((await page("/fund?view=business")).settlement, /single, indivisible operation/);
  });

  await t.test("a public desk shows network figures while the fund sees its own payment", async () => {
    state.system = { actions: [{ name: "reset", available: true }] };
    state.roles.network = { block: 42, stablecoinFaucet: { supply: 820 }, publicAccounts: [], privateAccounts: [] };
    state.results = [{ ...payment, facts: { actor: "creditor", target: "investor", amount: 43127 } }];
    const network = await page("/network?view=business");
    assert.match(network.text, /Stablecoin supply/);
    assert.match(network.text, /820/);
    assert.doesNotMatch(network.text, /43,127|Send a confidential payment/i);
    assert.match((await page("/fund?view=business")).text, /43,127 stablecoins/);
  });

  await t.test("transaction notes and vault changes keep every stablecoin unit", async () => {
    const asset = { asset: "token", faucet: "0xfaucet" };
    const lower = "9007199254740992";
    const higher = "9007199254740993";
    const vault = { ...asset, before: lower, after: higher };
    const record = {
      seq: 1, step: payment.id, kind: "own", id: "0xpayment", block: 42, inputs: [],
      account: { id: desk.account, details: "full", before: {}, after: {}, vault: [vault] },
      outputs: [{ id: "0xnote", noteType: "public", known: "full", assets: [{ ...asset, amount: higher }] }],
    };
    state.results = [payment];
    desk.transactions = [record];
    let { text } = await page();
    assert.match(text, /9,007,199,254,740,993 stablecoins/);
    assert.match(text, /stablecoins: 9,007,199,254,740,993 \(\+1\)/);
    Object.assign(vault, { before: higher, after: lower });
    assert.match((await page()).text, /stablecoins: 9,007,199,254,740,992 \([−-]1\)/);
    const facts = { actor: "creditor", target: "investor", amount: Number(higher), amountExact: higher };
    state.results = [{ ...payment, facts }];
    assert.match((await page("/fund?view=business")).text, /9,007,199,254,740,993 stablecoins sent/);
  });

  await t.test("a failed refresh preserves the last block and shows that the desk is stale", async () => {
    desk.sync = { block: 42, error: "The latest refresh is pending." };
    const business = await page("/fund?view=business");
    assert.doesNotMatch(business.text, /Up to date/i);
    assert.match(business.text, /out of date|stale|last (?:synced|updated)|catching up/i);
    const advanced = await page();
    assert.doesNotMatch(advanced.text, /Synced at block 42/i);
    assert.match(advanced.text, /last (?:synced|updated)[^.!]{0,40}42|42[^.!]{0,40}(?:stale|out of date)/i);
    desk.sync = { error: "Waiting for the first block." };
    const noBlock = await page();
    assert.match(noBlock.text, /Out of date/i);
    assert.doesNotMatch(noBlock.text, /block NaN/i);
    desk.sync = { block: 42 };
    assert.match((await page("/fund?view=business")).text, /Up to date/i);
  });

  await t.test("a rejected record distinguishes omitted inputs from an empty input list", async () => {
    state.results = [{ ...payment, code: "pay.rejected", outcome: "rejected", shape: { transactions: 0, rejected: 1, kinds: [] } }];
    const record = {
      seq: 1, step: payment.id, kind: "rejected", rejection: "Example declined before execution.",
      account: { id: desk.account, details: "full" }, inputs: [], outputs: [], omittedInputs: 2,
    };
    desk.transactions = [record];
    const card = async () => {
      const { markup } = await page();
      const summary = markup.match(/<p class="sr-only">([\s\S]*?)<\/p>/)?.[1];
      const inputs = markup.match(/class="tx-side tx-consumed"([\s\S]*?)class="tx-account"/)?.[1];
      return [summary, inputs].map((section) => visible(section));
    };
    for (const section of await card()) {
      assert.match(section, /2 input notes omitted/i);
      assert.doesNotMatch(section, /no note/i);
    }
    delete record.omittedInputs;
    for (const section of await card()) assert.match(section, /no note/i);
  });

  await t.test("message-only steps describe what the sender did", async () => {
    desk.transactions = [];
    state.results = [{ ...payment, action: "propose-loan", code: "propose-loan.confirmed", shape: { transactions: 0, messages: 1, kinds: [] } }];
    const business = await page("/fund?view=business");
    assert.match(business.settlement, /message/i);
    assert.doesNotMatch(business.settlement, /signed|encrypted/i);
    const advanced = await page();
    assert.match(advanced.text, /No transaction · 1 message/);
    assert.match(advanced.text, /outgoing messages for other desks/i);
    assert.doesNotMatch(advanced.text, /signed and encrypted|signed messages/i);
  });
});
