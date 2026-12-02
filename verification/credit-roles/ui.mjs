// Walk the desks of the credit demo with one backend per role in headless Chrome over its
// DevTools protocol: click the real buttons at each role's own desk, wait for the other desks
// to update by themselves and read them. Each desk is its own app on its own port. It proposes
// a loan to the second fund, so that fund needs 120 stablecoins, and one to the first fund,
// which sells the bond to the second. It reads the authority's accounts table and the bond
// holder at the originator's desk, and checks what the walk is about: every desk under its
// party's name and in its own colour, loans sorted under tabs that stay chosen while the page
// reloads, a fund that is shown neither the borrower nor an unaccepted loan, and accounts that
// claim what is addressed to them by themselves, or by hand once switched. Needs Node 22 or
// later.
//
//   CHROME=<chrome binary> node ui.mjs http://localhost <directory for screenshots>
//
// Behind the HTTPS front door, give the address with the desk's place marked and the desk
// password in the environment. The walk then signs in at each desk it opens. A seat is held
// until its holder leaves, so a walk that finds a desk taken (by an earlier walk with another
// browser profile, say) takes it over with the presenter password, if it is given one:
//
//   CREDIT_DESK_PASSWORD=… CREDIT_PRESENTER_PASSWORD=… \
//     node ui.mjs 'https://{desk}.203-0-113-7.sslip.io' <directory>
//   node ui.mjs --receipt  (local action and form fixture)
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import Module, { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { stopDecryptingIfActive } from "../credit-web/supervision.mjs";

async function checkReceipts() {
  const frontends = new URL("../../frontends/", import.meta.url);
  const ui = fileURLToPath(new URL("ui/", frontends));
  const require = createRequire(new URL("package.json", frontends));
  const babel = require("next/dist/compiled/babel/core");
  const reactPreset = require("next/dist/compiled/babel/preset-react");
  const commonjs = require("next/dist/compiled/babel/plugin-transform-modules-commonjs");
  const React = require("react");
  const { renderToStaticMarkup } = require("react-dom/server");
  let access = { mode: "open" };
  let result;
  const actions = new Set();

  // Load the desk and its form without a Next server. Supply the seat and the client's action state.
  const load = Module._load;
  Module._load = function (id, parent, isMain) {
    if (id === "server-only") return {};
    if (parent?.filename === ui + "credit.jsx" && id === "./seat") return { standing: () => access };
    if (parent?.filename === ui + "controls.jsx") {
      if (id === "next/navigation") return { useRouter: () => ({}) };
      if (id === "react") {
        return {
          ...React,
          useActionState: (submit) => {
            actions.add(submit);
            return [result, submit, false];
          },
        };
      }
    }
    return load.call(this, id, parent, isMain);
  };
  const js = Module._extensions[".js"];
  Module._extensions[".js"] = Module._extensions[".jsx"] = (mod, filename) => {
    if (!filename.startsWith(ui)) return js(mod, filename);
    const { code } = babel.transformSync(readFileSync(filename, "utf8"), {
      filename, babelrc: false, configFile: false, presets: [[reactPreset, { runtime: "automatic" }]], plugins: [commonjs],
    });
    mod._compile(code, filename);
  };
  Module._extensions[".css"] = (mod) => { mod.exports = {}; };
  Module._extensions[".png"] = (mod) => { mod.exports = { src: "/fixture.png", width: 72, height: 72 }; };

  for (const key of Object.keys(process.env)) {
    if (/^(CREDIT_|PARTICIPANT_API_)/.test(key)) delete process.env[key];
  }
  const baseUrl = "http://receipt.invalid";
  process.env.PARTICIPANT_API_URL = baseUrl;
  const CreditDesk = require(ui + "credit.jsx").default;
  const Desk = require(ui + "page.jsx").default;
  const { ParticipantConfigurationError, participantApi } = require(ui + "api.js");
  const creditorActions = [{ name: "claim" }, { name: "pay", available: true }];
  const creditor = { balance: 1000, actions: creditorActions, loans: [], unclaimed: [], sync: { block: 10 }, transactions: [] };
  const state = { service: "credit-demo", phase: "ready", roles: { creditor }, results: [], log: [] };
  const id = "0x" + "1".repeat(64);
  const dashboard = { role: "fidc", balance: 1000, block: 1, account: "fixture", loans: [{ id, step: "reserve", principal: 1000, refundBlock: 20 }] };
  const configuration = "The participant API configuration is invalid.";
  const setup = "Set PARTICIPANT_API_URL to connect this app to its backend.";
  const reserveRefusal = "The loan is already funded.";
  const exactRefusal = "The amount must be between 1 and 9007199254740993, not 9007199254740994.";
  let unreachable = false;
  const requests = [];
  globalThis.fetch = async (url, options) => {
    requests.push({ url, ...options });
    if (unreachable) throw new Error("Missing fixture response");
    if (options.method === "GET") return Response.json(url.pathname === "/dashboard" ? dashboard : state);
    if (url.pathname === `/loans/${id}/reserve`) return new Response(reserveRefusal, { status: 400 });
    const amount = url.searchParams.get("amount");
    const refusal = amount === "9007199254740994" ? exactRefusal : "The amount must be between 1 and 1000, not 1001.";
    return new Response(refusal, { status: 400 });
  };

  function deskForm(page, field) {
    const inline = () => {
      const form = renderToStaticMarkup(page).match(/<form\b[^>]*>[\s\S]*?<\/form>/g)?.find((form) => form.includes(field));
      assert.ok(form, `Expected a form with ${field}`);
      return form;
    };
    actions.clear();
    inline();
    assert.equal(actions.size, 1);
    const [submit] = actions;
    return { submit, inline };
  }

  function checkRequest({ url, method, headers, cache, redirect, signal }, endpoint, verb, expectedHeaders = []) {
    const expected = new URL(endpoint);
    assert.equal(url.origin + url.pathname, expected.origin + expected.pathname);
    assert.deepEqual(Object.fromEntries(url.searchParams), Object.fromEntries(expected.searchParams));
    assert.equal(method, verb);
    assert.deepEqual([...new Headers(headers)], expectedHeaders);
    assert.equal(cache, "no-store");
    assert.equal(redirect, "error");
    assert.ok(signal instanceof AbortSignal);
    assert.equal(signal.aborted, false);
  }

  const callers = [];
  for (const view of ["business", "advanced"]) {
    access = { mode: "open" };
    const page = await CreditDesk({ desk: "fund", example: { view } });
    const form = new FormData();
    form.set("$action", "pay");
    form.set("actor", "creditor");
    form.set("amount", "2");
    form.set("target", "investor");
    const path = "/actions/pay?actor=creditor&amount=2&target=investor";
    callers.push({ view, form, path, ...deskForm(page, 'name="$action" value="pay"') });
  }
  const reserve = new FormData();
  reserve.set("loan", id);
  reserve.set("command", "reserve");
  const fidc = await Desk({ role: "fidc" });
  callers.push({ view: "fidc", form: reserve, path: `/loans/${id}/reserve`, ...deskForm(fidc, 'name="command" value="reserve"') });

  const tokenDir = mkdtempSync(join(tmpdir(), "credit-receipt-"));
  const tokenFile = join(tokenDir, "token");
  try {
    writeFileSync(tokenFile, "fixture\ninvalid");
    const failures = [
      { url: baseUrl, file: join(tokenDir, "missing"), message: configuration },
      { url: "broken endpoint fixture", message: configuration },
      { url: "ftp://fixture.invalid/", message: configuration },
      { url: "http://fixture-user@receipt.invalid/", message: configuration },
      { url: baseUrl, file: tokenFile, message: configuration },
      { message: setup },
    ];
    for (const { url, file, message } of failures) {
      if (url) process.env.PARTICIPANT_API_URL = url;
      else delete process.env.PARTICIPANT_API_URL;
      if (file) process.env.PARTICIPANT_API_TOKEN_FILE = file;
      else delete process.env.PARTICIPANT_API_TOKEN_FILE;

      const before = requests.length;
      for (const { view, submit, form, inline } of callers) {
        result = await submit(null, form);
        assert.equal(requests.length, before, `${view} must stop before dispatch`);
        assert.deepEqual(result, { ok: false, message }, `${view} configuration feedback`);
        assert.ok(inline().includes(`role="status" class="error">${message}</span>`), view);
      }
      await assert.rejects(participantApi("/dashboard"), { constructor: ParticipantConfigurationError, message });
      assert.equal(requests.length, before);
    }

    process.env.PARTICIPANT_API_URL = "https://receipt.invalid/";
    process.env.PARTICIPANT_API_TOKEN_FILE = tokenFile;
    writeFileSync(tokenFile, "  fixture-token\n");
    const before = requests.length;
    await participantApi("/dashboard");
    assert.equal(requests.length, before + 1);
    checkRequest(requests.at(-1), "https://receipt.invalid/dashboard", "GET", [["authorization", "Bearer fixture-token"]]);
  } finally {
    delete process.env.PARTICIPANT_API_TOKEN_FILE;
    rmSync(tokenDir, { recursive: true, force: true });
  }

  process.env.PARTICIPANT_API_URL = baseUrl;
  unreachable = true;
  const before = requests.length;
  await assert.rejects(participantApi("/dashboard"), { message: "The participant API could not be reached." });
  assert.equal(requests.length, before + 1);
  checkRequest(requests.at(-1), baseUrl + "/dashboard", "GET");

  for (const { view, form, path, submit, inline } of callers) {
    const before = requests.length;
    result = await submit(null, form);
    assert.equal(requests.length, before + 1, `${view} dispatches once`);
    checkRequest(requests.at(-1), baseUrl + path, "POST");
    assert.equal(result.ok, false);
    assert.match(result.message, /refresh to check the operation before retrying/i, `${view} missing receipt`);
    if (view === "fidc") {
      assert.equal(result.unconfirmed, undefined);
      assert.match(inline(), /role="status" class="error">The API did not return a receipt\./);
    } else {
      assert.equal(result.unconfirmed, true);
      assert.match(inline(), /role="status" class="hint">Submission unconfirmed\. Refresh to check the operation before retrying\./);
    }
  }

  unreachable = false;
  const beforeRefusals = requests.length;
  for (const { view, form, submit, inline } of callers) {
    if (view === "fidc") {
      result = await submit(null, form);
      assert.deepEqual(result, { ok: false, message: reserveRefusal });
      assert.match(inline(), /role="status" class="error">The loan is already funded\./);
      continue;
    }
    access = { mode: "open" };
    form.set("amount", "1001");
    result = await submit(null, form);
    assert.equal(result.message, view === "business"
      ? "The amount must be between 1 and 1,000."
      : "The amount must be between 1 and 1000, not 1001.");
    assert.match(inline(), /role="status" class="error">The amount must be between 1 and [\d,]+/);

    form.set("amount", "9007199254740994");
    result = await submit(null, form);
    assert.equal(result.message, view === "business" ? "The amount must be between 1 and 9,007,199,254,740,993." : exactRefusal);
    assert.ok(inline().includes(result.message));

    access = { mode: "signin" };
    result = await submit(null, form);
    assert.match(inline(), /role="status" class="error">Sign in at this desk first\./);
    access = { mode: "occupied", by: "Alice" };
    result = await submit(null, form);
    assert.match(inline(), /role="status" class="error">This desk is in use by Alice\./);
  }
  assert.equal(requests.length, beforeRefusals + 5, "only the visitor with desk access submits to the backend");
  console.log("Configuration, receipt and refusal feedback passed for both credit views and FIDC");
}

const [base, out] = process.argv.slice(2);
if (base === "--receipt") {
  await checkReceipts();
  process.exit(0);
}
const ports = { originator: 3121, fund: 3122, investor: 3123, borrower: 3124, authority: 3125, holder: 3126, recovery: 3128 };
const port = 9347;
const binary = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const chrome = spawn(binary, [
  "--headless=new", "--disable-gpu", `--remote-debugging-port=${port}`, "--window-size=1280,1600",
  // a local check of the front door uses Caddy's own certificate authority
  ...(process.env.CREDIT_INSECURE_TLS ? ["--ignore-certificate-errors"] : []),
  "--user-data-dir=" + out + "/chrome-profile", "about:blank",
], { stdio: "ignore" });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let target;
for (let i = 0; i < 50 && !target; i++) {
  await sleep(200);
  try { target = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === "page"); } catch {}
}
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((r) => (ws.onopen = r));
let next = 0; const waiting = new Map();
ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && waiting.has(d.id)) { waiting.get(d.id)(d); waiting.delete(d.id); } };
const send = (method, params = {}) => new Promise((r) => { const id = ++next; waiting.set(id, r); ws.send(JSON.stringify({ id, method, params })); });
const js = async (expression) => {
  const r = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
  if (r.result.exceptionDetails) throw new Error(JSON.stringify(r.result.exceptionDetails));
  return r.result.result.value;
};
await send("Page.enable");
const publicMode = base.includes("{desk}");
const address = (desk) => (publicMode ? base.replace("{desk}", desk) : `${base}:${ports[desk]}`);
const explorerOrigin = new URL(publicMode ? address("network") : "http://explorer.localhost:3127").origin;
const password = process.env.CREDIT_DESK_PASSWORD;
const presenter = process.env.CREDIT_PRESENTER_PASSWORD;
// Open a desk. Where a desk asks for it, sign in and take its seat. The walk keeps the seats it
// took: its browser profile holds the cookies, and no desk gives a seat up by itself.
// The walk reads the advanced view, which it pins in the address: a desk opens in the business
// view by default, and business.mjs walks that.
const open = async (desk, path = "/") => {
  await send("Page.navigate", { url: address(desk) + path + "?view=advanced" });
  await sleep(2500);
  if (!password || !(await js(`Boolean(document.querySelector('input[name="password"]'))`))) return;
  const taken = /This desk is in use by/.test(await js("document.body.innerText"));
  if (taken && !presenter) throw new Error(`the ${desk} desk is in use: set CREDIT_PRESENTER_PASSWORD to take it over`);
  await js(`(() => {
    const form = document.querySelector('input[name="password"]').form;
    const set = (field, value) => {
      const input = form.querySelector('[name="' + field + '"]');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    };
    set("name", "Browser walk");
    set("password", ${JSON.stringify(taken ? presenter : password)});
    form.requestSubmit();
  })()`);
  for (let i = 0; i < 60; i++) {
    await sleep(500);
    if (/(At this desk|Signed in):\s*Browser walk/.test(await js("document.body.innerText"))) return sleep(1500);
  }
  throw new Error(`could not sign in at the ${desk} desk`);
};
const text = (row) => row
  ? js(`[...document.querySelectorAll(".activity-row")].find(r => r.querySelector("h3, b")?.innerText.trim() === ${JSON.stringify(row)})?.innerText ?? ""`)
  : js("document.body.innerText");
const shot = async (name) => {
  const { result } = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true });
  writeFileSync(`${out}/ui-${name}.png`, Buffer.from(result.data, "base64"));
};
// Click the enabled button with this label, after setting inputs of its form by name. `row`
// picks the button inside the list row whose text contains it, and `loan` the one on the
// newest loan card that shows this principal, so that a loan left over from an earlier walk is
// not the one a step is taken on.
const click = (label, values = {}, row = null, loan = null) => js(`(() => {
  const row = ${JSON.stringify(row)};
  const loan = ${JSON.stringify(loan)};
  const card = loan && [...document.querySelectorAll(".record")].findLast((candidate) =>
    [...candidate.querySelectorAll(".record-main strong")].some((value) => value.innerText.trim() === loan));
  const button = [...document.querySelectorAll("button")].find((b) =>
    b.innerText.trim().startsWith(${JSON.stringify(label)}) && !b.disabled &&
    (!row || b.closest(".activity-row")?.innerText.includes(row)) &&
    (!loan || (card && b.closest(".record") === card)));
  if (!button) return "no enabled button: " + ${JSON.stringify(label)};
  for (const [name, value] of Object.entries(${JSON.stringify(values)})) {
    const input = button.form.querySelector('[name="' + name + '"]');
    const proto = input.tagName === "SELECT" ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, "value").set.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
  }
  button.click();
  return "clicked " + ${JSON.stringify(label)};
})()`);
// Click once the button is there and enabled: a desk enables a step when its role has seen
// what the step needs and no other step of the role is running.
const press = async (label, values, row, loan) => {
  for (let i = 0; i < 240; i++) {
    const done = await click(label, values, row, loan);
    if (done.startsWith("clicked")) {
      console.log("     " + done);
      // let the page send the step to its backend before anything navigates away
      return sleep(2500);
    }
    await sleep(1000);
  }
  throw new Error("no enabled button: " + label + "\n" + (await text()).slice(0, 1200));
};
// A step on the newest loan of this principal.
const pressOn = (loan, label, values) => press(label, values, null, loan);
// The number under a hero label such as "Stablecoin balance".
const amount = async () => Number((await js(`document.querySelector(".amount")?.innerText ?? ""`)).replace(/[^0-9]/g, ""));
// What a wallet's desk shows next to what it holds: what of it is available, and what the
// issuer froze or confiscated, as { Available, Frozen, Confiscated } with null for a line that
// is not shown.
const restrictions = () => js(`(() => {
  const lines = [...document.querySelectorAll(".hero .balance-restrictions > span")].map((line) => line.innerText.trim());
  const number = (label) => {
    const line = lines.find((candidate) => candidate.startsWith(label + " "));
    return line ? Number(line.slice(label.length + 1).replaceAll(",", "")) : null;
  };
  return { available: number("Available"), frozen: number("Frozen"), confiscated: number("Confiscated") };
})()`);
const untilRestrictions = async (what, test) => {
  let shown;
  for (let i = 0; i < 240; i++) {
    shown = await restrictions();
    if (test(shown)) return console.log("ok   " + what);
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + JSON.stringify(shown));
};
const untilAmount = async (what, wanted) => {
  for (let i = 0; i < 240; i++) {
    if ((await amount()) === wanted) return console.log("ok   " + what);
    await sleep(1000);
  }
  throw new Error(`timed out: ${what}: the desk shows ${await amount()}, not ${wanted}`);
};
// Wait on the open page, which reloads itself, until its text matches.
const until = async (what, pattern, seconds = 240, row) => {
  for (let i = 0; i < seconds; i++) {
    if (pattern.test(await text(row))) { console.log("ok   " + what); return; }
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + (await text()).slice(0, 1500));
};
// The authority's accounts table as the page shows it: desk name to its numbers.
const ledger = () => js(`Object.fromEntries([...document.querySelectorAll(".ledger tbody tr")].map((row) => {
  const cells = [...row.querySelectorAll("td")].map((cell) => cell.innerText.trim());
  const number = (text) => (/^[0-9,]+/.test(text) ? Number(text.match(/^[0-9,]+/)[0].replaceAll(",", "")) : null);
  return [cells[0].split("\\n")[0].replace(/\\s*Blocked$/, ""), { balance: number(cells[1]), text: cells[1], inTransit: number(cells[2]), frozen: number(cells[3]), confiscated: number(cells[4]), available: number(cells[5]) }];
}))`);
const untilLedger = async (what, test) => {
  let rows;
  for (let i = 0; i < 240; i++) {
    rows = await ledger();
    try { if (test(rows)) { console.log("ok   " + what); return rows; } } catch {}
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + JSON.stringify(rows));
};
// The text of the newest loan card that shows this principal.
const loanCard = (principal) => js(`[...document.querySelectorAll(".record")].findLast((card) =>
  [...card.querySelectorAll(".record-main strong")].some((value) => value.innerText.trim() === ${JSON.stringify(principal)}))?.innerText ?? ""`);
const untilCard = async (what, principal, pattern) => {
  for (let i = 0; i < 240; i++) {
    if (pattern.test(await loanCard(principal))) { console.log("ok   " + what); return; }
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + (await loanCard(principal)));
};
const expect = (what, condition) => { if (!condition) throw new Error("failed: " + what); console.log("ok   " + what); };
// The transaction cards of the newest finished step with this code, at the open desk: the
// step's badge and, for each card, who executed it and whether it is framed as atomic.
const cards = (code) => js(`(() => {
  const group = [...document.querySelectorAll('.tx-group[data-code="${code}"]')].sort((one, other) => other.dataset.step - one.dataset.step)[0];
  if (!group) return null;
  return {
    label: group.querySelector("h3")?.textContent.trim() ?? "",
    badge: group.querySelector(".tx-shape")?.textContent.trim() ?? group.closest("details")?.querySelector("summary .pill")?.textContent.trim() ?? "",
    cards: [...group.querySelectorAll(".tx-card")].map((card) => ({ kind: card.dataset.kind, atomic: Boolean(card.querySelector(".tx-atomic") && card.querySelector(".tx-frame")), consumed: card.querySelectorAll(".tx-consumed .tx-note").length, created: card.querySelectorAll(".tx-created .tx-note").length })),
    connector: group.querySelector(".tx-connector")?.textContent.trim() ?? "",
    linked: group.querySelectorAll(".tx-note.linked").length,
    unknown: /unknown to this desk/.test(group.textContent),
  };
})()`);
const untilCards = async (what, code, test) => {
  let found;
  for (let i = 0; i < 120; i++) {
    found = await cards(code);
    try { if (found && test(found)) { console.log("ok   " + what); return found; } } catch {}
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + JSON.stringify(found));
};
// The parties as the desks name them. The walk has its own copy of frontends/ui/parties.js, so
// that a name that changes in one place only shows up here.
const names = {
  originator: "SCD (originator)", fund: "FIDC 1 (first fund)", investor: "FIDC 2 (second fund)",
  borrower: "Company A (borrower)", authority: "Stablecoin issuer (token authority)",
  holder: "Company B (account holder)", recovery: "Recovery account (forced transfer)",
};
// A regular expression for text with a name in it.
const quoted = (literal) => literal.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const naming = (before, name, after = "") => new RegExp(before + quoted(name) + after);
// The loan tabs of the open desk as { label: count }, and the label of the chosen one.
const tabs = () => js(`(() => {
  const all = [...document.querySelectorAll('[role="tab"]')];
  const label = (tab) => tab.childNodes[0].textContent.trim();
  return {
    counts: Object.fromEntries(all.map((tab) => [label(tab), Number(tab.querySelector(".count").innerText)])),
    chosen: all.filter((tab) => tab.getAttribute("aria-selected") === "true").map(label)[0] ?? null,
  };
})()`);
const untilTabs = async (what, test) => {
  let current;
  for (let i = 0; i < 240; i++) {
    current = await tabs();
    if (test(current.counts)) { console.log("ok   " + what); return current.counts; }
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + JSON.stringify(current));
};
const chooseTab = async (label) => {
  await js(`[...document.querySelectorAll('[role="tab"]')].find((tab) => tab.childNodes[0].textContent.trim() === ${JSON.stringify(label)}).click()`);
  await sleep(400);
};
// The colour of the desk's band across the top and of its main button, as the browser computes it.
const colours = () => js(`(() => {
  const desk = document.querySelector(".desk");
  return { desk: desk?.dataset.desk, accent: getComputedStyle(desk).getPropertyValue("--green").trim(),
    role: getComputedStyle(document.querySelector(".desk-role")).backgroundColor,
    icon: document.querySelector('link[rel="icon"]')?.href ?? "" };
})()`);
try {
  const seen = new Set();
  for (const [desk, name] of Object.entries(names)) {
    await open(desk);
    const page = await text();
    expect(`${desk} desk loads on its own port and names its party: ${name}`, page.includes(name) && /Synced at block|Connected/.test(page));
    expect(`the browser tab is named for the party`, (await js("document.title")).startsWith(name));
    const colour = await colours();
    expect(`${desk} desk has a colour of its own, also in its tab's icon`,
      colour.desk === desk && /^#[0-9a-f]{6}$/.test(colour.accent) && !seen.has(colour.accent) &&
      decodeURIComponent(colour.icon).includes(colour.accent));
    seen.add(colour.accent);
    await shot("desk-" + desk);
  }
  await open("originator", "/borrower");
  expect("a desk's app serves no other desk", /404|could not be found/i.test(await text()));

  // Whom a desk can pay by name: a fund not the borrower, and the borrower no fund.
  const payees = () => js(`[...document.querySelectorAll('select[name="target"] option')].map((option) => option.innerText.trim())`);
  await open("fund");
  expect("the first fund can pay the second by name and not the borrower", JSON.stringify(await payees()) === JSON.stringify([names.investor, "An outside account"]));
  await open("investor");
  expect("the second fund can pay the first by name and not the borrower", JSON.stringify(await payees()) === JSON.stringify([names.fund, "An outside account"]));

  // The borrower claims by hand for the first loan, so that the walk sees its loan note wait.
  await open("borrower");
  expect("the borrower can pay no fund by name", JSON.stringify(await payees()) === JSON.stringify(["An outside account"]));
  const borrowerAccount = await js(`document.querySelector(".account .identifier").innerText.trim()`);
  expect("the borrower desk shows its account", /^0x[0-9a-f]{30}$/.test(borrowerAccount));
  await until("an account claims by itself by default", /Automatic claiming: on/, 30);
  // the desk's list of steps names the automatic claim, so it is the buttons that are read
  expect("with automatic claiming there is no button to claim by hand", !(await js(`[...document.querySelectorAll("button")].some((b) => b.innerText.trim().startsWith("Claim received notes"))`)));
  await press("Switch to claiming by hand");
  await until("the borrower switched to claiming by hand", /Automatic claiming: off/);

  await open("originator");
  expect("the loans are under tabs with counts, and the desk opens on those in progress",
    JSON.stringify(Object.keys((await tabs()).counts)) === JSON.stringify(["In progress", "Proposed", "Issued", "Repaid"]) && (await tabs()).chosen === "In progress");
  const before = (await tabs()).counts;
  await press("Send the terms", { principal: "120", interestPercent: "10", creditor: "investor" });
  await until("originator desk shows the proposed loan", /Proposed\. Waiting for the borrower to accept/);
  const proposed = (await tabs()).counts;
  expect("one more loan in progress, among the proposed", proposed["In progress"] === before["In progress"] + 1 && proposed["Proposed"] === before["Proposed"] + 1);
  // read the buttons: the desk's list of earlier steps may name the issue of another bond
  expect("originator cannot issue before acceptance", !(await js(`[...document.querySelectorAll("button")].some((b) => b.innerText.trim().startsWith("Issue the bond") && !b.disabled)`)));
  await shot("originator");

  await open("fund");
  expect("the first fund was not told of a loan proposed to the second", !/\b120\b/.test(await text()));
  await open("investor");
  await sleep(5000);
  expect("the fund the loan is meant for is not told either, before the borrower accepted", !/\b120\b/.test(await text()));
  await open("authority");
  expect("the authority desk shows no loan", /Loans and bonds known\s*None/.test(await text()) && !/Loan and bond/.test(await text()));

  await open("borrower");
  await until("borrower desk shows the proposal that the originator's backend sent", /Proposed by the originator\. Not accepted yet/);
  await pressOn("120", "Accept the terms");
  await until("borrower desk shows the acceptance", /Accepted\. Watching the chain for the loan note/);
  await shot("borrower");

  await open("originator");
  await until("originator desk learnt of the acceptance from the borrower's backend", /Accepted by the borrower, and the fund was told\. The bond is not issued/);
  await pressOn("120", "Issue the bond");
  await until("originator desk shows its running step", /Running: Issue the bond/, 20);
  await open("investor");
  expect("another desk is not blocked by the originator's step", !/step is running/.test(await text()));
  await until("the fund's desk shows the loan once the borrower accepted, and the issue note by itself", /The issue note is on-chain\. Filling it pays the principal/);
  // what the fund is shown of the loan: the amounts, and nothing of the borrower
  await js(`[...document.querySelectorAll(".record summary")].forEach((summary) => summary.click())`);
  await sleep(500);
  const fundsLoan = await loanCard("120");
  expect("the fund's loan shows the amounts and its own account", /Principal\s*120/.test(fundsLoan) && /Fund account/.test(fundsLoan));
  expect("the fund's loan shows neither the borrower nor whether it accepted", !/Borrower account|Accepted by borrower/.test(fundsLoan));
  expect("nothing on the fund's desk holds the borrower's account", !(await js("document.documentElement.outerHTML")).includes(borrowerAccount.slice(2)));
  await shot("fund-loan");
  await pressOn("120", "Fund the loan");
  await until("the second fund holds the bond", /Holds the bond\. Watching the chain for the repayment note/);
  await untilCards("funding the loan is one transaction card, framed as atomic", "fund-loan.confirmed",
    (step) => step.badge === "1 transaction · atomic" && step.cards.length === 1 && step.cards[0].kind === "own" && step.cards[0].atomic && step.cards[0].consumed === 1 && step.cards[0].created >= 2);
  await shot("investor");

  // nobody told the originator: it reads from the chain which account took the bond
  await open("originator");
  await untilCard("originator desk shows who holds the bond", "120", naming("Bond holder\\s*", names.investor));
  await untilCards("issuing the bond is a group of two cards, the second executed by the network, joined by the note they share", "issue-bond.confirmed",
    (step) => step.badge === "2 transactions · not atomic: the second is executed by the network" && step.cards.map((card) => card.kind).join() === "own,network" &&
      /output of the first transaction and the input of the second/.test(step.connector) && step.linked === 2 && step.unknown);
  await shot("originator-cards");
  const funded = (await tabs()).counts;
  expect("the loan moved from proposed to issued", funded["Proposed"] === before["Proposed"] && funded["Issued"] === before["Issued"] + 1);

  await open("authority");
  // an authority that already decrypts stops first, so that the walk shows before and after
  await stopDecryptingIfActive(js, press);
  await until("authority has decrypted nothing", /Nothing is decrypted yet/);
  const hidden = await ledger();
  expect("no private account's balance is known before decrypting", hidden[names.borrower].text === "Not decrypted" && hidden[names.investor].text === "Not decrypted");
  expect("the authority desk has no note list and no per-note button", !/Its transaction|Decrypt this note/.test(await text()));
  await shot("authority-before");
  await press("Decrypt everything");
  await until("authority decrypts every block", /Decrypting every block as it arrives/);
  // the fund paid a recipient that names no account, so not even the issuer can tell whom
  await untilLedger("authority's table: 120 are in transit, to nobody it can name", (rows) => rows[names.borrower].inTransit === 0 && rows[names.investor].balance != null);
  const unnamed = Number((await text()).match(/In notes that name no account the authority knows\s*([0-9,]+)/)?.[1].replaceAll(",", "") ?? 0);
  expect("authority's table counts the 120 among the notes that name no account", unnamed >= 120);
  await until("authority's table adds up to the supply", /Adds up/);
  await until("authority's log shows the payment without a recipient", naming("", names.investor, " sent 120 to an account the authority cannot name, not yet claimed"));
  expect("the authority desk still shows no loan", /Loans and bonds known\s*None/.test(await text()));
  await shot("authority");
  const borrowerBefore = (await ledger())[names.borrower].balance;

  // the rest of the loan: the borrower needs the interest, which the authority mints
  await press("Mint", { amount: "12", target: "borrower" });
  await open("borrower");
  await until("borrower desk shows the loan note and the minted note by itself, both waiting", /The loan note is on-chain[\s\S]*not yet claimed/);
  const own = await amount();
  await press("Claim received notes");
  await untilAmount("borrower claimed the interest by hand", own + 12);
  await pressOn("120", "Take the loan");
  await until("borrower holds the principal", /Holds the principal\. The repayment is due/);
  await open("authority");
  await untilLedger("authority's table follows without being asked: the borrower holds the principal and the interest",
    (rows) => rows[names.borrower].balance === borrowerBefore + 132 && rows[names.borrower].inTransit === 0);
  await until("now that the borrower took it, the authority's log names who was paid", naming("", names.investor, " paid 120 to " + quoted(names.borrower)));
  await open("borrower");
  const owing = (await tabs()).counts;
  await pressOn("120", "Repay");
  await until("borrower repaid", /Repay: confirmed/);
  await untilTabs("the repaid loan moved from the borrower's loans in progress to the repaid ones",
    (counts) => counts["In progress"] === owing["In progress"] - 1 && counts["Repaid"] === owing["Repaid"] + 1);
  expect("the desk still shows the loans in progress, without it", (await tabs()).chosen === "In progress" && (await loanCard("120")) === "");
  await chooseTab("Repaid");
  await untilCard("the borrower's Repaid tab holds it", "120", /Repaid principal plus interest/);
  await open("investor");
  await until("the fund's desk shows the repayment note by itself", /The repayment note is on-chain/);
  expect("the fund's desk still holds nothing of the borrower's account", !(await js("document.documentElement.outerHTML")).includes(borrowerAccount.slice(2)));
  await pressOn("120", "Accept the repayment");
  await until("the fund was repaid and the bond is burned", /Accept the repayment: confirmed/);
  await chooseTab("Repaid");
  await untilCard("the repaid loan is under the fund's Repaid tab", "120", /Repaid with interest\. The bond is burned/);
  await open("originator");
  await untilTabs("originator desk counts the loan among the repaid ones",
    (counts) => counts["Repaid"] === funded["Repaid"] + 1 && counts["Issued"] === funded["Issued"] - 1);
  expect("a repaid loan is not among those in progress", (await loanCard("120")) === "");
  await chooseTab("Repaid");
  await untilCard("the Repaid tab holds it, with the bond burned in the faucet", "120", /The faucet records the bond as burned/);
  await untilCard("originator desk names the last holder", "120", naming("Burned\\. Last holder: ", names.investor));
  // the page reloads its data every two seconds: the chosen tab stays
  await sleep(7000);
  expect("the chosen tab survives the page's own updates", (await tabs()).chosen === "Repaid" && /The faucet records the bond as burned/.test(await loanCard("120")));
  await shot("loans-tabs");

  // from here on the borrower claims by itself again
  await open("borrower");
  await press("Switch to automatic claiming");
  await until("the borrower claims by itself again", /Automatic claiming: on/);

  // a secondary sale: a loan of 77 from the first fund, which sells the bond to the second
  await open("fund");
  const fundBefore = await amount();
  const fundTabs = (await tabs()).counts;
  await open("authority");
  await press("Mint", { amount: "77", target: "creditor" });
  await until("the mint is confirmed", /Mint: confirmed/);
  await open("fund");
  await untilAmount("the fund's account claimed the mint by itself", fundBefore + 77);
  await until("the fund desk says so", /Claim received notes \(automatic\): confirmed/);
  await untilCards("the automatic claim is a step of its own, with its transaction card", "claim.confirmed",
    (step) => /\(automatic\)/.test(step.label) && step.badge === "1 transaction · atomic" && step.cards.length === 1 && step.cards[0].kind === "own" && step.cards[0].consumed >= 1);
  await open("originator");
  await press("Send the terms", { principal: "77", interestPercent: "5", creditor: "creditor" });
  await untilCard("originator desk shows the second loan, not issued", "77", /Bond\s*Not issued/);
  await open("borrower");
  const borrowerHeld = await amount();
  await pressOn("77", "Accept the terms");
  await open("originator");
  await pressOn("77", "Issue the bond");
  await untilCard("originator desk shows the bond in the issue note", "77", /The issue note, waiting for the fund/);
  await open("fund");
  await pressOn("77", "Fund the loan");
  await until("fund holds the bond", /Holds the bond\. Watching the chain for the repayment note/);
  await open("borrower");
  // nobody presses a button here: the loan note is addressed to this account
  await untilAmount("the borrower's account took the loan by itself", borrowerHeld + 77);
  await until("the borrower desk says so", /Take the loan \(automatic\): confirmed/);
  await open("originator");
  await untilCard("originator desk shows the first fund as holder", "77", naming("Bond holder\\s*", names.fund));
  await open("fund");
  await pressOn("77", "Offer to the other fund", { price: "77" });
  await until("fund offered the bond", /The bond is in the sale note, waiting for the buyer/);
  await open("originator");
  await untilCard("originator desk shows the bond offered, read from the chain", "77", naming("Offered by ", names.fund, " in a private note, not yet taken"));
  await open("investor");
  await until("the second fund's desk shows the offer and the sale note", /Offered this bond\. The sale note is on-chain/);
  expect("what the buying fund is shown holds nothing of the borrower's account", !(await js("document.documentElement.outerHTML")).includes(borrowerAccount.slice(2)));
  await pressOn("77", "Buy the bond");
  await until("the second fund holds the bought bond", /Holds the bond\. Watching the chain for the repayment note/);
  await open("originator");
  await untilCard("originator desk shows the second fund as holder after the sale", "77", naming("Bond holder\\s*", names.investor));
  await shot("originator-after-sale");
  await open("fund");
  await untilTabs("the selling fund's desk sorts the sold bond under its own tab",
    (counts) => counts["Sold"] === (fundTabs["Sold"] ?? 0) + 1 && counts["In progress"] === fundTabs["In progress"]);
  await untilAmount("and its account claimed the price by itself", fundBefore + 77);

  // a seizure: the authority gives the holder 100, blocks it, takes 60 and re-mints them
  await open("recovery");
  const recovered = await amount();
  await open("holder");
  const held = await amount();
  await open("authority");
  await press("Mint", { amount: "100", target: "holder" });
  await open("holder");
  await untilAmount("the holder's account claimed the mint by itself: its balance grew by 100", held + 100);
  await open("authority");
  const supply = await amount();
  // freezing leaves what the holder holds and takes from what it can spend
  const frozen = (wanted) => (rows) => {
    const holder = rows[names.holder];
    return holder.frozen === wanted && holder.balance === held + 100 && holder.available === held + 100 - seizedBefore - wanted;
  };
  const seizedBefore = (await untilLedger("authority's table lists the holder", (rows) => rows[names.holder]))[names.holder].confiscated;
  await press("Freeze", { amount: "35" }, names.holder);
  await untilLedger("the holder has 35 frozen stablecoins: its balance is unchanged and 35 less are available", frozen(35));
  expect("freezing preserves supply", await amount() === supply);
  await open("holder");
  await untilRestrictions("the holder's desk shows the frozen 35 and what is left to spend",
    (shown) => shown.frozen === 35 && shown.available === held + 100 - seizedBefore - 35);
  expect("and still shows what the account holds", await amount() === held + 100);
  await open("authority");
  await press("Unfreeze", { amount: "36" }, names.holder);
  await until("the desk rejects releasing more than 35", /between 1 and 35/, 240, names.holder);
  await press("Unfreeze", { amount: "15" }, names.holder);
  await untilLedger("releasing 15 leaves 20 frozen and makes 15 available again", frozen(20));
  await press("Unfreeze", { amount: "20" }, names.holder);
  await untilLedger("releasing the rest makes all of it available again", frozen(0));
  expect("unfreezing preserves supply", await amount() === supply);
  const seized = seizedBefore;
  await press("Block", {}, names.holder);
  await until("the holder is blocked", naming("", names.holder, "\\s*Blocked"));
  await open("holder");
  await press("Send in a private note", { amount: "40" });
  await until("the blocked holder's transfer is rejected", /Send stablecoins: rejected[\s\S]*account is blocked/);
  await untilCards("the rejected transfer is a card that created nothing", "pay.rejected",
    (step) => step.badge === "Rejected · nothing was submitted" && step.cards.length === 1 && step.cards[0].kind === "rejected" && !step.cards[0].atomic && step.cards[0].created === 0);
  expect("the card gives the reason", /account is blocked\s*Nothing was submitted/.test(await text()));
  await shot("holder-rejected");
  await open("authority");
  await press("Confiscate", { amount: "60" }, names.holder);
  await until("the confiscation is confirmed", /Confiscate: confirmed/);
  await untilLedger("authority's table: 60 of the holder's balance are confiscated, and the balance is unchanged",
    (rows) => rows[names.holder].confiscated === seized + 60 && rows[names.holder].balance === held + 100 &&
      rows[names.holder].available === held + 100 - seized - 60);
  await until("authority's table adds up to the supply after the confiscation", /Adds up/);
  await shot("authority-confiscated");
  await open("holder");
  await untilRestrictions("the holder's desk shows the confiscated amount and what is left to spend",
    (shown) => shown.confiscated === seized + 60 && shown.frozen === null && shown.available === held + 100 - seized - 60);
  expect("and still shows what the account holds", await amount() === held + 100);
  await open("authority");
  await press("Re-mint 60 to the recovery account");
  await until("the re-mint is confirmed", /Re-mint to the recovery account: confirmed/);
  await open("recovery");
  await untilAmount("the recovery account claimed the 60 by itself", recovered + 60);
  await shot("recovery");
  await open("authority");
  await press("Unblock", {}, names.holder);
  await until("the holder is unblocked", /Unblock: confirmed/);
  await open("holder");
  await press("Send in a private note", { amount: "40" });
  await until("the unblocked holder sends 40", /Send stablecoins: confirmed/);
  await shot("holder");
  await open("authority");
  await untilLedger("authority's table: the holder paid 40 and the recovery account holds the 60",
    (rows) => rows[names.holder].balance === held + 60 && rows[names.recovery].balance === recovered + 60);
  await until("authority's log names the holder's payment", naming("", names.holder, " sent 40 to an account the authority cannot name, not yet claimed"));
  await until("authority's table adds up to the supply after the seizure", /Adds up/);
  await shot("authority-seizure");

  await open("holder");
  const links = await js(`Array.from(document.links, (link) => ({ href: link.href, target: link.target, text: link.textContent.trim() }))`);
  // the one that shows the whole ID: a transaction card links the account too, under a short one
  const account = links.find(({ href, text }) => new URL(href).pathname.startsWith("/account/") && /^0x[0-9a-f]{30}$/.test(text));
  expect("the holder's transaction cards link their transaction and its account to Midenscan too",
    links.some(({ href, target }) => target === "_blank" && href.startsWith(`${explorerOrigin}/tx/0x`)) &&
    links.some(({ href, text }) => href.startsWith(`${explorerOrigin}/account/0x`) && text.includes("…")));
  expect("the holder's account ID links to Midenscan",
    account?.target === "_blank" && account.href === `${explorerOrigin}/account/${account.text}`);
  if (!publicMode) {
    await send("Page.navigate", { url: account.href });
    // the explorer's page of this very account, not a page that says it knows none
    for (let i = 0; ; i++) {
      // the explorer's page may still be loading and have no body yet
      const page = await js(`document.body?.innerText ?? ""`);
      const found = /Account ID/.test(page) && page.toLowerCase().includes(account.text.toLowerCase()) && !/not found|no account|404/i.test(page);
      if (found) { console.log("ok   Midenscan shows the holder's account"); break; }
      if (i >= 90) throw new Error("timed out: Midenscan shows the holder's account\n" + page.slice(0, 800));
      await sleep(1000);
    }
    expect("the page is the explorer's, at the account's address", (await js("location.href")) === account.href);
    await shot("midenscan-account");
  }
  console.log("ui passed");
} finally {
  ws.close(); chrome.kill();
}
