import { Fragment } from "react";
import { revalidatePath } from "next/cache";
import { parse as parseLossless } from "lossless-json";
import {
  Activity,
  ArrowDownLeft,
  ArrowRight,
  Banknote,
  Building2,
  CircleAlert,
  Coins,
  Eye,
  FileText,
  Landmark,
  Layers,
  Lock,
  LogIn,
  Mail,
  Wallet,
} from "lucide-react";
import { MissingReceiptError, ParticipantConfigurationError, participantApi } from "./api";
import logo from "./assets/lift-learning-72.png";
import { Brand, Logo } from "./brand";
import BusinessDesk, { BusinessStatus, BusinessSyncNotice } from "./business";
import { AutoRefresh, Leave, PledgeAmount, SignIn, Step, Tabs } from "./controls";
import { BondDecision, BondNotice } from "./bond";
import { AccountsTable } from "./ledger";
import { AccountLink, TransactionLink } from "./midenscan";
import { accent, names, tabIcon } from "./parties";
import { durable, leave, locked, signIn, standing } from "./seat";
import { ViewSwitch } from "./switch";
import { actionLabel, advanced, business, capitalized, loanSteps, percent, pillLabel, reference, refusal, sentence, spelled } from "./terms";
import { Transactions } from "./transactions";
import { currentView, withView } from "./view";
import "./views.css";
import "./miden.css";
import "./miden-clean.css";

// With CREDIT_DESK set, this app is one role's desk and talks to that role's own backend. Without
// it, the app serves every desk from the single backend that plays all roles.
export const only = process.env.CREDIT_DESK || null;
const split = Boolean(only);

// One desk per role. `roles` are the roles of the API's state the desk may read: a desk never
// renders another role's part of the state. A desk is named for its party (see ./parties).
export const desks = {
  originator: {
    name: names.originator,
    title: "Loan origination",
    about: `Agrees terms with ${names.borrower}, selects a fund and issues the bond and principal together. SCD signs freezes and seizures with the bond faucet.`,
    roles: ["originator"],
    Icon: Landmark,
  },
  fund: {
    name: names.creditor,
    title: "FIDC 1 portfolio",
    about: `Finances loans, holds their bonds and can sell a bond to ${names.investor}. It sees the borrower’s account when SCD forwards the repayment note.`,
    roles: ["creditor"],
    Icon: Layers,
  },
  investor: {
    name: names.investor,
    title: "FIDC 2 portfolio",
    about: `Can finance loans or buy a bond from ${names.creditor}. It sees the borrower’s account when SCD forwards the repayment note.`,
    roles: ["investor"],
    Icon: Layers,
  },
  borrower: {
    name: names.borrower,
    title: "My credit",
    about: "Accepts loan terms, receives the principal and repays it with interest.",
    roles: ["borrower"],
    Icon: Wallet,
  },
  authority: {
    name: names.authority,
    title: "Stablecoin treasury",
    about: "Issues the stablecoin, can block accounts, freeze or confiscate funds and re-mint them, and follows every account's balance once it decrypts the chain.",
    roles: ["authority"],
    Icon: Banknote,
  },
  holder: {
    name: names.holder,
    title: split ? "Company B account" : "Company B and recovery accounts",
    about: split
      ? "A public account, which the stablecoin issuer can block and seize from."
      : "The public account the stablecoin issuer can block and seize from, and the recovery account that receives re-minted funds.",
    roles: split ? ["holder"] : ["holder", "recovery"],
    Icon: Wallet,
  },
  ...(split && {
    recovery: {
      name: names.recovery,
      title: "Recovery account",
      about: "The public account that receives what the stablecoin issuer re-mints after a confiscation.",
      roles: ["recovery"],
      Icon: Wallet,
    },
  }),
  // The lending pool is an account without an operator. With a backend per role it has a desk
  // that shows its public state and has nothing to press.
  ...(split && {
    pool: {
      name: names.pool,
      title: "Lending pool",
      about:
        "A public network account without a key. It lends stablecoins against a bond of the originator's faucet and releases the bond by its own code: to the depositor for the loan and the fee before the deadline, to whoever pays that from the deadline on. This desk reads its public state.",
      roles: ["pool"],
      Icon: Coins,
    },
  }),
  // With a backend per role, the network is looked at in Midenscan, which every account and
  // transaction on a desk links to.
  ...(!split && {
    network: {
      name: names.network,
      title: "Network and timeline",
      about: "What anyone reads from the chain, every executed step with its transaction and block, and the demo's controls.",
      roles: ["network"],
      Icon: Activity,
    },
  }),
};

// The icon of a desk's browser tab: its colour and initial, or the logo where there is no desk.
export const deskIcon = (desk) => tabIcon(desk, desks[desk]?.name) ?? logo.src;

const loanActions = {
  "accept-terms": "Accept the terms",
  "issue-bond": "Issue",
  "offer-loan": "Offer loan",
  "cancel-request": "Cancel request",
  "reclaim-escrow": "Reclaim escrow",
  "claim-bond": "Claim bond",
  "fund-loan": "Fund the loan",
  "take-loan": "Take the loan",
  repay: "Repay",
  "accept-repayment": "Accept the repayment",
  "offer-sale": "Offer the bond to the other fund",
  "buy-bond": "Buy the bond",
  "pledge-bond": "Borrow against the bond",
  "redeem-bond": "Redeem the bond",
  "buy-from-pool": "Buy the bond from the pool",
  "collect-from-pool": "Consume the pool's note",
  "collect-from-pool:loan": "Claim the loan note",
  "collect-from-pool:bond": "Claim the bond note",
  "collect-from-pool:pledge": "Reclaim the deposit note",
  "collect-from-pool:payment": "Reclaim the release note",
};
// The fund a fund can sell a bond to, which the button to offer it names.
const otherFund = { creditor: "investor", investor: "creditor" };
const loanActionLabel = (name, role) =>
  name === "offer-sale" && otherFund[role] ? `Offer the bond to ${names[otherFund[role]]}` : loanActions[name];
// What a sale's price is called, by whether this fund sells or buys and whether it happened.
const saleCaption = (sale) =>
  sale.selling ? (sale.filled ? "Sold for" : "Offered for") : sale.filled ? "Bought for" : "Offered to this fund for";
// The lists a desk sorts its loans into, by the stage its backend reports. The first is the
// one a desk opens on: what is still in progress.
const loanTabs = {
  originator: [
    { id: "progress", label: "In progress", stages: ["proposed", "issued"], empty: "No loan in progress" },
    { id: "proposed", label: "Proposed", stages: ["proposed"], empty: "No loan waiting for its bond" },
    { id: "issued", label: "Issued", stages: ["issued"], empty: "No bond issued and not yet repaid" },
    { id: "repaid", label: "Repaid", stages: ["repaid"], empty: "No loan repaid yet" },
    { id: "closed", label: "Closed", stages: ["closed"], empty: "No cancelled loans", optional: true },
  ],
  fund: [
    { id: "progress", label: "In progress", stages: ["open"], empty: "No loan in progress" },
    { id: "repaid", label: "Repaid", stages: ["repaid"], empty: "No loan repaid yet" },
    { id: "closed", label: "Closed", stages: ["closed"], empty: "No cancelled loans", optional: true },
    { id: "sold", label: "Sold", stages: ["sold"], empty: "No bond sold", optional: true },
  ],
  borrower: [
    { id: "progress", label: "In progress", stages: ["open"], empty: "No loan in progress" },
    { id: "repaid", label: "Repaid", stages: ["repaid"], empty: "No loan repaid yet" },
    { id: "closed", label: "Closed", stages: ["closed"], empty: "No cancelled loans", optional: true },
  ],
};
// The parties each account can pay by name, for the business view's payment form. They are the
// `targets` the advanced page gives each desk below.
const payees = { creditor: ["investor"], investor: ["creditor"], borrower: [] };
const quantity = new Intl.NumberFormat("en-US");
const units = (amount) => (amount == null ? "—" : quantity.format(amount));
function walletBalance(view) {
  // Older backends only report what the wallet holds.
  if (view.availableBalance === undefined) return view.balance;
  return view.availableBalance === null ? null : BigInt(view.availableBalance);
}
function short(id) {
  return id && id.length > 20 ? id.slice(0, 10) + "…" + id.slice(-6) : id;
}

function Fact({ label, children }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}
// Every technical value a desk shows (an account, note, transaction or bond ID) goes through
// here, so that a later, plainer view has one place to change.
function Identifier({ value }) {
  return <code className="identifier">{value}</code>;
}
function Empty({ Icon, children }) {
  return (
    <div className="empty">
      <span className="tile">
        <Icon size={21} />
      </span>
      <div>
        <h3>{children}</h3>
      </div>
    </div>
  );
}
function Heading({ children }) {
  return (
    <div className="section-heading">
      <h2>{children}</h2>
    </div>
  );
}
const action = (view, name) => view.actions.find((candidate) => candidate.name === name);

// Where a bond is, in words. The originator reads this from the chain with its own key.
function bondPlace(bond) {
  const who = (role, account) => {
    if (!account) return names[role] ?? "an account the originator cannot name";
    return <AccountLink value={account} label={names[role] ?? `account ${short(account)}`} />;
  };
  const from = who(bond.role, bond.account);
  switch (bond.state) {
    case "awaiting-claim":
      return ["Bond", <>Ready for {bond.toRole ? who(bond.toRole, bond.toAccount) : "the fund"} to claim</>];
    case "held":
      return ["Bond holder", bond.pool ? <AccountLink value={bond.account} label={names.pool} /> : from];
    case "to-pool":
      return ["Bond is in transit", <>Pledged by {from} in a public note for the lending pool, not yet executed</>];
    case "in-transit":
      return [
        "Bond is in transit",
        <>
          From {bond.pool ? <AccountLink value={bond.account} label={names.pool} /> : from} to{" "}
          {who(bond.toRole, bond.toAccount)}, not yet taken
        </>,
      ];
    case "offered":
      return ["Bond is in transit", <>Offered by {from} in a private note, not yet taken</>];
    case "returning":
      return ["Bond is in transit", <>Returned by {from}, waiting for the faucet to burn it</>];
    case "burned":
      return ["Bond", bond.account ? <>Burned. Last holder: {from}</> : "Burned"];
    default:
      return ["Bond", "Not issued"];
  }
}

// A bond's passage through the lending pool, as a fund's backend reports it.
function PoolDeal({ deal }) {
  return (
    <dl className="details pool-deal">
      <Fact label="Lending pool">{deal.state}</Fact>
      <Fact label="Depositor">{deal.mine ? "This fund" : "The other fund"}</Fact>
      {deal.loan != null && <Fact label="Loan">{units(deal.loan)}</Fact>}
      {deal.redemption != null && <Fact label="Redemption amount">{units(deal.redemption)}</Fact>}
      {deal.deadline != null && (
        <Fact label="Deadline">
          Block {quantity.format(deal.deadline)}
          {deal.deadlinePassed ? ", reached" : ""}
          {deal.deadlineExtended ? " · moved by the desks after a freeze outlasted the pool's deadline" : ""}
        </Fact>
      )}
      {deal.returnsAt != null && <Fact label="Reclaimable from">Block {quantity.format(deal.returnsAt)}</Fact>}
      {deal.reason && <Fact label="Not accepted so far">{deal.reason}</Fact>}
      {deal.detail && <Fact label="The network's last error">{deal.detail}</Fact>}
    </dl>
  );
}

function Loan({ loan, role, submit, automatic, pool }) {
  const sale = loan.sale;
  // an account that claims by itself takes the loan note without a click
  const actions = loanSteps(loan, automatic, pool);
  const [bondLabel, bondText] = loan.bond ? bondPlace(loan.bond) : [];
  return (
    <article className="record">
      <div className="record-top">
        <div className="record-name">
          <span className="tile">
            <FileText size={20} />
          </span>
          <div>
            {/* the same reference as the business view, so that a loan is found in both */}
            <h3>{reference(loan.id)}</h3>
            <span className="caption">
              Loan and bond · <code>{short(loan.id)}</code>
            </span>
          </div>
        </div>
        <span className={"pill " + (loan.bondFrozen || loan.reclaimAt ? "warn" : actions.length ? "ready" : "")}>{pillLabel(loan.status)}</span>
      </div>
      <div className="record-main">
        <div>
          <span className="caption">Principal</span>
          <strong>{units(loan.principal)}</strong>
        </div>
        <div>
          <span className="caption">Interest ({loan.interestPercent}%)</span>
          <b>{units(loan.interest)}</b>
        </div>
        <div>
          <span className="caption">Repayment</span>
          <b>{units(loan.repayment)}</b>
        </div>
        {sale && (
          <div>
            <span className="caption">{saleCaption(sale)}</span>
            <b>{units(sale.price)}</b>
          </div>
        )}
        {loan.bond && (
          <div className="bond-place">
            <span className="caption">{bondLabel}</span>
            <b>{bondText}</b>
          </div>
        )}
      </div>
      <BondNotice loan={loan} role={role} advanced />
      {loan.pool && <PoolDeal deal={loan.pool} />}
      <details>
        <summary>{loan.borrower ? "Terms" : "Details"}</summary>
        <dl className="details">
          <Fact label="Proposal identifier">
            <Identifier value={loan.id} />
          </Fact>
          {/* a fund is told neither who borrows nor of a loan the borrower has not accepted */}
          {loan.borrower && (
            <Fact label="Borrower account">
              <AccountLink value={loan.borrower} />
            </Fact>
          )}
          {loan.creditor && <Fact label={loan.bondGeneration ? "Original fund account" : "Fund account"}><AccountLink value={loan.creditor} /></Fact>}
          {loan.repaymentSender && <Fact label="Repayment sender"><Identifier value={loan.repaymentSender} /></Fact>}
          {loan.accepted != null && <Fact label="Authorized by borrower">{loan.accepted ? "Yes" : "No"}</Fact>}
          {loan.bondStatus && <Fact label="Bond in the faucet's public record">{capitalized(loan.bondStatus)}</Fact>}
          {loan.bond?.account && (
            <Fact label={loan.bond.state === "held" ? "Holder's account" : "Last account to hold it"}>
              <AccountLink value={loan.bond.account} />
            </Fact>
          )}
          {loan.bondGeneration > 0 && <Fact label="Replacement number">{loan.bondGeneration}</Fact>}
          {/* SCD's own decisions. No other desk lists them, whatever its backend sends. */}
          {role === "originator" && loan.bondOrders?.map((order, index) => (
            <Fact key={index} label={`${actionLabel(order.action)} · block ${order.block}`}>
              <Identifier value={order.token} />
              {order.replacement && (
                <div>Replacement for {names[order.target]} <Identifier value={order.replacement} /></div>
              )}
            </Fact>
          ))}
          {loan.bond?.block != null && <Fact label="Last change seen in block">{quantity.format(loan.bond.block)}</Fact>}
        </dl>
      </details>
      {automatic && actions.length < loan.actions.length && (
        <p className="hint">This account claims the loan's notes by itself, as it claims every note addressed to it.</p>
      )}
      {actions.map((name) => (
        <Step key={name} submit={submit} name={name} label={loanActions[`${name}:${loan.pool?.next}`] ?? loanActionLabel(name, role) ?? actionLabel(name)} secondary={name === "freeze-bond"} fields={{ loan: loan.id, actor: role }}>
          <BondDecision name={name} loan={loan} />
          {name === "pledge-bond" && (
            <>
              <PledgeAmount label="Loan" pool={pool} loan={loan} />
              <p className="hint">
                The pool lends at most {units(pool.maxLoan)} per bond and holds {units(pool.balance)}. It sets the deadline{" "}
                {quantity.format(pool.term)} blocks after its reference block and the redemption amount at the loan plus{" "}
                {percent(pool.fee)}. The deposit note, the loan note and the deal are public.
              </p>
            </>
          )}
          {(name === "redeem-bond" || name === "buy-from-pool") && (
            <p className="hint">
              Posts a public release note with {units(loan.pool?.redemption)} stablecoins. The network executes it against
              the pool, which sends the bond in a public P2ID note.
            </p>
          )}
          {name === "offer-loan" && (
            <label>
              Fund
              <select name="creditor" defaultValue="creditor">
                <option value="creditor">{names.creditor}</option>
                <option value="investor">{names.investor}</option>
              </select>
            </label>
          )}
          {name === "offer-sale" && (
            <label>
              Price
              <input type="number" name="price" min="1" defaultValue={loan.principal} required />
            </label>
          )}
        </Step>
      ))}
    </article>
  );
}

function Loans({ view, role, submit, empty }) {
  const kind = role === "originator" ? "originator" : role === "borrower" ? "borrower" : "fund";
  const tabs = loanTabs[kind]
    .map((tab) => ({ ...tab, loans: view.loans.filter((loan) => tab.stages.includes(loan.stage)) }))
    .filter((tab) => !tab.optional || tab.loans.length > 0)
    .map(({ id, label, loans, empty: none }) => ({
      id,
      label,
      count: loans.length,
      panel: loans.length ? (
        <div className="records">
          {loans.map((loan) => (
            <Loan key={loan.id} loan={loan} role={role} submit={submit} automatic={view.autoClaim === true} pool={view.pool} />
          ))}
        </div>
      ) : (
        <Empty Icon={FileText}>{view.loans.length ? none : empty}</Empty>
      ),
    }));
  return (
    <section aria-label="Loans">
      <Heading>Loans</Heading>
      <Tabs tabs={tabs} label="Loans by stage" />
    </section>
  );
}

// A wallet's own notes and payments. `targets` are the accounts it can pay by name.
function WalletPanel({ view, role, submit, targets, title }) {
  const claim = action(view, "claim");
  const pay = action(view, "pay");
  const balance = walletBalance(view);
  const automatic = view.autoClaim === true;
  const toggle = action(view, automatic ? "manual-claim" : "auto-claim");
  const busy = toggle?.reason?.startsWith("A step is running") ? toggle.reason : null;
  return (
    <section aria-label={title}>
      <Heading>{title}</Heading>
      <div className="panel">
        <div className="switch-row">
          <span className={"pill " + (automatic ? "ready" : "")} role="status">
            Automatic claiming: {automatic ? "on" : "off"}
          </span>
          <span className="hint">
            {automatic
              ? "Notes addressed to this account are claimed automatically, a few seconds after they arrive."
              : "Notes addressed to this account wait until they are claimed here."}
          </span>
          <Step
            submit={submit}
            name={automatic ? "manual-claim" : "auto-claim"}
            label={automatic ? "Switch to claiming by hand" : "Switch to automatic claiming"}
            fields={{ actor: role }}
            reason={busy}
            secondary
          />
        </div>
        {view.unclaimed.length > 0 && (
          <p>
            Notes addressed to this account and not yet claimed:{" "}
            {view.unclaimed.map((note, index) => (
              <span key={note.note}>
                {index > 0 && ", "}
                {units(note.amount)} (<Identifier value={short(note.note)} />)
              </span>
            ))}
          </p>
        )}
        {!automatic && (
          <Step submit={submit} name="claim" label="Claim received notes" fields={{ actor: role }} reason={claim.reason} secondary />
        )}
        <Step submit={submit} name="pay" label="Send in a private note" fields={{ actor: role }} reason={pay.reason}>
          <label>
            Amount
            <input type="number" name="amount" min="1" defaultValue={balance ? String(balance) : ""} required />
          </label>
          <label>
            To
            <select name="target" defaultValue={targets[0] ?? ""}>
              {targets.map((target) => (
                <option key={target} value={target}>
                  {names[target]}
                </option>
              ))}
              <option value="">An outside account</option>
            </select>
          </label>
        </Step>
      </div>
    </section>
  );
}

function Hero({ Icon, label, amount, foot, restrictions }) {
  const value = <div className="amount">{amount}</div>;
  return (
    <div className="hero">
      <span className="engraving" aria-hidden="true" />
      <div className="hero-content">
        <div className="hero-label">
          <Icon size={18} />
          {label}
        </div>
        {restrictions ? (
          <div className="balance-with-restrictions">
            {value}
            {restrictions}
          </div>
        ) : value}
        <div className="hero-foot">{foot}</div>
      </div>
    </div>
  );
}

// Next to what a wallet holds: what of it is available, and what the issuer froze or
// confiscated, if anything.
function walletRestrictions(view) {
  if (view.availableBalance === undefined) return null;
  const frozen = BigInt(view.frozenAmount ?? 0);
  const confiscated = BigInt(view.confiscatedAmount ?? 0);
  return (
    <span className="balance-restrictions">
      <span>Available {units(walletBalance(view))}</span>
      {frozen > 0n && <span>Frozen {units(frozen)}</span>}
      {confiscated > 0n && <span>Confiscated {units(confiscated)}</span>}
    </span>
  );
}

function Account({ title, children }) {
  return (
    <div className="account">
      <h2>
        <Building2 size={17} />
        {title}
      </h2>
      <dl>{children}</dl>
    </div>
  );
}

// Terms the presenter can fill in with one click. The first is the protocol test's loan.
// The fund is chosen once the borrower authorizes, so an example names none.
const examples = [
  { label: "1,000 at 5%", principal: 1000, interest: 5 },
  { label: "500 at 4%", principal: 500, interest: 4 },
  { label: "250 at 12%", principal: 250, interest: 12 },
];

function Originator({ view, submit, example }) {
  const propose = action(view, "propose-loan");
  const principal = /^[0-9]{1,10}$/.test(example?.principal ?? "") ? example.principal : "1000";
  const interest = /^[0-9]{1,3}$/.test(example?.interest ?? "") ? example.interest : "5";
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Landmark} label="Loans proposed" amount={quantity.format(view.loans.length)} foot="Terms stay off-chain, between the originator and the borrower" />
        <Account title="Originator details">
          <Fact label="Account ID">
            <AccountLink value={view.account} />
          </Fact>
          <Fact label="Bond (NFT) faucet">
            <AccountLink value={view.nftFaucet} />
          </Fact>
        </Account>
      </section>
      <section aria-label="Propose a loan">
        <Heading>Propose a loan</Heading>
        <div className="panel">
          <p>
            Send the terms privately to the borrower. Once the borrower authorizes the loan, select a fund.
          </p>
          <Step
            key={`${principal}-${interest}`}
            submit={submit}
            name="propose-loan"
            label="Send the terms"
            reason={propose.available ? null : propose.reason}
          >
            <label>
              Principal
              <input type="number" name="principal" min="1" defaultValue={principal} required />
            </label>
            <label>
              Interest %
              <input type="number" name="interestPercent" min="0" max="100" defaultValue={interest} required />
            </label>
            <label>
              Borrower
              <select name="borrower" defaultValue="borrower">
                <option value="borrower">{names.borrower}</option>
              </select>
            </label>
          </Step>
          <p>
            Fill example terms:{" "}
            {examples.map((terms, index) => (
              <span key={terms.label}>
                {index > 0 && " · "}
                <a href={withView({ principal: terms.principal, interest: terms.interest }, example)}>
                  {terms.label}
                </a>
              </span>
            ))}
          </p>
        </div>
      </section>
      <div className="notice">
        <Eye size={17} />
        The originator follows each bond with a key of its own. The bond faucet attaches the contents of every private
        note that carries a bond, readable only with that key. Nobody reports a sale to the originator: it reads from
        the chain who holds the bond. It cannot read what was paid, because notes that carry stablecoins open only with
        the stablecoin issuer's key.
      </div>
      <Loans view={view} role="originator" submit={submit} empty="No loan proposed yet" />
    </>
  );
}

function Party({ view, role, submit, targets, Icon }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero
          Icon={Icon}
          label="Stablecoin balance"
          amount={units(view.balance)}
          foot="From this account's own private state"
          restrictions={walletRestrictions(view)}
        />
        <Account title="Account details">
          <Fact label="Account ID">
            <AccountLink value={view.account} />
          </Fact>
          {view.pool && (
            <Fact label="Lending pool">
              <AccountLink value={view.pool.account} label={`holds ${units(view.pool.balance)}, read at block ${quantity.format(view.pool.block)}`} />
            </Fact>
          )}
          <Fact label="Loans known">{quantity.format(view.loans.length)}</Fact>
          {role !== "borrower" && (
            <Fact label="Bonds held">{quantity.format(view.loans.filter((loan) => loan.holdsBond).length)}</Fact>
          )}
        </Account>
      </section>
      {role !== "borrower" && (
        <div className="notice">
          <Eye size={17} />
          The offer to fund a loan names no borrower. Only the fund that holds the bond when the loan is repaid learns
          the borrower's account: it is the sender of the repayment note, which {names.originator} passes on.
        </div>
      )}
      <Loans
        view={view}
        role={role}
        submit={submit}
        empty={role === "borrower" ? "No loan proposed to this account yet" : "No loan to finance and no bond offered to this fund yet"}
      />
      <WalletPanel view={view} role={role} submit={submit} targets={targets} title="Payments outside a loan" />
    </>
  );
}

// One public account's details and wallet.
function PublicAccount({ view, role, submit, label = "Stablecoin balance", title = "Wallet" }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero
          Icon={Wallet}
          label={label}
          amount={units(view.balance)}
          foot="A public account: its balance is readable on-chain"
          restrictions={walletRestrictions(view)}
        />
        <Account title="Account details">
          <Fact label="Account ID">
            <AccountLink value={view.account} />
          </Fact>
        </Account>
      </section>
      <WalletPanel view={view} role={role} submit={submit} targets={[]} title={title} />
    </>
  );
}

function Holder({ holder, recovery, submit }) {
  if (!holder) {
    return recovery && <PublicAccount view={recovery} role="recovery" submit={submit} label="Recovery balance" title="Recovery account's wallet" />;
  }
  if (!recovery) {
    return <PublicAccount view={holder} role="holder" submit={submit} label="Company B's stablecoin balance" title="Company B's wallet" />;
  }
  const recoveryBalance = units(recovery.balance);
  const recoveryRestrictions = walletRestrictions(recovery);
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero
          Icon={Wallet}
          label="Company B's stablecoin balance"
          amount={units(holder.balance)}
          foot="A public account: its balance is readable on-chain"
          restrictions={walletRestrictions(holder)}
        />
        <Account title="Accounts">
          <Fact label="Company B account">
            <AccountLink value={holder.account} />
          </Fact>
          <Fact label="Recovery account">
            <AccountLink value={recovery.account} />
          </Fact>
          <Fact label="Recovery balance">
            {recoveryRestrictions ? (
              <span className="balance-with-restrictions">
                <span>{recoveryBalance}</span>
                {recoveryRestrictions}
              </span>
            ) : recoveryBalance}
          </Fact>
        </Account>
      </section>
      <WalletPanel view={holder} role="holder" submit={submit} targets={[]} title="Company B's wallet" />
      <WalletPanel view={recovery} role="recovery" submit={submit} targets={[]} title="Recovery account's wallet" />
    </>
  );
}

// One line of the issuer's log: a note that moved stablecoins, in words. `Named` names an
// account at the start of the line.
function movementText(movement, named, Named = named) {
  const amount = units(movement.amount);
  const from = Named(movement.from);
  if (movement.minted) {
    const to = movement.to ? named(movement.to) : "an account";
    return movement.consumedBy ? <>Minted {amount} to {named(movement.consumedBy)}</> : <>Minted {amount} for {to}, not yet claimed</>;
  }
  if (movement.burned) {
    return <>{from} returned {amount} to <AccountLink value={movement.consumedBy} label="the faucet" />, which burned it</>;
  }
  if (movement.consumedBy) return <>{from} paid {amount} to {named(movement.consumedBy)}</>;
  if (movement.kind === "payment") {
    return <>{from} sent {amount} to {movement.to ? named(movement.to) : "an account the issuer cannot name"}, not yet claimed</>;
  }
  return <>{from} put {amount} into a private note that the recipient has not taken yet</>;
}

// What the issuer's table of accounts says of its columns and of notes it cannot place.
const ledgerWords = {
  balance: "What the account holds, worked out from the decrypted notes",
  inTransit: "Sent to the account in a note it has not claimed yet",
  frozen: "Part of the balance the issuer has frozen for now. It cannot be spent until it is released",
  confiscated: "Part of the balance the issuer seized. It stays in the account and cannot be spent",
  available: "What the account can spend: its balance, less what is frozen or confiscated",
  unnamed: "In notes to accounts the issuer cannot name",
};

function Authority({ view, sync, submit }) {
  const who = Object.fromEntries(view.customers.map((customer) => [customer.account, names[customer.role]]));
  who[view.faucet] = "the faucet";
  who[view.account] = "the issuer's wallet";
  const named = (account) =>
    account ? <AccountLink value={account} label={who[account] ?? `account ${short(account)}`} /> : null;
  // the same, at the start of a sentence
  const Named = (account) =>
    account ? <AccountLink value={account} label={capitalized(who[account] ?? `account ${short(account)}`)} /> : null;
  const mint = action(view, "mint");
  const remint = action(view, "remint");
  const decrypt = action(view, "decrypt");
  const stop = action(view, "stop-decrypting");
  const { tracking, totals: ledger } = view;
  const hasRead = sync.block != null && tracking.readThrough >= tracking.readFrom;
  const supply = units(view.supplyAmount == null ? view.supply : BigInt(view.supplyAmount));
  const totals = ledger && {
    ...ledger,
    held: BigInt(ledger.heldAmount ?? ledger.held),
    inTransit: BigInt(ledger.inTransitAmount ?? ledger.inTransit),
    inTransitUnnamed: BigInt(ledger.inTransitUnnamedAmount ?? ledger.inTransitUnnamed),
    confiscated: BigInt(ledger.confiscatedAmount ?? ledger.confiscated),
  };
  const busy = (candidate) => (candidate.reason?.startsWith("A step is running") ? candidate.reason : null);
  // Amounts come as decimal strings where a number could lose digits.
  const rows = [
    ...view.customers.map((customer) => ({ ...customer, name: names[customer.role] })),
    ...view.others.map((other, index) => ({ ...other, name: `Outside account ${index + 1}`, actions: [] })),
  ].map((row) => {
    // what the account holds: by the ledger once the chain is decrypted, or on-chain if public
    const heldAmount = row.heldAmount ?? row.balance ?? row.publicBalance;
    const held = heldAmount == null ? null : BigInt(heldAmount);
    const inTransit = row.inTransitAmount == null ? row.inTransit : BigInt(row.inTransitAmount);
    const frozen = BigInt(row.frozenAmount ?? row.frozen);
    const confiscated = BigInt(row.confiscatedAmount ?? row.confiscated);
    const available = held == null ? null : held - frozen - confiscated;
    return { ...row, held, inTransit, frozen, confiscated, available: available != null && available < 0n ? 0n : available };
  });
  const balance = (row) => {
    if (row.held == null) return "Not decrypted";
    const formatted = units(row.held);
    return row.balance == null ? `${formatted} (public account)` : formatted;
  };
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Banknote} label="Stablecoins in circulation" amount={supply} foot="Token supply in the faucet's public storage" />
        <Account title="Issuer details">
          <Fact label="Issuer account">
            <AccountLink value={view.account} />
          </Fact>
          <Fact label="Stablecoin faucet">
            <AccountLink value={view.faucet} />
          </Fact>
          <Fact label="Confiscated, not re-minted">{units(view.pendingRemint)}</Fact>
          <Fact label="Loans and bonds known">None</Fact>
        </Account>
      </section>
      <div className="notice">
        <Eye size={17} />
        Private notes hide their contents from everyone. A note that carries this stablecoin also carries its contents
        encrypted to the issuer, so the issuer's key opens it. With that, the issuer works out every account's balance.
        It receives no terms and no message from the other desks, and its key does not open the notes that carry a
        bond.
      </div>

      <section aria-label="Accounts">
        <Heading>Accounts</Heading>
        <div className="panel">
          {tracking.decrypting ? (
            <>
              <p>
                {!hasRead
                  ? "Waiting to read the first block."
                  : tracking.caughtUp
                  ? `Decrypting every block as it arrives. Blocks ${quantity.format(tracking.readFrom)}–${quantity.format(tracking.readThrough)} are read, up to the chain tip.`
                  : `Catching up: blocks ${quantity.format(tracking.readFrom)}–${quantity.format(tracking.readThrough)} are read so far. The balances are complete once the chain tip is reached.`}{" "}
                Of {quantity.format(tracking.privateNotes)} private notes, the key opened {quantity.format(tracking.opened)}.
                The other {quantity.format(tracking.notOurs)} carry no stablecoin and stay closed.
              </p>
              <Step submit={submit} name="stop-decrypting" label="Stop decrypting" reason={busy(stop)} secondary />
            </>
          ) : (
            <>
              <p>
                Nothing is decrypted yet. {hasRead
                  ? `Blocks ${quantity.format(tracking.readFrom)}–${quantity.format(tracking.readThrough)} hold ${quantity.format(tracking.privateNotes)} private notes.`
                  : "Waiting to read the first block."}{" "}
                Anyone can see that private notes exist, and nobody can see what they carry. Decrypting opens every one
                that carries this stablecoin, up to the latest block, and keeps doing so for new blocks.
              </p>
              <Step submit={submit} name="decrypt" label="Decrypt everything" reason={busy(decrypt)} />
            </>
          )}
        </div>
        <AccountsTable
          rows={rows}
          totals={totals}
          submit={submit}
          name={(row) => (
            <>
              <b>{row.name}</b> {row.blocked && <span className="pill warn">Blocked</span>}
              <br />
              <AccountLink value={row.account} label={<code className="identifier">{short(row.account)}</code>} />
            </>
          )}
          balance={balance}
          words={ledgerWords}
        />
        <p className="reconciliation">
          No more than an account holds can be confiscated. For a private account the issuer knows that only from the
          decrypted ledger, so it has to decrypt and catch up first. Freezing more than a private account holds is
          allowed: the faucet then also freezes what the account receives later.
        </p>
        {totals && (
          <p className="reconciliation">
            <span className={"pill " + (totals.matchesSupply ? "ready" : "warn")}>
              {totals.matchesSupply ? "Adds up" : tracking.caughtUp ? "Does not add up" : "Still catching up"}
            </span>{" "}
            Balances {units(totals.held)} + in transit {units(totals.inTransit)} − confiscated {units(totals.confiscated)} ={" "}
            {units(totals.held + totals.inTransit - totals.confiscated)}. The faucet's public supply is {supply}.
          </p>
        )}
      </section>

      <section aria-label="Issuance">
        <Heading>Issuance</Heading>
        <div className="panel">
          <Step submit={submit} name="mint" label="Mint" reason={busy(mint)}>
            <label>
              Amount
              <input type="number" name="amount" min="1" defaultValue="50" required />
            </label>
            <label>
              To
              <select name="target" defaultValue="borrower">
                {view.customers
                  .filter((customer) => !["recovery", "pool"].includes(customer.role))
                  .map((customer) => (
                    <option key={customer.role} value={customer.role}>
                      {names[customer.role]}
                    </option>
                  ))}
              </select>
            </label>
          </Step>
          <Step
            submit={submit}
            name="remint"
            label={`Re-mint ${units(view.pendingRemint)} to the recovery account`}
            reason={remint.reason}
            secondary
          />
          {view.minted.length > 0 && (
            <p>
              Minted so far:{" "}
              {view.minted.map((mint, index) => (
                <Fragment key={mint.note}>
                  {index > 0 && ", "}
                  {units(mint.amount)} to {named(mint.account)} (block {quantity.format(mint.block)})
                </Fragment>
              ))}
            </p>
          )}
        </div>
      </section>

      {tracking.decrypting && (
        <section aria-label="Movements">
          <Heading>Latest movements</Heading>
          <div className="activity movements">
            {view.movements.map((movement) => (
              <div className="activity-row" key={movement.note}>
                <span className="tile">{movement.consumedBy ? <ArrowDownLeft size={16} /> : <ArrowRight size={16} />}</span>
                <div>
                  <h3>{movementText(movement, named, Named)}</h3>
                </div>
                <span className="block">
                  Block {quantity.format(movement.consumedBlock ?? movement.block)}
                </span>
              </div>
            ))}
            {!view.movements.length && <Empty Icon={Lock}>No stablecoin has moved yet</Empty>}
          </div>
        </section>
      )}
    </>
  );
}

// A step of the timeline in words. The backend labels a step by its internal role, as in
// `creditor-fills-issue-note`, and the page puts the party's name there; a step labelled
// without one, as `fund-loan`, is named for the account that ran it. `owners` names the
// demo's accounts.
const stepActors = { ...names, issuer: names.authority, "other-fund": names.investor, faucet: "Stablecoin faucet" };
// what a party does in a step labelled without its name, said of the party
const stepDeeds = {
  "authorize-loan": "authorizes the loan",
  "fund-loan": "funds the loan",
  "issue-credit": "issues the bond and the principal",
  "freeze-bond": "freezes the CCB",
  "unfreeze-bond": "unfreezes the CCB",
  "seize-bond": "seizes and replaces the CCB",
  "reclaim-repayment": "recovers the outstanding payment",
  "claim-bond": "claims the bond",
  "take-loan": "takes the loan",
  repay: "repays the loan",
  "accept-repayment": "accepts the repayment",
  "burn-bond": "burns the bond",
  "offer-sale": "offers the bond for sale",
  "buy-bond": "buys the bond",
  "cancel-request": "cancels the funding request",
  "reclaim-escrow": "reclaims the reserved funds",
  "fund-stablecoin-faucet": "funds the stablecoin faucet",
};
const stepScopes = { provision: "Demo setup", sync: "Chain sync" };
// The demo's accounts by the party each belongs to.
const accountOwners = (state) =>
  Object.fromEntries(
    Object.entries(state.roles ?? {})
      .filter(([, part]) => part?.account)
      .map(([party, part]) => [part.account, names[party]]),
  );
function stepLabel(event, owners) {
  const label = event.label ?? "";
  const actor = Object.keys(stepActors)
    .sort((one, other) => other.length - one.length)
    .find((candidate) => label.startsWith(candidate + "-"));
  const rest = actor ? label.slice(actor.length + 1) : label;
  // a step that ends in `-to-creditor` names the party it is for
  const target = Object.keys(names).find((role) => rest.endsWith("-to-" + role));
  const words = target
    ? rest.slice(0, rest.length - target.length).replaceAll("-", " ") + names[target]
    : rest.replaceAll("-", " ");
  if (actor) return `${stepActors[actor]}: ${words}`;
  const owner = owners[event.account];
  return owner ? `${owner}: ${stepDeeds[label.replace(/-\d+$/, "")] ?? words}` : capitalized(words);
}

function Network({ view, state, sync, submit }) {
  const reset = state.system.actions[0];
  const events = [...state.log].reverse();
  const owners = accountOwners(state);
  const tipLabel = sync.block == null || sync.freshness === "fresh"
    ? "Chain tip"
    : sync.freshness === "stale" ? "Last known chain tip" : "Last reported chain tip";
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Activity} label={tipLabel} amount={units(sync.block)} foot={`Scenario ${state.scenario} · ${state.log.length} steps executed`} />
        <Account title="Public state">
          <Fact label="Stablecoin faucet">
            <AccountLink value={view.stablecoinFaucet.account} label={<Identifier value={short(view.stablecoinFaucet.account)} />} />
          </Fact>
          <Fact label="Stablecoin supply">{units(view.stablecoinFaucet.supply)}</Fact>
          <Fact label="Bond (NFT) faucet">
            <AccountLink value={view.nftFaucet.account} label={<Identifier value={short(view.nftFaucet.account)} />} />
          </Fact>
          {view.publicAccounts.map((account) => (
            <Fact key={account.account} label={`${names[account.role]} balance`}>
              {units(account.balance)}
            </Fact>
          ))}
          <Fact label="Private accounts">{view.privateAccounts.length} (commitments only)</Fact>
        </Account>
      </section>

      <section aria-label="Timeline">
        <Heading>Timeline</Heading>
        <div className="activity">
          {events.map((event) => (
            <div className="activity-row" key={event.step} data-loan={event.loan}>
              <span className="tile">{event.kind === "rejected" ? <CircleAlert size={18} /> : <ArrowDownLeft size={18} />}</span>
              <div>
                <h3>
                  {stepLabel(event, owners)}{" "}
                  <span className={"pill " + (event.kind === "rejected" ? "warn" : event.kind === "network" ? "sealed" : "")}>
                    {event.kind === "network" ? "Executed by the network" : event.kind === "rejected" ? "Rejected" : "Transaction"}
                  </span>
                </h3>
                {event.transaction ? <TransactionLink value={event.transaction} /> : <Identifier value={event.detail} />}
                <div className="facts">
                  {event.scope && <span>{stepScopes[event.scope] ?? spelled(event.scope)}</span>}
                  <span>
                    Account <AccountLink value={event.account} label={short(event.account)} />
                  </span>
                </div>
              </div>
              <span className="block">{event.block == null ? "Not submitted" : `Block ${quantity.format(event.block)}`}</span>
            </div>
          ))}
          {!events.length && <Empty Icon={Activity}>No step executed yet</Empty>}
        </div>
      </section>

      <section aria-label="Messages">
        <Heading>Off-chain messages between desks</Heading>
        <div className="activity">
          {[...state.messages].reverse().map((message, index) => (
            <div className="activity-row" key={state.messages.length - index}>
              <span className="tile">
                <Mail size={18} />
              </span>
              <div>
                <h3>
                  {names[message.from]} → {names[message.to]}: {spelled(message.kind)}
                </h3>
                <Identifier value={short(message.subject)} />
              </div>
              <span className="block">At block {quantity.format(message.block)}</span>
            </div>
          ))}
          {!state.messages.length && <Empty Icon={Mail}>No message sent yet</Empty>}
        </div>
      </section>

      <section aria-label="Guide">
        <Heading>The protocol test's scenarios</Heading>
        <div className="records">
          {state.presets.map((preset) => (
            <article className="record" key={preset.name}>
              <h3>
                {capitalized(preset.name)} <code>{preset.test}</code>
              </h3>
              <ol className="guide">
                {preset.steps.map((step) => (
                  <li key={step}>{step}</li>
                ))}
              </ol>
            </article>
          ))}
        </div>
      </section>

      <section aria-label="Demo controls">
        <Heading>Demo controls</Heading>
        <div className="panel">
          <p>{reset.summary} Provisioning takes a few minutes.</p>
          <Step submit={submit} name="reset" label={reset.label} reason={reset.reason} secondary />
        </div>
      </section>
    </>
  );
}

const stateAmounts = new Set([
  "amount", "balance", "availableBalance", "publicBalance",
  "principal", "interest", "repayment", "price",
  "supply", "supplyAmount", "pendingRemint", "held", "heldAmount",
  "inTransit", "inTransitAmount", "inTransitUnnamed", "inTransitUnnamedAmount",
  "frozen", "frozenAmount", "confiscated", "confiscatedAmount", "minted", "burned",
]);
function decodeState(source) {
  // Rust writes its integer amounts in decimal. At least 16 digits are needed to exceed
  // Number's exact range. Ordinary polls can use the native JSON parser directly.
  if (!/:\s*-?\d{16}/.test(source)) return JSON.parse(source);
  return parseLossless(
    source,
    (key, value) => typeof value === "bigint" && !stateAmounts.has(key) ? Number(value) : value,
    {
      parseNumber(token) {
        const number = Number(token);
        return !Number.isSafeInteger(number) && /^-?\d+$/.test(token) ? BigInt(token) : number;
      },
      onDuplicateKey: ({ newValue }) => newValue,
    },
  );
}

async function load(history) {
  try {
    const state = decodeState(await (await participantApi(`/state?history=${history}`)).text());
    const expected = split ? "credit-role" : "credit-demo";
    if (state.service !== expected) throw new Error("This app is connected to a different backend.");
    state.results ??= [];
    state.log ??= [];
    return { state };
  } catch (cause) {
    return { error: cause.message };
  }
}

function syncStatus(sync, role, tracking) {
  const error = sync?.error;
  const reported = sync?.block;
  // Older role responses used zero both for genesis and when a first refresh failed.
  const observed = sync?.observed ?? (reported > 0 || (reported === 0 && !error));
  const hasTarget = Number.isInteger(sync?.target);
  // The old authority sync height was the tip. Its tracking range recorded the scan.
  const legacyTracking = role === "authority" && !hasTarget
    && typeof tracking?.caughtUp === "boolean" && Number.isInteger(tracking.readThrough);
  const legacyScan = legacyTracking && sync?.observed !== false
    && tracking.readThrough >= (tracking.readFrom ?? 0)
    && (tracking.readThrough > 0 || observed);
  const block = legacyScan ? tracking.readThrough : observed ? (reported ?? null) : null;
  const target = hasTarget ? sync.target : legacyScan && reported >= block ? reported : null;
  const scanned = hasTarget || legacyScan;
  const unverified = !hasTarget && (role === "originator" || (legacyTracking && !legacyScan));
  const catchingUp = hasTarget ? block == null || block < target : legacyScan && !tracking.caughtUp;
  const freshness = error ? "stale" : catchingUp ? "catching-up" : block == null || unverified ? "unknown" : "fresh";
  return { freshness, block, target, scanned, unverified, error };
}

function networkSync(network) {
  if (!network?.sync) return { role: "network", freshness: "unknown", block: network?.block ?? null };
  // Public notices use generic wording.
  return { ...syncStatus(network.sync), role: "network", error: null };
}

function deskSync(syncs) {
  if (syncs.length === 1) return syncs[0];
  const blocks = syncs.map((sync) => sync.block);
  const block = blocks.every((block) => block != null) ? Math.min(...blocks) : null;
  const freshness = syncs.some((sync) => sync.freshness === "stale") ? "stale" : block == null ? "unknown" : "fresh";
  return { freshness, block };
}

function Shell({ desk, name, online, sync, seat, gated, view, query, children }) {
  const words = view === "business" ? business : advanced;
  return (
    // the desk's colour, for everything inside: the band, the hero, the buttons
    <div className="desk" data-desk={desk ?? "index"} style={accent(desk)}>
      <AutoRefresh seconds={2} />
      <header>
        <div className="band" aria-hidden="true" />
        <div className="bar">
          <Brand />
          <span className="divider" />
          <span className="desk-role">{name}</span>
          <span className="participant">Credit demo</span>
          <ViewSwitch view={view} path={desk && !split ? `/${desk}` : "/"} query={query} />
          <span className={"connection " + (online ? "online" : "")}>
            <i />
            {gated
              ? "Not signed in"
              : online
                ? words.connection(sync)
                : "Disconnected"}
          </span>
          {seat?.name && (
            <span className="seat">
              At this desk: <b>{seat.name}</b>
              <Leave submit={seat.leave} />
            </span>
          )}
        </div>
      </header>
      <main>{children}</main>
      {view === "business" ? (
        <footer>
          {desk === "pool" ? business.footerPool : split ? business.footerSplit : business.footerSingle}{" "}
          {split &&
            (locked()
              ? `One person at a time holds this desk's seat, until they leave the desk or a presenter takes it over.${durable() ? "" : " The seats are kept in memory only: restarting this desk frees its seat."}`
              : "No desk password is configured: this desk has no sign-in and is open to whoever can reach it, so it is published on this machine only.")}
        </footer>
      ) : split ? (
        <footer>
          {desk === "pool"
            ? "This desk has its own backend process, which holds no key and no wallet and exchanges no message. It reads the pool's public state from the chain."
            : "This desk has its own backend process, which holds only this role's keys and wallet. It learns from the other desks through signed and encrypted messages and from the chain."}{" "}
          {locked()
            ? `One person at a time holds this desk's seat, until they leave the desk or a presenter takes it over.${durable() ? "" : " The seats are kept in memory only: restarting this desk frees its seat."}`
            : "No desk password is configured: this desk has no sign-in and is open to whoever can reach it, so it is published on this machine's loopback only."}
        </footer>
      ) : (
        <footer>
          This is a demo. One backend process plays every party and holds all of their keys, exactly as the{" "}
          <code>drex-credit-e2e</code> runner does. Each desk shows its role’s view. Restarting resumes the active loans.
        </footer>
      )}
    </div>
  );
}

// What is running, and how this desk's last step ended. Another desk's step is not described.
function Status({ state, roles, all }) {
  const { running, phase } = state;
  const mine = (step) => step && (all || roles.includes(step.role) || step.role === "system");
  const last = [...state.results].reverse().find(mine);
  const elapsed = running ? Math.max(0, Math.round(Date.now() / 1000 - running.startedAt)) : 0;
  return (
    <>
      {running && (
        <div className="notice running" role="status">
          <Activity size={17} className="spinning" />
          {mine(running)
            ? `Running: ${running.label}, ${elapsed}s so far. A step takes a few blocks of proving and confirmation.`
            : `Another desk's step is running, ${elapsed}s so far. One step runs at a time.`}
          {running.action === "provision" && ` ${state.log.length} transactions so far.`}
        </div>
      )}
      {phase === "failed" && (
        <div className="notice failed" role="alert">
          <CircleAlert size={17} />
          The scenario could not be provisioned: {sentence(state.error)} Start a fresh scenario at the network desk.
        </div>
      )}
      {!running && last && (
        <div className={"notice " + (last.outcome === "confirmed" ? "running" : last.outcome === "failed" ? "failed" : "")} role="status">
          {last.outcome === "confirmed" ? <Activity size={17} /> : <CircleAlert size={17} />}
          <span>
            <b>
              {last.label}: {last.outcome}.
            </b>{" "}
            {sentence(last.message)}
          </span>
        </div>
      )}
    </>
  );
}

// What a visitor without the seat gets: who holds it, and how to sign in. Nothing here comes
// from the desk's backend.
function Gate({ access, enter }) {
  const taken = access.mode === "occupied";
  return (
    <>
      {taken && (
        <div className="notice" role="status">
          <Lock size={17} />
          This desk is in use by {access.by}.
        </div>
      )}
      <section aria-label="Sign in">
        <div className="panel signin">
          <Logo large />
          <p>
            <LogIn size={15} />{" "}
            {taken
              ? "The desk stays with its holder until they leave it. A presenter can take it over with the presenter password."
              : "Sign in with your name and the demo password to take this desk. One person holds a desk at a time."}
          </p>
          {/* a new form when the seat changes hands, so an old answer does not linger */}
          <SignIn key={taken ? access.by : "free"} submit={enter} label={taken ? "Take the desk over" : "Take this desk"} />
        </div>
      </section>
    </>
  );
}

export default async function CreditDesk({ desk, example }) {
  const { name, roles } = desks[desk];
  const view = await currentView(example);
  const plain = view === "business";
  const title = plain ? business.deskTitle(desk, desks[desk].title) : desks[desk].title;
  const about = plain ? business.deskAbout(desk, split) : desks[desk].about;

  async function enter(_, form) {
    "use server";
    const result = await signIn(desk, form.get("name"), form.get("password"));
    if (result.ok) revalidatePath("/", "layout");
    return result;
  }
  async function exit() {
    "use server";
    const result = await leave(desk);
    if (result.ok) revalidatePath("/", "layout");
    return result;
  }
  // A seat is held until its holder leaves or a presenter takes it. Nothing here times it out.
  const access = await standing(desk);
  if (access.mode === "signin" || access.mode === "occupied") {
    return (
      <Shell desk={desk} name={name} online={false} gated view={view} query={example}>
        <div className="page-heading">
          <h1>{title}</h1>
        </div>
        <p className="lede">{about}</p>
        <Gate access={access} enter={enter} />
      </Shell>
    );
  }
  const { state, error } = await load(plain ? "none" : roles.join("-"));

  async function submit(_, form) {
    "use server";
    // the seat is checked here as well: the page is not what keeps a visitor out
    const allowed = await standing(desk);
    if (allowed.mode === "occupied") return { ok: false, message: `This desk is in use by ${allowed.by}.` };
    if (allowed.mode === "signin") return { ok: false, message: "Sign in at this desk first." };
    const action = form.get("$action");
    if (typeof action !== "string" || !/^[a-z-]{1,32}$/.test(action)) {
      return { ok: false, message: "Unknown operation." };
    }
    const params = new URLSearchParams();
    for (const [key, value] of form.entries()) {
      if (!key.startsWith("$") && typeof value === "string" && value !== "") params.set(key, value);
    }
    try {
      await participantApi(`/actions/${action}?${params}`, "POST");
    } catch (cause) {
      if (cause instanceof MissingReceiptError) {
        return { ok: false, unconfirmed: true, message: "Submission unconfirmed. Refresh to check the operation before retrying." };
      }
      if (cause instanceof ParticipantConfigurationError) return { ok: false, message: cause.message };
      // the backend's answer is in its own words, which the business view does not show
      return { ok: false, message: plain ? refusal(cause.message) : cause.message };
    }
    revalidatePath("/", "layout");
    return { ok: true, message: "Started." };
  }

  const view_ = state?.roles && Object.fromEntries(roles.map((role) => [role, state.roles[role]]));
  // each role's backend state follows the chain by itself; the page says how far it got
  const syncs = roles.map((role) => {
    const party = view_?.[role];
    if (role === "network") return networkSync(party);
    const reported = split && role === "originator" && state?.block > 0 ? { block: state.block } : null;
    return { role, ...syncStatus(state?.roleSync?.[role] ?? party?.sync ?? reported, role, party?.tracking) };
  });
  const sync = deskSync(syncs);
  return (
    <Shell desk={desk} name={name} online={Boolean(state)} sync={sync} seat={{ ...access, leave: exit }} view={view} query={example}>
      <div className="page-heading">
        <h1>{title}</h1>
      </div>
      <p className="lede">{about}</p>
      {error && (
        <div className="notice" role="alert">
          <CircleAlert size={17} />
          {error}
        </div>
      )}
      {plain ? (
        <BusinessDesk
          desk={desk}
          state={state}
          view={view_}
          sync={sync}
          submit={submit}
          query={example}
          split={split}
          tabs={loanTabs}
          examples={examples}
          targets={payees}
        />
      ) : (
        <Advanced desk={desk} state={state} view={view_} roles={roles} syncs={syncs} submit={submit} example={example} />
      )}
    </Shell>
  );
}

function SyncNotices({ syncs }) {
  return syncs
    .filter((sync) => sync.freshness === "stale")
    .map((sync) => (
      <div className="notice failed" role="alert" key={sync.role}>
        <CircleAlert size={17} />
        This desk could not sync with the chain.{sync.error && ` ${sync.error}`}
      </div>
    ));
}

// The lending pool's public state, in the advanced view.
function Pool({ view }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Coins} label="Stablecoins in the pool's vault" amount={units(view.balance)} foot="Public state of a network account. Nobody holds a key for it" />
        <Account title="Terms in the pool's storage">
          <Fact label="Pool account">
            <AccountLink value={view.account} />
          </Fact>
          <Fact label="Term">{quantity.format(view.term)} blocks</Fact>
          <Fact label="Fee">
            {quantity.format(view.fee)} basis points ({percent(view.fee)})
          </Fact>
          <Fact label="Highest loan per bond">{units(view.maxLoan)}</Fact>
          <Fact label="Stablecoin faucet">
            <AccountLink value={view.stablecoin} />
          </Fact>
          <Fact label="Collateral faucet">
            <AccountLink value={view.collateral} />
          </Fact>
          <Fact label="Block interval">{view.blockSeconds == null ? "—" : `about ${view.blockSeconds} s`}</Fact>
        </Account>
      </section>
      <section aria-label="Open deals">
        <Heading>Open deals</Heading>
        <div className="activity">
          {view.deals.length === 0 && <Empty Icon={FileText}>The pool holds no bond</Empty>}
          {view.deals.map((deal) => (
            <div className="activity-row" key={deal.bond}>
              <span className="tile">
                <FileText size={18} />
              </span>
              <div>
                <h3>
                  Bond <code>{short(deal.bond)}</code>, deposited by{" "}
                  <AccountLink value={deal.depositor} label={names[deal.depositorRole] ?? `account ${short(deal.depositor)}`} />
                </h3>
                <span className="caption">
                  {deal.loan != null && <>Loan {units(deal.loan)} · </>}
                  redemption {units(deal.redemption)} · deadline block {quantity.format(deal.deadline)}
                  {deal.deadlinePassed ? " · reached: anyone who pays takes the bond" : " · before it only the depositor redeems"}
                </span>
              </div>
            </div>
          ))}
        </div>
      </section>
    </>
  );
}

// A desk's page under its heading, in the advanced view.
function Advanced({ desk, state, view, roles, syncs, submit, example }) {
  const all = desk === "network";
  // a desk shows the transactions of its own roles' steps, and not the demo's provisioning
  const mine = (step) => all || roles.includes(step.role);
  // the network desk of the single process shows what the chain holds of every step
  const records = view ? (all ? (view.network?.transactions ?? []) : roles.flatMap((role) => view[role]?.transactions ?? [])) : [];
  return (
    <>
      <SyncNotices syncs={syncs} />
      {state && <Status state={state} roles={roles} all={all} />}
      {state && view && (
        <Transactions
          steps={state.results.filter(mine)}
          records={records}
          actors={all ? names : null}
          title={all ? "Transactions of the latest step, as the chain holds them" : undefined}
        />
      )}
      {desk === "originator" && view?.originator && <Originator view={view.originator} submit={submit} example={example} />}
      {desk === "fund" && view?.creditor && (
        <Party view={view.creditor} role="creditor" submit={submit} targets={["investor"]} Icon={Layers} />
      )}
      {desk === "investor" && view?.investor && (
        <Party view={view.investor} role="investor" submit={submit} targets={["creditor"]} Icon={Layers} />
      )}
      {desk === "borrower" && view?.borrower && (
        <Party view={view.borrower} role="borrower" submit={submit} targets={[]} Icon={Wallet} />
      )}
      {state?.undelivered > 0 && (
        <div className="notice" role="status">
          <Mail size={17} />
          {business.undelivered(state.undelivered)}
        </div>
      )}
      {view && desk === "holder" && !split && <Holder holder={view.holder} recovery={view.recovery} submit={submit} />}
      {split && (desk === "holder" || desk === "recovery") && view?.[desk] && (
        <PublicAccount view={view[desk]} role={desk} submit={submit} />
      )}
      {desk === "authority" && view?.authority && <Authority view={view.authority} sync={syncs[0]} submit={submit} />}
      {desk === "pool" && view?.pool && <Pool view={view.pool} />}
      {desk === "network" && view?.network && <Network view={view.network} state={state} sync={syncs[0]} submit={submit} />}
      {state && !view && desk === "network" && state.phase !== "ready" && (
        <>
          <section aria-label="Timeline">
            <Heading>Provisioning</Heading>
            <div className="activity">
              {[...state.log].reverse().map((event) => (
                <div className="activity-row" key={event.step}>
                  <span className="tile">
                    <ArrowDownLeft size={18} />
                  </span>
                  <div>
                    <h3>{stepLabel(event, accountOwners(state))}</h3>
                    {event.transaction ? <TransactionLink value={event.transaction} /> : <Identifier value={event.detail} />}
                  </div>
                  <span className="block">{event.block == null ? "Not submitted" : `Block ${quantity.format(event.block)}`}</span>
                </div>
              ))}
              {!state.log.length && <Empty Icon={Activity}>No step executed yet</Empty>}
            </div>
          </section>
          {state.phase === "failed" && (
            <section aria-label="Demo controls">
              <Heading>Demo controls</Heading>
              <div className="panel">
                <Step submit={submit} name="reset" label={state.system.actions[0].label} reason={state.system.actions[0].reason} secondary />
              </div>
            </section>
          )}
        </>
      )}
    </>
  );
}

// The index of the desks. Each desk is meant to be opened in its own window.
export async function DeskIndex({ query }) {
  const { state } = await load("none");
  const view = await currentView(query);
  const plain = view === "business";
  const sync = networkSync(state?.roles?.network);
  return (
    <Shell name="Desks" online={Boolean(state)} sync={sync} view={view} query={query}>
      <div className="page-heading">
        <h1>Credit issuance demo</h1>
      </div>
      {plain ? (
        <p className="lede">{business.indexLede}</p>
      ) : (
        <p className="lede">
          One desk per role. Open each in its own window: a desk shows only what its role knows and can do, and follows the
          chain by itself. Every loan starts at the desk of {names.originator}.
        </p>
      )}
      {plain ? <BusinessSyncNotice sync={sync} /> : <SyncNotices syncs={[sync]} />}
      {state && (plain ? <BusinessStatus state={state} /> : <Status state={state} roles={[]} all={false} />)}
      <div className="desks">
        {Object.entries(desks).map(([path, { name, about, Icon }]) => (
          <a href={"/" + path + (query?.view ? withView({}, query) : "")} key={path} style={accent(path)}>
            <article className="record">
              <div className="record-name">
                <span className="tile">
                  <Icon size={20} />
                </span>
                <div>
                  <h3>{name}</h3>
                  <code>/{path}</code>
                </div>
              </div>
              <p>{plain ? business.deskAbout(path, split) : about}</p>
            </article>
          </a>
        ))}
      </div>
    </Shell>
  );
}
