// Walk the desks of the credit demo in headless Chrome over its DevTools protocol: click the
// real buttons, wait for the pages to update by themselves and read them. It proposes a loan to
// the second fund, so that fund needs 120 stablecoins. The borrower's account takes the loan by
// itself. Needs Node 22 or later.
//
//   CHROME=<chrome binary> node ui.mjs http://localhost:3110 <directory for screenshots>
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { stopDecryptingIfActive } from "./supervision.mjs";
const [base, out] = process.argv.slice(2);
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
// The walk reads the advanced view, which it pins in the address. credit-roles/business.mjs
// walks the business view, which is what a desk opens in.
const open = async (path) => { await send("Page.navigate", { url: base + path + "?view=advanced" }); await sleep(2500); };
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
// Click once the button is there and enabled. One step runs at a time for all desks, and an
// account may be claiming by itself just now, which disables every button for a few seconds.
const press = async (label, values) => {
  for (let i = 0; i < 240; i++) {
    const done = await click(label, values);
    if (done === "clicked") return "clicked " + label;
    await sleep(1000);
  }
  throw new Error("no enabled button: " + label + "\n" + (await text()).slice(0, 1200));
};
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
  await open("/");
  expect("index lists the desks by their parties", /SCD \(originator\)[\s\S]*FIDC 1 \(first fund\)[\s\S]*FIDC 2 \(second fund\)[\s\S]*Company A \(borrower\)[\s\S]*Stablecoin issuer \(token authority\)[\s\S]*Network \(observer\)/.test(await text()));
  await shot("index");

  await open("/originator");
  const before = ((await text()).match(/Loan and bond/g) ?? []).length;
  console.log(await press("Send the terms", { principal: "120", interestPercent: "10", creditor: "investor" }));
  await until("originator desk shows the proposed loan without a reload", /Proposed\. Waiting for the borrower to accept/);
  expect("one more loan", ((await text()).match(/Loan and bond/g) ?? []).length === before + 1);
  // read the buttons: the desk's list of earlier steps may name the issue of another bond
  expect("originator cannot issue before acceptance", !(await js(`[...document.querySelectorAll("button")].some((b) => b.innerText.trim().startsWith("Issue the bond") && !b.disabled)`)));
  await shot("originator");

  await open("/fund");
  expect("the first fund does not see a loan proposed to the second", !/\b120\b/.test(await text()));
  await open("/investor");
  expect("the fund the loan is meant for does not see it before the borrower accepted", !/\b120\b/.test(await text()));
  await open("/authority");
  expect("the authority desk shows no loan", /Loans and bonds known\s*None/.test(await text()) && !/Loan and bond/.test(await text()));
  await shot("authority");

  // the investor's desk is open while the borrower acts in another tab of the same demo
  await open("/borrower");
  await until("borrower desk shows the proposal", /Proposed by the originator\. Not accepted yet/);
  console.log(await press("Accept the terms"));
  await until("borrower desk shows the acceptance", /Accepted\. Watching the chain for the loan note/);
  await shot("borrower");

  await open("/originator");
  await until("originator desk learnt of the acceptance", /Accepted by the borrower, and the fund was told\. The bond is not issued/);
  console.log(await press("Issue the bond"));
  await until("originator desk shows the running step", /Running: Issue the bond/, 20);
  await open("/investor");
  expect("another desk sees only that a step runs", /Another desk's step is running/.test(await text()) && !/Issue the bond/.test(await text()));
  await until("investor desk shows the issue note by itself, without a reload", /The issue note is on-chain\. Filling it pays the principal/);
  expect("the fund can fund", /Fund the loan/.test(await text()));
  expect("the fund is shown neither the borrower nor whether it accepted", !/Borrower account|Accepted by borrower/.test(await js(`document.documentElement.innerHTML`)));
  await shot("investor");
  console.log(await press("Fund the loan"));
  await until("investor holds the bond", /Holds the bond\. Watching the chain for the repayment note/);

  // nobody told the originator: it reads from the chain which account took the bond
  await open("/originator");
  await until("originator desk shows who holds the bond", /Bond holder\s*FIDC 2 \(second fund\)/);

  await open("/authority");
  // an authority that already decrypts stops first, so that the walk shows before and after
  await stopDecryptingIfActive(js, async (label) => console.log(await press(label)));
  await until("authority has decrypted nothing", /Nothing is decrypted yet/);
  expect("the authority desk has no note list and no per-note button", !/Its transaction|Decrypt this note/.test(await text()));
  console.log(await press("Decrypt everything"));
  await until("authority decrypts every block", /Decrypting every block as it arrives/);
  // the borrower's account takes the loan note by itself, and only then can the issuer name it
  await until("authority's log names the loan payment once the borrower took it", /FIDC 2 \(second fund\) paid 120 to Company A \(borrower\)/);
  await until("authority's table adds up to the supply", /Adds up/);
  expect("the authority desk still shows no loan", /Loans and bonds known\s*None/.test(await text()));
  await shot("authority-decrypted");

  await open("/network");
  expect("timeline lists the steps, with the parties' names", /The network faucet: mints bond into issue note[\s\S]*SCD \(originator\): sends mint note/.test(await text()));
  expect("the borrower took the loan without a click", /Company A \(borrower\): consumes loan note/.test(await text()));
  expect("messages list who told whom: the terms go to the borrower, and the fund is told after the acceptance",
    /SCD \(originator\) → Company A \(borrower\): terms/.test(await text()) && /Company A \(borrower\) → SCD \(originator\): acceptance/.test(await text()) &&
    /SCD \(originator\) → FIDC 2 \(second fund\): funding/.test(await text()) && !/→ FIDC [12] \((first|second) fund\): terms/.test(await text()));
  const receipt = await js(`Array.from(document.querySelectorAll('[aria-label="Timeline"] a'), (link) =>
    ({ href: link.href, target: link.target, text: link.textContent.trim() })).find(({ text }) => /^0x[0-9a-f]{64}$/.test(text)) ?? null`);
  const explorer = (process.env.MIDENSCAN_URL || "http://explorer.localhost:3127").replace(/\/+$/, "");
  expect("the timeline transaction links to Midenscan", receipt?.target === "_blank" && receipt.href === `${explorer}/tx/${receipt.text}`);
  await shot("network");
  await open("/holder");
  await shot("holder");
  console.log("ui passed");
} finally {
  ws.close(); chrome.kill();
}
