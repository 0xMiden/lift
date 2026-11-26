// Drive the credit demo's role backends through the protocol test's three scenarios and a
// secondary sale, with real transactions, and check the facts the runner asserts. Each role
// is called at its own API with its own token. What one role does reaches another only
// through the chain and the roles' own messages, so the script waits for it to show there.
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
/// The one note from `sender` the issuer has seen and not been asked to decrypt.
async function sealed(sender) {
  const authority = await until("authority", `a sealed note from the ${sender}`, (v) =>
    v.notes.some((note) => note.state === "sealed" && note.sender === customer(v, sender).account));
  const notes = authority.notes.filter((note) => note.state === "sealed" && note.sender === customer(authority, sender).account);
  if (notes.length !== 1) throw new Error(`expected one sealed note from the ${sender}, found ${notes.length}`);
  return notes[0];
}
const reading = async (id) => (await view("authority")).notes.find((note) => note.note === id);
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
  const issued = await act("originator", "issue-bond", id);
  check("bond in the faucet's public storage", loanOf(issued.view, loan.id).bondStatus, "issued");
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
  }

  if (stage === "tracking") {
    console.log("== tracking: issuer_tracks_private_stablecoin_transfers ==");
    const [creditor, borrower] = [await balance("creditor"), await balance("borrower")];
    const amount = Math.min(creditor, 1000);
    await act("creditor", "pay", { target: "borrower", amount });
    let loan = await sealed("creditor");
    check("the note is seen and not decrypted", [loan.state, loan.amount], ["sealed", null]);
    await act("authority", "decrypt", { note: loan.note });
    loan = await reading(loan.note);
    check("issuer read the principal", [loan.state, loan.amount, loan.spentBlock], ["decrypted", amount, null]);
    await claim("borrower");
    const borrowerAccount = (await view("borrower")).account;
    await until("authority", "the loan note's nullifier, spent by the borrower", (v) =>
      v.notes.find((note) => note.note === loan.note).spentBy === borrowerAccount);
    check("borrower's balance", await balance("borrower"), borrower + amount);

    await act("borrower", "pay", { target: "creditor", amount: borrower + amount });
    let repayment = await sealed("borrower");
    await act("authority", "decrypt", { transaction: repayment.transaction });
    repayment = await reading(repayment.note);
    check("issuer read the repayment", [repayment.amount, repayment.spentBlock], [borrower + amount, null]);
    await claim("creditor");
    const creditorAccount = (await view("creditor")).account;
    await until("authority", "the repayment's nullifier, spent by the creditor", (v) =>
      v.notes.find((note) => note.note === repayment.note).spentBy === creditorAccount);
    check("balances", [await balance("creditor"), await balance("borrower")], [creditor + borrower, 0]);
  }

  if (stage === "bond-open") {
    console.log("== bond: credit_issuance_and_repayment, up to the funded loan ==");
    const loan = await originate(1000, 5);
    await hold("creditor", 1000);
    const creditor = await balance("creditor");
    const funded = await act("creditor", "fund-loan", { loan: loan.id });
    check("creditor holds the bond", loanOf(funded.view, loan.id).holdsBond, true);
    check("creditor paid the principal", funded.view.balance, creditor - 1000);
    await until("borrower", "the loan note on-chain", (v) => loanOf(v, loan.id).loanNoteSeen);
  }

  if (stage === "bond-close") {
    console.log("== bond: after the restart of the borrower's, the originator's and the issuer's backends ==");
    const loan = await latestLoan();
    const id = { loan: loan.id };
    // what each restarted backend saved
    const borrower = await until("borrower", "its synced state after the restart", (v) => v && !v.sync.error);
    check("borrower kept the accepted loan and the loan note it found", [loanOf(borrower, loan.id).accepted, loanOf(borrower, loan.id).loanNoteSeen], [true, true]);
    check("originator kept the loan", loanOf(await view("originator"), loan.id).accepted, true);
    const kept = (await view("authority")).notes.filter((note) => note.state === "decrypted").length;
    check("issuer kept what it had decrypted", kept >= 2, true);

    const creditor = await balance("creditor");
    await hold("borrower", loan.interest);
    const before = await balance("borrower");
    const taken = await act("borrower", "take-loan", id);
    check("borrower holds principal plus its own", taken.view.balance, before + 1000);
    const repaid = await act("borrower", "repay", id);
    check("borrower paid principal plus interest", repaid.view.balance, before + 1000 - loan.repayment);
    await until("creditor", "the repayment note on-chain", (v) => loanOf(v, loan.id).repaymentSeen);
    const accepted = await act("creditor", "accept-repayment", id);
    const mine = loanOf(accepted.view, loan.id);
    check("creditor no longer holds the bond, which is burned", [mine.holdsBond, mine.burned], [false, true]);
    check("creditor holds principal plus interest", accepted.view.balance, creditor + loan.repayment);
    await until("originator", "the bond burned in its faucet's public storage", (v) => loanOf(v, loan.id).bondStatus === "burned");

    // the issuer follows the money and learns nothing of the bond
    const principal = await sealed("creditor");
    const repayment = await sealed("borrower");
    // from the first block that holds a note the issuer has not been asked about
    const unread = (await view("authority")).notes.filter((note) => note.state === "sealed");
    await act("authority", "decrypt", { from: Math.min(...unread.map((note) => note.block)) });
    const [borrowerAccount, creditorAccount] = [(await view("borrower")).account, (await view("creditor")).account];
    const authority = await until("authority", "both notes spent", (v) =>
      v.notes.find((note) => note.note === principal.note).spentBy && v.notes.find((note) => note.note === repayment.note).spentBy);
    const read = (id) => authority.notes.find((note) => note.note === id);
    check("issuer read the loan note", [read(principal.note).amount, read(principal.note).spentBy], [1000, borrowerAccount]);
    check("issuer read the repayment note", [read(repayment.note).amount, read(repayment.note).spentBy], [loan.repayment, creditorAccount]);
    check("the issuer knows no loan", authority.loans, null);
    check("the issue note holding the bond stays closed to the issuer", authority.notes.some((note) => note.state === "not-ours"), true);
  }

  if (stage === "sale") {
    console.log("== sale: the creditor sells the bond before repayment (not in the protocol's test) ==");
    const loan = await originate(500, 4);
    const id = { loan: loan.id };
    await hold("creditor", 500);
    await hold("investor", 505);
    const [creditor, investor] = [await balance("creditor"), await balance("investor")];
    await act("creditor", "fund-loan", id);
    await refused("investor", "buy-bond", id, "knows no loan");
    await act("creditor", "offer-sale", { price: 505, ...id });
    const offered = await until("investor", "the sale offer, from the creditor's message, and the sale note on-chain", (v) => loanOf(v, loan.id)?.sale?.onChain);
    check("the investor received the terms and the price", loanOf(offered, loan.id).sale.price, 505);
    const bought = await act("investor", "buy-bond", id);
    check("investor holds the bond", loanOf(bought.view, loan.id).holdsBond, true);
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
    check("holder's (frozen, confiscated) amounts", [customer(authority, "holder").frozen, customer(authority, "holder").confiscated], [0, taken]);
    await act("authority", "remint");
    await claim("recovery");
    authority = await until("authority", "the recovery account's balance on-chain", (v) => customer(v, "recovery").publicBalance === recovery + taken);
    check("token supply after re-mint", authority.supply, supply);
    authority = (await act("authority", "unblock", on)).view;
    check("holder's balance on-chain is unchanged", customer(authority, "holder").publicBalance, holder);
    rejected = await act("holder", "pay", { amount: left + 1 }, "rejected");
    check("rejection", rejected.lastResult.message.includes("neither frozen nor confiscated"), true);
    await act("holder", "pay", { amount: left });
    let sent = await sealed("holder");
    await act("authority", "decrypt", { note: sent.note });
    sent = await reading(sent.note);
    check("issuer read the amount the holder sent", [sent.state, sent.amount], ["decrypted", left]);
    authority = await until("authority", "the holder's balance on-chain", (v) => customer(v, "holder").publicBalance === taken);
    check("holder's balance on-chain is the confiscated amount", customer(authority, "holder").publicBalance, taken);
  }
  console.log(`passed: ${stage}`);
}
