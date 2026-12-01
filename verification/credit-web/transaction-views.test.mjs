import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import { test } from "node:test";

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
  const backend = createServer((_request, response) => {
    response.setHeader("Content-Type", "application/json");
    response.end(JSON.stringify(state));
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
        assert.match(participant.alerts.join(" "), /Last known block 42\. Private participant refresh marker/);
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

test("the split authority distinguishes first failure, genesis and retained observations", async (t) => {
  const authority = {
    account: "0xissuer", faucet: "0xfaucet", supply: 0, pendingRemint: 0,
    customers: [], others: [], minted: [], movements: [], tracking: { readFrom: 0, readThrough: 0, privateNotes: 0 },
    actions: ["mint", "remint", "decrypt", "stop-decrypting"].map((name) => ({ name, available: true })),
  };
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
          if (block == null) assert.doesNotMatch(alerts[0], /block \d+/i);
          else assert.match(alerts[0], new RegExp(`Last known block ${block}\\.`));
        }
      } else {
        assert.equal(connection, layout === "business" ? "Up to date" : `Synced at block ${block}`);
        assert.deepEqual(alerts, []);
      }
    }
  }
});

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
