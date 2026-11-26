// Walk the desks of the credit demo with one backend per role in headless Chrome over its
// DevTools protocol: click the real buttons at each role's own desk, wait for the other desks
// to update by themselves and read them. Each desk is its own app on its own port. It proposes
// a loan to the second investor, so that fund needs 120 stablecoins. Needs Node 22 or later.
//
//   CHROME=<chrome binary> node ui.mjs http://localhost <directory for screenshots>
//
// Behind the HTTPS front door, give the address with the desk's place marked and the desk
// password in the environment. The walk then signs in at each desk it opens:
//
//   CREDIT_DESK_PASSWORD=… node ui.mjs 'https://{desk}.203-0-113-7.sslip.io' <directory>
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
const [base, out] = process.argv.slice(2);
const ports = { originator: 3121, fund: 3122, investor: 3123, borrower: 3124, authority: 3125, holder: 3126, network: 3127, recovery: 3128 };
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
const address = (desk) => (base.includes("{desk}") ? base.replace("{desk}", desk) : `${base}:${ports[desk]}`);
const password = process.env.CREDIT_DESK_PASSWORD;
// Open a desk. Where a desk asks for it, sign in and take its seat. The seat of a desk the walk
// left frees itself after a while, so the walk signs in again when it comes back.
const open = async (desk, path = "/") => {
  await send("Page.navigate", { url: address(desk) + path });
  await sleep(2500);
  if (!password || !(await js(`Boolean(document.querySelector('input[name="password"]'))`))) return;
  await js(`(() => {
    const form = document.querySelector('input[name="password"]').form;
    const set = (field, value) => {
      const input = form.querySelector('[name="' + field + '"]');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    };
    set("name", "Browser walk");
    set("password", ${JSON.stringify(password)});
    form.requestSubmit();
  })()`);
  for (let i = 0; i < 60; i++) {
    await sleep(500);
    if (/(At this desk|Signed in):\s*Browser walk/.test(await js("document.body.innerText"))) return sleep(1500);
  }
  throw new Error(`could not sign in at the ${desk} desk`);
};
const text = (row) => row
  ? js(`[...document.querySelectorAll(".activity-row")].find(r => r.querySelector("h3")?.innerText.trim() === ${JSON.stringify(row)})?.innerText ?? ""`)
  : js("document.body.innerText");
const shot = async (name) => {
  const { result } = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true });
  writeFileSync(`${out}/ui-${name}.png`, Buffer.from(result.data, "base64"));
};
// Click the enabled button with this label, after setting inputs of its form by name. `row`
// picks the button inside the list row whose text contains it.
const click = (label, values = {}, row = null) => js(`(() => {
  const row = ${JSON.stringify(row)};
  const button = [...document.querySelectorAll("button")].find((b) =>
    b.innerText.trim().startsWith(${JSON.stringify(label)}) && !b.disabled &&
    (!row || b.closest(".activity-row")?.innerText.includes(row)));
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
const press = async (label, values, row) => {
  for (let i = 0; i < 240; i++) {
    const done = await click(label, values, row);
    if (done.startsWith("clicked")) {
      console.log("     " + done);
      // let the page send the step to its backend before anything navigates away
      return sleep(2500);
    }
    await sleep(1000);
  }
  throw new Error("no enabled button: " + label + "\n" + (await text()).slice(0, 1200));
};
// The number under a hero label such as "Stablecoin balance".
const amount = async () => Number((await js(`document.querySelector(".amount")?.innerText ?? ""`)).replace(/[^0-9]/g, ""));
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
const expect = (what, condition) => { if (!condition) throw new Error("failed: " + what); console.log("ok   " + what); };
try {
  const titles = { originator: "Originator", fund: "Fund (creditor)", investor: "Second investor", borrower: "Borrower", authority: "Stablecoin authority", holder: "Account holder", network: "Network", recovery: "Recovery account" };
  for (const [desk, title] of Object.entries(titles)) {
    await open(desk);
    const page = await text();
    expect(`${desk} desk loads on its own port and names its role`, page.includes(title) && /Synced at block|Connected/.test(page));
  }
  await open("originator", "/borrower");
  expect("a desk's app serves no other desk", /404|could not be found/i.test(await text()));

  await open("originator");
  const before = ((await text()).match(/Loan and bond/g) ?? []).length;
  await press("Send the terms", { principal: "120", interestPercent: "10", creditor: "investor" });
  await until("originator desk shows the proposed loan", /Proposed\. Waiting for the borrower to accept/);
  expect("one more loan", ((await text()).match(/Loan and bond/g) ?? []).length === before + 1);
  expect("originator cannot issue before acceptance", !/Issue the bond/.test(await text()));
  await shot("originator");

  await open("fund");
  expect("the first fund was not told of a loan proposed to the investor", !/\b120\b/.test(await text()));
  await open("authority");
  expect("the authority desk shows no loan", /Loans and bonds known\s*None/.test(await text()) && !/Loan and bond/.test(await text()));

  await open("borrower");
  await until("borrower desk shows the proposal that the originator's backend sent", /Proposed by the originator\. Not accepted yet/);
  await press("Accept the terms");
  await until("borrower desk shows the acceptance", /Accepted\. Watching the chain for the loan note/);
  await shot("borrower");

  await open("originator");
  await until("originator desk learnt of the acceptance from the borrower's backend", /Accepted by the borrower\. The bond is not issued/);
  await press("Issue the bond");
  await until("originator desk shows its running step", /Running: Issue the bond/, 20);
  await open("investor");
  expect("another desk is not blocked by the originator's step", !/step is running/.test(await text()));
  await until("investor desk shows the issue note by itself", /The issue note is on-chain\. Filling it pays the principal/);
  await press("Fund the loan");
  await until("investor holds the bond", /Holds the bond\. Watching the chain for the repayment note/);
  await shot("investor");

  await open("authority");
  await until("authority sees a sealed note", /Seen, not decrypted/);
  await press("Decrypt everything not yet decrypted");
  await until("authority decrypted the loan note", /120 sent by Second investor/);
  expect("the authority desk still shows no loan", /Loans and bonds known\s*None/.test(await text()));
  await shot("authority");

  // the rest of the loan: the borrower needs the interest, which the authority mints
  await press("Mint", { amount: "12", target: "borrower" });
  await open("borrower");
  await until("borrower desk shows the loan note and the minted note by itself", /The loan note is on-chain[\s\S]*not yet claimed/);
  const own = await amount();
  await press("Claim received notes");
  await untilAmount("borrower claimed the interest", own + 12);
  await press("Take the loan");
  await until("borrower holds the principal", /Holds the principal\. The repayment is due/);
  await press("Repay");
  await until("borrower repaid", /Repaid principal plus interest/);
  await open("investor");
  await until("investor desk shows the repayment note by itself", /The repayment note is on-chain/);
  await press("Accept the repayment");
  await until("investor was repaid and the bond is burned", /Repaid with interest\. The bond is burned/);
  await open("originator");
  await until("originator desk shows the bond burned in its faucet", /The faucet records the bond as burned/);
  await shot("originator-burned");

  // a seizure: the authority gives the holder 100, blocks it, takes 60 and re-mints them
  await open("recovery");
  const recovered = await amount();
  await open("holder");
  const held = await amount();
  await open("authority");
  await press("Mint", { amount: "100", target: "holder" });
  await open("holder");
  await until("holder desk shows the minted note", /not yet claimed/);
  await press("Claim received notes");
  await untilAmount("holder's balance grew by 100", held + 100);
  await open("authority");
  const supply = await amount();
  await press("Freeze", { amount: "35" }, "Account holder");
  await until("the holder has 35 frozen stablecoins", /\bFrozen 35\b/, 240, "Account holder");
  expect("freezing preserves supply", await amount() === supply);
  await press("Unfreeze", { amount: "36" }, "Account holder");
  await until("the desk rejects releasing more than 35", /between 1 and 35/, 240, "Account holder");
  await press("Unfreeze", { amount: "15" }, "Account holder");
  await until("the holder has 20 still frozen", /\bFrozen 20\b/, 240, "Account holder");
  await press("Unfreeze", { amount: "20" }, "Account holder");
  await until("the rest is released", /\bFrozen 0\b/, 240, "Account holder");
  expect("unfreezing preserves supply", await amount() === supply);
  await press("Block", {}, "Account holder");
  await until("the holder is blocked", /Account holder\s*Blocked/);
  await open("holder");
  await press("Send in a private note", { amount: "40" });
  await until("the blocked holder's transfer is rejected", /Send stablecoins: rejected[\s\S]*account is blocked/);
  await open("authority");
  await press("Confiscate", { amount: "60" }, "Account holder");
  await until("the confiscation is confirmed", /Confiscate: confirmed/);
  await press("Re-mint 60 to the recovery account");
  await until("the re-mint is confirmed", /Re-mint to the recovery account: confirmed/);
  await open("recovery");
  await until("recovery desk shows the re-minted note", /not yet claimed/);
  await press("Claim received notes");
  await untilAmount("recovery account received 60", recovered + 60);
  await shot("recovery");
  await open("authority");
  await press("Unblock", {}, "Account holder");
  await until("the holder is unblocked", /Unblock: confirmed/);
  await open("holder");
  await press("Send in a private note", { amount: "40" });
  await until("the unblocked holder sends 40", /Send stablecoins: confirmed/);
  await shot("holder");
  await open("authority");
  await until("authority sees the holder's note", /Seen, not decrypted/);
  await press("Decrypt everything not yet decrypted");
  await until("authority decrypted the holder's note", /40 sent by Account holder/);
  await shot("authority-seizure");

  await open("network");
  const network = await text();
  expect("the network desk reads blocks with no key", /This desk has no key/.test(network) && /Public note \((MINT|BURN)\)/.test(network) && /Private note/.test(network));
  expect("the network desk shows no message and no terms", !/terms|acceptance|Principal/i.test(network.replace(/Terms, amounts, recipients[^.]*\./, "")));
  await shot("network");
  console.log("ui passed");
} finally {
  ws.close(); chrome.kill();
}
