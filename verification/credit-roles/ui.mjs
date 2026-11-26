// Walk the desks of the credit demo with one backend per role in headless Chrome over its
// DevTools protocol: click the real buttons at each role's own desk, wait for the other desks
// to update by themselves and read them. Each desk is its own app on its own port. It proposes
// a loan to the second investor, so that fund needs 120 stablecoins. Needs Node 22 or later.
//
//   CHROME=<chrome binary> node ui.mjs http://localhost <directory for screenshots>
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
const [base, out] = process.argv.slice(2);
const ports = { originator: 3121, fund: 3122, investor: 3123, borrower: 3124, authority: 3125, holder: 3126, network: 3127, recovery: 3128 };
const port = 9347;
const binary = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const chrome = spawn(binary, [
  "--headless=new", "--disable-gpu", `--remote-debugging-port=${port}`, "--window-size=1280,1600",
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
const open = async (desk, path = "/") => { await send("Page.navigate", { url: `${base}:${ports[desk]}${path}` }); await sleep(2500); };
const text = () => js("document.body.innerText");
const shot = async (name) => {
  const { result } = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true });
  writeFileSync(`${out}/ui-${name}.png`, Buffer.from(result.data, "base64"));
};
// Click the enabled button with this label, after setting inputs of its form by name.
const click = (label, values = {}) => js(`(() => {
  const button = [...document.querySelectorAll("button")].find((b) => b.innerText.trim().startsWith(${JSON.stringify(label)}) && !b.disabled);
  if (!button) return "no enabled button: " + ${JSON.stringify(label)};
  for (const [name, value] of Object.entries(${JSON.stringify(values)})) {
    const input = button.form.querySelector('[name="' + name + '"]');
    const proto = input.tagName === "SELECT" ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(proto, "value").set.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
  }
  button.click();
  return "clicked";
})()`);
// Wait on the open page, which reloads itself, until its text matches.
const until = async (what, pattern, seconds = 240) => {
  for (let i = 0; i < seconds; i++) {
    if (pattern.test(await text())) { console.log("ok   " + what); return; }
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
  console.log(await click("Send the terms", { principal: "120", interestPercent: "10", creditor: "investor" }));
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
  console.log(await click("Accept the terms"));
  await until("borrower desk shows the acceptance", /Accepted\. Watching the chain for the loan note/);
  await shot("borrower");

  await open("originator");
  await until("originator desk learnt of the acceptance from the borrower's backend", /Accepted by the borrower\. The bond is not issued/);
  console.log(await click("Issue the bond"));
  await until("originator desk shows its running step", /Running: Issue the bond/, 20);
  await open("investor");
  expect("another desk is not blocked by the originator's step", !/step is running/.test(await text()));
  await until("investor desk shows the issue note by itself", /The issue note is on-chain\. Filling it pays the principal/);
  console.log(await click("Fund the loan"));
  await until("investor holds the bond", /Holds the bond\. Watching the chain for the repayment note/);
  await shot("investor");

  await open("authority");
  await until("authority sees a sealed note", /Seen, not decrypted/);
  console.log(await click("Decrypt everything not yet decrypted"));
  await until("authority decrypted the loan note", /120 sent by Second investor/);
  expect("the authority desk still shows no loan", /Loans and bonds known\s*None/.test(await text()));
  await shot("authority");

  await open("network");
  const network = await text();
  expect("the network desk reads blocks with no key", /This desk has no key/.test(network) && /Public note \(MINT\)/.test(network) && /Private note/.test(network));
  expect("the network desk shows no message and no terms", !/terms|acceptance|Principal/i.test(network.replace(/Terms, amounts, recipients[^.]*\./, "")));
  await shot("network");
  await open("holder");
  await shot("holder");
  console.log("ui passed");
} finally {
  ws.close(); chrome.kill();
}
