// Drive the credit demo's role backends through the protocol test's scenarios and a secondary
// sale, with real transactions, and check the facts the runner asserts. Each role is called at
// its own API with its own token. What one role does reaches another only through the chain
// and the roles' own messages, so the script waits for it to show there.
//
// Two authorities follow a token from the chain alone, each with its own key. The stablecoin
// authority keeps a balance per account, which the script compares with every wallet's own
// balance and with the faucet's supply. The originator keeps the holder of each bond, which the
// script compares with what the funds hold.
//
//   CREDIT_TOKENS='{"originator":"…",…}' node drive.mjs <stage>...
//
// Stages: setup tracking bond-open bond-close sale confiscation. `drive.sh` runs them, and
// restarts backends between bond-open and bond-close.
const tokens = JSON.parse(process.env.CREDIT_TOKENS);
// On the backends' network each one is reached by its service name. CREDIT_URLS overrides that.
const urls = JSON.parse(process.env.CREDIT_URLS ?? "{}");
const stages = process.argv.slice(2);
const parties = ["originator", "creditor", "investor", "borrower", "authority", "holder", "recovery"];

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
async function call(role, path, method = "GET") {
  const response = await fetch(`${urls[role] ?? `http://credit-${role}:57331`}${path}`, {
    method,
    headers: { Authorization: `Bearer ${tokens[role]}` },
  });
  return [response.status, await response.text()];
}
/// A role's own state, with its view at `.view`.
async function state(role) {
  const [status, body] = await call(role, "/state");
  if (status !== 200) throw new Error(`${role}: /state answered ${status}`);
  const all = JSON.parse(body);
  all.view = all.roles[role];
  return all;
}
const logged = {};
function report(role, current) {
  for (const event of current.log.slice(logged[role] ?? 0)) {
    console.log(`    ${event.kind.padEnd(11)} ${event.label}  ${event.transaction ?? event.detail}  block ${event.block ?? "-"}`);
  }
  logged[role] = current.log.length;
}
/// Start one step at a role's backend, wait for it and return that role's state.
async function act(role, name, params = {}, expected = "confirmed") {
  const [status, body] = await call(role, `/actions/${name}?${new URLSearchParams(params)}`, "POST");
  if (status !== 202) throw new Error(`${role} ${name} was not started: ${status} ${body}`);
  let current;
  do {
    await sleep(1500);
    current = await state(role);
  } while (current.running);
  const result = current.lastResult;
  console.log(`${result.outcome.toUpperCase()}  ${role}: ${name} ${JSON.stringify(params)}\n    ${result.message}`);
  report(role, current);
  if (result.action !== name || result.outcome !== expected) throw new Error(`${role} ${name}: expected ${expected}`);
  return current;
}
/// A step the role's backend must refuse to start.
async function refused(role, name, params, reason) {
  const [status, body] = await call(role, `/actions/${name}?${new URLSearchParams(params)}`, "POST");
  if (status !== 400 || !body.includes(reason)) {
    throw new Error(`${role} ${name} should be refused with "${reason}": ${status} ${body}`);
  }
  console.log(`REFUSED  ${role}: ${name} ${JSON.stringify(params)}\n    ${body}`);
}
/// Wait until a role sees something, by its own sync or from a message, and return its view.
async function until(role, what, test, seconds = 120) {
  for (let i = 0; i < seconds; i++) {
    const current = await state(role);
    const found = test(current.view, current);
    if (found) {
      console.log(`  seen   ${role}: ${what}`);
      return current.view;
    }
    await sleep(1000);
  }
  throw new Error(`timed out waiting for the ${role} to see: ${what}`);
}
function check(what, actual, expected) {
  if (JSON.stringify(actual) !== JSON.stringify(expected)) {
    throw new Error(`${what}: expected ${JSON.stringify(expected)}, found ${JSON.stringify(actual)}`);
  }
  console.log(`  check  ${what}: ${JSON.stringify(actual)}`);
}
const view = async (role) => (await state(role)).view;
const balance = async (role) => (await view(role)).balance;
const loanOf = (party, id) => party.loans.find((loan) => loan.id === id);
const customer = (authority, role) => authority.customers.find((c) => c.role === role);
const holders = ["creditor", "investor", "borrower", "holder", "recovery"];
/// The authority's ledger at rest: it has read up to the chain tip, its balance of every account
/// is that account's own, and balances plus what is in transit, less what is confiscated, is the
/// supply in the faucet's public storage. `inTransit` is what no account has claimed yet.
async function reconcile(what, inTransit = 0) {
  const own = Object.fromEntries(await Promise.all(holders.map(async (role) => [role, await balance(role)])));
  const settled = (v) => v.tracking.decrypting && v.tracking.caughtUp && v.totals.inTransit === inTransit &&
    holders.every((role) => customer(v, role).balance === own[role]);
  let authority;
  try {
    authority = await until("authority", `its ledger equal to every wallet (${what})`, settled, 60);
  } catch (error) {
    const v = await view("authority");
    throw new Error(`${error.message}\n  wallets ${JSON.stringify(own)}\n  ledger ${JSON.stringify(v.customers.map((c) => [c.role, c.balance, c.inTransit]))} ${JSON.stringify(v.totals)}`);
  }
  const totals = authority.totals;
  check(`ledger of ${what}: balances, in transit, confiscated, supply`,
    [totals.held, totals.inTransit, totals.confiscated, totals.held + totals.inTransit - totals.confiscated, totals.matchesSupply],
    [Object.values(own).reduce((sum, amount) => sum + amount, 0), inTransit, totals.confiscated, authority.supply, true]);
  check("nobody outside the desks holds stablecoins", authority.others.filter((other) => other.balance !== 0), []);
  return authority;
}
/// Wait until the originator's ledger shows the bond of a loan in this state, with this desk.
async function bondIs(loan, state, role) {
  const originator = await until("originator", `the bond ${state}${role ? ` (${role})` : ""}, read from the chain with its key`,
    (v) => loanOf(v, loan)?.bond.state === state && (loanOf(v, loan).bond.role ?? null) === (role ?? null));
  return loanOf(originator, loan).bond;
}
/// Wait for a payment's details to arrive, then claim it.
async function claim(role) {
  await until(role, "a note addressed to it", (v) => v.unclaimed.length > 0);
  return act(role, "claim");
}
/// Top a party up to `amount` with a mint and a claim.
async function hold(role, amount) {
  const missing = amount - (await balance(role));
  if (missing <= 0) return;
  await act("authority", "mint", { target: role, amount: missing });
  await claim(role);
}
/// Propose a loan at the originator's desk and take it up to the bond being issued.
async function originate(principal, percent) {
  const before = new Set((await view("originator")).loans.map((loan) => loan.id));
  const originator = await act("originator", "propose-loan", { principal, interestPercent: percent, borrower: "borrower", creditor: "creditor" });
  const loan = originator.view.loans.find((candidate) => !before.has(candidate.id));
  check("terms", [loan.principal, loan.repayment], [principal, principal + loan.interest]);
  const id = { loan: loan.id };
  await until("borrower", "the terms, from the originator's message", (v) => loanOf(v, loan.id));
  await until("creditor", "the terms, from the originator's message", (v) => loanOf(v, loan.id));
  check("the investor was not told", Boolean(loanOf(await view("investor"), loan.id)), false);
  await refused("originator", "issue-bond", id, "has not accepted");
  await refused("creditor", "fund-loan", id, "has not seen the issue note");
  await refused("investor", "fund-loan", id, "knows no loan");
  await act("borrower", "accept-terms", id);
  await until("originator", "the borrower's acceptance", (v) => loanOf(v, loan.id).accepted);
  check("the originator's ledger before the bond is issued", loanOf(await view("originator"), loan.id).bond.state, "not-issued");
  const issued = await act("originator", "issue-bond", id);
  check("bond in the faucet's public storage", loanOf(issued.view, loan.id).bondStatus, "issued");
  // the faucet minted it into a note without an attachment, which the originator derived
  await bondIs(loan.id, "issue-note");
  await until("creditor", "the issue note on-chain", (v) => loanOf(v, loan.id).issueNoteSeen);
  return loan;
}
const latestLoan = async () => (await view("originator")).loans.at(-1);

for (const stage of stages) {
  if (stage === "setup") {
    console.log("== setup: every role follows the chain, and the account holders claim what the issuer minted ==");
    const before = Math.max(...(await Promise.all(parties.map(async (role) => (await state(role)).view.sync.block))));
    for (const role of parties) {
      await until(role, `a block after ${before}, by its own sync`, (v) => !v.sync.error && v.sync.block > before);
    }
    check("the issuer knows no loan", (await view("authority")).loans, null);
    // four roles act at the same time, each in its own backend
    const holders = ["creditor", "investor", "borrower", "holder"];
    const claimed = await Promise.all(holders.map((role) => claim(role)));
    const spans = claimed.map((current) => [current.lastResult.startedAt, current.lastResult.finishedAt]);
    const overlapping = spans.filter(([start, end], i) => spans.some(([s, e], j) => i !== j && start <= e && s <= end)).length;
    check("roles whose steps ran at the same time as another role's", overlapping >= 2, true);
    check("starting balances", await Promise.all(holders.map(balance)), [1000, 1000, 50, 500]);
    const authority = await view("authority");
    check("the authority decrypts nothing until asked", [authority.tracking.decrypting, authority.totals, customer(authority, "creditor").balance], [false, null, null]);
    await refused("authority", "stop-decrypting", {}, "is not decrypting");
  }

  if (stage === "tracking") {
    console.log("== tracking: issuer_tracks_private_stablecoin_transfers ==");
    const [creditor, borrower] = [await balance("creditor"), await balance("borrower")];
    const amount = Math.min(creditor, 1000);
    await act("creditor", "pay", { target: "borrower", amount });
    // anyone sees that private notes exist; the authority has opened none
    let authority = await until("authority", "the block of the payment, not decrypted", (v) => !v.tracking.decrypting && v.tracking.privateNotes > 0);
    check("no balance is known before decrypting", [customer(authority, "creditor").balance, customer(authority, "borrower").inTransit, authority.movements.length], [null, null, 0]);
    await act("authority", "decrypt");
    await refused("authority", "decrypt", {}, "already decrypts");
    authority = await until("authority", "every block up to the tip, decrypted", (v) => v.tracking.caughtUp && v.totals && customer(v, "borrower").inTransit === amount);
    check("authority's ledger: the amount left the creditor and is in transit to the borrower",
      [customer(authority, "creditor").balance, customer(authority, "borrower").balance, customer(authority, "borrower").inTransit],
      [creditor - amount, borrower, amount]);
    await reconcile("the unclaimed payment", amount);
    await claim("borrower");
    check("borrower's balance", await balance("borrower"), borrower + amount);
    authority = await reconcile("the claimed payment");
    check("authority's ledger: the borrower holds it", [customer(authority, "borrower").balance, customer(authority, "borrower").inTransit], [borrower + amount, 0]);

    await act("borrower", "pay", { target: "creditor", amount: borrower + amount });
    // without being asked again, the authority reads the new block
    authority = await until("authority", "the repayment in transit to the creditor, by itself", (v) => customer(v, "creditor").inTransit === borrower + amount);
    check("authority's ledger: the borrower paid everything", customer(authority, "borrower").balance, 0);
    await claim("creditor");
    check("balances", [await balance("creditor"), await balance("borrower")], [creditor + borrower, 0]);
    authority = await reconcile("the repayment");
    const last = authority.movements[0];
    check("authority's log: the last movement", [last.amount, last.from, last.consumedBy, last.private],
      [borrower + amount, customer(authority, "borrower").account, customer(authority, "creditor").account, true]);
  }

  if (stage === "bond-open") {
    console.log("== bond: credit_issuance_and_repayment, up to the funded loan ==");
    const loan = await originate(1000, 5);
    await hold("creditor", 1000);
    const creditor = await balance("creditor");
    const funded = await act("creditor", "fund-loan", { loan: loan.id });
    check("creditor holds the bond", loanOf(funded.view, loan.id).holdsBond, true);
    check("creditor paid the principal", funded.view.balance, creditor - 1000);
    // the originator was told nothing: it reads in the block which account took the issue note
    await bondIs(loan.id, "held", "creditor");
    await until("borrower", "the loan note on-chain", (v) => loanOf(v, loan.id).loanNoteSeen);
    const authority = await reconcile("the funded loan", 1000);
    check("authority's ledger: the principal is in transit to the borrower", customer(authority, "borrower").inTransit, 1000);
  }

  if (stage === "bond-close") {
    console.log("== bond: after the restart of the borrower's, the originator's and the issuer's backends ==");
    const loan = await latestLoan();
    const id = { loan: loan.id };
    // what each restarted backend saved
    const borrower = await until("borrower", "its synced state after the restart", (v) => v && !v.sync.error);
    check("borrower kept the accepted loan and the loan note it found", [loanOf(borrower, loan.id).accepted, loanOf(borrower, loan.id).loanNoteSeen], [true, true]);
    check("originator kept the loan", loanOf(await view("originator"), loan.id).accepted, true);
    const kept = await reconcile("the funded loan, after the authority's restart", 1000);
    check("authority kept its ledger and goes on decrypting", [kept.tracking.decrypting, kept.totals.minted > 0, customer(kept, "borrower").inTransit], [true, true, 1000]);
    check("originator kept its ledger: the creditor holds the bond", [(await bondIs(loan.id, "held", "creditor")).state], ["held"]);

    const creditor = await balance("creditor");
    await hold("borrower", loan.interest);
    const before = await balance("borrower");
    const taken = await act("borrower", "take-loan", id);
    check("borrower holds principal plus its own", taken.view.balance, before + 1000);
    const repaid = await act("borrower", "repay", id);
    check("borrower paid principal plus interest", repaid.view.balance, before + 1000 - loan.repayment);
    // the repayment waits in a note that names no account: whoever holds the bond takes it
    const waiting = await reconcile("the repayment note", loan.repayment);
    check("authority's ledger: the repayment names no recipient", waiting.totals.inTransitUnnamed, loan.repayment);
    await until("creditor", "the repayment note on-chain", (v) => loanOf(v, loan.id).repaymentSeen);
    const accepted = await act("creditor", "accept-repayment", id);
    const mine = loanOf(accepted.view, loan.id);
    check("creditor no longer holds the bond, which is burned", [mine.holdsBond, mine.burned], [false, true]);
    check("creditor holds principal plus interest", accepted.view.balance, creditor + loan.repayment);
    await until("originator", "the bond burned in its faucet's public storage", (v) => loanOf(v, loan.id).bondStatus === "burned");

    const burned = await bondIs(loan.id, "burned", "creditor");
    check("originator's ledger: the creditor was the last holder", burned.account, (await view("creditor")).account);

    // the authority follows the money and learns nothing of the bond
    const authority = await reconcile("the repaid loan");
    check("the authority knows no loan", authority.loans, null);
    check("the notes holding the bond stay closed to the authority", authority.tracking.notOurs > 0, true);
  }

  if (stage === "sale") {
    console.log("== sale: the creditor sells the bond before repayment (not in the protocol's test) ==");
    const loan = await originate(500, 4);
    const id = { loan: loan.id };
    await hold("creditor", 500);
    await hold("investor", 505);
    const [creditor, investor] = [await balance("creditor"), await balance("investor")];
    await act("creditor", "fund-loan", id);
    await bondIs(loan.id, "held", "creditor");
    await refused("investor", "buy-bond", id, "knows no loan");
    await act("creditor", "offer-sale", { price: 505, ...id });
    // nobody tells the originator of a sale: it decrypts the note the creditor put the bond into
    await bondIs(loan.id, "offered", "creditor");
    const offered = await until("investor", "the sale offer, from the creditor's message, and the sale note on-chain", (v) => loanOf(v, loan.id)?.sale?.onChain);
    check("the investor received the terms and the price", loanOf(offered, loan.id).sale.price, 505);
    const bought = await act("investor", "buy-bond", id);
    check("investor holds the bond", loanOf(bought.view, loan.id).holdsBond, true);
    const held = await bondIs(loan.id, "held", "investor");
    check("originator's ledger: the bond's holder is the investor's account", held.account, (await view("investor")).account);
    await until("creditor", "the buyer's payment on-chain", (v) => v.unclaimed.length > 0);
    check("creditor no longer holds it", loanOf(await view("creditor"), loan.id).holdsBond, false);
    const paid = await act("creditor", "claim");
    check("creditor was paid the price", paid.view.balance, creditor - 500 + 505);
    await refused("creditor", "accept-repayment", id, "does not hold the bond");
    await until("borrower", "the loan note on-chain", (v) => loanOf(v, loan.id).loanNoteSeen);
    await hold("borrower", loan.interest);
    await act("borrower", "take-loan", id);
    await act("borrower", "repay", id);
    await until("investor", "the repayment note on-chain", (v) => loanOf(v, loan.id).repaymentSeen);
    const collected = await act("investor", "accept-repayment", id);
    check("investor collected the repayment", collected.view.balance, investor - 505 + loan.repayment);
    await until("originator", "the bond burned", (v) => loanOf(v, loan.id).bondStatus === "burned");
    await bondIs(loan.id, "burned", "investor");
    check("the originator learnt no amount", (await view("originator")).balance, null);
    const before = await reconcile("the sold and repaid loan");

    // decrypting again from the first block gives the same ledger
    const stopped = await act("authority", "stop-decrypting");
    check("the authority forgot the balances", [stopped.view.tracking.decrypting, stopped.view.totals, customer(stopped.view, "investor").balance], [false, null, null]);
    await act("authority", "decrypt");
    const again = await reconcile("the chain decrypted again from the first block");
    check("same balances as before", again.customers.map((c) => c.balance), before.customers.map((c) => c.balance));
  }

  if (stage === "confiscation") {
    console.log("== confiscation: stablecoin_confiscation_and_remint ==");
    let authority = await view("authority");
    const holder = customer(authority, "holder").publicBalance;
    const [supply, recovery] = [authority.supply, customer(authority, "recovery").publicBalance];
    const [taken, left] = [300, holder - 300];
    const on = { target: "holder" };
    await refused("authority", "confiscate", { ...on, amount: taken }, "Block the account first");
    authority = (await act("authority", "block", on)).view;
    check("holder is blocked", customer(authority, "holder").blocked, true);
    let rejected = await act("holder", "pay", { amount: left }, "rejected");
    check("rejection", rejected.lastResult.message.includes("account is blocked"), true);
    authority = (await act("authority", "confiscate", { ...on, amount: taken })).view;
    check("token supply after confiscation", authority.supply, supply - taken);
    // a confiscated amount stays in the holder's vault and leaves the supply
    const seized = await reconcile("the confiscation");
    check("authority's ledger: the holder's balance is unchanged", [customer(seized, "holder").balance, seized.totals.confiscated >= taken], [holder, true]);
    check("holder's (frozen, confiscated) amounts", [customer(authority, "holder").frozen, customer(authority, "holder").confiscated], [0, taken]);
    await act("authority", "remint");
    await claim("recovery");
    authority = await until("authority", "the recovery account's balance on-chain", (v) => customer(v, "recovery").publicBalance === recovery + taken);
    check("token supply after re-mint", authority.supply, supply);
    await reconcile("the re-mint");
    authority = (await act("authority", "unblock", on)).view;
    check("holder's balance on-chain is unchanged", customer(authority, "holder").publicBalance, holder);
    rejected = await act("holder", "pay", { amount: left + 1 }, "rejected");
    check("rejection", rejected.lastResult.message.includes("neither frozen nor confiscated"), true);
    await act("holder", "pay", { amount: left });
    // the payee is an account outside the demo, which never claims
    authority = await until("authority", "the holder's balance on-chain and its payment in the ledger", (v) => customer(v, "holder").publicBalance === taken && v.totals.inTransitUnnamed === left);
    check("holder's balance on-chain is the confiscated amount", customer(authority, "holder").publicBalance, taken);
    check("authority's ledger: the holder keeps what it cannot spend", [customer(authority, "holder").balance, customer(authority, "holder").confiscated], [taken, taken]);
    await reconcile("the seizure", left);
  }
  console.log(`passed: ${stage}`);
}
