import { Activity, ArrowDownLeft, ArrowRight, Banknote, Building2, CircleAlert, Eye, FileText, Landmark, Layers, Lock, Mail, Wallet } from "lucide-react";
import { Step, Tabs } from "./controls";
import { names } from "./parties";
import { bondPlace, business, lasting, loanStatus, movement, percent, poolRefusal, reason, reference, registerStatus, stepSummary, actionLabel, within } from "./terms";
import { withView } from "./view";

// The desks in the business view: the same state and the same steps as the advanced pages in
// ./credit.jsx, in the words of ./terms and without anything of the ledger underneath. No
// account, loan or operation is shown by an identifier: a party's name is its identity, and a
// loan has a reference.
//
// Nothing here prints a backend's prose. A status, the outcome of a step and the reason a
// button is disabled are worded from the codes the backend reports.

const quantity = new Intl.NumberFormat("en-US");
const units = (amount) => (amount == null ? "—" : quantity.format(amount));

function Fact({ label, children }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd>{children}</dd>
    </div>
  );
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
        ) : (
          value
        )}
        <div className="hero-foot">{foot}</div>
      </div>
    </div>
  );
}
// What an account can spend: what it holds, less what the issuer froze or confiscated.
function available(view) {
  // an older backend reports only what the account holds
  if (view.availableBalance === undefined) return view.balance;
  return view.availableBalance === null ? null : BigInt(view.availableBalance);
}
// Next to what an account holds: what of it is available, and what is frozen or confiscated.
function restrictions(view) {
  if (view.availableBalance === undefined) return null;
  const frozen = BigInt(view.frozenAmount ?? 0);
  const confiscated = BigInt(view.confiscatedAmount ?? 0);
  return (
    <span className="balance-restrictions">
      <span>Available {units(available(view))}</span>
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
const action = (view, name) => view.actions.find((candidate) => candidate.name === name);
const loanActions = {
  "accept-terms": "Accept the terms",
  "issue-bond": "Issue",
  "offer-loan": "Offer loan",
  "cancel-request": "Cancel request",
  "reclaim-escrow": "Reclaim escrow",
  "claim-bond": "Claim bond",
  "fund-loan": "Fund the loan",
  "take-loan": "Receive the loan",
  repay: "Repay",
  "accept-repayment": "Accept the repayment",
  "offer-sale": "Offer to the other fund",
  "buy-bond": "Buy the bond",
  "pledge-bond": "Borrow against the CCB",
  "redeem-bond": "Redeem the CCB",
  "buy-from-pool": "Buy the CCB from the pool",
  "collect-from-pool": "Receive from the lending pool",
};

// What the fund receives from the lending pool or takes back, for the button that does it by
// hand when the account does not accept by itself.
const poolNext = {
  loan: "Receive the loan",
  bond: "Receive the CCB",
  pledge: "Take the CCB back",
  payment: "Take the payment back",
};
// What the pool charges on top of a loan, as the pool works it out: rounded down.
const poolFee = (pool, loan) => Math.floor((loan * (pool.fee ?? 0)) / 10_000);
// The deadline of a pledged CCB, as time.
const deadline = (deal) => (deal.deadlinePassed ? "passed" : within(deal.secondsLeft));

// A CCB's passage through the lending pool, on a fund's loan.
function PoolDeal({ deal, role }) {
  const other = names[role === "creditor" ? "investor" : "creditor"];
  const back = deal.returnsInSeconds == null ? "shortly" : within(deal.returnsInSeconds);
  return (
    <div className="pool-deal">
      <dl className="details">
        <Fact label="Pledged to">{names.pool}</Fact>
        {!deal.mine && <Fact label="Pledged by">{other}</Fact>}
        {deal.loan != null && <Fact label={deal.state === "pledged" ? "Loan received" : "Loan asked for"}>{units(deal.loan)}</Fact>}
        {deal.redemption != null && <Fact label={deal.mine ? "To redeem" : "Price at the pool"}>{units(deal.redemption)}</Fact>}
        {deal.deadline != null && <Fact label={deal.mine ? "Redeem by" : "Can be bought"}>{deal.mine ? deadline(deal) : deal.deadlinePassed ? "now" : within(deal.secondsLeft)}</Fact>}
      </dl>
      {deal.state === "pledging" && <p className="hint">The lending pool lends by itself, usually within a minute or two.</p>}
      {deal.state === "pledge-refused" && (
        <p className="hint">
          {poolRefusal(deal)} If the pool still does not lend, the CCB comes back to this fund {back}.
        </p>
      )}
      {deal.state === "pledged" && deal.mine && deal.loanToClaim && <p className="hint">The loan is paid out and on its way to this fund.</p>}
      {deal.state === "pledged" && deal.mine && !deal.deadlinePassed && (
        <p className="hint">Until the deadline only this fund can take the CCB back, for the loan and the fee.</p>
      )}
      {deal.state === "pledged" && deal.deadlinePassed && (
        <p className="hint">
          The deadline has passed: {deal.mine ? `whoever pays the amount to redeem now gets the CCB, ${other} included` : "this fund can buy the CCB for the price at the pool"}.
        </p>
      )}
      {deal.state === "pledged" && !deal.mine && !deal.deadlinePassed && (
        <p className="hint">Until the deadline only {other} can take the CCB back. After it this fund can buy the CCB.</p>
      )}
      {deal.state === "paying" && <p className="hint">The lending pool hands the CCB over by itself, usually within a minute or two.</p>}
      {deal.state === "payment-refused" && (
        <p className="hint">
          {poolRefusal(deal)} If the pool still does not accept the payment, it comes back to this fund {back}.
        </p>
      )}
      {deal.state === "released" && <p className="hint">The CCB is on its way to this fund.</p>}
    </div>
  );
}

// What the fund reads before it borrows against a CCB: the pool's own terms, and what is public.
function PoolTerms({ pool, loan }) {
  const lent = Math.min(Math.floor((loan.principal * 80) / 100), pool.maxLoan);
  const time = lasting(pool.blockSeconds == null ? null : pool.term * pool.blockSeconds);
  return (
    <>
      <label>
        Loan amount
        <input type="number" name="amount" min="1" max={pool.maxLoan} defaultValue={Math.max(1, lent)} required />
      </label>
      <p className="hint pool-terms">
        The {names.pool.toLowerCase()} lends up to {units(pool.maxLoan)} against one CCB and has {units(pool.balance)}{" "}
        to lend. Its fee is {percent(pool.fee)} of the loan: for {units(lent)} this fund pays back{" "}
        {units(lent + poolFee(pool, lent))}. The fund has {time} to do so. After that, anyone who pays that amount gets
        the CCB, and this fund keeps the loan. The pool has no operator: it follows fixed rules that nobody can change.
        Unlike a sale between the funds, the pledge, the loan and the CCB’s return are publicly visible.
      </p>
    </>
  );
}

// What is settling, and how the last step for this desk or the public demo setup ended.
export function BusinessStatus({ state, roles = [] }) {
  const { running, phase } = state;
  const setup = (step) => step.role === "system" && (step.action === "provision" || step.action === "reset");
  const mine = (step) => roles.includes(step.role);
  const last = state.results.findLast((step) => step && (setup(step) || mine(step)));
  const elapsed = running ? Math.max(0, Math.round(Date.now() / 1000 - running.startedAt)) : 0;
  const summary =
    last &&
    (setup(last)
      ? {
          label: actionLabel(last.action),
          outcome: business.outcome[last.outcome],
          message: last.outcome === "confirmed" ? "The demo is ready." : "The demo could not be set up.",
        }
      : stepSummary(last));
  return (
    <>
      {running && (
        <div className="notice running" role="status">
          <Activity size={17} className="spinning" />
          {setup(running) || mine(running)
            ? business.running(actionLabel(running.action, running.automatic), elapsed)
            : business.runningElsewhere(elapsed)}
          {setup(running) && running.action === "provision" && business.provisioning(state.log.length)}
        </div>
      )}
      {phase === "failed" && (
        <div className="notice failed" role="alert">
          <CircleAlert size={17} />
          {business.provisionFailed}
        </div>
      )}
      {!running && summary && (
        <div className={"notice " + (last.outcome === "confirmed" ? "running" : last.outcome === "failed" ? "failed" : "")} role="status">
          {last.outcome === "confirmed" ? <Activity size={17} /> : <CircleAlert size={17} />}
          <span>
            <b>
              {summary.label}: {summary.outcome}.
            </b>{" "}
            {summary.message}
            {summary.settled && <span className="settled">{summary.settled}</span>}
          </span>
        </div>
      )}
    </>
  );
}

function Loan({ loan, role, kind, submit, automatic, pool }) {
  const sale = loan.sale;
  // an account that accepts payments by itself receives the loan without a click
  const actions = loan.actions.filter(
    (name) => !(automatic && ["take-loan", "claim-bond", "collect-from-pool"].includes(name)) && !(name === "pledge-bond" && !pool),
  );
  const [bondLabel, bondText] = loan.bond ? bondPlace(loan.bond) : [];
  return (
    <article className="record">
      <div className="record-top">
        <div className="record-name">
          <span className="tile">
            <FileText size={20} />
          </span>
          <div>
            <h3>Loan and bond (CCB)</h3>
            <span className="caption">Reference {reference(loan.id)}</span>
          </div>
        </div>
        <span className={"pill " + (actions.length ? "ready" : "")}>{loanStatus(kind, loan)}</span>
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
            <span className="caption">{sale.selling ? "Offered for" : "Offered to this fund for"}</span>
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
      {loan.pool && <PoolDeal deal={loan.pool} role={role} />}
      {/* a fund is told neither who borrows nor of a loan the borrower has not accepted */}
      {(loan.accepted != null || loan.bondStatus) && (
        <details>
          <summary>Details</summary>
          <dl className="details">
            {loan.accepted != null && <Fact label="Authorized by borrower">{loan.accepted ? "Yes" : "No"}</Fact>}
            {loan.bondStatus && <Fact label="Bond in the public register">{registerStatus(loan.bondStatus)}</Fact>}
          </dl>
        </details>
      )}
      {actions.length < loan.actions.length && (
        <p className="hint">Incoming loan payments and bonds are claimed automatically.</p>
      )}
      {actions.map((name) => (
        <Step
          key={name}
          submit={submit}
          name={name}
          label={name === "collect-from-pool" ? (poolNext[loan.pool?.next] ?? loanActions[name]) : loanActions[name]}
          fields={{ loan: loan.id, actor: role }}
        >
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
          {name === "pledge-bond" && <PoolTerms pool={pool} loan={loan} />}
          {name === "redeem-bond" && (
            <p className="hint pool-terms">
              Pays the {names.pool.toLowerCase()} {units(loan.pool?.redemption)} stablecoins, the loan and its fee, and
              takes the CCB back. The payment is publicly visible.
            </p>
          )}
          {name === "buy-from-pool" && (
            <p className="hint pool-terms">
              Pays the {names.pool.toLowerCase()} {units(loan.pool?.redemption)} stablecoins. This fund then holds the
              CCB and collects its repayment. The purchase is publicly visible.
            </p>
          )}
        </Step>
      ))}
    </article>
  );
}

function Loans({ view, role, submit, empty, tabs }) {
  const kind = role === "originator" ? "originator" : role === "borrower" ? "borrower" : "fund";
  const lists = tabs[kind]
    .map((tab) => ({ ...tab, loans: view.loans.filter((loan) => tab.stages.includes(loan.stage)) }))
    .filter((tab) => !tab.optional || tab.loans.length > 0)
    .map(({ id, label, loans, empty: none }) => ({
      id,
      label,
      count: loans.length,
      panel: loans.length ? (
        <div className="records">
          {loans.map((loan) => (
            <Loan key={loan.id} loan={loan} role={role} kind={kind} submit={submit} automatic={view.autoClaim === true} pool={view.pool} />
          ))}
        </div>
      ) : (
        <Empty Icon={FileText}>{view.loans.length ? none : empty}</Empty>
      ),
    }));
  return (
    <section aria-label="Loans">
      <Heading>Loans</Heading>
      <Tabs tabs={lists} label="Loans by stage" />
    </section>
  );
}

// An account's incoming and outgoing payments. `targets` are the parties it can pay by name.
function Payments({ view, role, submit, targets, title }) {
  const claim = action(view, "claim");
  const pay = action(view, "pay");
  const spendable = available(view);
  const automatic = view.autoClaim === true;
  const toggle = action(view, automatic ? "manual-claim" : "auto-claim");
  const waiting = view.unclaimed.reduce((sum, payment) => sum + BigInt(payment.amount ?? 0), 0n);
  return (
    <section aria-label={title}>
      <Heading>{title}</Heading>
      <div className="panel">
        <div className="switch-row">
          <span className={"pill " + (automatic ? "ready" : "")} role="status">
            Automatic acceptance: {automatic ? "on" : "off"}
          </span>
          <span className="hint">
            {automatic
              ? "Incoming payments are accepted by themselves, a few seconds after they arrive."
              : "Incoming payments wait until they are accepted here."}
          </span>
          <Step
            submit={submit}
            name={automatic ? "manual-claim" : "auto-claim"}
            label={automatic ? "Switch to accepting by hand" : "Switch to automatic acceptance"}
            fields={{ actor: role }}
            reason={toggle?.reasonCode === "busy" ? reason(toggle) : null}
            secondary
          />
        </div>
        {view.unclaimed.length > 0 && (
          <p>
            Incoming and not yet accepted: {view.unclaimed.length} payment(s), {units(waiting)} stablecoins in all.
          </p>
        )}
        {!automatic && (
          <Step submit={submit} name="claim" label="Accept incoming payments" fields={{ actor: role }} reason={reason(claim)} secondary />
        )}
        <Step submit={submit} name="pay" label="Send a confidential payment" fields={{ actor: role }} reason={reason(pay)}>
          <label>
            Amount
            <input type="number" name="amount" min="1" defaultValue={spendable ? String(spendable) : ""} required />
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

function Originator({ view, submit, query, examples, tabs }) {
  const propose = action(view, "propose-loan");
  const principal = /^[0-9]{1,10}$/.test(query?.principal ?? "") ? query.principal : "1000";
  const interest = /^[0-9]{1,3}$/.test(query?.interest ?? "") ? query.interest : "5";
  const count = (stage) => view.loans.filter((loan) => loan.stage === stage).length;
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Landmark} label="Loans proposed" amount={quantity.format(view.loans.length)} foot="Terms stay between the originator and the borrower" />
        <Account title="Originator's loans">
          <Fact label="Waiting for their bond">{quantity.format(count("open"))}</Fact>
          <Fact label="Bond issued, not yet repaid">{quantity.format(count("issued"))}</Fact>
          <Fact label="Repaid">{quantity.format(count("repaid"))}</Fact>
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
            reason={propose.available ? null : reason(propose)}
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
                <a href={withView({ principal: terms.principal, interest: terms.interest, creditor: terms.creditor }, query)}>
                  {terms.label}
                </a>
              </span>
            ))}
          </p>
        </div>
      </section>
      <div className="notice">
        <Eye size={17} />
        The originator follows every bond it issued. Nobody reports a sale to it: the bond's register tells the
        originator, and nobody else, who holds each bond. It cannot see what was paid, because payments in stablecoins
        are visible only to the stablecoin issuer.
      </div>
      <Loans view={view} role="originator" submit={submit} empty="No loan proposed yet" tabs={tabs} />
    </>
  );
}

function Party({ view, role, submit, targets, Icon, tabs }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero
          Icon={Icon}
          label="Stablecoin balance"
          amount={units(view.balance)}
          foot="Known to this account and to nobody else, except the stablecoin issuer"
          restrictions={restrictions(view)}
        />
        <Account title="Account details">
          <Fact label="Loans known">{quantity.format(view.loans.length)}</Fact>
          {role !== "borrower" && (
            <Fact label="Bonds held">{quantity.format(view.loans.filter((loan) => loan.holdsBond).length)}</Fact>
          )}
          <Fact label="Incoming payments waiting">{quantity.format(view.unclaimed.length)}</Fact>
          {view.pool && (
            <Fact label="Lending pool">
              Lends up to {units(view.pool.maxLoan)} per CCB, has {units(view.pool.balance)} to lend
            </Fact>
          )}
        </Account>
      </section>
      {role !== "borrower" && (
        <div className="notice">
          <Eye size={17} />
          Funding uses a private offer. When the holder receives repayment from SCD, the payment identifies its sender.
        </div>
      )}
      <Loans
        view={view}
        role={role}
        submit={submit}
        tabs={tabs}
        empty={role === "borrower" ? "No loan proposed to this account yet" : "No loan to finance and no bond offered to this fund yet"}
      />
      <Payments view={view} role={role} submit={submit} targets={targets} title="Payments outside a loan" />
    </>
  );
}

// A public account's own desk.
function PublicAccount({ view, role, submit, label = "Stablecoin balance", title = "Payments", children }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Wallet} label={label} amount={units(view.balance)} foot="A public account: anyone can read its balance" restrictions={restrictions(view)} />
        <Account title="Account details">
          <Fact label="Kind of account">Public</Fact>
          <Fact label="Incoming payments waiting">{quantity.format(view.unclaimed.length)}</Fact>
          {children}
        </Account>
      </section>
      <Payments view={view} role={role} submit={submit} targets={[]} title={title} />
    </>
  );
}

function Authority({ view, submit }) {
  const who = Object.fromEntries(view.customers.map((customer) => [customer.account, names[customer.role]]));
  who[view.faucet] = "the issuer";
  // the issuer's own account, from which it funds the lending pool
  who[view.account] = "the issuer";
  const named = (account) => (account ? (who[account] ?? null) : null);
  const mint = action(view, "mint");
  const remint = action(view, "remint");
  const open = action(view, "decrypt");
  const close = action(view, "stop-decrypting");
  // Amounts come as decimal strings where a number could lose digits.
  const { tracking, totals: ledger } = view;
  const supply = units(view.supplyAmount == null ? view.supply : BigInt(view.supplyAmount));
  const totals = ledger && {
    ...ledger,
    held: BigInt(ledger.heldAmount ?? ledger.held),
    inTransit: BigInt(ledger.inTransitAmount ?? ledger.inTransit),
    inTransitUnnamed: BigInt(ledger.inTransitUnnamedAmount ?? ledger.inTransitUnnamed),
    confiscated: BigInt(ledger.confiscatedAmount ?? ledger.confiscated),
  };
  const busy = (candidate) => (candidate?.reasonCode === "busy" ? reason(candidate) : null);
  const rows = [
    ...view.customers.map((customer) => ({ ...customer, name: names[customer.role] })),
    ...view.others.map((other, index) => ({ ...other, name: `Outside account ${index + 1}`, actions: [] })),
  ].map((row) => {
    const heldAmount = row.heldAmount ?? row.balance ?? row.publicBalance;
    const held = heldAmount == null ? null : BigInt(heldAmount);
    const inTransit = row.inTransitAmount == null ? row.inTransit : BigInt(row.inTransitAmount);
    const frozen = BigInt(row.frozenAmount ?? row.frozen);
    const confiscated = BigInt(row.confiscatedAmount ?? row.confiscated);
    const free = held == null ? null : held - frozen - confiscated;
    return { ...row, held, inTransit, frozen, confiscated, available: free != null && free < 0n ? 0n : free };
  });
  const balance = (row) => {
    if (row.held == null) return "Hidden";
    const formatted = units(row.held);
    return row.balance == null ? `${formatted} (public account)` : formatted;
  };
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Banknote} label="Stablecoins in circulation" amount={supply} foot="The public supply, which anyone can read" />
        <Account title="Issuer details">
          <Fact label="Confiscated, not re-issued">{units(view.pendingRemint)}</Fact>
          <Fact label="Supervisory view">{tracking.decrypting ? (tracking.caughtUp ? "Open" : "Open, catching up") : "Closed"}</Fact>
          <Fact label="Loans and bonds known">None</Fact>
        </Account>
      </section>
      <div className="notice">
        <Eye size={17} />
        Payments are confidential: nobody else sees an amount or who pays whom. Every payment in this stablecoin also
        carries a sealed copy for its issuer, which the supervisory view opens. With that, the issuer works out every
        account's balance. It receives no loan terms and no message from the other desks, and it cannot see bonds.
      </div>

      <section aria-label="Accounts">
        <Heading>Accounts</Heading>
        <div className="panel">
          {tracking.decrypting ? (
            <>
              <p>
                {tracking.caughtUp
                  ? "The supervisory view is open and up to date."
                  : "The supervisory view is open and still catching up. The balances are complete once it is up to date."}{" "}
                Of {quantity.format(tracking.privateNotes)} confidential items on the network, {quantity.format(tracking.opened)}{" "}
                are payments in this stablecoin, which the issuer sees. The other {quantity.format(tracking.notOurs)} are
                not and stay closed.
              </p>
              <Step submit={submit} name="stop-decrypting" label="Close the supervisory view" reason={busy(close)} secondary />
            </>
          ) : (
            <>
              <p>
                The supervisory view is closed. The network holds {quantity.format(tracking.privateNotes)} confidential
                items. Anyone can see that they exist, and nobody can see what they carry. The supervisory view opens every
                one that is a payment in this stablecoin, and keeps doing so for new ones.
              </p>
              <Step submit={submit} name="decrypt" label="Open the supervisory view" reason={busy(open)} />
            </>
          )}
        </div>
        <div className="activity ledger" style={{ marginTop: 12 }}>
          <table>
            <thead>
              <tr>
                <th>Account</th>
                <th className="number" title="What the account holds, as the supervisory view works it out">Balance</th>
                <th className="number" title="Sent to the account and not yet accepted by it">In transit to it</th>
                <th className="number" title="Part of the balance the issuer has frozen for now. It cannot be spent until it is released">Frozen</th>
                <th className="number" title="Part of the balance the issuer seized. It stays in the account and cannot be spent">Confiscated</th>
                <th className="number" title="What the account can spend: its balance, less what is frozen or confiscated">Available</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => (
                <tr className="activity-row" key={row.account}>
                  <td>
                    <b>{row.name}</b> {row.blocked && <span className="pill warn">Blocked</span>}
                  </td>
                  <td className="number">{balance(row)}</td>
                  <td className="number">{units(row.inTransit)}</td>
                  <td className="number">{units(row.frozen)}</td>
                  <td className="number">{units(row.confiscated)}</td>
                  <td className="number">{units(row.available)}</td>
                  <td>
                    <div className="row-actions">
                      {row.actions.includes("block") && (
                        <Step submit={submit} name="block" label="Block" fields={{ target: row.role }} secondary />
                      )}
                      {row.actions.includes("unblock") && (
                        <Step submit={submit} name="unblock" label="Unblock" fields={{ target: row.role }} secondary />
                      )}
                      <Step
                        submit={submit}
                        fields={{ target: row.role }}
                        buttons={[
                          { name: "freeze", label: "Freeze", disabled: !row.actions.includes("freeze") },
                          { name: "unfreeze", label: "Unfreeze", disabled: !row.actions.includes("unfreeze") },
                        ]}
                        secondary
                      >
                        <input type="number" name="amount" min="1" defaultValue="1" aria-label="Amount to freeze or unfreeze" required />
                      </Step>
                      {row.actions.includes("confiscate") && (
                        <Step submit={submit} name="confiscate" label="Confiscate" fields={{ target: row.role }} secondary>
                          <input type="number" name="amount" min="1" defaultValue="300" aria-label="Amount to confiscate" required />
                        </Step>
                      )}
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
            {totals && (
              <tfoot>
                {totals.inTransitUnnamed > 0n && (
                  <tr>
                    <td>In payments to recipients the issuer cannot name</td>
                    <td className="number" />
                    <td className="number">{units(totals.inTransitUnnamed)}</td>
                    <td className="number" />
                    <td className="number" />
                    <td className="number" />
                    <td />
                  </tr>
                )}
                <tr>
                  <td>
                    <b>Total</b>
                  </td>
                  <td className="number">{units(totals.held)}</td>
                  <td className="number">{units(totals.inTransit)}</td>
                  <td className="number">{units(rows.reduce((sum, row) => sum + row.frozen, 0n))}</td>
                  <td className="number">{units(totals.confiscated)}</td>
                  <td className="number" />
                  <td />
                </tr>
              </tfoot>
            )}
          </table>
        </div>
        <p className="reconciliation">
          No more than an account holds can be confiscated. For a confidential account the issuer knows that only from
          the supervisory view, so that view has to be open and up to date first. Freezing more than a confidential
          account holds is allowed: what the account receives later is then frozen too.
        </p>
        {totals && (
          <p className="reconciliation">
            <span className={"pill " + (totals.matchesSupply ? "ready" : "warn")}>
              {totals.matchesSupply ? "Adds up" : tracking.caughtUp ? "Does not add up" : "Still catching up"}
            </span>{" "}
            Balances {units(totals.held)} + in transit {units(totals.inTransit)} − confiscated {units(totals.confiscated)} ={" "}
            {units(totals.held + totals.inTransit - totals.confiscated)}. The public supply is {supply}.
          </p>
        )}
      </section>

      <section aria-label="Issuance">
        <Heading>Issuance</Heading>
        <div className="panel">
          <Step submit={submit} name="mint" label="Issue" reason={busy(mint)}>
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
            label={`Re-issue ${units(view.pendingRemint)} to the recovery account`}
            reason={reason(remint)}
            secondary
          />
          {view.minted.length > 0 && (
            <p>
              Issued so far:{" "}
              {view.minted.map((issued) => `${units(issued.amount)} to ${named(issued.account) ?? "an outside account"}`).join(", ")}
            </p>
          )}
        </div>
      </section>

      {tracking.decrypting && (
        <section aria-label="Movements">
          <Heading>Latest movements</Heading>
          <div className="activity movements">
            {view.movements.map((entry) => (
              <div className="activity-row" key={entry.note}>
                <span className="tile">{entry.consumedBy ? <ArrowDownLeft size={16} /> : <ArrowRight size={16} />}</span>
                <div>
                  <h3>{movement(entry, named)}</h3>
                </div>
              </div>
            ))}
            {!view.movements.length && <Empty Icon={Lock}>No stablecoin has moved yet</Empty>}
          </div>
        </section>
      )}
    </>
  );
}

function Count({ amount, children }) {
  return (
    <article className="record">
      <strong>{quantity.format(amount)}</strong>
      <span>{children}</span>
    </article>
  );
}
function Outsider({ children }) {
  return (
    <>
      <div className="notice">
        <Eye size={17} />
        This is all an outsider learns. It can count what happens and read what is public. Who took part, the amounts,
        the terms of a loan and what the desks tell each other stay hidden from it.
      </div>
      <section aria-label="What an outsider can see">
        <Heading>What an outsider can see</Heading>
        <div className="outsider">{children}</div>
      </section>
    </>
  );
}

// The network desk of the demo that plays every party in one system.
function Network({ view, state, submit }) {
  const reset = state.system.actions[0];
  const executed = state.log.filter((event) => event.kind !== "rejected");
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Activity} label="Operations on the network" amount={quantity.format(executed.length)} foot={`Scenario ${state.scenario}`} />
        <Account title="Public figures">
          <Fact label="Stablecoin supply">{units(view.stablecoinFaucet.supply)}</Fact>
          {view.publicAccounts.map((account) => (
            <Fact key={account.role} label={`${names[account.role]} balance`}>
              {units(account.balance)}
            </Fact>
          ))}
          <Fact label="Confidential accounts">{view.privateAccounts.length} (nothing visible)</Fact>
        </Account>
      </section>
      <Outsider>
        <Count amount={executed.length}>operations, of contents hidden unless public</Count>
        <Count amount={executed.filter((event) => event.kind === "network").length}>of them confirmed by a registry by itself</Count>
        <Count amount={view.privateAccounts.length}>confidential accounts, of which nothing is visible</Count>
        <Count amount={view.publicAccounts.length}>public accounts, with a readable balance</Count>
      </Outsider>
      <section aria-label="Demo controls">
        <Heading>Demo controls</Heading>
        <div className="panel">
          <p>Starts a fresh demo with new accounts. The current scenario is discarded. Setting up takes a few minutes.</p>
          <Step submit={submit} name="reset" label="Start a fresh scenario" reason={reason(reset)} secondary />
        </div>
      </section>
    </>
  );
}

export function BusinessSyncNotice({ sync }) {
  return sync.freshness === "stale" && (
    <div className="notice failed" role="alert">
      <CircleAlert size={17} />
      {business.outOfDate}
    </div>
  );
}

// A desk's page under its heading, in the business view. `view` holds the roles this desk may
// read, `split` says whether each role has a backend of its own, and `tabs` and `examples` are
// the advanced page's.
// The lending pool's desk: what anyone can read about it. Nobody operates the pool, so the desk
// has nothing to press.
function Pool({ view }) {
  const time = lasting(view.termSeconds);
  const by = (deal) => names[deal.depositorRole] ?? "an outside account";
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Landmark} label="Available to lend" amount={units(view.balance)} foot="Public: anyone can read what the pool holds" />
        <Account title="The pool's terms">
          <Fact label="Lends at most">{units(view.maxLoan)} per CCB</Fact>
          <Fact label="Fee">{percent(view.fee)} of the loan</Fact>
          <Fact label="Time to redeem">{time}</Fact>
          <Fact label="Operator">None</Fact>
        </Account>
      </section>
      <div className="notice">
        <Eye size={17} />
        The {names.pool.toLowerCase()} has no operator. It follows fixed rules that nobody can change: it lends against a
        CCB of {names.originator}, gives the CCB back to the fund that pledged it for the loan plus the fee, and once the
        time to redeem is over gives it to whoever pays that amount. Its balance, its terms and every agreement below are
        public. The loan a CCB stands for stays private: the pool cannot value a CCB, so the most it lends per CCB is
        fixed.
      </div>
      <section aria-label="Pledged CCBs">
        <Heading>Pledged CCBs</Heading>
        {view.deals.length ? (
          <div className="activity ledger">
            <table>
              <thead>
                <tr>
                  <th>CCB</th>
                  <th>Pledged by</th>
                  <th className="number">Loan</th>
                  <th className="number">To redeem</th>
                  <th>Deadline</th>
                  <th>Now</th>
                </tr>
              </thead>
              <tbody>
                {view.deals.map((deal, index) => (
                  <tr className="activity-row" key={deal.bond}>
                    <td>
                      <b>CCB {index + 1}</b>
                    </td>
                    <td>{by(deal)}</td>
                    <td className="number">{units(deal.loan)}</td>
                    <td className="number">{units(deal.redemption)}</td>
                    <td>{deadline(deal)}</td>
                    <td>
                      {deal.deadlinePassed ? (
                        <span className="pill warn">Anyone who pays gets it</span>
                      ) : (
                        <span className="pill">Only {by(deal)} can redeem</span>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <Empty Icon={FileText}>The pool holds no CCB</Empty>
        )}
      </section>
      {view.closedDeals.length > 0 && (
        <section aria-label="Earlier agreements">
          <Heading>Earlier agreements</Heading>
          <div className="activity">
            {view.closedDeals.map((deal) => (
              <div className="activity-row" key={deal.bond + deal.deadline}>
                <span className="tile">
                  <FileText size={18} />
                </span>
                <div>
                  <h3>
                    Pledged by {by(deal)} for {units(deal.redemption)} to redeem
                  </h3>
                  <span className="caption">
                    {deal.deadlinePassed ? "Left the pool after its deadline" : "Left the pool before its deadline"}
                  </span>
                </div>
              </div>
            ))}
          </div>
        </section>
      )}
    </>
  );
}

export default function BusinessDesk({ desk, state, view, sync, submit, query, split, tabs, examples, targets }) {
  return (
    <>
      <BusinessSyncNotice sync={sync} />
      {state && <BusinessStatus state={state} roles={desk === "network" ? [] : Object.keys(view ?? {})} />}
      {desk === "originator" && view?.originator && <Originator view={view.originator} submit={submit} query={query} examples={examples} tabs={tabs} />}
      {desk === "fund" && view?.creditor && <Party view={view.creditor} role="creditor" submit={submit} targets={targets.creditor} Icon={Layers} tabs={tabs} />}
      {desk === "investor" && view?.investor && <Party view={view.investor} role="investor" submit={submit} targets={targets.investor} Icon={Layers} tabs={tabs} />}
      {desk === "borrower" && view?.borrower && <Party view={view.borrower} role="borrower" submit={submit} targets={targets.borrower} Icon={Wallet} tabs={tabs} />}
      {state?.undelivered > 0 && (
        <div className="notice" role="status">
          <Mail size={17} />
          {business.undelivered(state.undelivered)}
        </div>
      )}
      {desk === "holder" && !split && view?.holder && (
        <PublicAccount view={view.holder} role="holder" submit={submit} label="Company B's stablecoin balance" title="Company B's payments">
          {view.recovery && (
            <>
              <Fact label="Recovery balance">{units(view.recovery.balance)}</Fact>
              <Fact label="Recovery, available">{units(available(view.recovery))}</Fact>
            </>
          )}
        </PublicAccount>
      )}
      {desk === "holder" && !split && view?.recovery && (
        view.holder ? (
          <Payments view={view.recovery} role="recovery" submit={submit} targets={[]} title="Recovery account's payments" />
        ) : (
          <PublicAccount view={view.recovery} role="recovery" submit={submit} label="Recovery balance" title="Recovery account's payments" />
        )
      )}
      {split && (desk === "holder" || desk === "recovery") && view?.[desk] && <PublicAccount view={view[desk]} role={desk} submit={submit} />}
      {desk === "authority" && view?.authority && <Authority view={view.authority} submit={submit} />}
      {desk === "pool" && view?.pool && <Pool view={view.pool} />}
      {desk === "network" && view?.network && <Network view={view.network} state={state} submit={submit} />}
      {state && !view && desk === "network" && state.phase !== "ready" && (
        <>
          <section aria-label="Setting up">
            <Heading>Setting up</Heading>
            <Empty Icon={Activity}>{quantity.format(state.log.length)} operations done so far</Empty>
          </section>
          {state.phase === "failed" && (
            <section aria-label="Demo controls">
              <Heading>Demo controls</Heading>
              <div className="panel">
                <Step submit={submit} name="reset" label="Start a fresh scenario" reason={reason(state.system.actions[0])} secondary />
              </div>
            </section>
          )}
        </>
      )}
    </>
  );
}
