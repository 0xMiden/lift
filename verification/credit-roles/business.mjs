// Walk a whole loan through the desks in their business view, in headless Chrome over its
// DevTools protocol, and read every desk's text against the words that view never shows
// (banned-terms.mjs): after every step at the desk that took it, and at every desk before the
// loan, once it is funded and once it is repaid. It also checks what the business view says
// while principal is reserved, when SCD delivers the bond and principal, and at collection.
// Needs Node 22 or later.
//
//   CHROME=<chrome binary> node business.mjs http://localhost <directory for screenshots>
//
// With one backend per role each desk is its own app on its own port. For the demo that plays
// every party in one process, give its address and `single`:
//
//   node business.mjs http://localhost:3110 <directory> single
//
// Behind the HTTPS front door, give the address with the desk's place marked and the desk
// password in the environment, as for ui.mjs.
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { proofWaitSeconds } from "../credit-web/proof-wait.mjs";
import { offences } from "./banned-terms.mjs";
const [base, out, layout] = process.argv.slice(2);
const single = layout === "single";
const ports = { originator: process.env.CREDIT_ORIGINATOR_PORT || 3121, fund: process.env.CREDIT_CREDITOR_PORT || 3122, investor: process.env.CREDIT_INVESTOR_PORT || 3123, borrower: process.env.CREDIT_BORROWER_PORT || 3124, authority: process.env.CREDIT_AUTHORITY_PORT || 3125, holder: process.env.CREDIT_HOLDER_PORT || 3126, recovery: process.env.CREDIT_RECOVERY_PORT || 3128 };
const desks = Object.keys(ports).filter((desk) => !(single && desk === "recovery"));
const port = 9349;
const binary = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const chrome = spawn(binary, [
  "--headless=new", "--disable-gpu", `--remote-debugging-port=${port}`, "--window-size=1280,1600",
  ...(process.env.CREDIT_INSECURE_TLS ? ["--ignore-certificate-errors"] : []),
  "--user-data-dir=" + out + "/chrome-profile-business", "about:blank",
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
const address = (desk) =>
  single ? `${base}/${desk}` : base.includes("{desk}") ? base.replace("{desk}", desk) + "/" : `${base}:${ports[desk]}/`;
const password = process.env.CREDIT_DESK_PASSWORD;
const presenter = process.env.CREDIT_PRESENTER_PASSWORD;
const text = () => js("document.body.innerText");
// What a person can read at the open desk: its text, and what its controls say on hover or to
// a screen reader.
const readable = async () => (await text()) + "\n" +
  (await js(`[...document.querySelectorAll("[title], [aria-label], option, input[placeholder]")].map((element) =>
    [element.title, element.getAttribute("aria-label"), element.tagName === "OPTION" ? element.textContent : "", element.placeholder].filter(Boolean).join(" ")).join("\\n")`));
let current;
// The business view is pinned in the address, whatever this browser chose before.
const open = async (desk) => {
  current = desk;
  await send("Page.navigate", { url: address(desk) + "?view=business" });
  await sleep(2500);
  if (!password || !(await js(`Boolean(document.querySelector('input[name="password"]'))`))) return;
  await clean("the sign-in page");
  const taken = /This desk is in use by/.test(await text());
  if (taken && !presenter) throw new Error(`the ${desk} desk is in use: set CREDIT_PRESENTER_PASSWORD to take it over`);
  await js(`(() => {
    const form = document.querySelector('input[name="password"]').form;
    const set = (field, value) => {
      const input = form.querySelector('[name="' + field + '"]');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    };
    set("name", "Business walk");
    set("password", ${JSON.stringify(taken ? presenter : password)});
    form.requestSubmit();
  })()`);
  for (let i = 0; i < 60; i++) {
    await sleep(500);
    if (/(At this desk|Signed in):\s*Business walk/.test(await text())) return sleep(1500);
  }
  throw new Error(`could not sign in at the ${desk} desk`);
};
const shot = async (name) => {
  const { result } = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true });
  writeFileSync(`${out}/business-${name}.png`, Buffer.from(result.data, "base64"));
};
let read = 0;
// The open desk shows none of the banned words.
const clean = async (when) => {
  const found = offences(await readable());
  if (found.length) throw new Error(`the ${current} desk shows the ledger's vocabulary, ${when}:\n  ${found.join("\n  ")}`);
  read += 1;
  console.log(`ok   ${current} desk, ${when}: none of the banned words`);
};
const sweep = async (when) => {
  for (const desk of desks) {
    await open(desk);
    if (!/Up to date/.test(await text())) throw new Error(`the ${desk} desk is not in the business view, or not connected:\n` + (await text()).slice(0, 400));
    await clean(when);
  }
};
// Click the enabled button with this label, after setting inputs of its form by name. `loan`
// picks the button on the newest loan card that shows this principal, and `row` the one in the
// table row whose text contains it.
const click = (label, values = {}, loan = null, row = null) => js(`(() => {
  const loan = ${JSON.stringify(loan)};
  const row = ${JSON.stringify(row)};
  const card = loan && [...document.querySelectorAll(".record")].findLast((candidate) =>
    [...candidate.querySelectorAll(".record-main strong")].some((value) => value.innerText.trim() === loan));
  const button = [...document.querySelectorAll("button")].find((b) =>
    b.innerText.trim().startsWith(${JSON.stringify(label)}) && !b.disabled && !b.closest(".view-switch") &&
    (!row || b.closest("tr")?.innerText.includes(row)) &&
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
const press = async (label, values, loan, row) => {
  for (let i = 0; i < proofWaitSeconds; i++) {
    const done = await click(label, values, loan, row);
    if (done.startsWith("clicked")) {
      console.log("     " + done);
      return sleep(2500);
    }
    await sleep(1000);
  }
  throw new Error("no enabled button: " + label + "\n" + (await text()).slice(0, 1200));
};
// Wait on the open page, which reloads itself, until its text matches. While it waits, the
// page shows a step settling, which is read against the banned words too.
const until = async (what, pattern, seconds = proofWaitSeconds) => {
  let settling = false;
  for (let i = 0; i < seconds; i++) {
    const page = await text();
    if (!settling && /settling…/.test(page)) {
      settling = true;
      await clean("while a step settles");
    }
    if (pattern.test(page)) { console.log("ok   " + what); return; }
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + (await text()).slice(0, 1500));
};
const amount = async () => Number((await js(`document.querySelector(".amount")?.innerText ?? ""`)).replace(/[^0-9]/g, ""));
const chooseTab = async (label) => {
  await js(`[...document.querySelectorAll('[role="tab"]')].find((tab) => tab.childNodes[0].textContent.trim() === ${JSON.stringify(label)}).click()`);
  await sleep(400);
};
const loanCard = (principal) => js(`[...document.querySelectorAll(".record")].findLast((card) =>
  [...card.querySelectorAll(".record-main strong")].some((value) => value.innerText.trim() === ${JSON.stringify(principal)}))?.innerText ?? ""`);
const untilCard = async (what, principal, pattern) => {
  for (let i = 0; i < proofWaitSeconds; i++) {
    if (pattern.test(await loanCard(principal))) { console.log("ok   " + what); return; }
    await sleep(1000);
  }
  throw new Error("timed out: " + what + "\n" + (await loanCard(principal)) + "\n" + (await text()).slice(0, 800));
};
const expect = (what, condition) => { if (!condition) throw new Error("failed: " + what); console.log("ok   " + what); };

// A principal no earlier walk used, so that the loan's card is told from older ones.
const principal = String(300 + Math.floor(Math.random() * 600));
const interest = Math.floor((Number(principal) * 10) / 100);
try {
  await sweep("before the loan");
  await open("originator");
  expect("the desk says it is up to date, and names no block", /Up to date/.test(await text()));
  expect("the switch offers both views", (await js(`[...document.querySelectorAll(".view-switch button")].map((b) => b.innerText + ":" + b.getAttribute("aria-pressed")).join(",")`)) === "Business:true,Advanced:false");
  await shot("originator");

  await open("borrower");
  if (/Automatic acceptance: off/.test(await text())) {
    await press("Switch to automatic acceptance");
    await until("the borrower accepts incoming payments by itself", /Automatic acceptance: on/);
  }
  await open("fund");
  if ((await amount()) < Number(principal)) {
    await open("authority");
    await press("Issue", { amount: principal, target: "creditor" });
    await until("the issuer issued stablecoins to the fund", /Issue: done\./);
    await clean("after issuing");
    await open("fund");
    await until("the fund's account accepted them by itself", /Accept incoming payments \(automatic\): done\./);
    await clean("after an automatic acceptance");
  }

  await open("originator");
  await press("Send the terms", { principal, interestPercent: "10" });
  await until("the originator sent the terms", /Propose a loan: done\.[\s\S]*Outgoing messages only\. Nothing was registered publicly\./);
  await untilCard("the loan waits for the borrower", principal, /Waiting for borrower authorization\./);
  expect("the loan has a reference and no identifier", /Reference CCB-[0-9]{6}/.test(await loanCard(principal)));
  await clean("after proposing");

  await open("borrower");
  await untilCard("the borrower sees the proposal", principal, /Terms ready for acceptance\./);
  await press("Accept the terms", {}, principal);
  await untilCard("the borrower accepted", principal, /Authorized\. Waiting for funding and issuance\./);
  await clean("after accepting");

  await open("originator");
  await untilCard("SCD can choose a fund", principal, /Authorized\. Choose a fund/);
  await press("Offer loan", {creditor:"creditor"}, principal);
  await untilCard("SCD offered the loan", principal, /Loan offered to the fund/);
  await open("fund");
  await untilCard("fund received the offer", principal, /Loan offered for funding/);
  expect("fund offer keeps borrower private", !/Borrower|Company A/.test(await loanCard(principal)));
  await press("Fund the loan", {}, principal);
  await untilCard("the fund reserved principal",principal,/Funds reserved for issuance/);
  await clean("after reserving principal");
  await open("originator");
  await untilCard("both instructions are ready",principal,/Funds reserved\. Ready to issue/);
  await press("Issue",{},principal);
  await until("SCD delivered both payments", /Issue: done\.[\s\S]*Bond and principal were delivered in one operation/);
  await clean("after issuance");
  await shot("originator-issued");
  await open("fund");
  await untilCard("the fund holds the bond", principal, /Holds the bond\. Waiting for the repayment\./);
  await clean("after funding");
  await shot("fund-funded");

  await sweep("once the loan is funded");

  await open("borrower");
  await untilCard("the borrower received the principal by itself", principal, /Holds the principal\. The repayment is due\./);
  const held = await amount();
  await clean("after receiving the loan");
  await open("authority");
  await press("Issue", { amount: String(interest), target: "borrower" });
  await until("the issuer issued the interest", /Issue: done\./);
  if (/Open the supervisory view/.test(await text())) {
    await press("Open the supervisory view");
    await until("the supervisory view is open", /The supervisory view is open/);
  }
  await until("the issuer's accounts add up", /Adds up/);
  await clean("with the supervisory view open");
  await shot("authority");
  await open("borrower");
  for (let i = 0; i < proofWaitSeconds && (await amount()) < held + interest; i++) await sleep(1000);
  expect("the borrower's account accepted the interest by itself", (await amount()) >= held + interest);
  await press("Repay", {}, principal);
  await until("the borrower repaid", /Repay: done\./);
  await clean("after repaying");

  await open("fund");
  await untilCard("the fund can collect the repayment", principal, /Holds the bond\. The repayment is ready to collect\./);
  await press("Accept the repayment", {}, principal);
  await until("fund collected principal and interest", /Principal and interest collected\. The bond was returned to SCD/);
  await chooseTab("Repaid");
  await untilCard("the loan is among the fund's repaid ones", principal, /Repaid with interest\. The bond is cancelled\./);
  await clean("after the repayment");

  await open("originator");
  await chooseTab("Repaid");
  await untilCard("the originator sees the bond cancelled", principal, /Repaid\. The bond is cancelled\.[\s\S]*Cancelled\. Last holder: FIDC 1 \(first fund\)/);
  await clean("on the repaid tab");

  // a refusal, in business words: a blocked account cannot pay
  const holder = "Company B (account holder)";
  // what the open desk's account can spend: its balance, less what is frozen or confiscated
  const available = async () => {
    const shown = (await text()).match(/Available\s*([0-9,]+)/)?.[1];
    return shown == null ? amount() : Number(shown.replaceAll(",", ""));
  };
  await open("authority");
  // an earlier walk that stopped half way may have left the account blocked
  if ((await click("Unblock", {}, null, holder)).startsWith("clicked")) await until("the account is unblocked first", /Unblock: done\./);
  await open("holder");
  if ((await available()) < 1) {
    await open("authority");
    await press("Issue", { amount: "5", target: "holder" });
    await until("the issuer issued the account something to spend", /Issue: done\. 5 stablecoins issued to Company B/);
    await open("holder");
    for (let i = 0; i < proofWaitSeconds && (await available()) < 1; i++) await sleep(1000);
    expect("the account accepted it by itself and can spend it", (await available()) >= 1);
  }
  await clean("with held and available amounts");
  await open("authority");
  await press("Block", {}, null, holder);
  await until("the issuer blocked an account", /Block: done\. Company B \(account holder\) is blocked\./);
  await clean("after blocking");
  await open("holder");
  await press("Send a confidential payment", { amount: "1" });
  await until("the blocked account's payment is refused in plain words", /Send a confidential payment: refused\.[\s\S]*Refused: this account is blocked\. Nothing was sent\./);
  await clean("after a refused payment");
  await shot("holder-refused");
  await open("authority");
  await press("Unblock", {}, null, holder);
  await until("the account is unblocked", /Unblock: done\./);

  await sweep("once the loan is repaid");
  console.log(`business passed: ${read} readings of the desks' text, none with a banned word`);
} finally {
  ws.close(); chrome.kill();
}
