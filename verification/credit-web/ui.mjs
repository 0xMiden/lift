// Walk the desks of the credit demo in headless Chrome over its DevTools protocol: click the
// real buttons, wait for the pages to update by themselves and read them. It proposes a loan to
// the second fund, so that fund needs 120 stablecoins. The borrower's account takes the loan by
// itself. Needs Node 22 or later.
//
//   CHROME=<chrome binary> node ui.mjs http://localhost:3110 <directory for screenshots>
import { execFileSync, spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { proofWaitSeconds } from "./proof-wait.mjs";
import { readIssuanceCard, verifyNewIssuanceCard } from "./issuance-card.mjs";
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
let proposal;
const loanText = () => js(`Array.from(document.querySelectorAll(".record")).find(card =>
  card.querySelector(".details .identifier")?.textContent === ${JSON.stringify(proposal)})?.textContent ?? ""`);
const click = (label, values = {}, loan) => js(`(() => {
  const button = [...document.querySelectorAll("button")].find((b) => b.innerText.trim().startsWith(${JSON.stringify(label)}) && !b.disabled &&
    (!${JSON.stringify(loan)} || b.form?.elements.namedItem("loan")?.value === ${JSON.stringify(loan)}));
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
const press = async (label, values, loan) => {
  for (let i = 0; i < proofWaitSeconds; i++) {
    const done = await click(label, values, loan);
    if (done === "clicked") return "clicked " + label;
    await sleep(1000);
  }
  throw new Error("no enabled button: " + label + "\n" + (await text()).slice(0, 1200));
};
// Wait on the open page, which reloads itself, until its text matches.
const until = async (what, pattern, read = text) => {
  for (let i = 0; i < proofWaitSeconds; i++) {
    if (pattern.test(await read())) { console.log("ok   " + what); return; }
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
  console.log(await press("Send the terms", { principal: "120", interestPercent: "10" }));
  await until("originator desk shows the proposed loan without a reload", /Waiting for borrower authorization/);
  expect("one more loan", ((await text()).match(/Loan and bond/g) ?? []).length === before + 1);
  proposal = await js(`Array.from(document.querySelectorAll(".record")).findLast(card =>
    card.querySelector(".record-main strong")?.textContent === "120")?.querySelector(".details .identifier")?.textContent`);
  expect("the proposal has a stable identifier", /^0x[0-9a-f]{64}$/.test(proposal));
  expect("originator cannot issue before acceptance", !(await js(`[...document.querySelectorAll("button")].some((b) => b.innerText.trim() === "Issue" && b.form?.elements.namedItem("loan")?.value === ${JSON.stringify(proposal)} && !b.disabled)`)));
  await shot("originator");

  await open("/fund");
  expect("the first fund has no proposal", !(await loanText()));
  await open("/investor");
  expect("the second fund sees the proposal only after an offer", !(await loanText()));
  await open("/authority");
  expect("the authority desk shows no loan", /Loans and bonds known\s*None/.test(await text()) && !/Loan and bond/.test(await text()));
  await shot("authority");

  // the investor's desk is open while the borrower acts in another tab of the same demo
  await open("/borrower");
  await until("borrower desk shows the proposal", /Terms ready for acceptance/, loanText);
  console.log(await press("Accept the terms", {}, proposal));
  await until("borrower desk shows the acceptance", /Loan authorized on-chain/, loanText);
  await shot("borrower");

  await open("/originator");
  await until("the originator received the authorization", /Authorized\. Choose a fund/, loanText);
  await press("Offer loan", { creditor: "investor" }, proposal);
  await open("/investor");
  await until("the second fund received the offer", /Loan offered for funding/, loanText);
  await press("Fund the loan", {}, proposal);
  await until("the fund reserved the principal", /Principal reserved for issuance/, loanText);
  const project = process.env.CREDIT_WALK_RESTART_PROJECT;
  if (project) {
    const containers = execFileSync("docker", ["ps", "--quiet",
      "--filter", `label=com.docker.compose.project=${project}`,
      "--filter", "label=com.docker.compose.service=credit-api",
    ], { encoding: "utf8" }).trim().split(/\s+/);
    expect("one shared backend belongs to the requested project", containers.length === 1 && /^[0-9a-f]+$/.test(containers[0]));
    execFileSync("docker", ["restart", containers[0]], { stdio: "ignore" });
    await open("/investor");
    await until("the fund retained the reservation after restarting", /Principal reserved for issuance/, loanText);
  }
  await open("/originator");
  await until("SCD can issue", /Principal reserved\. Ready to issue/, loanText);
  const previousIssuance = await readIssuanceCard(js);
  await press("Issue", {}, proposal);
  await verifyNewIssuanceCard(js, previousIssuance);
  await open("/investor");
  await until("the fund received its bond", /Bond held in this wallet/, loanText);
  await shot("fund-funded");
  await open("/authority");
  // an authority that already decrypts stops first, so that the walk shows before and after
  await stopDecryptingIfActive(js, async (label) => console.log(await press(label)));
  await until("authority has decrypted nothing", /Nothing is decrypted yet/);
  expect("the authority desk has no note list and no per-note button", !/Its transaction|Decrypt this note/.test(await text()));
  console.log(await press("Decrypt everything"));
  await until("authority decrypts every block", /Decrypting every block as it arrives/);
  await until("authority's log names the loan payment once the borrower took it", /paid 120 to Company A \(borrower\)/);
  await until("authority's table adds up to the supply", /Adds up/);
  expect("the authority desk still shows no loan", /Loans and bonds known\s*None/.test(await text()));
  await shot("authority-decrypted");

  await open("/borrower");
  await until("borrower received the principal", /Principal received/, loanText);
  const borrowerAccount = await js('document.querySelector(".account .identifier").textContent.trim()');
  await press("Repay", {}, proposal);
  await until("borrower submitted repayment", /Repay: confirmed/);
  await open("/investor");
  await until("the fund received the sealed repayment", /Repayment ready to collect/, loanText);
  const repayment = await loanText();
  expect("the collecting fund sees the payer", repayment.includes("Repayment sender") && repayment.includes(borrowerAccount));
  await press("Accept the repayment", {}, proposal);
  await until("fund collected the repayment", /Accept the repayment: confirmed/);
  await open("/originator");
  await js(`Array.from(document.querySelectorAll('[role="tab"]')).find(tab => tab.textContent.startsWith("Repaid")).click()`);
  await until("SCD burned the returned bond", /Bond burned after collection/, loanText);
  await shot("originator-burned");

  await open("/network");
  expect("timeline lists the steps, with the parties' names", /issue.credit/.test(await text()));
  expect("the borrower took the loan without a click", /take.loan/.test(await text()));
  const subject = proposal.slice(0, 10) + "…" + proposal.slice(-6);
  const route = await js(`Array.from(document.querySelectorAll('[aria-label="Messages"] .activity-row'))
    .filter(row => row.querySelector(".identifier")?.textContent === ${JSON.stringify(subject)})
    .map(row => row.querySelector("h3").textContent.trim()).reverse()`);
  const scd = "SCD (originator)", borrower = "Company A (borrower)", fund = "FIDC 2 (second fund)";
  expect("the timeline retains every handoff for this loan in order", JSON.stringify(route) === JSON.stringify([
    `${scd} → ${borrower}: terms`, `${borrower} → ${scd}: acceptance`, `${scd} → ${fund}: funding`,
    `${fund} → ${scd}: escrow`, `${borrower} → ${scd}: repayment`, `${scd} → ${fund}: repayment`,
  ]));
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
