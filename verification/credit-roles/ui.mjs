// Walk the desks of the credit demo with one backend per role in headless Chrome over its
// DevTools protocol: click the real buttons at each role's own desk, wait for the other desks
// to update by themselves and read them. Each desk is its own app on its own port. It proposes
// a loan to the second investor, so that fund needs 120 stablecoins, and one to the first fund,
// which sells the bond to the second investor. It reads the authority's account list and the
// bond holder at the originator's desk. Needs Node 22 or later.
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
  ? js(`[...document.querySelectorAll(".activity-row")].find(r => r.querySelector("h3, b")?.innerText.trim() === ${JSON.stringify(row)})?.innerText ?? ""`)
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
// The amounts shown for each account on the authority's desk.
const ledger = () => js(`Object.fromEntries([...document.querySelectorAll(".account-row")].map((row) => {
  const name = row.querySelector("h3").innerText.trim().replace(/\\s*Blocked$/, "");
  const facts = [...row.querySelectorAll(".facts > span")].map((fact) => fact.innerText.trim());
  const value = (label) => {
    const prefix = label + " ";
    return facts.find((fact) => fact.startsWith(prefix))?.slice(prefix.length);
  };
  const number = (value) => {
    const match = value?.match(/^[0-9,]+/);
    return match ? Number(match[0].replaceAll(",", "")) : null;
  };
  const text = value("Balance") ?? facts.find((fact) => fact === "Not decrypted");
  return [name, {
    balance: number(text),
    text,
    frozen: number(value("Frozen")),
    confiscated: number(value("Confiscated")),
  }];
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
try {
  const titles = { originator: "Originator", fund: "Fund (creditor)", investor: "Second investor", borrower: "Borrower", authority: "Stablecoin authority", holder: "Account holder", recovery: "Recovery account" };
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

  // nobody told the originator: it reads from the chain which account took the bond
  await open("originator");
  await untilCard("originator desk shows who holds the bond", "120", /Bond holder\s*Second investor/);

  await open("authority");
  // an authority that already decrypts stops first, so that the walk shows before and after
  if (/Decrypting every block|Catching up/.test(await text())) await press("Stop decrypting");
  await until("authority has decrypted nothing", /Nothing is decrypted yet/);
  const hidden = await ledger();
  expect("no private account's balance is known before decrypting", hidden["Borrower"].text === "Not decrypted" && hidden["Second investor"].text === "Not decrypted");
  expect("the authority desk has no note list and no per-note button", !/Its transaction|Decrypt this note/.test(await text()));
  await shot("authority-before");
  await press("Decrypt everything");
  await until("authority decrypts every block", /Decrypting every block as it arrives/);
  await untilLedger("the authority shows the decrypted balances", (rows) => rows["Borrower"].balance != null && rows["Second investor"].balance != null);
  await until("authority's ledger matches the supply", /Matches supply/);
  await until("authority's log names the payment", /Second investor sent 120 to Borrower, not yet claimed/);
  expect("the authority desk still shows no loan", /Loans and bonds known\s*None/.test(await text()));
  await shot("authority");
  const borrowerBefore = (await ledger())["Borrower"].balance;

  // the rest of the loan: the borrower needs the interest, which the authority mints
  await press("Mint", { amount: "12", target: "borrower" });
  await open("borrower");
  await until("borrower desk shows the loan note and the minted note by itself", /The loan note is on-chain[\s\S]*not yet claimed/);
  const own = await amount();
  await press("Claim received notes");
  await untilAmount("borrower claimed the interest", own + 12);
  await press("Take the loan");
  await until("borrower holds the principal", /Holds the principal\. The repayment is due/);
  await open("authority");
  await untilLedger("the authority sees the borrower holds the principal and the interest",
    (rows) => rows["Borrower"].balance === borrowerBefore + 132);
  await open("borrower");
  await press("Repay");
  await until("borrower repaid", /Repaid principal plus interest/);
  await open("investor");
  await until("investor desk shows the repayment note by itself", /The repayment note is on-chain/);
  await press("Accept the repayment");
  await until("investor was repaid and the bond is burned", /Repaid with interest\. The bond is burned/);
  await open("originator");
  await until("originator desk shows the bond burned in its faucet", /The faucet records the bond as burned/);
  await untilCard("originator desk names the last holder", "120", /Burned\. Last holder: Second investor/);
  await shot("originator-burned");

  // a secondary sale: a loan of 77 from the first fund, which sells the bond to the second investor
  await open("authority");
  await press("Mint", { amount: "77", target: "creditor" });
  await until("the mint is confirmed", /Mint: confirmed/);
  await open("fund");
  await until("fund desk shows the minted note", /not yet claimed/);
  await press("Claim received notes");
  await until("fund claimed", /Claim received notes: confirmed/);
  await open("originator");
  await press("Send the terms", { principal: "77", interestPercent: "5", creditor: "creditor" });
  await untilCard("originator desk shows the second loan, not issued", "77", /Bond\s*Not issued/);
  await open("borrower");
  await press("Accept the terms");
  await open("originator");
  await press("Issue the bond");
  await untilCard("originator desk shows the bond in the issue note", "77", /The issue note, waiting for the fund/);
  await open("fund");
  await press("Fund the loan");
  await until("fund holds the bond", /Holds the bond\. Watching the chain for the repayment note/);
  await open("originator");
  await untilCard("originator desk shows the first fund as holder", "77", /Bond holder\s*Fund \(creditor\)/);
  await open("fund");
  await press("Offer to the other fund", { price: "77" });
  await until("fund offered the bond", /The bond is in the sale note, waiting for the buyer/);
  await open("originator");
  await untilCard("originator desk shows the bond offered, read from the chain", "77", /Offered by Fund \(creditor\) in a private note, not yet taken/);
  await open("investor");
  await until("investor desk shows the offer and the sale note", /Offered this bond\. The sale note is on-chain/);
  await press("Buy the bond");
  await until("investor holds the bought bond", /Holds the bond\. Watching the chain for the repayment note/);
  await open("originator");
  await untilCard("originator desk shows the second investor as holder after the sale", "77", /Bond holder\s*Second investor/);
  await shot("originator-after-sale");

  // a seizure: the authority gives the holder 100, blocks it, takes 60 and re-mints them
  await open("recovery");
  const recovered = await amount();
  await open("holder");
  const available = await amount();
  await open("authority");
  await press("Mint", { amount: "100", target: "holder" });
  await open("holder");
  await until("holder desk shows the minted note", /not yet claimed/);
  await press("Claim received notes");
  await untilAmount("holder's balance grew by 100", available + 100);
  await open("authority");
  const supply = await amount();
  const seized = (await untilLedger("the authority lists the holder", (rows) => rows["Account holder"]))["Account holder"].confiscated;
  const frozen = (wanted) => (rows) => {
    const holder = rows["Account holder"];
    return holder.frozen === wanted && holder.balance === available + 100 - wanted;
  };
  await press("Freeze", { amount: "35" }, "Account holder");
  await untilLedger("freezing 35 reduces the holder's available balance by 35", frozen(35));
  expect("freezing preserves supply", await amount() === supply);
  await open("holder");
  await untilAmount("holder's desk deducts the frozen 35", available + 65);
  expect("the holder's card shows the frozen amount", (await text()).split("\n").includes("Frozen 35"));
  await open("authority");
  await press("Unfreeze", { amount: "36" }, "Account holder");
  await until("the desk rejects releasing more than 35", /between 1 and 35/, 240, "Account holder");
  await press("Unfreeze", { amount: "15" }, "Account holder");
  await untilLedger("releasing 15 restores them to the holder's available balance", frozen(20));
  await press("Unfreeze", { amount: "20" }, "Account holder");
  await untilLedger("releasing the rest restores the holder's available balance", frozen(0));
  expect("unfreezing preserves supply", await amount() === supply);
  await press("Block", {}, "Account holder");
  await until("the holder is blocked", /Account holder\s*Blocked/);
  await open("holder");
  await press("Send in a private note", { amount: "40" });
  await until("the blocked holder's transfer is rejected", /Send stablecoins: rejected[\s\S]*account is blocked/);
  await open("authority");
  await press("Confiscate", { amount: "60" }, "Account holder");
  await until("the confiscation is confirmed", /Confiscate: confirmed/);
  await untilLedger("confiscating 60 reduces the holder's available balance by 60",
    (rows) => rows["Account holder"].confiscated === seized + 60 && rows["Account holder"].balance === available + 40);
  await until("authority's ledger matches the supply after the confiscation", /Matches supply/);
  await shot("authority-confiscated");
  await open("holder");
  await untilAmount("holder's desk deducts the confiscated 60", available + 40);
  const confiscated = new Intl.NumberFormat("en-US").format(seized + 60);
  expect("the holder's card shows the confiscated amount", (await text()).split("\n").includes(`Confiscated ${confiscated}`));
  await open("authority");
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
  await untilLedger("the holder's available balance reflects the payment and the recovery account holds the 60",
    (rows) => rows["Account holder"].balance === available && rows["Recovery account"].balance === recovered + 60);
  await until("authority's log names the holder's payment", /Account holder sent 40 to an account the authority cannot name, not yet claimed/);
  await until("authority's ledger matches the supply after the seizure", /Matches supply/);
  await shot("authority-seizure");

  await open("holder");
  const links = await js(`Array.from(document.links, (link) => ({ href: link.href, target: link.target, text: link.textContent.trim() }))`);
  const account = links.find(({ href }) => new URL(href).pathname.startsWith("/account/"));
  expect("the holder's account ID links to Midenscan",
    account?.target === "_blank" && account.href === `${explorerOrigin}/account/${account.text}`);
  if (!publicMode) {
    await send("Page.navigate", { url: account.href });
    await until("Midenscan loads the holder's account ID", /Account ID/, 90);
    await shot("midenscan-account");
  }
  console.log("ui passed");
} finally {
  ws.close(); chrome.kill();
}
