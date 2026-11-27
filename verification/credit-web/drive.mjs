// Drive the credit demo's HTTP API through the scenarios of the protocol's test and a secondary
// sale, with real transactions, and check the facts the runner asserts. Along the way it
// compares the ledger the stablecoin authority keeps from the chain with every wallet's own
// balance and the faucet's supply, and the bond holder the originator reads from the chain with
// what the funds hold.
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
const holders = ["creditor", "investor", "borrower", "holder", "recovery"];
/// The authority's ledger at rest: it has read up to the chain tip, its balance of every account
/// is that account's own, and balances plus what is in transit, less what is confiscated, is the
/// supply in the faucet's public storage. `inTransit` is what no account has claimed yet.
async function reconcile(what, inTransit = 0) {
  let current;
  for (let i = 0; i < 40; i++) {
    current = await settled();
    const authority = current.roles.authority;
    if (authority.tracking.decrypting && authority.tracking.caughtUp && authority.totals.inTransit === inTransit &&
      holders.every((role) => customer(current, role).balance === balance(current, role))) break;
    await sleep(2000);
  }
  const authority = current.roles.authority;
  check(`ledger of ${what}: every account's balance is the wallet's own`,
    holders.map((role) => customer(current, role).balance), holders.map((role) => balance(current, role)));
  const totals = authority.totals;
  check(`ledger of ${what}: in transit, and balances plus in transit less confiscated is the supply`,
    [totals.inTransit, totals.held + totals.inTransit - totals.confiscated, totals.matchesSupply], [inTransit, authority.supply, true]);
  return current;
}
/// Wait until the originator's ledger shows the bond of a loan in this state, with this desk.
async function bondIs(loan, state, role = null) {
  let bond;
  for (let i = 0; i < 40; i++) {
    bond = (await settled()).roles.originator.loans.find((l) => l.id === loan).bond;
    if (bond.state === state && (bond.role ?? null) === role) break;
    await sleep(2000);
  }
  check(`originator's ledger, read from the chain with its key: the bond`, [bond.state, bond.role ?? null], [state, role]);
  return bond;
}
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
  await bondIs(loan.id, "issue-note");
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
  check("the issuer read the new blocks", now.roles.authority.tracking.readThrough > before, true);
  current = now;
}

if (stages.includes("tracking")) {
  console.log("== tracking: issuer_tracks_private_stablecoin_transfers ==");
  const amount = Math.min(balance(current, "creditor"), 1000);
  const [creditor, borrower] = [balance(current, "creditor"), balance(current, "borrower")];
  current = await act("pay", { actor: "creditor", target: "borrower", amount });
  if (!current.roles.authority.tracking.decrypting) {
    check("no balance is known before decrypting", [customer(current, "creditor").balance, current.roles.authority.totals, current.roles.authority.tracking.privateNotes > 0], [null, null, true]);
    await act("decrypt");
    await refused("decrypt", {}, "already decrypts");
  }
  current = await reconcile("the unclaimed payment", amount);
  check("authority's ledger: the amount left the creditor and is in transit to the borrower",
    [customer(current, "creditor").balance, customer(current, "borrower").balance, customer(current, "borrower").inTransit],
    [creditor - amount, borrower, amount]);
  await act("claim", { actor: "borrower" });
  current = await reconcile("the claimed payment");
  check("borrower's balance", balance(current, "borrower"), borrower + amount);

  await act("pay", { actor: "borrower", target: "creditor", amount: borrower + amount });
  current = await reconcile("the unclaimed repayment", borrower + amount);
  check("authority's ledger: the repayment is in transit to the creditor", customer(current, "creditor").inTransit, borrower + amount);
  await act("claim", { actor: "creditor" });
  current = await reconcile("the repayment");
  check("creditor's balance", balance(current, "creditor"), creditor + borrower);
  check("borrower's balance", balance(current, "borrower"), 0);
}

if (stages.includes("bond")) {
  console.log("== bond: credit_issuance_and_repayment ==");
  let loan;
  [current, loan] = await originate(current, 1000, 5);
  const [creditor, id] = [balance(current, "creditor"), { loan: loan.id }];
  await refused("fund-loan", { actor: "investor", ...id }, "knows no loan");
  current = await act("fund-loan", { actor: "creditor", ...id });
  check("creditor holds the bond", current.roles.creditor.loans.find((l) => l.id === loan.id).holdsBond, true);
  check("creditor paid the principal", balance(current, "creditor"), creditor - 1000);
  await bondIs(loan.id, "held", "creditor");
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

  await bondIs(loan.id, "burned", "creditor");

  // the issuer follows the money and learns nothing of the bond
  if (current.roles.authority.tracking.decrypting) {
    current = await reconcile("the repaid loan");
    check("the issuer knows no loan", current.roles.authority.loans, null);
    check("the notes holding the bond stay closed to the issuer", current.roles.authority.tracking.notOurs > 0, true);
  }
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
  await bondIs(loan.id, "held", "creditor");
  current = await act("offer-sale", { actor: "creditor", price: 505, ...id });
  // nobody tells the originator of a sale: it decrypts the note the creditor put the bond into
  await bondIs(loan.id, "offered", "creditor");
  check("the investor received the terms from the creditor", current.roles.investor.loans.find((l) => l.id === loan.id).sale.price, 505);
  current = await act("buy-bond", { actor: "investor", ...id });
  check("investor holds the bond", current.roles.investor.loans.find((l) => l.id === loan.id).holdsBond, true);
  await bondIs(loan.id, "held", "investor");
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
  await bondIs(loan.id, "burned", "investor");
  if (current.roles.authority.tracking.decrypting) await reconcile("the sold and repaid loan");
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
  check("holder's balance on-chain is the confiscated amount", customer(current, "holder").publicBalance, taken);
  if (!current.roles.authority.tracking.decrypting) await act("decrypt");
  // the payee is an account outside the demo, which never claims
  current = await reconcile("the seizure", left);
  check("authority's ledger: the holder keeps what it cannot spend, and its payment names no known account",
    [customer(current, "holder").balance, customer(current, "holder").confiscated, current.roles.authority.totals.inTransitUnnamed], [taken, taken, left]);
}
console.log(`passed: ${stages.join(", ")}`);
