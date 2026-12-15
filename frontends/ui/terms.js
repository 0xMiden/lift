// The words of the credit desks, in two vocabularies.
//
// `business` is for somebody who knows credit and not the ledger underneath: it names no note,
// block, faucet, transaction or identifier, and no step of the protocol. `advanced` is the
// vocabulary of the protocol. The desks' advanced pages keep most of their words where they are
// rendered (ui/credit.jsx) and take what a backend reports as it is; what is here for
// `advanced` is what the two views share a place for: the header, the status line and the
// transaction cards.
//
// Business wording is made from what a backend reports as structure, never from its prose: a
// loan's `statusCode`, a finished step's `code`, `facts` and `shape`, an action's `reasonCode`.
// The one exception is the `reason` of a lending pool's refusal, which a backend words for a desk.
import { names } from "./parties";

export const VIEWS = ["business", "advanced"];
export const viewLabels = { business: "Business", advanced: "Advanced" };

const quantity = new Intl.NumberFormat("en-US");
const units = (amount) => (amount == null ? "—" : quantity.format(amount));
const party = (role) => names[role] ?? "an outside account";

function scanPosition({ block, target }) {
  if (block == null) return target == null ? "" : ` · target block ${quantity.format(target)}`;
  const through = ` · through block ${quantity.format(block)}`;
  return target != null && block < target ? `${through} of ${quantity.format(target)}` : through;
}

function reportedPosition(block) {
  return block == null ? "" : ` · last reported block ${quantity.format(block)}`;
}

// A loan's reference as a person says it. The same loan has the same reference at every desk.
export function reference(id) {
  const digits = Number.parseInt(String(id ?? "").slice(2, 12), 16);
  return Number.isFinite(digits) ? `CCB-${String(digits % 1_000_000).padStart(6, "0")}` : "CCB";
}

// A length of time, from a number of seconds a backend worked out from the pace of the ledger:
// "about 4 minutes". Never a count of anything else.
export function lasting(seconds) {
  if (seconds == null) return "a few minutes";
  if (seconds < 45) return "under a minute";
  const minutes = Math.round(seconds / 60);
  return minutes === 1 ? "about a minute" : `about ${quantity.format(minutes)} minutes`;
}
// How long until something: "in about 4 minutes".
export const within = (seconds) => (seconds == null ? "soon" : seconds <= 0 ? "now" : `in ${lasting(seconds)}`);
// The pool's fee as a percentage, from basis points.
export const percent = (basisPoints) => `${Number((basisPoints ?? 0) / 100)}%`;

// The form proposes 80% of principal, within both the per-bond cap and available liquidity.
export const pledgeLimit = (pool) => Math.min(pool.balance, pool.maxLoan);
export const pledgeDefault = (pool, loan) => Math.min(Math.max(1, Math.floor((loan.principal * 80) / 100)), pledgeLimit(pool));

// A fund can choose a pledge amount only if the pool can lend at least one unit.
export const loanSteps = (loan, automatic, pool) =>
  loan.actions.filter((name) =>
    name === "pledge-bond" ? pool && pledgeLimit(pool) > 0 : !(automatic && ["take-loan", "claim-bond", "collect-from-pool"].includes(name)),
  );

// THE DESKS
// ================================================================================================

// What each desk is for. `split` is the layout with a backend per role.
const deskAbout = {
  originator: () =>
    `Agrees terms with ${names.borrower}, selects a fund and delivers the bond and principal together. SCD can freeze or replace an individual CCB.`,
  fund: () =>
    `Finances loans, holds their bonds and can sell a bond to ${names.investor}. It sees the borrower’s account when SCD sends a payment for collection.`,
  investor: () =>
    `Can finance loans or buy a bond from ${names.creditor}. It sees the borrower’s account when SCD sends a payment for collection.`,
  borrower: () => "Accepts loan terms, receives the principal and repays it with interest.",
  authority: () =>
    "Issues the stablecoin, can block accounts, freeze or confiscate funds and re-issue them, and follows every account's balance once it opens the supervisory view.",
  holder: (split) =>
    split
      ? "A public account, which the stablecoin issuer can block and seize from."
      : "The public account the stablecoin issuer can block and seize from, and the recovery account that receives re-issued funds.",
  recovery: () => "The public account that receives what the stablecoin issuer re-issues after a confiscation.",
  pool: () =>
    `Lends stablecoins against a CCB and gives it back for the loan plus a fee. It has no operator: it follows fixed rules that nobody can change, and everything it holds and agrees is public. This desk only shows it.`,
  // only the demo that plays every party in one system has this desk
  network: () =>
    "What an outsider can see: how much is going on and the public supply of the stablecoin. Nothing about who, what or how much.",
};
const deskTitle = { network: "Network: the outsider's view" };

export const business = {
  deskAbout: (desk, split) => deskAbout[desk]?.(split),
  deskTitle: (desk, fallback) => deskTitle[desk] ?? fallback,
  indexLede: `One desk per party. Open each in its own window: a desk shows only what its party knows and can do, and keeps itself up to date. Every loan starts at the desk of ${names.originator}.`,

  // the header and the footer
  connection: ({ freshness, block }) => {
    if (freshness === "fresh") return "Up to date";
    if (freshness === "catching-up") return "Catching up";
    if (freshness === "stale") return "Out of date";
    return block == null ? "Connected" : "Connected · freshness unverified";
  },
  footerSplit:
    "This desk holds its own credentials and exchanges signed, encrypted messages with other desks. Payments settle on the demo network.",
  footerPool:
    "This desk holds no credentials and sends nothing. It shows what anyone can read about the lending pool on the demo network.",
  footerSingle:
    "One system runs all the desks and holds their credentials. Each desk shows its party’s view. Restarting resumes the active loans.",

  // the status line
  running: (label, seconds) => `${label}: settling… usually under a minute (${seconds}s).`,
  runningElsewhere: (seconds) => `Another desk's step is settling (${seconds}s). One step is settled at a time.`,
  provisioning: (done) => ` ${quantity.format(done)} operations so far.`,
  provisionFailed: "The demo could not be set up. Start a fresh scenario at the network desk.",
  outOfDate: "This desk is temporarily out of date. It catches up by itself.",
  undelivered: (count) =>
    count === 1
      ? "1 message from this desk has not been acknowledged by its recipient yet. It is sent again until it is."
      : `${count} messages from this desk have not been acknowledged by their recipients yet. They are sent again until they are.`,
  outcome: { confirmed: "done", rejected: "refused", failed: "not completed" },
};

export const advanced = {
  connection: (sync) => {
    const { freshness, block, scanned, unverified } = sync;
    if (freshness === "fresh") return `Synced at block ${quantity.format(block)}`;
    if (freshness === "catching-up") return `Catching up${scanPosition(sync)}`;
    if (freshness === "stale") {
      if (scanned) return `Out of date${scanPosition(sync)}`;
      if (unverified) return `Out of date${reportedPosition(block)}`;
      return block == null ? "Out of date" : `Out of date · last updated at block ${quantity.format(block)}`;
    }
    return block == null ? "Connected" : `Connected · freshness unverified${reportedPosition(block)}`;
  },
};

// ACTIONS
// ================================================================================================

// What a step is called. A backend's own label is the advanced one.
const actionLabels = {
  provision: "Set up the demo",
  "propose-loan": "Propose a loan",
  "issue-bond": "Issue",
  "freeze-bond": "Freeze CCB",
  "unfreeze-bond": "Unfreeze CCB",
  "seize-bond": "Seize and replace CCB",
  "reclaim-repayment": "Recover repayment",
  "offer-loan": "Offer loan",
  "cancel-request": "Cancel request",
  "reclaim-escrow": "Reclaim escrow",
  "claim-bond": "Claim bond",
  "accept-terms": "Accept the terms",
  "take-loan": "Receive the loan",
  repay: "Repay",
  "fund-loan": "Fund the loan",
  "accept-repayment": "Accept the repayment",
  "offer-sale": "Offer the bond for sale",
  "buy-bond": "Buy the bond",
  "pledge-bond": "Borrow against the CCB",
  "redeem-bond": "Redeem the CCB",
  "buy-from-pool": "Buy the CCB from the pool",
  "collect-from-pool": "Receive from the lending pool",
  pay: "Send a confidential payment",
  claim: "Accept incoming payments",
  "auto-claim": "Accept payments automatically",
  "manual-claim": "Accept payments by hand",
  mint: "Issue",
  block: "Block",
  unblock: "Unblock",
  freeze: "Freeze",
  unfreeze: "Unfreeze",
  confiscate: "Confiscate",
  remint: "Re-issue to the recovery account",
  decrypt: "Open the supervisory view",
  "stop-decrypting": "Close the supervisory view",
  reset: "Start a fresh scenario",
};
export function actionLabel(action, automatic) {
  const label = actionLabels[action] ?? "Step";
  return automatic ? `${label} (automatic)` : label;
}

// Why a button is disabled, from the action's `reasonCode`.
const reasons = {
  busy: "Another step is settling.",
  provisioning: "The demo is still being set up.",
  "not-provisioned": "The demo could not be set up. Start a fresh scenario.",
  "nothing-to-claim": "No incoming payment is waiting.",
  "nothing-to-remint": "Nothing is confiscated and waiting to be re-issued.",
  "already-automatic": "This account already accepts payments automatically.",
  "already-manual": "This account already accepts payments only when asked.",
  "already-decrypting": "The supervisory view is already open.",
  "not-decrypting": "The supervisory view is not open.",
  "insufficient-balance": "This account does not hold enough stablecoins.",
  "insufficient-available":
    "This account does not have enough available: part of what it holds is frozen or confiscated.",
  "amount-out-of-range": "The amount is outside what is possible now.",
  "missing-parameter": "Something is missing from this request.",
  other: "Not possible right now.",
};
export function reason(action) {
  if (!action || action.available || (!action.reason && !action.reasonCode)) return null;
  return reasons[action.reasonCode] ?? reasons.other;
}
// What a desk's own form answered: the backend refused the request before it started a step.
// Its answer is prose, so only the cases a page can tell apart from the outside are worded.
export function refusal(message) {
  const range = /must be between 1 and ([0-9]+)/.exec(message ?? "");
  if (range) return `The amount must be between 1 and ${units(BigInt(range[1]))}.`;
  if (/in use by|Sign in at this desk/.test(message ?? "")) return message;
  // another desk's step started first: the backend names it, which this desk does not repeat
  if (/^Another step/.test(message ?? "")) return "Another step is settling. Try again in a moment.";
  // the lending pool's limits, which the backend checks against the pool's public terms
  const cap = /lending pool lends between 1 and ([0-9]+)/.exec(message ?? "");
  if (cap) return `The lending pool lends at most ${units(BigInt(cap[1]))} against one CCB.`;
  const short = /lending pool holds ([0-9]+) stablecoins and cannot lend/.exec(message ?? "");
  if (short) return `The lending pool has only ${units(BigInt(short[1]))} stablecoins to lend right now.`;
  if (/deadline has passed/.test(message ?? "")) {
    return "The deadline has passed. The CCB now goes to whoever pays the lending pool.";
  }
  if (/Until the deadline/.test(message ?? "")) {
    return "Until the deadline only the fund that pledged the CCB can take it back.";
  }
  if (/already with the lending pool|already under way/.test(message ?? "")) {
    return "This CCB is already with the lending pool.";
  }
  if (/reserved for repayment collection/.test(message ?? "")) {
    return "This CCB is reserved for collecting its repayment.";
  }
  return "This could not be started. Check what you entered and try again.";
}

// A LOAN
// ================================================================================================

// A loan's state in words, by the kind of desk and the backend's `statusCode`. Each is the label
// of a pill: short, with no final period, and " · " before what comes next.
const statuses = {
  originator: {
    "bond-frozen": "CCB frozen",
    "replacement-issued": "Replacement CCB issued",
    proposed: "Awaiting borrower authorization",
    authorized: "Authorized · choose a fund",
    offered: "Offered to the fund",
    reserved: "Funds reserved · awaiting issuance",
    cancelled: "Authorization cancelled",
    reclaimed: "Principal returned to the fund",
    accepted: "Accepted · the fund was told",
    "mint-sent": "Bond requested · awaiting the registry",
    issued: "Bond and principal delivered",
    funded: "Funded · the bond is with its holder",
    pledged: "Bond pledged to the lending pool",
    pledging: "Bond on its way to the lending pool",
    "leaving-pool": "Bond on its way back from the lending pool",
    "changing-hands": "Bond changing hands",
    repaid: "Repaid · bond being cancelled",
    burned: "Repaid · bond cancelled",
  },
  borrower: {
    "bond-frozen": "CCB frozen · repayment paused",
    "bond-replaced": "CCB replaced · repayment due",
    "repayment-pending": "Payment sent · awaiting collection",
    "reclaim-repayment": "CCB replaced · recover payment",
    proposed: "Terms to accept",
    authorized: "Authorized · awaiting funding",
    issued: "Principal ready to receive",
    cancelled: "Authorization cancelled",
    accepted: "Accepted · awaiting the principal",
    funded: "Principal ready to receive",
    drawn: "Principal received · repayment due",
    repaid: "Repaid with interest",
  },
  fund: {
    "bond-frozen": "CCB frozen · transfers and collection paused",
    "replacement-issued": "Replacement CCB ready to claim",
    "bond-replaced": "Previous CCB cancelled",
    offered: "Offered for funding",
    reserved: "Funds reserved for issuance",
    cancelled: "Authorization cancelled",
    reclaimed: "Reserved funds returned",
    issued: "Bond ready to claim",
    // a sale as its buyer sees it
    "sale-proposed": "Bond offered to this fund · on its way",
    "sale-available": "Bond offered to this fund · ready to buy",
    funded: "Holds the bond · awaiting repayment",
    "repayment-available": "Holds the bond · repayment ready to collect",
    // a sale as its seller sees it
    "sale-offered": "Offered for sale · awaiting the buyer",
    // a bond at the lending pool
    pledging: "Sent to the lending pool · awaiting its loan",
    "pledge-refused": "The lending pool has not lent · the CCB is coming back",
    pledged: "Pledged to the lending pool",
    "pool-paying": "Payment sent to the lending pool · awaiting the CCB",
    "pool-payment-refused": "The lending pool has not accepted the payment · it is coming back",
    "pool-released": "The lending pool released the CCB to this fund",
    "pool-held": "Pledged to the lending pool by the other fund",
    "pool-forfeited": "Not redeemed in time · the pool sold the CCB, this fund keeps the loan",
    "pool-notice": "The other fund pledged this CCB to the lending pool",
    sold: "Bond sold · the buyer collects the repayment",
    repaid: "Repaid · bond being cancelled",
    burned: "Repaid with interest · bond cancelled",
  },
};
export const loanStatus = (kind, loan) => statuses[kind]?.[loan.statusCode] ?? "In progress";

// Where a bond is, as the originator follows it: a caption and a line.
export function bondPlace(bond) {
  const who = (role) => (role ? names[role] : "a party the originator cannot name");
  const from = who(bond.role);
  switch (bond.state) {
    case "awaiting-claim":
      return ["Bond", `Ready for ${bond.toRole ? who(bond.toRole) : "the fund"} to claim`];
    case "held":
      return ["Bond holder", bond.pool ? `${names.pool}, as security for a loan` : from];
    case "to-pool":
      return ["Bond is changing hands", `From ${from} to the ${names.pool.toLowerCase()}, not yet accepted`];
    case "in-transit":
      return [
        "Bond is changing hands",
        `From ${bond.pool ? `the ${names.pool.toLowerCase()}` : from} to ${who(bond.toRole)}, not yet received`,
      ];
    case "offered":
      return ["Bond is changing hands", `Offered for sale by ${from}, not yet bought`];
    case "returning":
      return ["Bond", `Handed back by ${from}, being cancelled`];
    case "burned":
      return ["Bond", bond.role || bond.account ? `Cancelled. Last holder: ${from}` : "Cancelled"];
    default:
      return ["Bond", "Not issued"];
  }
}
// How the bond's public register records it.
export const registerStatus = (status) =>
  ({ "not issued": "Not issued", issued: "Issued", burned: "Cancelled" })[status] ?? "Issued";

// A FINISHED STEP
// ================================================================================================

// What a step did, from its `code` and `facts`.
const registryOnly = (shape) => shape?.transactions === 1 && shape.kinds?.[0] === "network";
const done = {
  "provision.confirmed": () => "The demo is ready.",
  "propose-loan.confirmed": () => "Terms sent privately to the borrower.",
  "accept-terms.confirmed": () => "The borrower authorized the loan.",
  "offer-loan.confirmed": (facts) => `Loan offered to ${party(facts.target)}.`,
  "fund-loan.confirmed": () => "Principal reserved by the fund.",
  "issue-bond.confirmed": () => "SCD delivered the bond and principal together.",
  "freeze-bond.confirmed": () => "Transfers and collection are paused for this CCB.",
  "unfreeze-bond.confirmed": () => "SCD lifted the freeze. Transfers and collection can resume.",
  "seize-bond.confirmed": (facts) => `SCD permanently disabled the previous CCB and issued its replacement to ${party(facts.target)}.`,
  "reclaim-repayment.confirmed": () => "Your payment is back in your account. The loan is still due on the same terms.",
  "claim-bond.confirmed": () => "The fund received the bond.",
  "cancel-request.confirmed": () => "The borrower cancelled the authorization.",
  "reclaim-escrow.confirmed": () => "Reserved principal returned to the fund.",
  "take-loan.confirmed": () => "The principal arrived in this account.",
  "repay.confirmed": () => "Repayment sent for collection by the current bondholder.",
  "accept-repayment.confirmed": () => "Principal and interest collected. The bond was returned to SCD.",
  "offer-sale.confirmed": (facts) => `Bond offered to ${party(facts.target)} for ${units(facts.amount)} stablecoins.`,
  "buy-bond.confirmed": () => "Bond bought. The price was paid to the seller.",
  "pledge-bond.confirmed": (facts) =>
    `CCB sent to the lending pool for a loan of ${units(facts.amount)} stablecoins. The pool lends by its own rules, usually within a minute or two.`,
  "redeem-bond.confirmed": (facts) =>
    `${units(facts.amount)} stablecoins sent to the lending pool to take the CCB back.`,
  "buy-from-pool.confirmed": (facts) =>
    `${units(facts.amount)} stablecoins sent to the lending pool to buy the CCB.`,
  "collect-from-pool.confirmed": () => "Received what the lending pool sent, or took back what it did not accept.",
  "pay.confirmed": (facts) =>
    `${units(facts.amount)} stablecoins sent to ${party(facts.target)} as a confidential payment.`,
  "claim.confirmed": () => "Incoming payments accepted.",
  "auto-claim.confirmed": () => "Incoming payments are accepted automatically from now on.",
  "manual-claim.confirmed": () => "Incoming payments are accepted only when asked from now on.",
  "mint.confirmed": (facts) =>
    `${units(facts.amount)} stablecoins issued to ${party(facts.target)}, to be accepted by its account.`,
  "block.confirmed": (facts) => `${party(facts.target)} is blocked.`,
  "unblock.confirmed": (facts) => `${party(facts.target)} is unblocked.`,
  "freeze.confirmed": (facts) => `${units(facts.amount)} stablecoins of ${party(facts.target)} are frozen.`,
  "unfreeze.confirmed": (facts) => `${units(facts.amount)} stablecoins of ${party(facts.target)} are released.`,
  "confiscate.confirmed": (facts) =>
    `${units(facts.amount)} stablecoins of ${party(facts.target)} are confiscated. They no longer count towards the supply and cannot be spent.`,
  "remint.confirmed": (facts) => `${units(facts.amount)} stablecoins re-issued to the recovery account.`,
  "decrypt.confirmed": () =>
    "The supervisory view is open: the issuer sees every payment in this stablecoin, and every account's balance.",
  "stop-decrypting.confirmed": () => "The supervisory view is closed. Balances are hidden from the issuer again.",
};
// The status line already says "refused", so these say why.
const refused = {
  "account-blocked": "This account is blocked. Nothing was sent.",
  "ccb-restricted": "SCD has frozen or replaced this CCB. Nothing was sent.",
  "exceeds-unrestricted-balance":
    "The amount is more than this account may spend, because part of its balance is frozen or confiscated. Nothing was sent.",
  other: "The network's rules did not allow it. Nothing was sent.",
};
// How a step was settled, from its `shape`: whether it was indivisible.
function settled(step) {
  const shape = step.shape ?? {};
  const action = (step.code ?? "").split(".")[0];
  if (step.outcome !== "confirmed" || shape.transactions == null) return null;
  if (shape.transactions === 0) {
    return shape.messages > 0 ? "Outgoing messages only. Nothing was registered publicly." : null;
  }
  if (registryOnly(shape)) return "The registry confirmed the earlier request.";
  const own = shape.transactions === 1 && shape.kinds?.[0] === "own";
  if (own && action === "issue-bond") return "Bond and principal were delivered in one operation.";
  if (own && action === "buy-bond") return "Bond received and price paid in a single, indivisible operation.";
  if (["pledge-bond", "redeem-bond", "buy-from-pool"].includes(action)) {
    return "Sent publicly. The lending pool settles its side by itself, in one indivisible operation.";
  }
  if (shape.second === "network" && action === "accept-repayment") {
    return "Repayment received and bond handed back in a single, indivisible operation; the registry cancelled the bond a moment later.";
  }
  if (shape.second === "network") return "Requested; confirmed by the registry a moment later.";
  if (own) return "Settled in a single, indivisible operation.";
  return null;
}
// A finished step in business words: its label, how it ended, what it did and how it settled.
export function stepSummary(step) {
  let facts = step.facts ?? {};
  if (facts.amountExact != null) facts = { ...facts, amount: BigInt(facts.amountExact) };
  const action = (step.code ?? step.action ?? "").split(".")[0];
  let message;
  if (step.outcome === "rejected") message = refused[facts.rejectionCode] ?? refused.other;
  else if (step.outcome === "failed") {
    message = "This step could not be completed. The advanced view has the technical reason.";
  } else message = done[step.code]?.(facts, step.shape) ?? "Done.";
  return {
    label: actionLabel(action, facts.automatic),
    outcome: business.outcome[step.outcome] ?? step.outcome,
    message,
    settled: settled(step),
  };
}

// THE STABLECOIN ISSUER
// ================================================================================================

// One line of the issuer's log of movements. `named` gives an account's party, or nothing.
export function movement(entry, named) {
  const amount = units(entry.amount);
  const who = (account) => named(account) ?? "an outside account";
  const from = capitalized(who(entry.from));
  if (entry.minted) {
    return entry.consumedBy
      ? `Issued ${amount} to ${who(entry.consumedBy)}`
      : `Issued ${amount} for ${entry.to ? who(entry.to) : "an account"}, not yet accepted`;
  }
  if (entry.burned) return `${from} returned ${amount}, which were retired`;
  if (entry.consumedBy) return `${from} paid ${amount} to ${who(entry.consumedBy)}`;
  if (entry.kind === "payment") {
    return `${from} sent ${amount} to ${entry.to ? who(entry.to) : "a recipient the issuer cannot name"}, not yet accepted`;
  }
  return `${from} set ${amount} aside in an offer that its recipient has not taken yet`;
}

// TEXT FROM A BACKEND
// ================================================================================================

// Text a backend reports in its own words, such as an error, as a sentence: a capital first
// letter and a final stop. The advanced view prints it as it comes otherwise.
export function sentence(text) {
  const trimmed = String(text ?? "").trim();
  if (!trimmed) return trimmed;
  return capitalized(/[.!?]$/.test(trimmed) ? trimmed : trimmed + ".");
}
export const capitalized = (text) => (text ? text.charAt(0).toUpperCase() + text.slice(1) : text);
// A backend's status sentence as the label of a pill: "Principal reserved. Awaiting automatic
// issuance." reads "Principal reserved · awaiting automatic issuance". A word that is all
// capitals, such as SCD, keeps them.
export function pillLabel(text) {
  return String(text ?? "")
    .trim()
    .replace(/\.$/, "")
    .replace(/\. (\p{Lu})(?=\p{Ll})/gu, (_, letter) => " · " + letter.toLowerCase())
    .replace(/\. /g, " · ");
}
// An identifier of the backend, such as `collection-reserved` or `take-loan`, in words.
export const spelled = (id) => capitalized(String(id ?? "").replaceAll("-", " ").replaceAll("_", " "));
