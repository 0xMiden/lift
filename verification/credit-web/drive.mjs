// Drive the credit demo's HTTP API through the scenarios of the protocol's test and a secondary
// sale, with real transactions, and check the facts the runner asserts. Along the way it
// compares the ledger the stablecoin authority keeps from the chain with every wallet's own
// balance and the faucet's supply, and the bond holder the originator reads from the chain with
// what the funds hold.
//
// An account claims the notes addressed to it by itself unless that is switched off. This script
// checks each step of the scenarios one by one, so it first switches every account to claiming
// by hand, and at the end switches one back and lets it claim a mint by itself. It also reads
// what each fund is shown and fails if the borrower's account is anywhere in it.
//
//   CREDIT_API=http://credit-api:57331 node drive.mjs [tracking] [bond] [sale] [ccb] [confiscation]
//
// The API has no host port. Run this where the API is reachable, for example inside the
// frontend's container: docker exec -i <credit-web container> node - < drive.mjs
const api = process.env.CREDIT_API ?? "http://credit-api:57331";
const wanted = process.argv.slice(2).filter((name) => !name.startsWith("-"));
const stages = wanted.length ? wanted : ["tracking", "bond", "sale", "ccb", "confiscation"];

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
/// Start an action, wait for it and return the state. `expected` is its outcome. One step runs
/// at a time, and an account may be claiming by itself just now: the action is then asked for
/// again, and its result is the one this script started.
async function act(name, params = {}, expected = "confirmed") {
  let seen;
  for (let attempt = 0; ; attempt++) {
    seen = (await settled()).results.length;
    const response = await fetch(`${api}/actions/${name}?${new URLSearchParams(params)}`, { method: "POST" });
    const body = await response.text();
    if (response.status === 202) break;
    if (response.status !== 400 || !body.includes("Another step") || attempt >= 120) {
      throw new Error(`${name} was not started: ${response.status} ${body}`);
    }
    await sleep(1500);
  }
  let current, result;
  do {
    current = await settled();
    result = current.results.slice(seen).find((candidate) => candidate.action === name && !candidate.label.includes("(automatic)"));
    if (!result) await sleep(1000);
  } while (!result);
  console.log(`${result.outcome.toUpperCase()}  ${name} ${JSON.stringify(params)}\n    ${result.message}`);
  report(current);
  if (result.outcome !== expected) throw new Error(`${name}: expected ${expected}`);
  current.lastResult = result;
  return current;
}
/// An action the API must refuse to start.
async function refused(name, params, reason) {
  let response, body;
  for (let attempt = 0; attempt < 120; attempt++) {
    response = await fetch(`${api}/actions/${name}?${new URLSearchParams(params)}`, { method: "POST" });
    body = await response.text();
    if (response.status !== 400 || !body.includes("Another step")) break;
    await sleep(1500);
  }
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
/// What a fund is shown of a loan holds neither the borrower's account nor whether the borrower
/// accepted. The borrower's own part of the state is the control: it holds its account.
function fundsBlind(current, when) {
  const borrower = current.roles.borrower.account.replace(/^0x/, "");
  for (const fund of ["creditor", "investor"]) {
    const visible = current.roles[fund];
    const shown = JSON.stringify(visible, function(key, value) {
      if (key === "repaymentSender" && this.repaymentSeen) return undefined;
      if (key === "sender" && this.script === "SWAP" && visible.loans.some((l) => l.repaymentSender === value)) return undefined;
      return value;
    });
    if (shown.includes(borrower)) throw new Error(`the ${fund} is shown the borrower's account (${when})`);
    if (current.roles[fund].loans.some((loan) => "borrower" in loan || "accepted" in loan)) {
      throw new Error(`the ${fund} is shown a borrower or an acceptance (${when})`);
    }
  }
  if (!JSON.stringify(current.roles.borrower.loans).includes(borrower)) throw new Error("the control failed: the borrower's loans lack its account");
  console.log(`  check  no fund is shown the borrower's account (${when})`);
}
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
async function waitLoan(role, loan, predicate, attempts = 150) {
  for (let attempt = 0; attempt < attempts; attempt++) {
    const current = await settled();
    if (predicate(current.roles[role].loans.find((item) => item.id === loan))) return current;
    await sleep(1500);
  }
  throw new Error(`timed out waiting for loan ${loan} at ${role}`);
}

async function originate(current, principal, percent) {
  const before = new Set(current.roles.originator.loans.map((loan) => loan.id));
  current = await act("propose-loan", { principal, interestPercent: percent, borrower: "borrower" });
  const loan = current.roles.originator.loans.find((entry) => !before.has(entry.id));
  const id = { loan: loan.id };
  check("agreed principal and interest", [loan.principal, loan.repayment], [principal, principal + loan.interest]);
  await refused("issue-bond", id, "unspent authorization and funded escrow");
  current = await act("accept-terms", id);
  check("the borrower authorized on chain", current.lastResult.shape.kinds, ["own"]);
  check("funds have not received an offer", ["creditor","investor"].map((f) => current.roles[f].loans.some((l) => l.id === loan.id)), [false,false]);
  await waitLoan("originator", loan.id, (l) => l?.accepted);
  current = await act("offer-loan", { ...id, creditor: "creditor" });
  fundsBlind(current, "the offer");
  return [await hold(current, "creditor", principal), loan];
}

async function issueAndClaim(loan) {
  const id = { loan: loan.id };
  let current = await waitLoan("originator", loan.id, (l) => l?.bondStatus === "issued");
  const issues = current.results.filter((step) => step.action === "issue-bond" && step.facts.loan === loan.id);
  check("one final issuance receipt", issues.map((step) => step.outcome), ["confirmed"]);
  check("SCD issued this loan once, automatically", issues.map((step) => step.facts.automatic), [true]);
  const [step] = issues;
  const own = current.roles.originator.transactions.filter((tx) => tx.step === step.id);
  check("one signed SCD issuance", [step.shape.kinds, own.length, own[0].account.id], [["own"], 1, current.roles.originator.account]);
  check("issuance consumes the two notes in protocol order", own[0].inputs.map((n) => n.script), ["MINT_ON_PAYMENT", "ESCROW"]);
  check("issuance delivers two private P2IDs", own[0].outputs.filter((n) => !n.fee).map((n) => [n.script, n.noteType]), [["P2ID","private"],["P2ID","private"]]);
  for (const role of holders) check(`${role} has no SCD issuance card`, current.roles[role].transactions.some((tx) => tx.step === step.id), false);
  await refused("issue-bond", id, "unspent authorization and funded escrow");
  await waitLoan("creditor", loan.id, (l) => l?.bondClaimable || l?.holdsBond);
  current = await act("claim-bond", { ...id, actor: "creditor" });
  await waitLoan("borrower", loan.id, (l) => l?.loanNoteSeen);
  return current;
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

{
  // The scenarios below look at every note in transit before it is claimed.
  const accounts = ["creditor", "investor", "borrower", "holder", "recovery"];
  check("every account claims by itself by default, or was switched before", accounts.map((role) => typeof current.roles[role].autoClaim), accounts.map(() => "boolean"));
  for (const role of accounts) {
    if (current.roles[role].autoClaim) current = await act("manual-claim", { actor: role });
  }
  check("every account now claims by hand", accounts.map((role) => current.roles[role].autoClaim), accounts.map(() => false));
  await refused("manual-claim", { actor: "holder" }, "already claims only when asked");
}

if (stages.includes("tracking")) {
  console.log("== tracking: issuer_tracks_private_stablecoin_transfers, between the two funds ==");
  // A fund and the borrower do not pay each other by name: the originator stands between them.
  for (const [actor, target] of [["creditor", "borrower"], ["investor", "borrower"], ["borrower", "creditor"], ["borrower", "investor"]]) {
    await refused("pay", { actor, target, amount: 1 }, "do not pay each other directly");
  }
  const amount = Math.min(balance(current, "creditor"), 1000);
  const back = amount + 50;
  const [creditor, investor] = [balance(current, "creditor"), balance(current, "investor")];
  current = await act("pay", { actor: "creditor", target: "investor", amount });
  if (!current.roles.authority.tracking.decrypting) {
    check("no balance is known before decrypting", [customer(current, "creditor").balance, current.roles.authority.totals, current.roles.authority.tracking.privateNotes > 0], [null, null, true]);
    await act("decrypt");
    await refused("decrypt", {}, "already decrypts");
  }
  current = await reconcile("the unclaimed payment", amount);
  check("authority's ledger: the amount left the first fund and is in transit to the second",
    [customer(current, "creditor").balance, customer(current, "investor").balance, customer(current, "investor").inTransit],
    [creditor - amount, investor, amount]);
  await act("claim", { actor: "investor" });
  current = await reconcile("the claimed payment");
  check("the second fund's balance", balance(current, "investor"), investor + amount);

  await act("pay", { actor: "investor", target: "creditor", amount: back });
  current = await reconcile("the unclaimed payment back", back);
  check("authority's ledger: the payment back is in transit to the first fund", customer(current, "creditor").inTransit, back);
  await act("claim", { actor: "creditor" });
  current = await reconcile("the payment back");
  check("the first fund's balance", balance(current, "creditor"), creditor + 50);
  check("the second fund's balance", balance(current, "investor"), investor - 50);
  check("the messages about payments never ran between a fund and the borrower",
    current.messages.filter((m) => m.kind === "payment" && [m.from, m.to].includes("borrower") && ["creditor", "investor"].some((fund) => [m.from, m.to].includes(fund))), []);
}

if (stages.includes("bond")) {
  console.log("== bond: credit_issuance_and_repayment ==");
  let loan;
  [current, loan] = await originate(current, 1000, 5);
  const [creditor, id] = [balance(current, "creditor"), { loan: loan.id }];
  await refused("fund-loan", { actor: "investor", ...id }, "knows no loan");
  current = await act("fund-loan", { actor: "creditor", ...id });
  check("creditor reserved funds before the bond was issued", current.roles.creditor.loans.find((l) => l.id === loan.id).holdsBond, false);
  check("creditor paid the principal", balance(current, "creditor"), creditor - 1000);
  const funding = current.lastResult;
  check("funding the loan is one transaction of the fund's, which only the fund is shown",
    [funding.shape.kinds, ...["creditor", "originator", "borrower"].map((role) => current.roles[role].transactions.filter((record) => record.step === funding.id).map((record) => record.kind))],
    [["own"], ["own"], [], []]);
  fundsBlind(current, "the escrow");
  if (current.roles.authority.tracking.decrypting) await reconcile("the escrow", loan.principal);
  current = await issueAndClaim(loan);
  await bondIs(loan.id, "held", "creditor");
  if (current.roles.authority.tracking.decrypting) await reconcile("the issued principal", loan.principal);
  current = await hold(current, "borrower", loan.interest);
  const borrower = balance(current, "borrower");
  current = await act("take-loan", id);
  check("borrower holds principal plus its own", balance(current, "borrower"), borrower + 1000);
  current = await act("repay", id);
  check("borrower paid principal plus interest", balance(current, "borrower"), borrower + 1000 - loan.repayment);
  await waitLoan("creditor", loan.id, (l) => l?.repaymentSeen);
  current = await act("accept-repayment", { actor: "creditor", ...id });
  current = await waitLoan("creditor", loan.id, (l) => l?.burned);
  const mine = current.roles.creditor.loans.find((l) => l.id === loan.id);
  check("creditor no longer holds the bond, which is burned", [mine.holdsBond, mine.burned], [false, true]);
  check("the loan's stage at the fund and the borrower", [mine.stage, current.roles.borrower.loans.find((l) => l.id === loan.id).stage], ["repaid", "repaid"]);
  check("only the collecting holder received the repayment sender", [mine.repaymentSender, current.roles.investor.loans.find((l) => l.id === loan.id)?.repaymentSender ?? null], [current.roles.borrower.account, null]);
  check("creditor holds principal plus interest", balance(current, "creditor"), creditor + loan.interest);
  current = await waitLoan("originator", loan.id, (l) => l?.bondStatus === "burned");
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
  current = await issueAndClaim(loan);
  await refused("buy-bond", { actor: "investor", ...id }, "knows no loan");
  await bondIs(loan.id, "held", "creditor");
  current = await act("offer-sale", { actor: "creditor", price: 505, ...id });
  // nobody tells the originator of a sale: it decrypts the note the creditor put the bond into
  await bondIs(loan.id, "offered", "creditor");
  check("the investor received the amounts and the price from the creditor", current.roles.investor.loans.find((l) => l.id === loan.id).sale.price, 505);
  fundsBlind(current, "the bond offered to the second fund");
  current = await hold(current, "borrower", loan.interest);
  current = await act("take-loan", id);
  current = await act("repay", id);
  check("repayment waits for the sale", current.roles.creditor.loans.find((l) => l.id === loan.id).repaymentSeen, false);
  current = await act("buy-bond", { actor: "investor", ...id });
  check("investor holds the bond", current.roles.investor.loans.find((l) => l.id === loan.id).holdsBond, true);
  await bondIs(loan.id, "held", "investor");
  check("creditor no longer holds it", current.roles.creditor.loans.find((l) => l.id === loan.id).holdsBond, false);
  current = await act("claim", { actor: "creditor" });
  check("creditor was paid the price", balance(current, "creditor"), creditor - 500 + 505);
  await refused("accept-repayment", { actor: "creditor", ...id }, "does not hold the bond");
  current = await waitLoan("investor", loan.id, (l) => l?.repaymentSeen);
  current = await act("accept-repayment", { actor: "investor", ...id });
  check("investor collected the repayment", balance(current, "investor"), investor - 505 + loan.repayment);
  check("the buyer alone receives repayment metadata", [current.roles.investor.loans.find((l) => l.id === loan.id).repaymentSender, current.roles.creditor.loans.find((l) => l.id === loan.id).repaymentSender ?? null], [current.roles.borrower.account, null]);
  current = await waitLoan("originator", loan.id, (l) => l?.bondStatus === "burned");
  check("bond in the faucet's public storage", current.roles.originator.loans.find((l) => l.id === loan.id).bondStatus, "burned");
  await bondIs(loan.id, "burned", "investor");
  if (current.roles.authority.tracking.decrypting) await reconcile("the sold and repaid loan");
}

if (stages.includes("ccb")) {
  console.log("== CCB: seize a listed bond, sell the replacement, then collect ==");
  let loan;
  [current, loan] = await originate(current, 120, 5);
  const id = { loan: loan.id };
  const creditor = { actor: "creditor", ...id };
  const investor = { actor: "investor", ...id };
  const mine = (role) => current.roles[role].loans.find((l) => l.id === loan.id);
  await act("fund-loan", creditor);
  current = await issueAndClaim(loan);
  current = await hold(current, "borrower", loan.interest);
  current = await hold(current, "creditor", 121);
  await act("take-loan", id);
  await act("offer-sale", { ...creditor, price: 119 });
  await bondIs(loan.id, "offered", "creditor");
  await act("freeze-bond", id);
  for (const role of ["borrower", "creditor", "investor"]) {
    await waitLoan(role, loan.id, (l) => l?.bondFrozen);
  }
  await refused("buy-bond", investor, "frozen this CCB");
  await refused("repay", id, "frozen this CCB");
  await waitLoan("originator", loan.id, (l) => l?.actions.includes("seize-bond"), 600);
  await act("seize-bond", { ...id, target: "investor" });
  current = await waitLoan("investor", loan.id, (l) => l?.bondClaimable);
  check("the old listing is retired", mine("investor").sale, null);
  fundsBlind(current, "replacement delivery");
  current = await act("claim-bond", investor);
  await bondIs(loan.id, "held", "investor");
  const before = ["creditor", "investor"].map((role) => balance(current, role));
  await act("offer-sale", { ...investor, price: 121 });
  await waitLoan("creditor", loan.id, (l) => l?.actions.includes("buy-bond"));
  current = await act("buy-bond", creditor);
  check("the buyer cannot list the replacement again", mine("creditor").actions.includes("offer-sale"), false);
  await refused("offer-sale", creditor, "already been offered for sale");
  await bondIs(loan.id, "held", "creditor");
  current = await act("claim", { actor: "investor" });
  check("the replacement seller received the price", balance(current, "investor"), before[1] + 121);
  await act("repay", id);
  await waitLoan("creditor", loan.id, (l) => l?.repaymentSeen);
  current = await act("accept-repayment", creditor);
  check("the buyer collected on the original terms", balance(current, "creditor"), before[0] - 121 + loan.repayment);
  await waitLoan("borrower", loan.id, (l) => l?.repaid);
  await bondIs(loan.id, "burned", "creditor");
  check("the cash authority knows no loan", current.roles.authority.loans, null);
  if (current.roles.authority.tracking.decrypting) await reconcile("the replaced and repaid CCB");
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
  // the holder still holds everything and can spend what was not confiscated
  check("holder's desk: held, available, frozen, confiscated",
    [current.roles.holder.balance, current.roles.holder.availableBalance, current.roles.holder.frozenAmount, current.roles.holder.confiscatedAmount],
    [holder, String(left), "0", String(taken)]);
  await refused("pay", { actor: "holder", amount: left + 1 }, `between 1 and ${left}`);
  current = await act("pay", { actor: "holder", amount: left });
  check("holder's balance on-chain is the confiscated amount", customer(current, "holder").publicBalance, taken);
  if (!current.roles.authority.tracking.decrypting) await act("decrypt");
  // the payee is an account outside the demo, which never claims
  current = await reconcile("the seizure", left);
  check("authority's ledger: the holder keeps what it cannot spend, and its payment names no known account",
    [customer(current, "holder").balance, customer(current, "holder").confiscated, current.roles.authority.totals.inTransitUnnamed], [taken, taken, left]);
}
{
  console.log("== automatic claiming: an account takes what is addressed to it without being asked ==");
  const before = balance(current, "investor");
  current = await act("auto-claim", { actor: "investor" });
  check("the investor claims by itself", current.roles.investor.autoClaim, true);
  await act("mint", { target: "investor", amount: 7 });
  let claimed;
  for (let i = 0; i < 120 && !claimed; i++) {
    await sleep(2000);
    current = await settled();
    claimed = current.results.findLast((result) => result.action === "claim" && result.role === "investor" && result.label === "Claim received notes (automatic)");
  }
  check("the investor's account claimed the mint by itself", [claimed?.outcome, balance(current, "investor")], ["confirmed", before + 7]);
  check("the automatic claim is a step of its own with its transaction record",
    [claimed.facts.automatic, claimed.shape.kinds, current.roles.investor.transactions.filter((record) => record.step === claimed.id).map((record) => record.kind)],
    [true, ["own"], ["own"]]);
  for (const role of ["creditor", "borrower", "holder", "recovery"]) current = await act("auto-claim", { actor: role });
  check("every account claims by itself again", ["creditor", "investor", "borrower", "holder", "recovery"].map((role) => current.roles[role].autoClaim), [true, true, true, true, true]);
}
console.log(`passed: ${stages.join(", ")}`);
