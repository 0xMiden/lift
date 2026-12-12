// Drive the credit demo's role backends through the protocol test's scenarios and a secondary
// sale, with real transactions, and check the facts the runner asserts. Each role is called at
// its own API with its own token. What one role does reaches another only through the chain
// and the roles' own messages, so the script waits for it to show there.
//
// The script checks each fund's whole state for the borrower's account before repayment.
// Once SCD forwards the repayment, its metadata identifies the borrower to the collecting fund.
//
// An account claims the notes addressed to it by itself unless its holder switched that off.
// The script uses both: it switches claiming off where it looks at a note in transit.
//
// Two authorities follow a token from the chain alone, each with its own key. The stablecoin
// authority keeps a balance per account, which the script compares with every wallet's own
// balance and with the faucet's supply. The originator keeps the holder of each bond, which the
// script compares with what the funds hold.
//
// The lending pool is an account without a key, which holds stablecoins and, as collateral,
// bonds. The stablecoin authority's ledger has it like any account holder, and the script
// compares that with the pool's public balance, which the pool's read-only backend serves.
//
//   CREDIT_TOKENS='{"originator":"…",…}' node drive.mjs <stage>...
//
// drive.sh coordinates restarts during the bond and cancellation scenarios.
const tokens = JSON.parse(process.env.CREDIT_TOKENS);
// On the backends' network each one is reached by its service name. CREDIT_URLS overrides that.
const urls = JSON.parse(process.env.CREDIT_URLS ?? "{}");
const stages = process.argv.slice(2);
const parties = ["originator", "creditor", "investor", "borrower", "authority", "holder", "recovery"];
const startingBalances = { creditor: 1000, investor: 1000, borrower: 50, holder: 500 };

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
///
/// A role runs one step at a time, and an account may be claiming by itself just now. The step
/// is then asked for again, and its result is the one the script started, not a claim the
/// account made by itself in between.
async function act(role, name, params = {}, expected = "confirmed") {
  let seen;
  for (let attempt = 0; ; attempt++) {
    seen = (await state(role)).results.length;
    const [status, body] = await call(role, `/actions/${name}?${new URLSearchParams(params)}`, "POST");
    if (status === 202) break;
    if (status !== 400 || !body.includes("Another step") || attempt >= 120) {
      throw new Error(`${role} ${name} was not started: ${status} ${body}`);
    }
    await sleep(1500);
  }
  let current, result;
  do {
    await sleep(1500);
    current = await state(role);
    result = current.results.slice(seen).find((candidate) => candidate.action === name && !candidate.label.includes("(automatic)"));
  } while (!result || current.running);
  console.log(`${result.outcome.toUpperCase()}  ${role}: ${name} ${JSON.stringify(params)}\n    ${result.message}`);
  report(role, current);
  if (result.outcome !== expected) throw new Error(`${role} ${name}: expected ${expected}`);
  current.lastResult = result;
  return current;
}
/// What a finished step reports of its transactions: its shape, and one record for each
/// transaction, in the role's own state. `kinds` says who executed each, in order.
function recorded(what, current, kinds) {
  const step = current.lastResult;
  const records = current.view.transactions.filter((record) => record.step === step.id).sort((one, other) => one.seq - other.seq);
  check(`${what}: the step's code and shape`, [step.code, step.shape.transactions, step.shape.second ?? null, step.shape.kinds],
    [`${step.action}.${step.outcome}`, kinds.length, kinds.join() === "own,network" ? "network" : null, kinds]);
  check(`${what}: a record for each transaction`, records.map((record) => record.kind), kinds);
  check(`${what}: the records name the step's transactions`, records.map((record) => record.id), step.facts.transactions);
  return records;
}
/// A step the role's backend must refuse to start.
async function refused(role, name, params, reason) {
  let [status, body] = [0, ""];
  for (let attempt = 0; attempt < 120; attempt++) {
    [status, body] = await call(role, `/actions/${name}?${new URLSearchParams(params)}`, "POST");
    // an account that is claiming by itself refuses every step until it is done
    if (status !== 400 || !body.includes("Another step")) break;
    await sleep(1500);
  }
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
// The lending pool has a backend of its own to read, where the deployment has one.
const pooled = Boolean(tokens.pool);
/// The pool's public state once its backend has read the chain as far as a wallet has.
async function poolView() {
  const tip = (await view("creditor")).sync.block;
  return until("pool", `the pool's public state at block ${tip} or later`, (v) => v && !v.sync.error && v.block >= tip);
}
/// The authority's ledger at rest: it has read up to the chain tip, its balance of every account
/// is that account's own, and balances plus what is in transit, less what is confiscated, is the
/// supply in the faucet's public storage. `inTransit` is what no account has claimed yet.
async function reconcile(what, inTransit = 0) {
  const own = Object.fromEntries(await Promise.all(holders.map(async (role) => [role, await balance(role)])));
  // the pool's balance is public: its own backend reads it from the chain, and so does the authority
  if (pooled) own.pool = (await poolView()).balance;
  const settled = (v) => v.tracking.decrypting && v.tracking.caughtUp && v.totals.inTransit === inTransit &&
    Object.keys(own).every((role) => customer(v, role).balance === own[role]) &&
    (!pooled || customer(v, "pool").publicBalance === own.pool);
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
/// Wait for a payment to reach the role's account, which then holds `expected`. An account
/// that claims by itself needs no step. One that claims by hand is asked to.
async function claim(role, expected) {
  if ((await view(role)).autoClaim) {
    const arrived = await until(role, `${expected} in its account, claimed by itself`,
      (v, all) => v.balance === expected && v.unclaimed.length === 0 && !all.running);
    const last = (await state(role)).results.findLast((result) => result.action === "claim");
    check(`${role} claimed without being asked`, [last?.label, last?.outcome], ["Claim received notes (automatic)", "confirmed"]);
    // the step nobody asked for has an id of its own, and its transaction is recorded with it
    const own = arrived.transactions.filter((record) => record.step === last.id);
    check(`${role}'s automatic claim is a step with its own transaction record`,
      [last.id > 0, last.facts.automatic, last.shape.transactions, own.map((record) => record.kind), own[0]?.account.id],
      [true, true, 1, ["own"], arrived.account]);
    return arrived;
  }
  await until(role, "a note addressed to it", (v) => v.unclaimed.length > 0);
  const claimed = await act(role, "claim");
  check(`${role}'s balance after claiming by hand`, claimed.view.balance, expected);
  return claimed.view;
}
/// Switch a role's own claiming on or off, unless it already is.
async function claiming(role, automatic) {
  if ((await view(role)).autoClaim === automatic) return;
  const switched = await act(role, automatic ? "auto-claim" : "manual-claim");
  check(`${role} claims by itself`, switched.view.autoClaim, automatic);
}
/// Top a party up to `amount` with a mint, which it claims.
async function hold(role, amount) {
  const missing = amount - (await balance(role));
  if (missing <= 0) return;
  await act("authority", "mint", { target: role, amount: missing });
  await claim(role, amount);
}
/// Nothing a fund's backend shows holds the borrower's account: not a loan, not a message it
/// reports, not a log line. The borrower's own state is the control: it does hold it.
async function fundsBlind(when) {
  const borrower = (await view("borrower")).account;
  const bare = borrower.replace(/^0x/, "");
  for (const fund of ["creditor", "investor"]) {
    const [status, body] = await call(fund, "/state");
    if (status !== 200) throw new Error(`${fund}: /state answered ${status}`);
    const own = JSON.parse(body);
    const visible = JSON.stringify(own, function(key,value) {
      if (key === "repaymentSender" && this.repaymentSeen) return undefined;
      if (key === "sender" && this.script === "SWAP" && own.roles[fund].loans.some((l) => l.repaymentSender === value)) return undefined;
      return value;
    });
    if (visible.toLowerCase().includes(bare.toLowerCase())) {
      throw new Error(`the ${fund}'s state holds the borrower's account ${borrower} (${when})`);
    }
    const loans = JSON.parse(body).roles[fund].loans;
    const told = loans.filter((loan) => "borrower" in loan || "accepted" in loan);
    if (told.length) throw new Error(`the ${fund} is shown a borrower or an acceptance (${when})`);
  }
  const [, own] = await call("borrower", "/state");
  if (!own.includes(bare)) throw new Error("the control failed: the borrower's own state lacks its account");
  console.log(`  check  no fund's state holds the borrower's account (${when})`);
}
async function originate(principal, percent) {
  const before = new Set((await view("originator")).loans.map((loan) => loan.id));
  const originator = await act("originator", "propose-loan", { principal, interestPercent: percent, borrower: "borrower" });
  const loan = originator.view.loans.find((candidate) => !before.has(candidate.id));
  const id = {loan: loan.id};
  check("terms", [loan.principal, loan.repayment], [principal, principal + loan.interest]);
  await until("borrower", "the private proposal", (v) => loanOf(v, loan.id));
  await refused("originator", "issue-bond", id, "unspent authorization and funded escrow");
  const authorized = await act("borrower", "accept-terms", id);
  const [tx] = recorded("borrower authorization", authorized, ["own"]);
  const mint = tx.outputs.find((note) => note.script === "MINT_ON_PAYMENT");
  check("private mint authorization", mint?.noteType, "private");
  await until("originator", "confirmed borrower authorization", (v) => loanOf(v, loan.id)?.accepted);
  for (const fund of ["creditor","investor"]) await refused(fund, "fund-loan", id, "knows no loan");
  await act("originator", "offer-loan", {...id, creditor: "creditor"});
  const offered = await until("creditor", "the selected fund received an offer", (v) => loanOf(v, loan.id)?.offered);
  check("the fund can verify the amounts and faucet", [loanOf(offered, loan.id).principal, loanOf(offered, loan.id).creditor], [principal, offered.account]);
  const [, fundState] = await call("creditor", "/state");
  for (const secret of [tx.id, mint.id, mint.serial].filter(Boolean)) check("authorization identifier withheld", fundState.includes(secret), false);
  check("other fund knows nothing about the loan", Boolean(loanOf(await view("investor"), loan.id)), false);
  await fundsBlind("the loan offered");
  return loan;
}

async function waitForIssuance(loan) {
  const id = {loan: loan.id};
  await until("originator", "automatic issuance", (v) => loanOf(v, loan.id)?.bondStatus === "issued");
  const issued = await state("originator");
  const issues = issued.results.filter((step) => step.code === "issue-bond.confirmed" && step.facts.loan === loan.id);
  check("SCD issued this loan once, automatically", issues.map((step) => step.facts.automatic), [true]);
  issued.lastResult = issues[0];
  const [tx] = recorded("atomic SCD issuance", issued, ["own"]);
  check("authenticated inputs in protocol order", tx.inputs.map((n) => n.script), ["MINT_ON_PAYMENT", "ESCROW"]);
  check("one private bond and one private principal", tx.outputs.filter((n) => !n.fee).map((n) => [n.script,n.noteType]), [["P2ID","private"],["P2ID","private"]]);
  await refused("originator", "issue-bond", id, "unspent authorization and funded escrow");
}

const latestLoan = async () => (await view("originator")).loans.at(-1);
const latestFundLoan = async () => (await view("creditor")).loans.at(-1);

for (const stage of stages) {
  if (stage === "setup") {
    console.log("== setup: every role follows the chain, and each account holder claimed by itself what the issuer minted ==");
    const before = Math.max(...(await Promise.all(parties.map(async (role) => (await state(role)).view.sync.block))));
    for (const role of parties) {
      await until(role, `a block after ${before}, by its own sync`, (v) => !v.sync.error && v.sync.block > before);
    }
    check("the issuer knows no loan", (await view("authority")).loans, null);
    // Nobody asked: each backend consumed the note addressed to its account, each in its own
    // process and at its own time.
    const holders = Object.keys(startingBalances);
    check("every account claims by itself by default", await Promise.all([...holders, "recovery"].map(async (role) => (await view(role)).autoClaim)), [true, true, true, true, true]);
    await Promise.all(holders.map(role => until(role, "its starting mint in the wallet",
      (v, all) => v.balance === startingBalances[role] && v.unclaimed.length === 0 && !all.running)));
    check("the originator and the issuer have no such wallet", [(await view("originator")).autoClaim, (await view("authority")).autoClaim ?? null], [null, null]);
    const authority = await view("authority");
    check("the authority decrypts nothing until asked", [authority.tracking.decrypting, authority.totals, customer(authority, "creditor").balance], [false, null, null]);
    await refused("authority", "stop-decrypting", {}, "is not decrypting");
  }

  if (stage === "tracking") {
    console.log("== tracking: issuer_tracks_private_stablecoin_transfers, between the two funds ==");
    // A fund and the borrower do not pay each other by name, in either direction: the
    // originator stands between them. The protocol's test pays a principal and a repayment
    // between two private accounts, which here are the two funds.
    for (const [payer, payee] of [["creditor", "borrower"], ["investor", "borrower"], ["borrower", "creditor"], ["borrower", "investor"]]) {
      await refused(payer, "pay", { target: payee, amount: 1 }, "do not pay each other directly");
    }
    const [creditor, investor] = [await balance("creditor"), await balance("investor")];
    const amount = Math.min(creditor, 1000);
    const back = amount + 50;
    // the two claim by hand here, so that the script sees each payment in transit first
    await claiming("investor", false);
    await claiming("creditor", false);
    await refused("investor", "manual-claim", {}, "already claims only when asked");
    await act("creditor", "pay", { target: "investor", amount });
    // anyone sees that private notes exist; the authority has opened none
    let authority = await until("authority", "the block of the payment, not decrypted", (v) => !v.tracking.decrypting && v.tracking.privateNotes > 0);
    check("no balance is known before decrypting", [customer(authority, "creditor").balance, customer(authority, "investor").inTransit, authority.movements.length], [null, null, 0]);
    await act("authority", "decrypt");
    await refused("authority", "decrypt", {}, "already decrypts");
    authority = await until("authority", "every block up to the tip, decrypted", (v) => v.tracking.caughtUp && v.totals && customer(v, "investor").inTransit === amount);
    for (const [role, initial] of Object.entries(startingBalances)) {
      const account = customer(authority, role).account;
      const claimed = authority.movements.some(m => m.minted && m.amount === initial &&
        m.to === account && m.consumedBy === account && m.consumedBlock >= m.block);
      check(`${role} consumed its confirmed starting mint`, claimed, true);
    }
    check("authority's ledger: the amount left the first fund and is in transit to the second",
      [customer(authority, "creditor").balance, customer(authority, "investor").balance, customer(authority, "investor").inTransit],
      [creditor - amount, investor, amount]);
    await reconcile("the unclaimed payment", amount);
    await sleep(8000);
    check("an account that claims by hand leaves the note alone", [(await view("investor")).unclaimed.length, await balance("investor")], [1, investor]);
    await claim("investor", investor + amount);
    check("the second fund's balance", await balance("investor"), investor + amount);
    authority = await reconcile("the claimed payment");
    check("authority's ledger: the second fund holds it", [customer(authority, "investor").balance, customer(authority, "investor").inTransit], [investor + amount, 0]);

    await act("investor", "pay", { target: "creditor", amount: back });
    // without being asked again, the authority reads the new block
    authority = await until("authority", "the payment back in transit to the first fund, by itself", (v) => customer(v, "creditor").inTransit === back);
    check("authority's ledger: the second fund paid it back with 50 more", customer(authority, "investor").balance, investor - 50);
    await claim("creditor", creditor + 50);
    check("balances", [await balance("creditor"), await balance("investor")], [creditor + 50, investor - 50]);
    authority = await reconcile("the payment back");
    const last = authority.movements[0];
    check("authority's log: the last movement", [last.amount, last.from, last.consumedBy, last.private],
      [back, customer(authority, "investor").account, customer(authority, "creditor").account, true]);
    // the funds claim by themselves again
    await claiming("creditor", true);
    await claiming("investor", true);
    await fundsBlind("the funds paid each other");
  }

  if (stage === "bond-open") {
    console.log("== bond: prepare a loan and leave both issuance outputs unclaimed across restart ==");
    await claiming("borrower", false);
    await originate(1000, 5);
    await hold("creditor", 1000);
    await claiming("creditor", false);
  }

  if (stage === "bond-fund") {
    const loan = await latestFundLoan();
    const creditor = await balance("creditor");
    const funded = await act("creditor", "fund-loan", { loan: loan.id });
    check("principal withdrawn into escrow", funded.view.balance, creditor - loan.principal);
    const [reservation] = recorded("reserve principal", funded, ["own"]);
    check("escrow carries the stablecoin attachment", reservation.outputs.filter((n) => !n.fee).map((n) => [n.script,n.noteType,n.attachments.length]), [["ESCROW","private",1]]);
    await reconcile("escrow while SCD is offline", loan.principal);
  }

  if (stage === "bond-issue") {
    const loan = await latestLoan();
    await waitForIssuance(loan);
    await fundsBlind("automatic issuance after restart");
    await reconcile("issued principal", loan.principal);
  }

  if (stage === "bond-close") {
    console.log("== bond: after the restart of the borrower's, the originator's and the issuer's backends ==");
    const loan = await latestLoan();
    const id = { loan: loan.id };
    // what each restarted backend saved
    const borrower = await until("borrower", "its synced state after the restart", (v) => v && !v.sync.error);
    check("borrower kept the authorization and manual claiming", [loanOf(borrower, loan.id).accepted, loanOf(borrower, loan.id).drawn, borrower.autoClaim], [true,false,false]);
    await until("originator", "the issued bond after restart", (v) => loanOf(v, loan.id)?.bondStatus === "issued");
    await refused("originator", "issue-bond", id, "unspent authorization and funded escrow");
    await until("creditor","the bond derived from its escrow serial", (v) => loanOf(v, loan.id)?.bondClaimable);
    await act("creditor","claim-bond",id);
    await claiming("creditor",true);
    await until("borrower","the verified principal", (v) => loanOf(v, loan.id)?.loanNoteSeen);
    await bondIs(loan.id,"held","creditor");
    await reconcile("issued principal", loan.principal);
    const creditor = await balance("creditor");
    await hold("borrower", loan.interest);
    const before = await balance("borrower");
    const taken = await act("borrower", "take-loan", id);
    check("borrower holds principal plus its own", taken.view.balance, before + 1000);
    // the block of the borrower's transaction names it: now the issuer knows whom the fund paid
    const named = await reconcile("the loan taken");
    check("authority tracks the exact principal from SCD to the borrower",
      [named.movements[0].amount, named.movements[0].from, named.movements[0].consumedBy],
      [1000, (await view("originator")).account, customer(named, "borrower").account]);
    const repaid = await act("borrower", "repay", id);
    check("borrower paid principal plus interest", repaid.view.balance, before + 1000 - loan.repayment);
    // the repayment waits in a note that names no account: whoever holds the bond takes it
    const waiting = await reconcile("the repayment note", loan.repayment);
    check("authority's ledger: the repayment names no recipient", waiting.totals.inTransitUnnamed, loan.repayment);
    await until("creditor", "the repayment note on-chain", (v) => loanOf(v, loan.id).repaymentSeen);
    check("collecting holder learns the borrower", loanOf(await view("creditor"),loan.id).repaymentSender, (await view("borrower")).account);
    await refused("creditor", "offer-sale", id, "reserved for repayment collection");
    const accepted = await act("creditor", "accept-repayment", id);
    const closed = await until("creditor", "SCD burned the paid bond", (v) => loanOf(v,loan.id)?.burned);
    const mine = loanOf(closed, loan.id);
    check("creditor no longer holds the bond, which is burned", [mine.holdsBond, mine.burned], [false, true]);
    check("the loan's stage at the fund, the borrower and the originator",
      [mine.stage, loanOf(await view("borrower"), loan.id).stage], ["repaid", "repaid"]);
    check("the uninvolved fund received no repayment", loanOf(await view("investor"),loan.id)?.repaymentSender ?? null,null);
    check("creditor holds principal plus interest", accepted.view.balance, creditor + loan.repayment);
    await until("originator", "the bond burned in its faucet's public storage", (v) => loanOf(v, loan.id).bondStatus === "burned");

    const burned = await bondIs(loan.id, "burned", "creditor");
    check("originator's ledger: the creditor was the last holder", burned.account, (await view("creditor")).account);

    // the authority follows the money and learns nothing of the bond
    const authority = await reconcile("the repaid loan");
    check("the authority knows no loan", authority.loans, null);
    check("the notes holding the bond stay closed to the authority", authority.tracking.notOurs > 0, true);
    check("the loan's stage at the originator", loanOf(await view("originator"), loan.id).stage, "repaid");
    // from here on the borrower claims by itself again
    await claiming("borrower", true);
  }

  if (stage === "reclaim-open") {
    const loan = await originate(37, 5);
    await hold("creditor", loan.principal);
  }

  if (stage === "reclaim-cancel") {
    // Both spends confirm while SCD is offline. Its first sync must see the cancellation.
    const loan = await latestFundLoan();
    const id = {loan: loan.id};
    await act("creditor","fund-loan",id);
    await act("borrower","cancel-request",id);
  }

  if (stage === "reclaim-close") {
    const loan = await latestLoan();
    const id = {loan: loan.id};
    await until("creditor","SCD observed cancellation", (v) => loanOf(v,loan.id)?.cancelled);
    check("SCD left the cancelled loan unissued", loanOf(await view("originator"),loan.id).bondStatus, "not issued");
    const reservedBalance = await balance("creditor");
    await act("creditor","reclaim-escrow",id);
    check("escrow returns the full principal", await balance("creditor"), reservedBalance + loan.principal);
    await refused("originator","issue-bond",id,"unspent authorization and funded escrow");
    await reconcile("reclaimed escrow");
  }

  if (stage === "sale") {
    console.log("== sale: the creditor sells the bond before repayment (not in the protocol's test) ==");
    const loan = await originate(500, 4);
    const id = { loan: loan.id };
    await hold("creditor", 500);
    await hold("investor", 505);
    const [creditor, investor] = [await balance("creditor"), await balance("investor")];
    check("the loan's stage before the bond is with a fund", [loanOf(await view("originator"), loan.id).stage, loanOf(await view("creditor"), loan.id).stage], ["proposed", "open"]);
    const owed = await balance("borrower");
    await act("creditor", "fund-loan", id);
    await waitForIssuance(loan);
    await bondIs(loan.id, "held", "creditor");
    // nobody asks the borrower: its account takes the loan note addressed to it
    const drawn = await until("borrower", "the loan taken by itself", (v, all) => loanOf(v, loan.id).drawn && !all.running);
    check("borrower holds the principal", drawn.balance, owed + 500);
    const took = (await state("borrower")).results.findLast((result) => result.action === "take-loan");
    check("the borrower took the loan without being asked", [took?.label, took?.outcome], ["Take the loan (automatic)", "confirmed"]);
    await refused("investor", "buy-bond", id, "knows no loan");
    await act("creditor", "offer-sale", { price: 505, ...id });
    // nobody tells the originator of a sale: it decrypts the note the creditor put the bond into
    await bondIs(loan.id, "offered", "creditor");
    const offered = await until("investor", "the sale offer, from the creditor's message, and the sale note on-chain", (v) => loanOf(v, loan.id)?.sale?.onChain);
    check("the investor received the amounts and the price", [loanOf(offered, loan.id).principal, loanOf(offered, loan.id).sale.price], [500, 505]);
    await fundsBlind("the bond offered to the second fund");
    await hold("borrower", loan.repayment);
    await act("borrower", "repay", id);
    check("SCD waits while the sale is in flight", loanOf(await view("creditor"), loan.id).repaymentSeen, false);
    const bought = await act("investor", "buy-bond", id);
    check("investor holds the bond", loanOf(bought.view, loan.id).holdsBond, true);
    const held = await bondIs(loan.id, "held", "investor");
    check("originator's ledger: the bond's holder is the investor's account", held.account, (await view("investor")).account);
    // the seller finds the buyer's payment on-chain and claims it by itself
    const paid = await claim("creditor", creditor - 500 + 505);
    check("creditor no longer holds it, and the loan is among its sold ones", [loanOf(paid, loan.id).holdsBond, loanOf(paid, loan.id).stage], [false, "sold"]);
    await refused("creditor", "accept-repayment", id, "does not hold the bond");
    await until("investor", "the repayment note on-chain", (v) => loanOf(v, loan.id).repaymentSeen);
    const collected = await act("investor", "accept-repayment", id);
    check("investor collected the repayment", collected.view.balance, investor - 505 + loan.repayment);
    check("the new holder alone received repayment metadata", [loanOf(collected.view,loan.id).repaymentSender, loanOf(await view("creditor"),loan.id).repaymentSender ?? null], [(await view("borrower")).account,null]);
    await until("originator", "the bond burned", (v) => loanOf(v, loan.id).bondStatus === "burned");
    await bondIs(loan.id, "burned", "investor");
    const seller = await until("creditor", "the sold bond's final burn", (v) => loanOf(v, loan.id).burned);
    check("the seller keeps a sale receipt after the buyer collects", [loanOf(seller, loan.id).stage, loanOf(seller, loan.id).redeemed], ["sold", false]);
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
    check("the rejected step has a code, a reason code and a record of what was not submitted",
      [rejected.lastResult.code, rejected.lastResult.facts.rejectionCode, rejected.lastResult.shape.transactions, rejected.lastResult.shape.rejected,
        rejected.view.transactions.filter((record) => record.step === rejected.lastResult.id).map((record) => [record.kind, record.id, record.outputs.length])],
      ["pay.rejected", "account-blocked", 0, 1, [["rejected", null, 0]]]);
    authority = (await act("authority", "confiscate", { ...on, amount: taken })).view;
    check("token supply after confiscation", authority.supply, supply - taken);
    // a confiscated amount stays in the holder's vault and leaves the supply
    const seized = await reconcile("the confiscation");
    check("authority's ledger: the holder's balance is unchanged", [customer(seized, "holder").balance, seized.totals.confiscated >= taken], [holder, true]);
    check("holder's (frozen, confiscated) amounts", [customer(authority, "holder").frozen, customer(authority, "holder").confiscated], [0, taken]);
    await act("authority", "remint");
    await claim("recovery", recovery + taken);
    authority = await until("authority", "the recovery account's balance on-chain", (v) => customer(v, "recovery").publicBalance === recovery + taken);
    check("token supply after re-mint", authority.supply, supply);
    await reconcile("the re-mint");
    authority = (await act("authority", "unblock", on)).view;
    check("holder's balance on-chain is unchanged", customer(authority, "holder").publicBalance, holder);
    // the holder still holds everything and can spend what was not confiscated
    const restricted = await until("holder", "the confiscation in the faucet's record of its account", (v) => v.confiscatedAmount === String(taken));
    check("holder's desk: held, available, frozen, confiscated",
      [restricted.balance, restricted.availableBalance, restricted.frozenAmount, restricted.confiscatedAmount], [holder, String(left), "0", String(taken)]);
    await refused("holder", "pay", { amount: left + 1 }, `between 1 and ${left}`);
    await act("holder", "pay", { amount: left });
    // the payee is an account outside the demo, which never claims
    authority = await until("authority", "the holder's balance on-chain and its payment in the ledger", (v) => customer(v, "holder").publicBalance === taken && v.totals.inTransitUnnamed === left);
    check("holder's balance on-chain is the confiscated amount", customer(authority, "holder").publicBalance, taken);
    check("authority's ledger: the holder keeps what it cannot spend", [customer(authority, "holder").balance, customer(authority, "holder").confiscated], [taken, taken]);
    await reconcile("the seizure", left);
  }
  if (stage === "private-controls") {
    console.log("== private-controls: the authority's controls on the borrower, a private account ==");
    // The confiscation stage ran on Company B, whose balance anyone reads from the chain. The
    // borrower's account is private: the chain holds a commitment to it and nothing else. The
    // faucet records what it froze and confiscated under the account's ID all the same, and the
    // authority knows the balance only from the notes it decrypts.
    const on = { target: "borrower" };
    const [minted, late, kept, taken] = [500, 50, 100, 300];
    if (!(await view("authority")).tracking.decrypting) await act("authority", "decrypt");
    let authority = await until("authority", "every block up to the tip, decrypted", (v) => v.tracking.decrypting && v.tracking.caughtUp && v.totals);
    // what earlier stages left in notes nobody claims
    let inTransit = authority.totals.inTransit;
    let unnamed = authority.totals.inTransitUnnamed;
    const start = customer(authority, "borrower");
    check("the borrower starts unblocked, with nothing frozen", [start.blocked, start.frozen], [false, 0]);
    const account = (await view("borrower")).account;
    let confiscated = start.confiscated;
    // After each control: the ledger equals every wallet and the supply, the faucet's public
    // storage has the frozen and confiscated amounts under the borrower's account ID, and
    // the authority reads no balance of the borrower from the chain, as it does of Company B.
    const audit = async (what, frozen, blocked) => {
      const v = await reconcile(what, inTransit);
      const [seen, own, control] = [customer(v, "borrower"), await view("borrower"), customer(v, "holder")];
      check(`${what}: the faucet's record under the borrower's account ID`,
        [seen.account, seen.blocked, seen.frozen, seen.confiscated, own.frozenAmount, own.confiscatedAmount],
        [account, blocked, frozen, confiscated, String(frozen), String(confiscated)]);
      check(`${what}: the chain has no balance of the borrower, and has Company B's`,
        [seen.publicBalance, typeof control.publicBalance], [null, "number"]);
      return v;
    };
    // the borrower claims by hand here, so that a note can wait while it is blocked
    const automatic = (await view("borrower")).autoClaim;
    await claiming("borrower", false);

    // 1. the ledger has the balance of the private account
    const before = await balance("borrower");
    await act("authority", "mint", { ...on, amount: minted });
    inTransit += minted;
    await audit("the mint in transit to the private account", 0, false);
    await claim("borrower", before + minted);
    inTransit -= minted;
    let held = before + minted;
    authority = await audit("the private account's claim", 0, false);
    check("authority's ledger: the borrower's balance is the wallet's own", [customer(authority, "borrower").balance, await balance("borrower")], [held, held]);

    // 2. a frozen amount cannot be sent, and the rest can
    const frozen = held - kept;
    const supply = authority.supply;
    authority = (await act("authority", "freeze", { ...on, amount: frozen })).view;
    check("token supply after the freeze", authority.supply, supply);
    let desk = await until("borrower", "the freeze in the faucet's record of its account", (v) => v.frozenAmount === String(frozen));
    check("borrower's desk: held, available, frozen", [desk.balance, desk.availableBalance, desk.frozenAmount], [held, String(kept), String(frozen)]);
    await audit("the freeze", frozen, false);
    await refused("borrower", "pay", { amount: kept + 1 }, `between 1 and ${kept}`);
    check("nothing was submitted", await balance("borrower"), held);
    await act("borrower", "pay", { amount: kept });
    held -= kept;
    // the payee is an account outside the demo, which never claims
    inTransit += kept;
    unnamed += kept;
    await until("authority", "the borrower's payment in the ledger", (v) => v.totals.inTransitUnnamed === unnamed);
    await audit("the payment of the available part", frozen, false);
    // everything left is frozen
    await refused("borrower", "pay", { amount: 1 }, `has 0 stablecoins available of the ${held} it holds`);
    authority = (await act("authority", "unfreeze", { ...on, amount: frozen })).view;
    desk = await until("borrower", "the release in the faucet's record of its account", (v) => v.frozenAmount === "0");
    check("borrower's desk: held, available, frozen", [desk.balance, desk.availableBalance, desk.frozenAmount], [held, String(held - confiscated), "0"]);
    await audit("the release", 0, false);

    // 3. a blocked private account neither sends nor claims
    await refused("authority", "confiscate", { ...on, amount: taken }, "Block the account first");
    await act("authority", "mint", { ...on, amount: late });
    inTransit += late;
    await until("borrower", "a note addressed to it", (v) => v.unclaimed.length > 0);
    authority = (await act("authority", "block", on)).view;
    check("borrower is blocked", customer(authority, "borrower").blocked, true);
    for (const [name, params] of [["pay", { amount: 1 }], ["claim", {}]]) {
      const rejected = await act("borrower", name, params, "rejected");
      check(`${name}: rejection`, rejected.lastResult.message.includes("account is blocked"), true);
      check(`${name}: the rejected step has a reason code and a record of what was not submitted`,
        [rejected.lastResult.code, rejected.lastResult.facts.rejectionCode, rejected.lastResult.shape.transactions, rejected.lastResult.shape.rejected,
          rejected.view.transactions.filter((record) => record.step === rejected.lastResult.id).map((record) => [record.kind, record.id])],
        [`${name}.rejected`, "account-blocked", 0, 1, [["rejected", null]]]);
    }
    check("the blocked borrower holds what it held, and its note waits", [await balance("borrower"), (await view("borrower")).unclaimed.length], [held, 1]);
    await audit("the block", 0, true);

    // 5. what the authority may confiscate from a private account is what its ledger shows
    await act("authority", "stop-decrypting");
    await refused("authority", "confiscate", { ...on, amount: taken }, "does not know what this private account holds");
    await act("authority", "decrypt");
    await audit("the chain decrypted again", 0, true);
    await refused("authority", "confiscate", { ...on, amount: held - confiscated + 1 }, `between 1 and ${held - confiscated}`);

    // 4. confiscate, re-mint to the recovery account, unblock
    const recovery = customer(await view("authority"), "recovery").publicBalance;
    authority = (await act("authority", "confiscate", { ...on, amount: taken })).view;
    confiscated += taken;
    check("token supply after confiscation", authority.supply, supply + late - taken);
    // a confiscated amount stays in the borrower's vault and leaves the supply
    authority = await audit("the confiscation", 0, true);
    check("authority's ledger: the borrower's balance is unchanged", [customer(authority, "borrower").balance, await balance("borrower")], [held, held]);
    await act("authority", "remint");
    await claim("recovery", recovery + taken);
    authority = await until("authority", "the recovery account's balance on-chain", (v) => customer(v, "recovery").publicBalance === recovery + taken);
    check("token supply after re-mint", authority.supply, supply + late);
    await audit("the re-mint", 0, true);
    await act("authority", "unblock", on);
    await claim("borrower", held + late);
    held += late;
    inTransit -= late;
    const left = held - confiscated;
    desk = await until("borrower", "the confiscation in the faucet's record of its account", (v) => v.confiscatedAmount === String(confiscated));
    check("borrower's desk: held, available, frozen, confiscated",
      [desk.balance, desk.availableBalance, desk.frozenAmount, desk.confiscatedAmount], [held, String(left), "0", String(confiscated)]);
    await audit("the unblocked borrower's claim", 0, false);
    await refused("borrower", "pay", { amount: left + 1 }, `between 1 and ${left}`);
    await act("borrower", "pay", { amount: left });
    held -= left;
    inTransit += left;
    unnamed += left;
    await until("authority", "the borrower's payment in the ledger", (v) => v.totals.inTransitUnnamed === unnamed);
    authority = await audit("the seizure", 0, false);
    check("authority's ledger: the borrower keeps what it cannot spend", [customer(authority, "borrower").balance, customer(authority, "borrower").confiscated], [confiscated, confiscated]);
    await claiming("borrower", automatic);
  }
  if (stage === "pool") {
    console.log("== pool: a bond pledged to the lending pool, redeemed, refused twice, and bought after the deadline ==");
    if (!pooled) throw new Error("this deployment has no lending pool backend to read");
    const stuck = 900; // seconds for a pledge the pool refuses to come back, or for a deadline to pass
    await claiming("creditor", true);
    await claiming("investor", true);
    if (!(await view("authority")).tracking.decrypting) await act("authority", "decrypt");
    let authority = await until("authority", "every block up to the tip, decrypted", (v) => v.tracking.decrypting && v.tracking.caughtUp && v.totals);
    // what earlier stages left in notes nobody claims
    const inTransit = authority.totals.inTransit;
    const accounts = { creditor: (await view("creditor")).account, investor: (await view("investor")).account };
    /// Wait until the originator's ledger names the lending pool as the bond's holder.
    const bondAtPool = async (loan) => {
      const originator = await until("originator", "the bond held by the lending pool, read from the chain with its key",
        (v) => loanOf(v, loan)?.bond.state === "held" && loanOf(v, loan).bond.pool === true, 300);
      const bond = loanOf(originator, loan).bond;
      check("originator's ledger: the holder is the pool's account and no role", [bond.account, bond.role ?? null], [pool.account, null]);
      check("the originator's own words for it", loanOf(originator, loan).statusCode, "pledged");
    };
    /// The fund's view of the loan once its bond is back in its wallet and nothing is with the pool.
    const back = (fund, loan, seconds) => until(fund, "the bond in its wallet again",
      (v, all) => loanOf(v, loan).holdsBond && !loanOf(v, loan).pool && !all.running, seconds);

    // THE POOL'S TERMS: PUBLIC, AND THE SAME AT ITS OWN DESK AND AT A FUND'S
    let pool = await poolView();
    check("the pool's terms: 20 blocks, 2 %, and a cap per bond", [pool.term, pool.fee, pool.maxLoan > 0], [20, 200, true]);
    check("the pool's desk has nothing to press", [pool.actions, pool.loans], [[], null]);
    for (const [path, method] of [["/actions/claim", "POST"], ["/actions/pledge-bond", "POST"], ["/messages", "POST"]]) {
      check(`the pool's backend has no ${path}`, (await call("pool", path, method))[0], 404);
    }
    const terms = (await until("creditor", "the pool's terms, read from the chain", (v) => v.pool)).pool;
    check("the fund reads the same terms from the chain", [terms.account, terms.term, terms.fee, terms.maxLoan], [pool.account, pool.term, pool.fee, pool.maxLoan]);
    check("the authority lists the pool as an account holder", [customer(authority, "pool").account, customer(authority, "pool").blocked], [pool.account, false]);
    // what the pool holds before this stage lends any of it
    const start = pool.balance;
    check("the fund reads the same balance", terms.balance, start);
    const lent = Math.min(800, pool.maxLoan);
    const redemption = lent + Math.floor((lent * pool.fee) / 10_000);
    if (pool.balance < lent) throw new Error(`the pool holds ${pool.balance}, too little for this stage's loan of ${lent}`);
    await reconcile("the funded pool", inTransit);

    // THE LOAN THE BOND STANDS FOR
    const loan = await originate(1000, 5);
    const id = { loan: loan.id };
    await hold("creditor", 1000);
    await refused("creditor", "pledge-bond", id, "does not hold the bond");
    await act("creditor", "fund-loan", id);
    await waitForIssuance(loan);
    await until("creditor", "the bond claimed by itself", (v, all) => loanOf(v, loan.id).holdsBond && !all.running, 300);
    await bondIs(loan.id, "held", "creditor");
    const borrower = await until("borrower", "the principal note", (v) => loanOf(v, loan.id).loanNoteSeen, 300);
    if (!loanOf(borrower, loan.id).drawn && !borrower.autoClaim) await act("borrower", "take-loan", id);
    await until("borrower", "the loan taken", (v, all) => loanOf(v, loan.id).drawn && !all.running, 300);
    await reconcile("the issued loan", inTransit);

    // (c) WHAT THE POOL CANNOT LEND IS REFUSED BEFORE ANYTHING IS SENT
    await refused("creditor", "pledge-bond", { ...id, amount: pool.maxLoan + 1 }, `between 1 and ${pool.maxLoan}`);
    await refused("investor", "pledge-bond", id, "knows no loan");
    await refused("creditor", "redeem-bond", id, "no bond of this loan with the lending pool");

    // (a) PLEDGE AND REDEEM
    let creditor = await balance("creditor");
    const pledged = await act("creditor", "pledge-bond", { ...id, amount: lent });
    const [deposit] = recorded("the pledge", pledged, ["own"]);
    check("the pledge is one public note", deposit.outputs.filter((note) => !note.fee).map((note) => note.noteType), ["public"]);
    // nobody acts for the pool: the network executes the note, and the fund's account takes the loan
    let held = await until("creditor", "the pool's loan in its account, received by itself",
      (v, all) => loanOf(v, loan.id).pool?.state === "pledged" && !loanOf(v, loan.id).pool.loanToClaim && v.balance === creditor + lent && !all.running, 420);
    let deal = loanOf(held, loan.id).pool;
    check("the fund's view: pledged, with the loan and what redeems it", [deal.mine, deal.loan, deal.redemption, deal.deadlinePassed, loanOf(held, loan.id).holdsBond, loanOf(held, loan.id).statusCode],
      [true, lent, redemption, false, false, "pledged"]);
    check("the deadline is told as time as well", [Number.isInteger(deal.deadline), deal.secondsLeft > 0], [true, true]);
    await bondAtPool(loan.id);
    pool = await until("pool", "the deal in the pool's public storage", (v) => v.deals.length === 1 && v.balance === start - lent, 120);
    check("the pool's deal: the fund, the loan, the redemption amount and the deadline",
      [pool.deals[0].depositor, pool.deals[0].depositorRole, pool.deals[0].loan, pool.deals[0].redemption, pool.deals[0].deadline, pool.deals[0].deadlinePassed],
      [accounts.creditor, "creditor", lent, redemption, deal.deadline, false]);
    await reconcile("the pledged bond and the loan paid out", inTransit);
    // a pledged bond is neither sold nor collected by the fund, which does not hold it
    await refused("creditor", "offer-sale", id, "does not hold the bond");
    await refused("creditor", "accept-repayment", id, "does not hold the bond");
    await refused("creditor", "pledge-bond", id, "does not hold the bond");
    // the other fund was told of the loan, as a buyer would be, and may not buy before the deadline
    const told = await until("investor", "the pledge, from the first fund's message and the pool's public state",
      (v) => loanOf(v, loan.id)?.pool?.state === "pledged", 120);
    check("the other fund sees the price and not the loan", [loanOf(told, loan.id).pool.mine, loanOf(told, loan.id).pool.loan ?? null, loanOf(told, loan.id).pool.redemption, loanOf(told, loan.id).principal],
      [false, null, redemption, 1000]);
    await hold("investor", redemption);
    await refused("investor", "buy-from-pool", id, "Until the deadline");
    await refused("investor", "redeem-bond", id, "no bond of this loan with the lending pool");
    await fundsBlind("the bond pledged and the other fund told");

    await hold("creditor", redemption);
    creditor = await balance("creditor");
    await act("creditor", "redeem-bond", id);
    await back("creditor", loan.id, 420);
    check("the fund paid the loan and the fee", await balance("creditor"), creditor - redemption);
    await bondIs(loan.id, "held", "creditor");
    pool = await until("pool", "the deal closed and the payment in the pool", (v) => v.deals.length === 0 && v.balance === start - lent + redemption, 120);
    check("the pool earned its fee, and its desk remembers the closed deal", [pool.balance - start, pool.closedDeals[0]?.redemption, pool.closedDeals[0]?.deadlinePassed], [redemption - lent, redemption, false]);
    check("the other fund sees the bond gone from the pool", loanOf(await until("investor", "no deal for the bond", (v) => !loanOf(v, loan.id).pool, 120), loan.id).holdsBond, false);
    await reconcile("the redeemed bond", inTransit);

    // (c) A LOAN THE POOL CANNOT FUND, AND (d) A BLOCKED POOL: REFUSED ON THE LEDGER, AND THE BOND COMES BACK
    const refusedOnLedger = async (what, reason, restrict, release) => {
      await restrict();
      const before = await balance("creditor");
      const poolBefore = (await poolView()).balance;
      await act("creditor", "pledge-bond", { ...id, amount: lent });
      await bondIs(loan.id, "to-pool", "creditor");
      const waiting = await until("creditor", `the pool's refusal (${what})`, (v) => loanOf(v, loan.id).pool?.state === "pledge-refused", 420);
      const refusal = loanOf(waiting, loan.id).pool;
      console.log(`    the network reported: ${refusal.detail}`);
      check(`${what}: the reason, as a code and in words`, [refusal.reasonCode, typeof refusal.reason, refusal.returnsAt > 0], [reason, "string", true]);
      check(`${what}: the pool recorded no deal and paid nothing`, [(await poolView()).deals.length, (await poolView()).balance], [0, poolBefore]);
      // the fund's backend takes the pledge back by itself once the pool can no longer accept it
      await back("creditor", loan.id, stuck);
      check(`${what}: the fund holds the bond again and received no loan`, [await balance("creditor"), loanOf(await view("creditor"), loan.id).statusCode], [before, "funded"]);
      await bondIs(loan.id, "held", "creditor");
      await release();
      await reconcile(what, inTransit);
    };
    await refusedOnLedger("a pool with nothing available to lend", "insufficient-available",
      async () => {
        const frozen = (await act("authority", "freeze", { target: "pool", amount: (await poolView()).balance })).view;
        check("the pool's whole balance is frozen", customer(frozen, "pool").frozen, customer(frozen, "pool").publicBalance);
      },
      async () => {
        const released = (await act("authority", "unfreeze", { target: "pool", amount: (await poolView()).balance })).view;
        check("the pool's balance is released", customer(released, "pool").frozen, 0);
      });
    await refusedOnLedger("a blocked pool", "account-blocked",
      async () => check("the pool is blocked", customer((await act("authority", "block", { target: "pool" })).view, "pool").blocked, true),
      async () => check("the pool is unblocked", customer((await act("authority", "unblock", { target: "pool" })).view, "pool").blocked, false));

    // (b) PLEDGE, THE DEADLINE PASSES, THE OTHER FUND BUYS AND COLLECTS
    creditor = await balance("creditor");
    const poolBefore = (await poolView()).balance;
    await act("creditor", "pledge-bond", { ...id, amount: lent });
    held = await until("creditor", "the pool's loan in its account",
      (v, all) => loanOf(v, loan.id).pool?.state === "pledged" && !loanOf(v, loan.id).pool.loanToClaim && v.balance === creditor + lent && !all.running, 420);
    deal = loanOf(held, loan.id).pool;
    await bondAtPool(loan.id);
    // the borrower repays meanwhile: the pool collects nothing, and the repayment waits
    const due = await view("borrower");
    const available = Number(due.availableBalance ?? due.balance);
    if (available < loan.repayment) {
      await act("authority", "mint", { target: "borrower", amount: loan.repayment - available });
      await claim("borrower", due.balance + loan.repayment - available);
    }
    await act("borrower", "repay", id);
    await reconcile("the repayment waiting while the pool holds the bond", inTransit + loan.repayment);
    await hold("investor", redemption);
    await refused("investor", "buy-from-pool", id, "Until the deadline");
    // the deadline is the pool's own rule: nobody extends it and nobody enforces it by hand
    const due2 = await until("investor", "the pool's deadline passed", (v) => loanOf(v, loan.id).pool?.deadlinePassed, stuck);
    check("no fund was asked to collect while the pool held the bond",
      [loanOf(await view("creditor"), loan.id).repaymentSeen, loanOf(due2, loan.id).repaymentSeen, loanOf(await view("originator"), loan.id).bond.pool], [false, false, true]);
    await until("creditor", "the passed deadline", (v) => loanOf(v, loan.id).pool?.deadlinePassed, 120);
    await refused("creditor", "redeem-bond", id, "deadline has passed");
    check("the pool's desk says the same", (await until("pool", "the deadline passed", (v) => v.deals[0]?.deadlinePassed, 120)).deals[0].depositorRole, "creditor");
    const investor = await balance("investor");
    await act("investor", "buy-from-pool", id);
    const bought = await back("investor", loan.id, 420);
    check("the buyer paid what the first fund owed the pool", bought.balance, investor - redemption);
    const buyer = await bondIs(loan.id, "held", "investor");
    check("originator's ledger: the bond's holder is the buyer's account", buyer.account, accounts.investor);
    pool = await until("pool", "the purchase in the pool", (v) => v.deals.length === 0 && v.balance === poolBefore - lent + redemption, 120);
    check("the pool's desk: the deal ended after its deadline", pool.closedDeals[0]?.deadlinePassed, true);
    const lost = await until("creditor", "its bond sold by the pool", (v) => loanOf(v, loan.id).statusCode === "pool-forfeited", 120);
    check("the first fund keeps the loan and no longer holds the bond", [lost.balance, loanOf(lost, loan.id).holdsBond, loanOf(lost, loan.id).stage], [creditor + lent, false, "sold"]);
    await refused("creditor", "accept-repayment", id, "does not hold the bond");
    await fundsBlind("the bond bought from the pool");
    await reconcile("the bond bought from the pool", inTransit + loan.repayment);

    // the buyer holds the bond as after a sale: the originator now routes the waiting repayment to it
    await until("investor", "the repayment, routed to the bond's new holder", (v) => loanOf(v, loan.id).repaymentSeen, 300);
    const collected = await act("investor", "accept-repayment", id);
    check("the buyer collected principal and interest", collected.view.balance, investor - redemption + loan.repayment);
    check("the buyer alone learnt who repaid", [loanOf(collected.view, loan.id).repaymentSender, loanOf(await view("creditor"), loan.id).repaymentSender ?? null], [(await view("borrower")).account, null]);
    await until("originator", "the bond burned", (v) => loanOf(v, loan.id).bondStatus === "burned", 300);
    await bondIs(loan.id, "burned", "investor");
    pool = await poolView();
    check("the pool's terms did not change, and it holds no bond", [pool.term, pool.fee, pool.maxLoan, pool.deals.length], [terms.term, terms.fee, terms.maxLoan, 0]);
    authority = await reconcile("the pledged, bought and repaid loan", inTransit);
    check("the authority knows no loan", authority.loans, null);
  }
  console.log(`passed: ${stage}`);
}
