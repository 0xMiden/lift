import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { offences } from "../credit-roles/banned-terms.mjs";
import { stopDecryptingIfActive } from "./supervision.mjs";
import { collectionAndBurn, issuanceAndReceipt, readTimeline, timelineSince } from "./timeline.mjs";

// Build @lift/credit in frontends first. Run with node --test verification/credit-web/transaction-views.test.mjs.
async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return `http://127.0.0.1:${server.address().port}`;
}

function visible(html) {
  return html.replace(/<[^>]+>/g, " ").replaceAll("&#x27;", "'").replace(/\s+/g, " ");
}

async function serve(t, state, desk) {
  const backend = createServer((request, response) => {
    response.setHeader("Content-Type", "application/json");
    response.end(typeof state === "function" ? state(request.url) : JSON.stringify(state));
  });
  const apiUrl = await listen(backend);
  t.after(() => new Promise((resolve) => backend.close(resolve)));
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^(CREDIT_|PARTICIPANT_API_)/.test(key)));
  env.PARTICIPANT_API_URL = apiUrl;
  if (desk) env.CREDIT_DESK = desk;
  const app = fork(new URL("./serve-test-app.mjs", import.meta.url), [], {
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

  return async function page(path = "/fund?view=advanced") {
    const response = await fetch(base + path, { signal: AbortSignal.timeout(15_000) });
    const markup = (await response.text()).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
    assert.equal(response.status, 200, `${path}\n${output}`);
    const settlement = markup.match(/<span class="settled">([^<]*)<\/span>/)?.[1];
    const connection = visible(markup.match(/<span class="connection[^"]*">([\s\S]*?)<\/span>/)?.[1] ?? "").trim();
    const alerts = Array.from(markup.matchAll(/<div class="notice failed" role="alert">([\s\S]*?)<\/div>/g),
      ([, content]) => visible(content).trim());
    return { markup, text: visible(markup), hasBadge: markup.includes('class="pill tx-shape '), settlement, connection, alerts };
  };
}

function wallet() {
  return {
    account: "0x" + "1".repeat(30), balance: 7, autoClaim: false, sync: { block: 42 }, loans: [], unclaimed: [],
    actions: ["pay", "claim", "auto-claim", "manual-claim"].map((name) => ({ name, available: true })),
  };
}

// Put decimal text on the wire as an integer, without passing it through a Number.
const exact = "9007199254740993";
const grouped = "9,007,199,254,740,993";
const integer = (decimal) => "fixture-integer:" + decimal;
const exactState = (state) => () => JSON.stringify(state)
  .replace(/"fixture-integer:(-?\d+)"/g, "$1")
  .replace('"escapedBalance"', String.raw`"bal\u0061nce"`)
  .replace('"escapedAmount"', String.raw`"amou\u006et"`);

function section(markup, label) {
  const content = markup.match(new RegExp(`<section[^>]* aria-label="${label}"[^>]*>([\\s\\S]*?)</section>`))?.[1];
  assert.ok(content, `missing section ${label}`);
  return content;
}

function amountField(markup) {
  const input = markup.match(/<input\b[^>]*\bname="amount"[^>]*>/)?.[0];
  assert.ok(input, "missing payment amount field");
  return input.match(/\bvalue="([^"]*)"/)?.[1];
}

test("the browser walk requires both timeline events from the current loan in order", async (t) => {
  const require = createRequire(new URL("../../frontends/package.json", import.meta.url));
  const { parse } = require("next/dist/compiled/node-html-parser");
  const roles = {
    originator: { account: "0xscd" }, borrower: { account: "0xborrower" }, investor: { account: "0xfund" },
    network: { block: 42, stablecoinFaucet: {}, nftFaucet: {}, publicAccounts: [], privateAccounts: [] },
  };
  const loan = [
    ["originator", "issue-credit"], ["borrower", "take-loan"],
    ["investor", "accept-repayment"], ["originator", "burn-bond"],
  ];
  const [earlier, current, other] = ["a", "b", "c"].map(digit => "0x" + digit.repeat(64));
  const log = [...loan, ...loan].map(([role, label], step) => ({
    step, label, account: roles[role].account, kind: "transaction", block: 42, transaction: "0x" + String(step).repeat(64),
    loan: step < loan.length ? earlier : current,
  }));
  const page = await serve(t, {
    service: "credit-demo", phase: "ready", roles, log, results: [], messages: [], presets: [],
    system: { actions: [{ name: "reset", available: true }] },
  });
  const document = parse((await page("/network?view=advanced")).markup);
  const rows = await readTimeline(expression => runInNewContext(expression, { document }));
  assert.equal(rows.length, log.length);
  assert.deepEqual(Array.from(rows, row => row.loan), [...Array(4).fill(current), ...Array(4).fill(earlier)]);
  const [burn, collect, take, issue, ...previous] = rows;
  for (const [pattern, first, second, history] of [
    [issuanceAndReceipt, issue, take, previous],
    [collectionAndBurn, collect, burn, [take, issue, ...previous]],
  ]) {
    const matches = (...recent) => pattern.test(timelineSince([...recent, ...history], history[0].transaction, current));
    const another = row => ({ ...row, loan: other });
    assert.equal(matches(), false, "only the previous loan has the pair");
    assert.equal(matches(first), false, "the second event is missing");
    assert.equal(matches(second), false, "the first event is missing");
    assert.equal(matches(first, second), false, "the events are reversed");
    assert.equal(matches(second, first), true);
    // Two loans in the same period: one loan's event cannot stand in for the other's.
    assert.equal(matches(second, another(first)), false, "the first event is another loan's");
    assert.equal(matches(another(second), first), false, "the second event is another loan's");
    assert.equal(matches(another(second), another(first)), false, "the pair is another loan's");
    assert.equal(matches(another(second), second, another(first), first), true, "interleaved loans keep their own pair");
    assert.equal(matches(second, first.loan ? { ...first, loan: undefined } : first), false, "an event without a loan is not this loan's");
  }
  assert.equal(timelineSince(rows, "missing", current), "", "a lost checkpoint cannot match old events");
});

test("every desk polls for the transaction cards its layout uses", async (t) => {
  const deskRoles = {
    originator: "originator", fund: "creditor", investor: "investor", borrower: "borrower",
    authority: "authority", holder: "holder", recovery: "recovery",
  };
  const results = Object.values(deskRoles).map((role, index) => ({
    id: index + 1, code: "pay.confirmed", role, action: "pay", outcome: "confirmed",
    label: `Recorded payment for ${role}`, message: "Payment recorded.", startedAt: 1, finishedAt: 2,
    shape: { transactions: 1, kinds: ["own"] },
  }));
  const card = (step, account, id) => ({
    seq: step.id, step: step.id, id, kind: "own", block: 42, inputs: [], outputs: [],
    account: { id: account, details: "full", before: {}, after: {} },
  });
  const roles = Object.fromEntries(results.map((step) => {
    const view = step.role === "authority" ? authorityView() : wallet();
    if (step.role === "originator") view.actions.push({ name: "propose-loan", available: true });
    return [step.role, { ...view, transactions: [card(step, view.account, `0x${step.role}-card`)] }];
  }));
  roles.network = {
    block: 42, stablecoinFaucet: { supply: 820 }, nftFaucet: {}, publicAccounts: [], privateAccounts: [],
    transactions: results.map((step) => {
      const record = card(step, roles[step.role].account, `0xpublic-${step.role}-card`);
      record.account.details = "commitments";
      return record;
    }).reverse(),
  };
  const sharedDesks = Object.keys(deskRoles).filter((desk) => desk !== "recovery").concat("network");

  for (const desk of [undefined, ...Object.keys(deskRoles)]) {
    await t.test(desk ? `split ${desk}` : "shared", async (t) => {
      const own = deskRoles[desk];
      const state = {
        service: desk ? "credit-role" : "credit-demo", role: own, phase: "ready", log: [],
        roles: desk ? { [own]: roles[own] } : roles,
        results: desk ? results.filter((step) => step.role === own) : results,
        system: { actions: [{ name: "reset", available: true }] }, presets: [], messages: [],
      };
      const requests = [];
      let legacy = false;
      const page = await serve(t, (url) => {
        requests.push(url);
        if (legacy) return JSON.stringify(state);
        const history = new URLSearchParams(url.split("?")[1]).get("history");
        const selected = history === "holder-recovery" ? ["holder", "recovery"] : [history];
        const views = Object.fromEntries(Object.entries(state.roles).map(([role, view]) => {
          const { transactions, ...ordinary } = view;
          return [role, selected.includes(role) ? view : ordinary];
        }));
        return JSON.stringify({ ...state, roles: views });
      }, desk);

      const routes = desk ? [["/", own]] : [
        ["/", "none"],
        ...sharedDesks.map((name) => [`/${name}`, name === "holder" ? "holder-recovery" : deskRoles[name] ?? name]),
      ];
      for (const [route, advancedHistory] of routes) {
        for (const layout of ["business", "advanced"]) {
          const path = `${route}?view=${layout}`;
          const history = layout === "business" ? "none" : advancedHistory;
          const { markup, text } = await page(path);
          assert.deepEqual(requests.splice(0), [`/state?history=${history}`], path);
          if (history === "none") {
            assert.doesNotMatch(markup, /aria-label="Transactions"/, path);
            if (!desk && route === "/") assert.match(text, /Credit issuance demo/, path);
            else section(markup, "Overview");
            continue;
          }
          const cards = section(markup, "Transactions");
          const expected = history === "holder-recovery" ? ["holder", "recovery"] : [history];
          for (const [role, view] of Object.entries(roles)) {
            for (const record of view.transactions) {
              assert.equal(cards.includes(`title="${record.id}"`), expected.includes(role), path);
            }
          }
          assert.doesNotMatch(cards, /tx-atomic|tx-frame/, "a payment's card carries no atomic mark");
          assert.equal((cards.match(/class="pill tx-shape ready">1 transaction</g) ?? []).length,
            history === "network" ? results.length : expected.length, path);
        }
      }

      if (!desk) {
        legacy = true;
        const { markup } = await page("/fund?view=advanced");
        assert.deepEqual(requests, ["/state?history=creditor"]);
        assert.match(section(markup, "Transactions"), /title="0xcreditor-card"/);
      }
    });
  }
});

for (const desk of [undefined, "fund"]) {
  test(`exact wallet amounts on the ${desk ? "split fund" : "shared"} desks`, async (t) => {
    const creditor = {
      ...wallet(), balance: integer(exact), unclaimed: [{ note: "0xprivate-note", escapedAmount: integer(exact) }],
      loans: [{
        id: "loan-exact", stage: "open", status: 'Quoted "amount":9007199254740993 in C:\\desk.',
        principal: integer(exact), interestPercent: 5, interest: integer("9007199254740995"),
        repayment: integer("18014398509481988"), sale: { price: integer("9007199254740997"), selling: true },
        actions: ["offer-sale"],
      }],
    };
    const holder = { ...wallet(), account: "0x" + "3".repeat(30), balance: integer(exact) };
    const recovery = { ...wallet(), account: "0x" + "2".repeat(30), balance: integer("9007199254740995") };
    const network = {
      block: 42, stablecoinFaucet: { supply: integer(exact) }, nftFaucet: {},
      publicAccounts: [
        { role: "holder", account: holder.account, balance: holder.balance },
        { role: "recovery", account: recovery.account, balance: recovery.balance },
      ],
      privateAccounts: [{ role: "creditor", account: creditor.account, balance: integer("9007199254740997") }],
    };
    const state = {
      service: desk ? "credit-role" : "credit-demo", role: desk && "creditor", phase: "ready",
      roles: { creditor, holder, recovery, network }, system: { actions: [{ name: "reset", available: true }] },
      presets: [], messages: [],
    };
    const page = await serve(t, exactState(state), desk);
    for (const layout of ["business", "advanced"]) {
      const path = `${desk ? "/" : "/fund"}?view=${layout}`;
      const { markup } = await page(path);
      assert.match(visible(section(markup, "Overview")), /Stablecoin balance 9,007,199,254,740,993/);
      const payments = section(markup, "Payments outside a loan");
      assert.equal(amountField(payments), exact);
      assert.match(visible(payments), layout === "business"
        ? /1 payment, 9,007,199,254,740,993 stablecoins in all/
        : /not yet claimed: 9,007,199,254,740,993 \( 0xprivate-note \)/);
      const loans = section(markup, "Loans");
      assert.match(visible(loans), /Principal 9,007,199,254,740,993 Interest \( *5 *%\) 9,007,199,254,740,995 Repayment 18,014,398,509,481,988 Offered for 9,007,199,254,740,997/);
      assert.match(loans, /name="price"[^>]*value="9007199254740993"/);
      // the status is a pill's label, without its final period
      if (layout === "advanced") assert.ok(loans.includes("Quoted &quot;amount&quot;:9007199254740993 in C:\\desk<"));

      if (!desk) {
        const holderPage = await page(`/holder?view=${layout}`);
        const overview = visible(section(holderPage.markup, "Overview"));
        assert.match(overview, /Company B's stablecoin balance 9,007,199,254,740,993/);
        assert.match(overview, /Recovery balance 9,007,199,254,740,995/);
        const networkPage = await page(`/network?view=${layout}`);
        const publicFigures = visible(section(networkPage.markup, "Overview"));
        assert.match(publicFigures, /Stablecoin supply 9,007,199,254,740,993/);
        assert.match(publicFigures, /Company B \(account holder\) balance 9,007,199,254,740,993/);
        assert.match(publicFigures, /Recovery account \(forced transfer\) balance 9,007,199,254,740,995/);
        if (layout === "business") {
          assert.doesNotMatch(networkPage.text, /9,007,199,254,740,997|0xprivate-note|Send a confidential payment/i);
        }
      }
    }

    creditor.unclaimed = [{ note: "0xfirst", amount: 9007199254740991 }, { note: "0xsecond", amount: 2 }];
    const sum = await page(`${desk ? "/" : "/fund"}?view=business`);
    assert.match(visible(section(sum.markup, "Payments outside a loan")), /2 payments, 9,007,199,254,740,993 stablecoins in all/);

    delete creditor.balance;
    for (const [balance, available, displayed, value] of [
      [integer("9007199254740997"), exact, "9,007,199,254,740,997", exact],
      [integer("9007199254740997"), integer(exact), "9,007,199,254,740,997", exact],
      [7, undefined, "7", "7"],
      [0, undefined, "0", ""],
      [7, 0, "7", ""],
      [7, "0", "7", ""],
      [7, null, "7", ""],
      [null, undefined, "—", ""],
      [undefined, undefined, "—", ""],
    ]) {
      Object.assign(creditor, { escapedBalance: balance, availableBalance: available });
      for (const layout of ["business", "advanced"]) {
        const { markup } = await page(`${desk ? "/" : "/fund"}?view=${layout}`);
        assert.ok(visible(section(markup, "Overview")).includes(`Stablecoin balance ${displayed} `), layout);
        assert.equal(amountField(section(markup, "Payments outside a loan")), value, `${layout}: ${balance}, ${available}`);
      }
    }
  });
}

test("the shared credit desks render transaction history and sync status", async (t) => {
  const payment = { role: "creditor", action: "pay", label: "Send stablecoins", message: "Payment accepted by the fund.", outcome: "confirmed", startedAt: 1, finishedAt: 2 };
  const desk = wallet();
  const state = { service: "credit-demo", phase: "ready", roles: { creditor: desk }, running: null, results: [payment], log: [] };
  const page = await serve(t, state);
  const legacy = await page();
  assert.match(legacy.text, /Payment accepted by the fund/);
  assert.equal(legacy.hasBadge, false, "older backend omitted the count");
  Object.assign(payment, { id: 8, code: "pay.confirmed", facts: {}, shape: {} });
  desk.transactions = [];
  assert.equal((await page()).hasBadge, false, "newer snapshot omitted the count");

  for (const [shape, expected] of [
    [{ transactions: 0, kinds: [] }, /No transaction/],
    [{ transactions: 0, kinds: [], rejected: 1 }, /nothing was submitted/i],
    [{ transactions: 1, kinds: ["own"] }, /1 transaction(?! · atomic)/],
    [{ transactions: 1, kinds: ["network"] }, /executed by the network/i],
    [{ transactions: 2, kinds: ["own", "network"], second: "network" }, /2 transactions/i],
  ]) {
    payment.shape = shape;
    assert.match((await page()).text, expected);
  }

  await t.test("SCD's signed issuance delivers the bond and principal together", async () => {
    state.roles.originator = { loans: [], actions: [{ name: "propose-loan", available: true }], sync: { block: 42 } };
    state.results = [{ ...payment, role: "originator", action: "issue-bond", code: "issue-bond.confirmed", shape: { transactions: 1, kinds: ["own"] } }];
    assert.match((await page("/originator?view=advanced")).text, /1 transaction · atomic/, "only issuance, purchase and collection are marked atomic");
    const issued = await page("/originator?view=business");
    assert.match(issued.settlement, /Bond and principal were delivered in one operation/);
    assert.deepEqual(offences(issued.text), []);
    state.results = [{ ...payment, action: "fund-loan", code: "fund-loan.confirmed", shape: { transactions: 1, kinds: ["own"] } }];
    assert.match((await page("/fund?view=business")).text, /Principal reserved by the fund/);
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

  await t.test("the index and network report public freshness independently of the participant", async () => {
    const privateError = "Private participant refresh marker";
    desk.sync = { block: 42, error: privateError };
    const network = {
      block: 42, stablecoinFaucet: { account: "0xfaucet", supply: 820 },
      nftFaucet: { account: "0xbond" }, publicAccounts: [], privateAccounts: [],
    };
    state.roles.network = network;
    state.messages = [];
    state.presets = [];
    state.results = [];
    state.log = [{ step: 7, label: "creditor-pays", kind: "network", scope: "public", block: 38, account: desk.account }];

    for (const [sync, business, advanced, stale, tip] of [
      [undefined, "Connected · freshness unverified", "Connected · freshness unverified · last reported block 42", false, /Last reported chain tip 42/],
      [{ block: 42, observed: true, error: "The node could not be reached." }, "Out of date", "Out of date · last updated at block 42", true, /Last known chain tip 42/],
      [{ block: 43, observed: true, error: null }, "Up to date", "Synced at block 43", false, /Chain tip 43/],
      [{ block: 0, observed: false, error: "The node could not be reached." }, "Out of date", "Out of date", true, /Chain tip —/],
    ]) {
      network.sync = sync;
      network.block = sync?.block ?? 42;
      for (const route of ["/", "/network"]) {
        for (const [layout, connection] of [["business", business], ["advanced", advanced]]) {
          const path = `${route}?view=${layout}`;
          const report = await page(path);
          assert.equal(report.connection, connection, path);
          assert.equal(report.alerts.length, stale ? 1 : 0, path);
          assert.doesNotMatch(report.text, /Private participant refresh marker/);
          if (route === "/network") {
            assert.match(report.text, /Stablecoin supply 820/);
            if (layout === "advanced") {
              assert.match(report.text, tip);
              assert.match(report.text, /Timeline.*FIDC 1 \(first fund\): pays.*Block 38/);
            }
          }
        }
      }
      if (sync?.observed && !sync.error) {
        const participant = await page();
        assert.equal(participant.connection, "Out of date · last updated at block 42");
        assert.deepEqual(participant.alerts, [`This desk could not sync with the chain. ${privateError}`]);
        assert.equal((await page("/fund?view=business")).connection, "Out of date");
      }
    }
  });

  await t.test("participant pages show their first refresh failure before a wallet is available", async () => {
    for (const role of ["originator", "investor", "borrower"]) {
      state.roles[role] = null;
      state.roleSync = { [role]: { block: 0, observed: false, error: "Wallet refresh failed." } };
      for (const layout of ["business", "advanced"]) {
        const first = await page(`/${role}?view=${layout}`);
        assert.equal(first.connection, "Out of date");
        assert.equal(first.alerts.length, 1);
        assert.doesNotMatch(first.alerts[0], /block \d+/i);
      }
    }
  });

  await t.test("either half of the shared holder desk can recover independently", async () => {
    const roleViews = {
      holder: { ...wallet(), balance: 13, sync: { block: 42, observed: true } },
      recovery: { ...wallet(), balance: 19, sync: { block: 42, observed: true } },
    };
    for (const [available, missing] of [["holder", "recovery"], ["recovery", "holder"]]) {
      state.roles[available] = roleViews[available];
      state.roles[missing] = null;
      state.roleSync = { [missing]: { block: 0, observed: false, error: "Wallet refresh failed." } };
      for (const layout of ["business", "advanced"]) {
        const path = `/holder?view=${layout}`;
        const titles = {
          holder: layout === "business" ? "Company B's payments" : "Company B's wallet",
          recovery: layout === "business" ? "Recovery account's payments" : "Recovery account's wallet",
        };
        const partial = await page(path);
        assert.equal(partial.connection, "Out of date");
        assert.equal(partial.alerts.length, 1);
        assert.doesNotMatch(partial.alerts[0], /block \d+/i);
        const balance = available === "holder" ? /Company B's stablecoin balance 13/ : /Recovery balance 19/;
        assert.match(partial.text, balance);
        assert.ok(partial.text.includes(titles[available]));
        assert.ok(!partial.text.includes(titles[missing]));
        assert.match(partial.markup, new RegExp(`name="actor" value="${available}"`));
      }

      state.roles[missing] = roleViews[missing];
      state.roleSync[missing] = roleViews[missing].sync;
      for (const layout of ["business", "advanced"]) {
        const recovered = await page(`/holder?view=${layout}`);
        assert.equal(recovered.connection, layout === "business" ? "Up to date" : "Synced at block 42");
        assert.deepEqual(recovered.alerts, []);
        assert.match(recovered.text, /Company B's stablecoin balance 13.*Recovery balance 19/);
        assert.match(recovered.markup, /name="actor" value="holder"/);
        assert.match(recovered.markup, /name="actor" value="recovery"/);
      }
    }
  });
});

function authorityView() {
  return {
    account: "0xissuer", faucet: "0xfaucet", supply: 0, pendingRemint: 0,
    customers: [], others: [], minted: [], movements: [], tracking: { readFrom: 0, readThrough: 0, privateNotes: 0 },
    actions: ["mint", "remint", "decrypt", "stop-decrypting"].map((name) => ({ name, available: true })),
  };
}

test("the advanced authority walk stops only when the Accounts form offers it", async (t) => {
  const require = createRequire(new URL("../../frontends/package.json", import.meta.url));
  const { parse } = require("next/dist/compiled/node-html-parser");
  for (const desk of [undefined, "authority"]) {
    await t.test(desk ? "split authority" : "shared authority", async (t) => {
      const authority = authorityView();
      const sync = { block: 1000, observed: true, target: 3030, error: null };
      Object.assign(authority.tracking, { readFrom: 1, readThrough: sync.block, caughtUp: false, opened: 0, notOurs: 0 });
      const state = {
        service: desk ? "credit-role" : "credit-demo", role: desk, phase: "ready",
        roles: { authority }, roleSync: { authority: sync },
      };
      const page = await serve(t, state, desk);
      const stop = authority.actions.find(({ name }) => name === "stop-decrypting");
      for (const [decrypting, disabled] of [[false, false], [true, false], [true, true]]) {
        authority.tracking.decrypting = decrypting;
        Object.assign(stop, { available: !disabled, reason: disabled ? "A step is running." : null });
        const { markup, connection } = await page(`${desk ? "/" : "/authority"}?view=advanced`);
        assert.equal(connection, "Catching up · through block 1,000 of 3,030");

        const document = parse(markup);
        const accounts = document.querySelector('section[aria-label="Accounts"]');
        assert.ok(accounts);
        const controls = accounts.querySelectorAll('form input[type="hidden"][name="$action"]')
          .filter((input) => ["decrypt", "stop-decrypting"].includes(input.getAttribute("value")));
        assert.deepEqual(controls.map((input) => input.getAttribute("value")), [decrypting ? "stop-decrypting" : "decrypt"]);
        const button = controls[0].closest("form").querySelector("button");
        assert.equal(button.textContent.trim(), decrypting ? "Stop decrypting" : "Decrypt everything");
        assert.equal(button.hasAttribute("disabled"), disabled);

        const presses = [];
        await stopDecryptingIfActive((expression) => runInNewContext(expression, { document }),
          (label) => presses.push(label));
        assert.deepEqual(presses, decrypting ? ["Stop decrypting"] : []);
      }
    });
  }
});

for (const desk of [undefined, "authority"]) {
  test(`exact treasury amounts on the ${desk ? "split" : "shared"} authority desk`, async (t) => {
    const customer = {
      role: "holder", account: "0xholder", balance: null, publicBalance: integer(exact),
      inTransit: integer("9007199254740995"), frozen: 2, confiscated: 1, actions: [],
    };
    const other = {
      account: "0xother", balance: integer("-" + exact), inTransit: 0,
      frozen: integer("9007199254740995"), confiscated: integer("9007199254740997"),
    };
    const totals = {
      held: integer("-" + exact), inTransit: integer("18014398509481987"),
      inTransitUnnamed: integer("9007199254740997"), confiscated: 1, matchesSupply: true,
    };
    const authority = {
      ...authorityView(), supply: integer(exact), pendingRemint: integer(exact), customers: [customer], others: [other], totals,
      sync: { block: 42, observed: true },
      tracking: { decrypting: true, caughtUp: true, readFrom: 1, readThrough: 42, privateNotes: 2, opened: 1, notOurs: 1 },
      minted: [{ account: customer.account, note: "0xmint", amount: integer("9007199254740995"), block: 41 }],
      movements: [{
        note: "0xmove", kind: "payment", amount: integer("9007199254740997"), minted: true, burned: false,
        from: "0xfaucet", to: customer.account, private: true, block: 42,
      }],
    };
    const state = {
      service: desk ? "credit-role" : "credit-demo", role: desk, phase: "ready", roles: { authority },
    };
    const page = await serve(t, exactState(state), desk);
    async function checkTreasury() {
      for (const layout of ["business", "advanced"]) {
        const { markup } = await page(`${desk ? "/" : "/authority"}?view=${layout}`);
        const overview = visible(section(markup, "Overview"));
        assert.ok(overview.includes(`Stablecoins in circulation ${grouped} `));
        assert.match(overview, /Confiscated, not re-(issued|minted) 9,007,199,254,740,993/);
        const accounts = visible(section(markup, "Accounts"));
        assert.match(accounts, /9,007,199,254,740,993 \(public account\) 9,007,199,254,740,995 2 1 9,007,199,254,740,990/);
        assert.match(accounts, /-9,007,199,254,740,993 0 9,007,199,254,740,995 9,007,199,254,740,997 0/);
        assert.match(accounts, /In (?:payments to recipients|notes to accounts) the issuer cannot name 9,007,199,254,740,997/);
        assert.match(accounts, /Balances -9,007,199,254,740,993 \+ in transit 18,014,398,509,481,987 − confiscated 1 = 9,007,199,254,740,993/);
        const issuance = visible(section(markup, "Issuance"));
        assert.match(issuance, /Re-(issue|mint) 9,007,199,254,740,993 to the recovery account/);
        assert.match(issuance, /(Issued|Minted) so far: 9,007,199,254,740,995 to Company B/);
        const movements = visible(section(markup, "Movements"));
        assert.match(movements, /(Issued|Minted) 9,007,199,254,740,997 for Company B/);
      }
    }

    await checkTreasury();
    Object.assign(authority, { supply: 0, supplyAmount: exact });
    Object.assign(customer, { publicBalance: 0, heldAmount: exact, inTransit: 0, inTransitAmount: "9007199254740995" });
    Object.assign(other, {
      balance: 0, heldAmount: "-" + exact, frozen: 0, frozenAmount: "9007199254740995",
      confiscated: 0, confiscatedAmount: "9007199254740997",
    });
    Object.assign(totals, {
      held: 0, heldAmount: "-" + exact, inTransit: 0, inTransitAmount: "18014398509481987",
      inTransitUnnamed: 0, inTransitUnnamedAmount: "9007199254740997", confiscated: 0, confiscatedAmount: "1",
    });
    await checkTreasury();
  });
}

test("the split authority distinguishes first failure, genesis and retained observations", async (t) => {
  const authority = authorityView();
  const state = { service: "credit-role", role: "authority", phase: "ready", roles: { authority } };
  const page = await serve(t, state, "authority");
  const error = "Authority refresh failed.";
  for (const [sync, block] of [
    [{ block: 0, error }, null],
    [{ block: 0, observed: false, error }, null],
    [{ block: 0, error: null }, 0],
    [{ block: 0, observed: true, error: null }, 0],
    [{ block: 0, observed: true, error }, 0],
    [{ block: 17, observed: true, error }, 17],
  ]) {
    authority.sync = sync;
    state.block = sync.block;
    if (sync.observed === undefined) delete state.roleSync;
    else state.roleSync = { authority: sync };
    for (const layout of ["business", "advanced"]) {
      const { connection, alerts } = await page(`/?view=${layout}`);
      if (sync.error) {
        assert.equal(connection, layout === "business" || block == null ? "Out of date" : `Out of date · last updated at block ${block}`);
        assert.equal(alerts.length, 1);
        if (layout === "advanced") {
          assert.match(alerts[0], /Authority refresh failed/);
          assert.doesNotMatch(alerts[0], /block \d+/i);
        }
      } else {
        assert.equal(connection, layout === "business" ? "Up to date" : `Synced at block ${block}`);
        assert.deepEqual(alerts, []);
      }
    }
  }
});

for (const desk of [undefined, "authority", "originator"]) {
  test(`scan progress on the ${desk ? `split ${desk}` : "shared"} desks`, async (t) => {
    const authority = authorityView();
    const originator = { account: "0xoriginator", loans: [], actions: [{ name: "propose-loan", available: true }] };
    const network = {
      block: 3030, sync: { block: 3030, observed: true, error: null },
      stablecoinFaucet: { account: "0xfaucet", supply: 0 }, nftFaucet: { account: "0xbond" },
      publicAccounts: [], privateAccounts: [],
    };
    const state = {
      service: desk ? "credit-role" : "credit-demo", role: desk, phase: "ready",
      roles: { authority, originator, network },
      results: [], messages: [], presets: [], system: { actions: [{ name: "reset", available: true }] },
    };
    const page = await serve(t, state, desk);
    const error = "Private scanner diagnostic.";
    const first = { block: 0, observed: false, error };
    const genesis = { block: 0, observed: true, target: 0, error: null };
    const partial = { block: 1000, observed: true, target: 3030, error: null };
    const complete = { block: 3030, observed: true, target: 3030, error: null };

    for (const role of desk ? [desk] : ["authority", "originator"]) {
      const path = desk ? "/" : `/${role}`;
      const assertLayouts = async (sync, business, advanced, { legacy = false } = {}) => {
        state.roleSync = legacy ? undefined : { [role]: sync };
        state.roles[role].sync = sync;
        if (role === "authority" && sync.target !== undefined) {
          Object.assign(authority.tracking, { readThrough: sync.block, caughtUp: sync.observed && sync.block >= sync.target });
        }
        for (const [layout, connection] of [["business", business], ["advanced", advanced]]) {
          const report = await page(`${path}?view=${layout}`);
          assert.equal(report.connection, connection, `${role} ${layout}`);
          if (layout === "business") {
            assert.deepEqual(offences(report.connection), []);
            assert.doesNotMatch(report.connection, /\d/);
          }
          assert.equal(report.alerts.length, sync.error ? 1 : 0);
          if (sync.error) {
            assert.doesNotMatch(report.alerts[0], /block [\d,]+/i);
            if (layout === "advanced") assert.match(report.alerts[0], /Private scanner diagnostic/);
          }
          if (sync.observed === false && role === "authority" && layout === "advanced") {
            assert.match(report.text, /Waiting to read the first block/);
          }
        }
      };

      const assertPublicTip = async () => {
        if (desk) return;
        for (const path of ["/", "/network"]) {
          const business = await page(`${path}?view=business`);
          const advanced = await page(`${path}?view=advanced`);
          assert.equal(business.connection, "Up to date");
          assert.equal(advanced.connection, "Synced at block 3,030");
          for (const report of [business, advanced]) {
            assert.deepEqual(report.alerts, []);
            assert.doesNotMatch(report.text, /Private scanner diagnostic/);
          }
        }
      };

      await assertLayouts(first, "Out of date", "Out of date");
      if (role === "authority") {
        authority.tracking.decrypting = true;
        await assertLayouts(first, "Out of date", "Out of date");
        authority.tracking.decrypting = false;
      }
      await assertLayouts({ ...first, error: null }, "Connected", "Connected");
      await assertLayouts({ ...first, target: 3030, error: null }, "Catching up", "Catching up · target block 3,030");
      await assertLayouts(genesis, "Up to date", "Synced at block 0");
      await assertLayouts(partial, "Catching up", "Catching up · through block 1,000 of 3,030");
      await assertPublicTip();
      await assertLayouts({ ...partial, error }, "Out of date", "Out of date · through block 1,000 of 3,030");
      await assertPublicTip();
      await assertLayouts(complete, "Up to date", "Synced at block 3,030");
      await assertLayouts({ ...complete, error }, "Out of date", "Out of date · through block 3,030");

      const legacy = { block: 3030, observed: true, error: null };
      const legacyOptions = { legacy: true };
      if (role === "authority") {
        Object.assign(authority.tracking, { readFrom: 1, readThrough: 1000, caughtUp: false });
        await assertLayouts(legacy, "Catching up", "Catching up · through block 1,000 of 3,030", legacyOptions);
        await assertLayouts({ ...legacy, error }, "Out of date", "Out of date · through block 1,000 of 3,030", legacyOptions);
        await assertLayouts(first, "Out of date", "Out of date", legacyOptions);
        Object.assign(authority.tracking, { readThrough: 3030, caughtUp: true });
        await assertLayouts(legacy, "Up to date", "Synced at block 3,030", legacyOptions);
      } else {
        const reports = {
          business: "Connected · freshness unverified",
          advanced: "Connected · freshness unverified · last reported block 3,030",
        };
        await assertLayouts({ block: 3030 }, reports.business, reports.advanced, legacyOptions);
        await assertLayouts({ ...legacy, error }, "Out of date", "Out of date · last reported block 3,030", legacyOptions);
        if (desk) {
          delete originator.sync;
          state.block = 3030;
          for (const layout of ["business", "advanced"]) {
            assert.equal((await page(`/?view=${layout}`)).connection, reports[layout]);
          }
        }
      }
    }
  });
}

for (const [desk, role] of [["fund", "creditor"], ["holder", "holder"]]) {
  test(`the split ${desk} renders before its first account refresh and after recovery`, async (t) => {
    const state = { service: "credit-role", role, phase: "ready", block: 0, roles: { [role]: null } };
    const page = await serve(t, state, desk);
    for (const layout of ["business", "advanced"]) {
      const path = `/?view=${layout}`;
      assert.equal((await page(path)).connection, "Connected", "legacy null party");
      delete state.roles[role];
      assert.equal((await page(path)).connection, "Connected", "legacy missing party");
      state.roles[role] = null;
    }
    state.roleSync = { [role]: { block: 0, observed: false, error: "Wallet refresh failed." } };
    for (const layout of ["business", "advanced"]) {
      const first = await page(`/?view=${layout}`);
      assert.equal(first.connection, "Out of date");
      assert.equal(first.alerts.length, 1);
      assert.doesNotMatch(first.alerts[0], /block \d+/i);
      assert.doesNotMatch(first.text, /Stablecoin balance/);
      if (layout === "advanced") assert.match(first.alerts[0], /Wallet refresh failed/);
    }
    state.block = 19;
    state.roleSync[role] = { block: 19, observed: true, error: null };
    state.roles[role] = { ...wallet(), sync: state.roleSync[role] };
    for (const layout of ["business", "advanced"]) {
      const recovered = await page(`/?view=${layout}`);
      assert.equal(recovered.connection, layout === "business" ? "Up to date" : "Synced at block 19");
      assert.deepEqual(recovered.alerts, []);
      assert.match(recovered.text, /Stablecoin balance 7/);
      assert.match(recovered.markup, /name="\$action" value="pay"/);
    }
  });
}

// THE LENDING POOL AT THE DESKS
// ================================================================================================

const poolAccount = "0x" + "9".repeat(30);
const fundAccount = "0x" + "2".repeat(30);
const roleState = (role, view) => ({
  service: "credit-role", role, phase: "ready", error: null, block: 120, running: null, lastResult: null, results: [],
  roles: { [role]: { role, sync: { block: 120, observed: true, error: null }, ...view } },
  roleSync: { [role]: { block: 120, observed: true, error: null } }, undelivered: 0, log: [],
});
const pooledLoan = (index, extra) => ({
  id: `0x${String(index).repeat(64)}`, principal: 1000, interestPercent: 5, interest: 50, repayment: 1050, creditor: fundAccount,
  status: "backend prose with a note in block 7", statusCode: "funded", stage: "open", holdsBond: false, actions: [], sale: null, ...extra,
});
// Both views of a desk, with the business view read against the banned words.
async function bothViews(t, desk, role, view) {
  const page = await serve(t, roleState(role, view), desk);
  const [business, advanced] = [await page("/?view=business"), await page("/?view=advanced")];
  assert.deepEqual(offences(business.text), [], `the ${desk} desk's business view uses the ledger's words`);
  assert.ok(!business.text.includes("backend prose"));
  return { business, advanced };
}
const shows = (text, expected, what) => {
  for (const words of expected) assert.ok(text.includes(words), `${what} lacks "${words}"`);
};

test("only the SCD sees the seizure destination, decision history and confirmation", async (t) => {
  const token = "0x" + "f".repeat(64);
  const loan = pooledLoan(3, {
    stage: "issued", statusCode: "bond-frozen", bondStatus: "issued", bondFrozen: true,
    bond: { state: "held", role: "creditor", account: fundAccount },
    bondOrders: [{ action: "freeze-bond", block: 91, token }], seizeAfter: 111,
    actions: ["unfreeze-bond", "seize-bond"],
  });
  const scd = await bothViews(t, "originator", "originator", {
    account: "0x" + "1".repeat(30), loans: [loan], actions: [{ name: "propose-loan", available: true }],
  });
  for (const { markup, text } of [scd.business, scd.advanced]) {
    shows(text, ["Unfreeze CCB", "Seize and replace CCB", "FIDC 2 (second fund)", "I confirm permanent seizure"], "SCD");
    const box = markup.match(/<input[^>]*type="checkbox"[^>]*>/)?.[0];
    assert.ok(box?.includes('name="target"') && box.includes('value="investor"') && box.includes("required"));
    assert.doesNotMatch(box, /checked/);
    assert.match(markup, /name="decision" value="2"/);
  }
  shows(scd.advanced.text, ["Freeze CCB · block 91", token], "decision history");
  assert.ok(!scd.business.text.includes(token));

  // The same frozen CCB on the other desks, even if a backend sent SCD's history with it.
  const seen = { ...loan, stage: "open", actions: [] };
  const holder = {
    balance: 800, availableBalance: "800", frozenAmount: "0", confiscatedAmount: "0", autoClaim: false, unclaimed: [],
    actions: ["pay", "claim", "auto-claim", "manual-claim"].map((name) => ({ name, available: true })),
  };
  for (const [desk, role, view] of [
    ["borrower", "borrower", { ...holder, account: "0x" + "4".repeat(30), loans: [{ ...seen, repaymentPending: true }] }],
    ["fund", "creditor", { ...holder, account: fundAccount, loans: [{ ...seen, holdsBond: true }] }],
    ["investor", "investor", { ...holder, account: "0x" + "5".repeat(30), loans: [seen] }],
  ]) {
    const other = await bothViews(t, desk, role, view);
    for (const [name, { markup, text }] of Object.entries(other)) {
      const what = `the ${desk} desk's ${name} view`;
      assert.match(text, /In progress 1/, `${what} lacks the loan`);
      for (const words of ["Unfreeze CCB", "Seize and replace CCB", "I confirm permanent seizure", "Freeze CCB · block 91", token, "block 111"]) {
        assert.ok(!text.includes(words), `${what} shows "${words}"`);
      }
      assert.doesNotMatch(markup, /name="decision"|name="target" value="(creditor|investor)"|type="checkbox"[^>]*name="target"/, what);
    }
  }
});

test("a replacement names the receiving fund without announcing a second principal", async (t) => {
  const replacement = pooledLoan(4, {
    stage: "issued", statusCode: "replacement-issued", status: "Replacement CCB issued.",
    bondStatus: "issued", bondGeneration: 1, bond: {
      state: "awaiting-claim", toRole: "investor", toAccount: "0x" + "5".repeat(30),
    },
  });
  const scd = await bothViews(t, "originator", "originator", {
    account: "0x" + "1".repeat(30), loans: [replacement], actions: [{ name: "propose-loan", available: true }],
  });
  for (const { text } of [scd.business, scd.advanced]) {
    shows(text, ["Replacement CCB issued", "Ready for FIDC 2 (second fund) to claim"], "replacement");
    assert.doesNotMatch(text, /Bond and principal (delivered|issued)/);
  }
  shows(scd.advanced.text, ["Original fund account"], "financing");
});

test("the fund sees why a restriction stopped a transfer already in progress", async (t) => {
  const state = roleState("creditor", wallet());
  state.results = [{
    id: 8, role: "creditor", action: "accept-repayment", code: "accept-repayment.rejected",
    outcome: "rejected", facts: { rejectionCode: "ccb-restricted" },
    shape: { transactions: 0, rejected: 1, kinds: [] },
  }];
  const page = await serve(t, state, "fund");
  const { text } = await page("/?view=business");
  shows(text, ["SCD has frozen or replaced this CCB. Nothing was sent."], "rejected collection");
  assert.deepEqual(offences(text), []);
});

test("a borrower distinguishes a pending payment from recovery after seizure", async (t) => {
  const borrower = await bothViews(t, "borrower", "borrower", {
    account: "0x" + "4".repeat(30), balance: 0, unclaimed: [], autoClaim: true,
    actions: ["manual-claim", "claim", "pay"].map((name) => ({ name, available: true })),
    loans: [
      pooledLoan(1, { statusCode: "repayment-pending", repaymentPending: true }),
      pooledLoan(2, { statusCode: "reclaim-repayment", repaymentPending: true, bondGeneration: 1,
        reclaimAt: 103, actions: ["reclaim-repayment"] }),
    ],
  });
  shows(borrower.business.text, ["Payment sent · awaiting collection", "Recover repayment", "previous CCB"], "borrower");
  shows(borrower.advanced.text, ["Recovery starts at block 103", "Recover repayment"], "borrower");
  for (const { markup } of [borrower.business, borrower.advanced]) {
    assert.doesNotMatch(markup, /value="(repay|seize-bond|freeze-bond)"/);
  }
});

test("the pool's desk shows its public state and has nothing to press", async (t) => {
  const deal = { bond: "0x" + "c".repeat(64), depositor: fundAccount, depositorRole: "creditor", loan: 800, redemption: 816,
    deadline: 140, deadlinePassed: false, secondsLeft: 240 };
  const { business, advanced } = await bothViews(t, "pool", "pool", {
    name: "Lending pool", account: poolAccount, stablecoin: "0x" + "7".repeat(30), collateral: "0x" + "1".repeat(30),
    balance: 200, term: 20, fee: 200, maxLoan: 900, block: 120, blockSeconds: 12, termSeconds: 240, actions: [], loans: null,
    deals: [deal, { ...deal, bond: "0x" + "d".repeat(64), depositorRole: "investor", deadline: 110, deadlinePassed: true, secondsLeft: 0 }],
  });
  shows(business.text, ["Available to lend", "200", "900 per CCB", "2% of the loan", "about 4 minutes", "no operator",
    "fixed rules that nobody can change", "816", "in about 4 minutes", "Only FIDC 1 (first fund) can redeem", "passed",
    "Anyone who pays gets it", "public"], "the business view");
  shows(advanced.text, ["20 blocks", "200 basis points", "deadline block 140", "Collateral faucet", "Open deals"], "the advanced view");
  for (const { markup } of [business, advanced]) {
    assert.doesNotMatch(markup, /class="operation|name="\$action"|<input\b(?![^>]*type="hidden")/);
  }
});

test("a fund's desk words a CCB's way through the pool, with the deadline as time", async (t) => {
  const pledged = { state: "pledged", mine: true, loan: 800, redemption: 816, deadline: 140, deadlinePassed: false,
    secondsLeft: 240, loanToClaim: false, next: null };
  const late = { deadlinePassed: true, secondsLeft: 0 };
  const refused = { state: "pledge-refused", mine: true, loan: 800, reasonCode: "account-blocked",
    reason: "The stablecoin issuer has blocked an account of this exchange.", detail: "transaction failed in block 9 with a note",
    returnsAt: 131, returnsInSeconds: 132, next: "pledge" };
  const cases = [
    [{ statusCode: "funded", holdsBond: true, actions: ["offer-sale", "pledge-bond"] },
      ["Borrow against the CCB", "lends up to 900 against one CCB", "has 500 to lend", "2.75% of the loan", "for 500 this fund pays back 513",
        "about 4 minutes", "no operator", "fixed rules that nobody can change", "publicly visible"]],
    [{ statusCode: "pledged", pool: pledged, actions: ["redeem-bond"] },
      ["Pledged to the lending pool", "Loan received", "800", "To redeem", "816", "Redeem by", "in about 4 minutes", "Redeem the CCB", "publicly visible"]],
    [{ statusCode: "pledged", pool: { ...pledged, ...late } }, ["Redeem by", "passed", "whoever pays the amount to redeem now gets the CCB"]],
    [{ statusCode: "pool-held", pool: { ...pledged, ...late, mine: false, loan: null }, actions: ["buy-from-pool"] },
      ["Pledged by FIDC 2 (second fund)", "Price at the pool", "816", "Buy the CCB from the pool", "collects its repayment"]],
    [{ statusCode: "pledge-refused", pool: refused, actions: ["collect-from-pool"] },
      ["has not lent", "has blocked an account", "comes back to this fund in about 2 minutes", "Take the CCB back"]],
    [{ statusCode: "pool-paying", pool: { ...pledged, state: "paying", returnsAt: 135, returnsInSeconds: 180 } },
      ["Payment sent to the lending pool", "hands the CCB over by itself"]],
    // SCD had the CCB frozen when the pool's deadline passed: first still frozen, then lifted
    [{ statusCode: "bond-frozen", bondFrozen: true, pool: { ...pledged, deadlineExtended: true, secondsLeft: null } },
      ["Redeem by", "after the freeze is lifted", "gets the full time to redeem again"]],
    [{ statusCode: "pledged", pool: { ...pledged, deadline: 165, deadlineExtended: true }, actions: ["redeem-bond"] },
      ["Redeem by", "in about 4 minutes", "this fund gets the full time to redeem again", "Redeem the CCB"]],
    [{ statusCode: "pool-held", pool: { ...pledged, deadline: 165, deadlineExtended: true, mine: false, loan: null } },
      ["Can be bought", "in about 4 minutes", "FIDC 2 (second fund) gets the full time to redeem again"]],
  ];
  const view = {
    account: fundAccount, balance: 800, availableBalance: "800", frozenAmount: "0", confiscatedAmount: "0", autoClaim: false, unclaimed: [],
    pool: { account: poolAccount, balance: 500, term: 20, fee: 275, maxLoan: 900, block: 120, blockSeconds: 12 },
    loans: cases.map(([extra], index) => pooledLoan(index + 1, extra)),
    actions: ["pay", "claim", "auto-claim", "manual-claim"].map((name) => ({ name, available: true })),
  };
  const { business, advanced } = await bothViews(t, "fund", "creditor", view);
  const records = business.markup.split('<article class="record"').slice(1);
  assert.equal(records.length, cases.length);
  cases.forEach(([extra, expected], index) => shows(visible(records[index]), expected, extra.statusCode));
  // both forms ask only for the amount and cap the proposed loan at what the pool holds
  const pledgeForm = (markup) => markup.match(/<form[^>]*>(?:(?!<\/form>)[\s\S])*value="pledge-bond"[\s\S]*?<\/form>/)?.[0] ?? "";
  for (const { markup } of [business, advanced]) {
    const form = pledgeForm(markup);
    const inputs = Array.from(form.matchAll(/<input\b[^>]*>/g), ([input]) => input).filter((input) => !/type="hidden"/.test(input));
    assert.equal(inputs.length, 1, form);
    assert.match(inputs[0], /(?=.*name="amount")(?=.*min="1")(?=.*value="500")(?=.*max="500")/);
  }
  // the advanced view names the blocks and the network's own error
  shows(advanced.text, ["Borrow against the bond", "20 blocks", "Block 131", "transaction failed in block 9", "Reclaim the deposit note"], "the advanced view");

  const empty = await bothViews(t, "fund", "creditor", { ...view, pool: { ...view.pool, balance: 0 } });
  for (const { markup, text } of Object.values(empty)) {
    assert.equal(pledgeForm(markup), "");
    assert.doesNotMatch(text, /accepts incoming loan payments and bonds automatically|claims the loan's notes by itself/);
  }
  const funded = await bothViews(t, "fund", "creditor", { ...view, pool: { ...view.pool, balance: 1000 } });
  for (const { markup } of Object.values(funded)) {
    assert.match(pledgeForm(markup), /<input(?=[^>]*name="amount")(?=[^>]*value="800")(?=[^>]*max="900")/);
  }
});

test("the originator names the pool as holder and the issuer lists it", async (t) => {
  const originator = await bothViews(t, "originator", "originator", {
    account: "0x" + "1".repeat(30), nftFaucet: "0x" + "1".repeat(30), stablecoin: "0x" + "7".repeat(30), unclaimed: [], autoClaim: null,
    loans: [pooledLoan(1, { statusCode: "pledged", stage: "issued", accepted: true, bondStatus: "issued", borrower: "0x" + "4".repeat(30),
      bond: { state: "held", account: poolAccount, role: null, pool: true, block: 118 } })],
    actions: [{ name: "propose-loan", available: true }],
  });
  shows(originator.business.text, ["Lending pool, as security for a loan", "Bond pledged to the lending pool"], "the originator");
  assert.ok(originator.advanced.text.includes("Lending pool"));

  const row = (role, extra) => ({
    role, account: role === "pool" ? poolAccount : "0x" + "5".repeat(30), publicBalance: 200, blocked: false, frozen: 0, confiscated: 0,
    balance: 200, inTransit: 0, heldAmount: "200", inTransitAmount: "0", frozenAmount: "0", confiscatedAmount: "0",
    actions: ["block", "freeze"], ...extra,
  });
  const { business } = await bothViews(t, "authority", "authority", {
    account: "0x" + "6".repeat(30), faucet: "0x" + "7".repeat(30), supply: 400, supplyAmount: "400",
    customers: [row("holder"), row("pool", { blocked: true, actions: ["unblock"] })], others: [], pendingRemint: 0, minted: [],
    tracking: { decrypting: true, readFrom: 1, readThrough: 120, caughtUp: true, privateNotes: 3, opened: 3, notOurs: 0 },
    totals: { held: 400, inTransit: 0, inTransitUnnamed: 0, confiscated: 0, minted: 400, burned: 0, matchesSupply: true,
      heldAmount: "400", inTransitAmount: "0", inTransitUnnamedAmount: "0", confiscatedAmount: "0" },
    movements: [], loans: null, actions: ["mint", "remint", "decrypt", "stop-decrypting"].map((name) => ({ name, available: true })),
  });
  shows(business.text, ["Lending pool", "Adds up"], "the issuer");
  // the pool can be blocked and unblocked, and nothing is issued to it
  assert.match(business.markup, /name="target" value="pool"/);
  assert.doesNotMatch(business.markup, /<option[^>]*value="pool"/);
});
