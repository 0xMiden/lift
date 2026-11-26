// Drive the credit demo's HTTP API through the three scenarios of the protocol's test and a
// secondary sale, with real transactions, and check the facts the runner asserts.
//
//   CREDIT_API=http://credit-api:57331 node drive.mjs [tracking] [bond] [sale] [confiscation]
//
// The API has no host port. Run this where the API is reachable, for example inside the
// frontend's container: docker exec -i <credit-web container> node - < drive.mjs
const api = process.env.CREDIT_API ?? "http://credit-api:57331";
const wanted = process.argv.slice(2).filter((name) => !name.startsWith("-"));
const stages = wanted.length ? wanted : ["tracking", "bond", "sale", "confiscation"];

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function state() {
  return (await fetch(api + "/state")).json();
}
async function settled() {
  for (;;) {
    const current = await state();
    if (!current.running) return current;
    await sleep(2000);
  }
}
let logged = 0;
function report(current) {
  for (const event of current.log.slice(logged)) {
    console.log(`    ${event.kind.padEnd(11)} ${event.label}  ${event.transaction ?? event.detail}  block ${event.block ?? "-"}`);
  }
  logged = current.log.length;
}
/// Start an action, wait for it and return the state. `expected` is its outcome.
async function act(name, params = {}, expected = "confirmed") {
  const response = await fetch(`${api}/actions/${name}?${new URLSearchParams(params)}`, { method: "POST" });
  const body = await response.text();
  if (response.status !== 202) throw new Error(`${name} was not started: ${response.status} ${body}`);
  const current = await settled();
  const result = current.lastResult;
  console.log(`${result.outcome.toUpperCase()}  ${name} ${JSON.stringify(params)}\n    ${result.message}`);
  report(current);
  if (result.action !== name || result.outcome !== expected) throw new Error(`${name}: expected ${expected}`);
  return current;
}
/// An action the API must refuse to start.
async function refused(name, params, reason) {
  const response = await fetch(`${api}/actions/${name}?${new URLSearchParams(params)}`, { method: "POST" });
  const body = await response.text();
  if (response.status !== 400 || !body.includes(reason)) {
    throw new Error(`${name} should be refused with "${reason}": ${response.status} ${body}`);
  }
  console.log(`REFUSED  ${name} ${JSON.stringify(params)}\n    ${body}`);
}
function check(what, actual, expected) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`${what}: expected ${JSON.stringify(expected)}, found ${JSON.stringify(actual)}`);
  }
  console.log(`  check  ${what}: ${JSON.stringify(actual)}`);
}
const balance = (current, role) => current.roles[role].balance;
const customer = (current, role) => current.roles.authority.customers.find((c) => c.role === role);
/// The issuer's reading of the one note `sender` created that it has not been asked about.
const known = new Set();
function fresh(current, sender) {
  const notes = current.roles.authority.notes.filter(
    (note) => note.sender === current.roles[sender].account && !known.has(note.note),
  );
  if (notes.length !== 1) throw new Error(`expected one new note from the ${sender}, found ${notes.length}`);
  known.add(notes[0].note);
  return notes[0];
}
const reading = (current, id) => current.roles.authority.notes.find((note) => note.note === id);
/// Top the party up to `amount` with a mint and a claim.
async function hold(current, role, amount) {
  const missing = amount - balance(current, role);
  if (missing <= 0) return current;
  await act("mint", { target: role, amount: missing });
  return act("claim", { actor: role });
}
/// Propose a loan and take it up to the borrower holding the principal.
async function originate(current, principal, percent) {
  const before = new Set(current.roles.originator.loans.map((loan) => loan.id));
  current = await act("propose-loan", { principal, interestPercent: percent, borrower: "borrower", creditor: "creditor" });
  const loan = current.roles.originator.loans.find((loan) => !before.has(loan.id));
  check("terms", [loan.principal, loan.interest, loan.repayment], [principal, loan.interest, principal + loan.interest]);
  check("borrower and creditor received the terms", [
    current.roles.borrower.loans.some((l) => l.id === loan.id),
    current.roles.creditor.loans.some((l) => l.id === loan.id),
    current.roles.investor.loans.some((l) => l.id === loan.id),
  ], [true, true, false]);
  await refused("issue-bond", { loan: loan.id }, "has not accepted");
  await refused("fund-loan", { actor: "creditor", loan: loan.id }, "has not seen the issue note");
  await act("accept-terms", { loan: loan.id });
  current = await act("issue-bond", { loan: loan.id });
  check("bond in the faucet's public storage", current.roles.originator.loans.find((l) => l.id === loan.id).bondStatus, "issued");
  current = await hold(current, "creditor", principal);
  return [current, loan];
}

let current = await settled();
report(current);
if (current.phase !== "ready") throw new Error(`the scenario is ${current.phase}: ${current.error}`);
console.log(`scenario ${current.scenario} ready at block ${current.block}`);
check("the issuer knows no loan", current.roles.authority.loans, null);
{
  // Every role follows the chain by itself: with no action, each one's sync reaches new blocks.
  const before = current.block;
  let now = current;
  for (let i = 0; i < 30 && now.roles.network.block <= before + 1; i++) {
    await sleep(2000);
    now = await state();
  }
  const roles = ["originator", "creditor", "investor", "borrower", "authority", "holder", "recovery"];
  const behind = roles.filter((role) => now.roles[role].sync.error || now.roles[role].sync.block <= before);
  check(`roles left behind block ${before} after the chain moved on, with no action`, behind, []);
  check("the issuer read the new blocks", now.roles.authority.readThrough > before, true);
  current = now;
}

if (stages.includes("tracking")) {
  console.log("== tracking: issuer_tracks_private_stablecoin_transfers ==");
  const amount = Math.min(balance(current, "creditor"), 1000);
  const [creditor, borrower] = [balance(current, "creditor"), balance(current, "borrower")];
  current = await act("pay", { actor: "creditor", target: "borrower", amount });
  let loan = fresh(current, "creditor");
  check("the note is seen and not decrypted", [loan.state, loan.amount], ["sealed", null]);
  current = await act("decrypt", { note: loan.note });
  loan = reading(current, loan.note);
  check("issuer read the principal", [loan.state, loan.amount, loan.spentBlock], ["decrypted", amount, null]);
  current = await act("claim", { actor: "borrower" });
  loan = reading(current, loan.note);
  check("issuer sees the loan note spent by the borrower", loan.spentBy, current.roles.borrower.account);
  check("borrower's balance", balance(current, "borrower"), borrower + amount);

  current = await act("pay", { actor: "borrower", target: "creditor", amount: borrower + amount });
  let repayment = fresh(current, "borrower");
  current = await act("decrypt", { transaction: repayment.transaction });
  repayment = reading(current, repayment.note);
  check("issuer read the repayment", [repayment.amount, repayment.spentBlock], [borrower + amount, null]);
  current = await act("claim", { actor: "creditor" });
  check("issuer sees the repayment spent by the creditor", reading(current, repayment.note).spentBy, current.roles.creditor.account);
  check("creditor's balance", balance(current, "creditor"), creditor + borrower);
  check("borrower's balance", balance(current, "borrower"), 0);
}

if (stages.includes("bond")) {
  console.log("== bond: credit_issuance_and_repayment ==");
  const from = current.block;
  let loan;
  [current, loan] = await originate(current, 1000, 5);
  const [creditor, id] = [balance(current, "creditor"), { loan: loan.id }];
  await refused("fund-loan", { actor: "investor", ...id }, "knows no loan");
  current = await act("fund-loan", { actor: "creditor", ...id });
  check("creditor holds the bond", current.roles.creditor.loans.find((l) => l.id === loan.id).holdsBond, true);
  check("creditor paid the principal", balance(current, "creditor"), creditor - 1000);
  current = await hold(current, "borrower", loan.interest);
  const borrower = balance(current, "borrower");
  current = await act("take-loan", id);
  check("borrower holds principal plus its own", balance(current, "borrower"), borrower + 1000);
  current = await act("repay", id);
  check("borrower paid principal plus interest", balance(current, "borrower"), borrower + 1000 - loan.repayment);
  current = await act("accept-repayment", { actor: "creditor", ...id });
  const mine = current.roles.creditor.loans.find((l) => l.id === loan.id);
  check("creditor no longer holds the bond, which is burned", [mine.holdsBond, mine.burned], [false, true]);
  check("creditor holds principal plus interest", balance(current, "creditor"), creditor + loan.interest);
  check("bond in the faucet's public storage", current.roles.originator.loans.find((l) => l.id === loan.id).bondStatus, "burned");

  // the issuer follows the money and learns nothing of the bond
  current = await act("decrypt", { from });
  const principal = fresh(current, "creditor");
  const repayment = fresh(current, "borrower");
  check("issuer read the loan note", [principal.amount, principal.spentBy], [1000, current.roles.borrower.account]);
  check("issuer read the repayment note", [repayment.amount, repayment.spentBy], [loan.repayment, current.roles.creditor.account]);
  check("the issuer knows no loan", current.roles.authority.loans, null);
  const unopened = current.roles.authority.notes.filter((note) => note.block >= from && note.state === "not-ours");
  check("the issue note holding the bond stays closed to the issuer", unopened.length >= 1, true);
}

if (stages.includes("sale")) {
  console.log("== sale: the creditor sells the bond before repayment (not in the protocol's test) ==");
  let loan;
  [current, loan] = await originate(current, 500, 4);
  const id = { loan: loan.id };
  current = await hold(current, "investor", 505);
  const [creditor, investor] = [balance(current, "creditor"), balance(current, "investor")];
  current = await act("fund-loan", { actor: "creditor", ...id });
  await refused("buy-bond", { actor: "investor", ...id }, "knows no loan");
  current = await act("offer-sale", { actor: "creditor", price: 505, ...id });
  check("the investor received the terms from the creditor", current.roles.investor.loans.find((l) => l.id === loan.id).sale.price, 505);
  current = await act("buy-bond", { actor: "investor", ...id });
  check("investor holds the bond", current.roles.investor.loans.find((l) => l.id === loan.id).holdsBond, true);
  check("creditor no longer holds it", current.roles.creditor.loans.find((l) => l.id === loan.id).holdsBond, false);
  current = await act("claim", { actor: "creditor" });
  check("creditor was paid the price", balance(current, "creditor"), creditor - 500 + 505);
  await refused("accept-repayment", { actor: "creditor", ...id }, "does not hold the bond");
  current = await hold(current, "borrower", loan.interest);
  current = await act("take-loan", id);
  current = await act("repay", id);
  current = await act("accept-repayment", { actor: "investor", ...id });
  check("investor collected the repayment", balance(current, "investor"), investor - 505 + loan.repayment);
  check("bond in the faucet's public storage", current.roles.originator.loans.find((l) => l.id === loan.id).bondStatus, "burned");
}

if (stages.includes("confiscation")) {
  console.log("== confiscation: stablecoin_confiscation_and_remint ==");
  const holder = customer(current, "holder").publicBalance;
  const [supply, recovery] = [current.roles.authority.supply, customer(current, "recovery").publicBalance];
  const [taken, left] = [300, holder - 300];
  const on = { target: "holder" };
  await refused("confiscate", { ...on, amount: taken }, "Block the account first");
  current = await act("block", on);
  check("holder is blocked", customer(current, "holder").blocked, true);
  current = await act("pay", { actor: "holder", amount: left }, "rejected");
  check("rejection", current.lastResult.message.includes("account is blocked"), true);
  current = await act("confiscate", { ...on, amount: taken });
  check("token supply after confiscation", current.roles.authority.supply, supply - taken);
  check("holder's (frozen, confiscated) amounts", [customer(current, "holder").frozen, customer(current, "holder").confiscated], [0, taken]);
  current = await act("remint");
  current = await act("claim", { actor: "recovery" });
  check("recovery account's balance on-chain", customer(current, "recovery").publicBalance, recovery + taken);
  check("token supply after re-mint", current.roles.authority.supply, supply);
  current = await act("unblock", on);
  check("holder's balance on-chain is unchanged", customer(current, "holder").publicBalance, holder);
  current = await act("pay", { actor: "holder", amount: left + 1 }, "rejected");
  check("rejection", current.lastResult.message.includes("neither frozen nor confiscated"), true);
  current = await act("pay", { actor: "holder", amount: left });
  let sent = fresh(current, "holder");
  current = await act("decrypt", { note: sent.note });
  sent = reading(current, sent.note);
  check("issuer read the amount the holder sent", [sent.state, sent.amount], ["decrypted", left]);
  check("holder's balance on-chain is the confiscated amount", customer(current, "holder").publicBalance, taken);
}
console.log(`passed: ${stages.join(", ")}`);
