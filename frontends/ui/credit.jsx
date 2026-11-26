import { revalidatePath } from "next/cache";
import {
  Activity,
  ArrowDownLeft,
  Banknote,
  Building2,
  CircleAlert,
  Eye,
  FileText,
  Landmark,
  Layers,
  Lock,
  LogIn,
  Mail,
  ShieldAlert,
  Wallet,
} from "lucide-react";
import { participantApi } from "./api";
import { Brand, Logo } from "./brand";
import { AutoRefresh, Leave, SignIn, Step } from "./controls";
import { leave, locked, signIn, standing } from "./seat";

// With CREDIT_DESK set, this app is one role's desk and talks to that role's own backend. Without
// it, the app serves every desk from the single backend that plays all roles.
export const only = process.env.CREDIT_DESK || null;
const split = Boolean(only);

// One desk per role. `roles` are the roles of the API's state the desk may read: a desk never
// renders another role's part of the state.
export const desks = {
  originator: {
    name: "Originator",
    title: "Loan origination",
    about: "Proposes loan terms and issues the bond (CCB) of an accepted loan through its network faucet.",
    roles: ["originator"],
    Icon: Landmark,
  },
  fund: {
    name: "Fund (creditor)",
    title: "Fund portfolio",
    about: "Finances loans, holds their bonds, collects repayments and can sell a bond to the second investor.",
    roles: ["creditor"],
    Icon: Layers,
  },
  investor: {
    name: "Second investor",
    title: "Investor portfolio",
    about: "A second fund. It can finance loans itself or buy a bond from the first fund before repayment.",
    roles: ["investor"],
    Icon: Layers,
  },
  borrower: {
    name: "Borrower",
    title: "My credit",
    about: "Accepts loan terms, takes the principal and repays it with interest.",
    roles: ["borrower"],
    Icon: Wallet,
  },
  authority: {
    name: "Stablecoin authority",
    title: "Stablecoin treasury",
    about: "Issues the stablecoin, blocks accounts, freezes or confiscates funds, re-mints and decrypts private stablecoin notes on request.",
    roles: ["authority"],
    Icon: Banknote,
  },
  holder: {
    name: "Account holder",
    title: split ? "Holder account" : "Holder and recovery accounts",
    about: split
      ? "A public account, which the authority can block and seize from."
      : "The public account the authority can block and seize from, and the recovery account that receives re-minted funds.",
    roles: split ? ["holder"] : ["holder", "recovery"],
    Icon: Wallet,
  },
  ...(split && {
    recovery: {
      name: "Recovery account",
      title: "Recovery account",
      about: "The public account that receives what the authority re-mints after a confiscation.",
      roles: ["recovery"],
      Icon: Wallet,
    },
  }),
  network: {
    name: "Network",
    title: "Network and timeline",
    about: split
      ? "What anyone reads from the chain, without any key: blocks, transactions, note headers and public state."
      : "What anyone reads from the chain, every executed step with its transaction and block, and the demo's controls.",
    roles: ["network"],
    Icon: Activity,
  },
};

const names = {
  originator: "Originator",
  creditor: "Fund (creditor)",
  investor: "Second investor",
  borrower: "Borrower",
  authority: "Stablecoin authority",
  holder: "Account holder",
  recovery: "Recovery account",
  system: "Demo",
};
const loanActions = {
  "accept-terms": "Accept the terms",
  "issue-bond": "Issue the bond",
  "fund-loan": "Fund the loan",
  "take-loan": "Take the loan",
  repay: "Repay",
  "accept-repayment": "Accept the repayment",
  "offer-sale": "Offer to the other fund",
  "buy-bond": "Buy the bond",
};
const quantity = new Intl.NumberFormat("en-US");
const units = (amount) => (amount == null ? "—" : quantity.format(amount));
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

function Loan({ loan, role, submit }) {
  const sale = loan.sale;
  return (
    <article className="record">
      <div className="record-top">
        <div className="record-name">
          <span className="tile">
            <FileText size={20} />
          </span>
          <div>
            <h3>Loan and bond</h3>
            <code>{short(loan.id)}</code>
          </div>
        </div>
        <span className={"pill " + (loan.actions.length ? "ready" : "")}>{loan.status}</span>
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
      </div>
      <details>
        <summary>Terms</summary>
        <dl className="details">
          <Fact label="Bond identifier">
            <Identifier value={loan.id} />
          </Fact>
          <Fact label="Borrower account">
            <Identifier value={loan.borrower} />
          </Fact>
          <Fact label="Creditor account">
            <Identifier value={loan.creditor} />
          </Fact>
          <Fact label="Accepted by borrower">{loan.accepted ? "Yes" : "No"}</Fact>
          {loan.bondStatus && <Fact label="Bond in the faucet">{loan.bondStatus}</Fact>}
        </dl>
      </details>
      {loan.actions.map((name) => (
        <Step key={name} submit={submit} name={name} label={loanActions[name]} fields={{ loan: loan.id, actor: role }}>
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
  return (
    <section aria-label="Loans">
      <Heading>Loans</Heading>
      {view.loans.length ? (
        <div className="records">
          {view.loans.map((loan) => (
            <Loan key={loan.id} loan={loan} role={role} submit={submit} />
          ))}
        </div>
      ) : (
        <Empty Icon={FileText}>{empty}</Empty>
      )}
    </section>
  );
}

// A wallet's own notes and payments. `targets` are the accounts it can pay by name.
function WalletPanel({ view, role, submit, targets, title }) {
  const claim = action(view, "claim");
  const pay = action(view, "pay");
  return (
    <section aria-label={title}>
      <Heading>{title}</Heading>
      <div className="panel">
        {view.unclaimed.length > 0 && (
          <p>
            Notes addressed to this account and not yet claimed:{" "}
            {view.unclaimed.map((note) => `${units(note.amount)} (${short(note.note)})`).join(", ")}
          </p>
        )}
        <Step submit={submit} name="claim" label="Claim received notes" fields={{ actor: role }} reason={claim.reason} secondary />
        <Step submit={submit} name="pay" label="Send in a private note" fields={{ actor: role }} reason={pay.reason}>
          <label>
            Amount
            <input type="number" name="amount" min="1" defaultValue={view.balance || ""} required />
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

function Hero({ Icon, label, amount, foot }) {
  return (
    <div className="hero">
      <span className="engraving" aria-hidden="true" />
      <div className="hero-content">
        <div className="hero-label">
          <Icon size={18} />
          {label}
        </div>
        <div className="amount">{amount}</div>
        <div className="hero-foot">{foot}</div>
      </div>
    </div>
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
const examples = [
  { label: "1,000 at 5% from the fund", principal: 1000, interest: 5, creditor: "creditor" },
  { label: "500 at 4% from the fund", principal: 500, interest: 4, creditor: "creditor" },
  { label: "250 at 12% from the second investor", principal: 250, interest: 12, creditor: "investor" },
];

function Originator({ view, submit, example }) {
  const propose = action(view, "propose-loan");
  const principal = /^[0-9]{1,10}$/.test(example?.principal ?? "") ? example.principal : "1000";
  const interest = /^[0-9]{1,3}$/.test(example?.interest ?? "") ? example.interest : "5";
  const creditor = example?.creditor === "investor" ? "investor" : "creditor";
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Landmark} label="Loans proposed" amount={quantity.format(view.loans.length)} foot="Terms stay off-chain between the three parties" />
        <Account title="Originator details">
          <Fact label="Account ID">
            <Identifier value={view.account} />
          </Fact>
          <Fact label="Bond (NFT) faucet">
            <Identifier value={view.nftFaucet} />
          </Fact>
        </Account>
      </section>
      <section aria-label="Propose a loan">
        <Heading>Propose a loan</Heading>
        <div className="panel">
          <p>
            Every loan starts here. The terms are assumed to have been agreed between the originator, the borrower and
            the fund outside the system. Entering them sends them to the borrower and the chosen fund, off-chain;
            nothing goes on-chain until the borrower accepts and the bond is issued. The originator's account, its bond
            faucet, the stablecoin and a random salt complete the terms.
          </p>
          <Step
            key={`${principal}-${interest}-${creditor}`}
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
            <label>
              Fund
              <select name="creditor" defaultValue={creditor}>
                <option value="creditor">{names.creditor}</option>
                <option value="investor">{names.investor}</option>
              </select>
            </label>
          </Step>
          <p>
            Fill example terms:{" "}
            {examples.map((terms, index) => (
              <span key={terms.label}>
                {index > 0 && " · "}
                <a href={`?principal=${terms.principal}&interest=${terms.interest}&creditor=${terms.creditor}`}>
                  {terms.label}
                </a>
              </span>
            ))}
          </p>
        </div>
      </section>
      <Loans view={view} role="originator" submit={submit} empty="No loan proposed yet" />
    </>
  );
}

function Party({ view, role, submit, targets, Icon }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Icon} label="Stablecoin balance" amount={units(view.balance)} foot="From this account's own private state" />
        <Account title="Account details">
          <Fact label="Account ID">
            <Identifier value={view.account} />
          </Fact>
          <Fact label="Loans known">{quantity.format(view.loans.length)}</Fact>
          {role !== "borrower" && (
            <Fact label="Bonds held">{quantity.format(view.loans.filter((loan) => loan.holdsBond).length)}</Fact>
          )}
        </Account>
      </section>
      <Loans
        view={view}
        role={role}
        submit={submit}
        empty={role === "investor" ? "No loan proposed or offered to this fund yet" : "No loan proposed to this account yet"}
      />
      <WalletPanel view={view} role={role} submit={submit} targets={targets} title="Payments outside a loan" />
    </>
  );
}

// One public account's own desk, in the layout with a backend per role.
function PublicAccount({ view, role, submit }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Wallet} label="Stablecoin balance" amount={units(view.balance)} foot="A public account: its balance is readable on-chain" />
        <Account title="Account details">
          <Fact label="Account ID">
            <Identifier value={view.account} />
          </Fact>
        </Account>
      </section>
      <WalletPanel view={view} role={role} submit={submit} targets={[]} title="Wallet" />
    </>
  );
}

// What the keyless observer read from the blocks.
function Observer({ view }) {
  const blocks = [...view.blocks].reverse();
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero
          Icon={Activity}
          label="Chain tip"
          amount={quantity.format(view.block)}
          foot={`Blocks ${quantity.format(view.readFrom)}–${quantity.format(view.readThrough)} read with no key`}
        />
        <Account title="Public state and totals">
          <Fact label="Stablecoin faucet">
            <Identifier value={short(view.stablecoinFaucet)} />
          </Fact>
          <Fact label="Stablecoin supply">{units(view.supply)}</Fact>
          <Fact label="Transactions">{quantity.format(view.transactions)}</Fact>
          <Fact label="Private notes created">{quantity.format(view.privateNotes)}</Fact>
          <Fact label="Public notes created">{quantity.format(view.publicNotes)}</Fact>
          <Fact label="Notes consumed">{quantity.format(view.consumedNotes)}</Fact>
        </Account>
      </section>
      {view.error && (
        <div className="notice failed" role="alert">
          <CircleAlert size={17} />
          The observer could not read the chain: {view.error}
        </div>
      )}
      <div className="notice">
        <Eye size={17} />
        This desk has no key, no account and no message from any role. A private account shows as an ID whose state is
        a commitment, and a private note as a header: who created it, and whether it carries an attachment. Terms,
        amounts, recipients and what the desks tell each other are not on the chain.
      </div>
      <section aria-label="Blocks">
        <Heading>Blocks with transactions</Heading>
        <div className="records">
          {blocks.map((block) => (
            <article className="record" key={block.number}>
              <div className="record-top">
                <div className="record-name">
                  <span className="tile">
                    <Layers size={20} />
                  </span>
                  <div>
                    <h3>Block {quantity.format(block.number)}</h3>
                    <code>
                      {block.transactions.length} transaction(s), {block.notes.length} note(s) created
                    </code>
                  </div>
                </div>
              </div>
              <dl className="details">
                {block.transactions.map((tx) => (
                  <Fact key={tx.id} label={tx.public ? "Public account" : "Private account"}>
                    <Identifier value={short(tx.account)} /> consumed {tx.consumed} note(s) in transaction{" "}
                    <Identifier value={short(tx.id)} />
                  </Fact>
                ))}
                {block.notes.map((note) => (
                  <Fact key={note.id} label={note.private ? "Private note" : `Public note${note.script ? ` (${note.script})` : ""}`}>
                    <Identifier value={short(note.id)} /> created by <Identifier value={short(note.sender)} />
                    {note.private && note.attachments ? ", with an encrypted attachment" : ""}
                  </Fact>
                ))}
              </dl>
            </article>
          ))}
          {!blocks.length && <Empty Icon={Activity}>No transaction read yet</Empty>}
        </div>
      </section>
    </>
  );
}

function Holder({ holder, recovery, submit }) {
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Wallet} label="Holder's stablecoin balance" amount={units(holder.balance)} foot="A public account: its balance is readable on-chain" />
        <Account title="Accounts">
          <Fact label="Holder account">
            <Identifier value={holder.account} />
          </Fact>
          <Fact label="Recovery account">
            <Identifier value={recovery.account} />
          </Fact>
          <Fact label="Recovery balance">{units(recovery.balance)}</Fact>
        </Account>
      </section>
      <WalletPanel view={holder} role="holder" submit={submit} targets={[]} title="Holder's wallet" />
      <WalletPanel view={recovery} role="recovery" submit={submit} targets={[]} title="Recovery account's wallet" />
    </>
  );
}

function Authority({ view, submit }) {
  const who = Object.fromEntries(view.customers.map((customer) => [customer.account, names[customer.role]]));
  const named = (account) => (account ? (who[account] ?? short(account)) : null);
  const mint = action(view, "mint");
  const remint = action(view, "remint");
  const sealed = view.notes.filter((note) => note.state === "sealed");
  const decrypted = view.notes.filter((note) => note.state === "decrypted");
  const foreign = view.notes.filter((note) => note.state === "not-ours");
  const busy = action(view, "decrypt").reason?.startsWith("A step is running") ? action(view, "decrypt").reason : null;
  const notes = [...view.notes].reverse();
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Banknote} label="Stablecoins in circulation" amount={units(view.supply)} foot="Token supply in the faucet's public storage" />
        <Account title="Authority details">
          <Fact label="Issuer account">
            <Identifier value={view.account} />
          </Fact>
          <Fact label="Stablecoin faucet">
            <Identifier value={view.faucet} />
          </Fact>
          <Fact label="Confiscated, not re-minted">{units(view.pendingRemint)}</Fact>
          <Fact label="Loans and bonds known">None</Fact>
        </Account>
      </section>
      <div className="notice">
        <Eye size={17} />
        The authority's key opens private notes that hold its stablecoin: amount, sender and spender. It receives no
        terms and no message from the other desks, and its key does not open the notes that carry a bond.
      </div>

      <section aria-label="Accounts">
        <Heading>Accounts</Heading>
        <div className="activity">
          {view.customers.map((customer) => (
            <div className="activity-row account-row" key={customer.account}>
              <span className="tile">{customer.blocked ? <ShieldAlert size={18} /> : <Wallet size={18} />}</span>
              <div>
                <h3>
                  {names[customer.role]} {customer.blocked && <span className="pill warn">Blocked</span>}
                </h3>
                <Identifier value={customer.account} />
                <div className="facts">
                  <span>
                    {customer.publicBalance == null
                      ? "Private account: no balance on-chain"
                      : `Balance on-chain ${units(customer.publicBalance)}`}
                  </span>
                  <span>Frozen {units(customer.frozen)}</span>
                  <span>Confiscated {units(customer.confiscated)}</span>
                </div>
              </div>
              <div className="row-actions">
                {customer.actions.includes("block") && (
                  <Step submit={submit} name="block" label="Block" fields={{ target: customer.role }} secondary />
                )}
                {customer.actions.includes("unblock") && (
                  <Step submit={submit} name="unblock" label="Unblock" fields={{ target: customer.role }} secondary />
                )}
                <Step
                  submit={submit}
                  fields={{ target: customer.role }}
                  buttons={[
                    { name: "freeze", label: "Freeze", disabled: !customer.actions.includes("freeze") },
                    { name: "unfreeze", label: "Unfreeze", disabled: !customer.actions.includes("unfreeze") },
                  ]}
                  secondary
                >
                  <label>
                    Amount
                    <input type="number" name="amount" min="1" defaultValue="1" aria-label="Amount to freeze or unfreeze" required />
                  </label>
                </Step>
                {customer.actions.includes("confiscate") && (
                  <Step submit={submit} name="confiscate" label="Confiscate" fields={{ target: customer.role }} secondary>
                    <input type="number" name="amount" min="1" defaultValue="300" aria-label="Amount to confiscate" required />
                  </Step>
                )}
              </div>
            </div>
          ))}
        </div>
      </section>

      <section aria-label="Issuance">
        <Heading>Issuance</Heading>
        <div className="panel">
          <Step submit={submit} name="mint" label="Mint" reason={mint.reason?.startsWith("A step is running") ? mint.reason : null}>
            <label>
              Amount
              <input type="number" name="amount" min="1" defaultValue="50" required />
            </label>
            <label>
              To
              <select name="target" defaultValue="borrower">
                {view.customers
                  .filter((customer) => customer.role !== "recovery")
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
              {view.minted.map((mint) => `${units(mint.amount)} to ${named(mint.account)} (block ${mint.block})`).join(", ")}
            </p>
          )}
        </div>
      </section>

      <section aria-label="Private notes">
        <Heading>Private notes on-chain</Heading>
        <div className="panel">
          <p>
            Blocks {quantity.format(view.readFrom)}–{quantity.format(view.readThrough)} read. {sealed.length} seen and not
            decrypted, {decrypted.length} decrypted, {foreign.length} the key does not open. Nothing is decrypted until
            requested here.
          </p>
          <Step
            submit={submit}
            name="decrypt"
            label="Decrypt everything not yet decrypted"
            reason={busy ?? (sealed.length ? null : "No sealed note.")}
          />
          <Step submit={submit} name="decrypt" label="Decrypt from this block on" reason={busy ?? (sealed.length ? null : "No sealed note.")} secondary>
            <label>
              From block
              <input type="number" name="from" min="0" defaultValue={sealed[0]?.block ?? view.readFrom} required />
            </label>
          </Step>
        </div>
        <div className="activity" style={{ marginTop: 12 }}>
          {notes.map((note) => (
            <div className="activity-row" key={note.note}>
              <span className="tile">{note.state === "decrypted" ? <ArrowDownLeft size={18} /> : <Lock size={18} />}</span>
              <div>
                <h3>
                  {note.state === "decrypted"
                    ? `${units(note.amount)} sent by ${named(note.sender)}`
                    : note.state === "sealed"
                      ? `Private note from ${named(note.sender)}`
                      : `Private note from ${named(note.sender)}: not a stablecoin note`}{" "}
                  <span className={"pill " + (note.state === "decrypted" ? "ready" : note.state === "sealed" ? "sealed" : "")}>
                    {note.state === "decrypted" ? "Decrypted" : note.state === "sealed" ? "Seen, not decrypted" : "Key does not open it"}
                  </span>
                </h3>
                <code className="identifier">{short(note.note)}</code>
                {note.state === "decrypted" && (
                  <div className="facts">
                    <span>
                      {note.spentBlock
                        ? `Spent by ${named(note.spentBy) ?? "an unknown account"} in block ${quantity.format(note.spentBlock)}`
                        : "Not spent yet"}
                    </span>
                  </div>
                )}
              </div>
              {note.state === "sealed" ? (
                <div className="row-actions">
                  <Step submit={submit} name="decrypt" label="Decrypt this note" fields={{ note: note.note }} reason={busy} secondary />
                  {note.transaction && (
                    <Step submit={submit} name="decrypt" label="Its transaction" fields={{ transaction: note.transaction }} reason={busy} secondary />
                  )}
                </div>
              ) : (
                <span className="block">Block {quantity.format(note.block)}</span>
              )}
            </div>
          ))}
          {!notes.length && <Empty Icon={Lock}>No private note seen yet</Empty>}
        </div>
      </section>
    </>
  );
}

function Network({ view, state, submit }) {
  const reset = state.system.actions[0];
  const events = [...state.log].reverse();
  return (
    <>
      <section className="overview" aria-label="Overview">
        <Hero Icon={Activity} label="Chain tip" amount={quantity.format(view.block)} foot={`Scenario ${state.scenario} · ${state.log.length} steps executed`} />
        <Account title="Public state">
          <Fact label="Stablecoin faucet">
            <Identifier value={short(view.stablecoinFaucet.account)} />
          </Fact>
          <Fact label="Stablecoin supply">{units(view.stablecoinFaucet.supply)}</Fact>
          <Fact label="Bond (NFT) faucet">
            <Identifier value={short(view.nftFaucet.account)} />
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
          {events.map((event, index) => (
            <div className="activity-row" key={events.length - index}>
              <span className="tile">{event.kind === "rejected" ? <CircleAlert size={18} /> : <ArrowDownLeft size={18} />}</span>
              <div>
                <h3>
                  {event.label}{" "}
                  <span className={"pill " + (event.kind === "rejected" ? "warn" : event.kind === "network" ? "sealed" : "")}>
                    {event.kind === "network" ? "Executed by the network" : event.kind === "rejected" ? "Rejected" : "Transaction"}
                  </span>
                </h3>
                <Identifier value={event.transaction ?? event.detail} />
                <div className="facts">
                  <span>{event.scope}</span>
                  <span>account {short(event.account)}</span>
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
                  {names[message.from]} → {names[message.to]}: {message.kind}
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
                {preset.name} <code>{preset.test}</code>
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

async function load() {
  try {
    const state = await (await participantApi("/state")).json();
    const expected = split ? ["credit-role", "credit-observer"] : ["credit-demo"];
    if (!expected.includes(state.service)) throw new Error("This app is connected to a different backend.");
    state.results ??= [];
    state.log ??= [];
    return { state };
  } catch (cause) {
    return { error: cause.message };
  }
}

function Shell({ name, online, synced, seat, gated, children }) {
  return (
    <>
      <AutoRefresh seconds={2} />
      <header>
        <div className="bar">
          <Brand />
          <span className="divider" />
          <span className="desk-role">{name}</span>
          <span className="participant">Credit demo</span>
          <span className={"connection " + (online ? "online" : "")}>
            <i />
            {gated
              ? "Not signed in"
              : online
                ? synced == null
                  ? "Connected"
                  : `Synced at block ${quantity.format(synced)}`
                : "Disconnected"}
          </span>
          {seat?.name && (
            <span className="seat">
              {seat.shared ? "Signed in:" : "At this desk:"} <b>{seat.name}</b>
              <Leave submit={seat.leave} />
            </span>
          )}
        </div>
      </header>
      <main>{children}</main>
      {split ? (
        <footer>
          This desk has its own backend process, which holds only this role's keys and wallet. It learns from the other
          desks through signed and encrypted messages and from the chain. Every step is a real transaction on the
          network.{" "}
          {locked()
            ? "One person at a time holds this desk's seat."
            : "No desk password is configured: this desk has no sign-in and is open to whoever can reach it, so it is published on this machine's loopback only."}
        </footer>
      ) : (
        <footer>
          This is a demo. One backend process plays every party and holds all of their keys, exactly as the{" "}
          <code>drex-credit-e2e</code> runner does. Each desk shows only what its role knows, and every step is a real
          transaction on the network. The scenario lives in memory: restarting the backend starts a fresh one.
        </footer>
      )}
    </>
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
            ? `Running: ${running.label} (${elapsed}s). A step takes a few blocks of proving and confirmation.`
            : `Another desk's step is running (${elapsed}s). One step runs at a time.`}
          {running.action === "provision" && ` ${state.log.length} transactions so far.`}
        </div>
      )}
      {phase === "failed" && (
        <div className="notice failed" role="alert">
          <CircleAlert size={17} />
          The scenario could not be provisioned: {state.error} Start a fresh scenario at the Network desk.
        </div>
      )}
      {!running && last && (
        <div className={"notice " + (last.outcome === "confirmed" ? "running" : last.outcome === "failed" ? "failed" : "")} role="status">
          {last.outcome === "confirmed" ? <Activity size={17} /> : <CircleAlert size={17} />}
          <span>
            <b>
              {last.label}: {last.outcome}.
            </b>{" "}
            {last.message}
          </span>
        </div>
      )}
    </>
  );
}

// What a visitor without the seat gets: who holds it, and how to sign in. Nothing here comes
// from the desk's backend.
function Gate({ desk, access, enter }) {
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
            {desk === "network"
              ? "Sign in with your name and the demo password to watch the network."
              : taken
                ? "The desk frees itself when its holder leaves or closes the page. A presenter can take it over with the presenter password."
                : "Sign in with your name and the demo password to take this desk. One person holds a desk at a time."}
          </p>
          {/* a new form when the seat changes hands, so an old answer does not linger */}
          <SignIn key={taken ? access.by : "free"} submit={enter} label={taken ? "Take the desk over" : desk === "network" ? "Sign in" : "Take this desk"} />
        </div>
      </section>
    </>
  );
}

export default async function CreditDesk({ desk, example }) {
  const { name, title, about, roles } = desks[desk];

  async function enter(_, form) {
    "use server";
    const result = await signIn(desk, form.get("name"), form.get("password"));
    if (result.ok) revalidatePath("/", "layout");
    return result;
  }
  async function exit() {
    "use server";
    await leave(desk);
    revalidatePath("/", "layout");
  }
  // The page's own refresh is the sign that the seat's holder is still there.
  const access = await standing(desk, true);
  if (access.mode === "signin" || access.mode === "occupied") {
    return (
      <Shell name={name} online={false} synced={null} gated>
        <div className="page-heading">
          <h1>{title}</h1>
        </div>
        <p className="lede">{about}</p>
        <Gate desk={desk} access={access} enter={enter} />
      </Shell>
    );
  }
  const { state, error } = await load();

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
      return { ok: false, message: cause.message };
    }
    revalidatePath("/", "layout");
    return { ok: true, message: "Started." };
  }

  const view = state?.roles && Object.fromEntries(roles.map((role) => [role, state.roles[role]]));
  // each role's backend state follows the chain by itself; the page says how far it got
  const syncs = view ? roles.map((role) => view[role]?.sync).filter(Boolean) : [];
  const synced = syncs.length ? Math.min(...syncs.map((sync) => sync.block)) : (view?.network?.block ?? null);
  return (
    <Shell name={name} online={Boolean(state)} synced={synced} seat={{ ...access, leave: exit }}>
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
      {syncs
        .filter((sync) => sync.error)
        .map((sync) => (
          <div className="notice failed" role="alert" key={sync.error}>
            <CircleAlert size={17} />
            This desk could not sync with the chain and shows its state at block {quantity.format(sync.block)}: {sync.error}
          </div>
        ))}
      {state && <Status state={state} roles={roles} all={desk === "network"} />}
      {view && desk === "originator" && <Originator view={view.originator} submit={submit} example={example} />}
      {view && desk === "fund" && (
        <Party view={view.creditor} role="creditor" submit={submit} targets={["borrower", "investor"]} Icon={Layers} />
      )}
      {view && desk === "investor" && (
        <Party view={view.investor} role="investor" submit={submit} targets={["borrower", "creditor"]} Icon={Layers} />
      )}
      {view && desk === "borrower" && (
        <Party view={view.borrower} role="borrower" submit={submit} targets={["creditor", "investor"]} Icon={Wallet} />
      )}
      {state?.undelivered > 0 && (
        <div className="notice" role="status">
          <Mail size={17} />
          {state.undelivered} message(s) from this desk have not been acknowledged by their recipient yet. They are sent
          again until they are.
        </div>
      )}
      {view && desk === "holder" && !split && <Holder holder={view.holder} recovery={view.recovery} submit={submit} />}
      {view && split && (desk === "holder" || desk === "recovery") && (
        <PublicAccount view={view[desk]} role={desk} submit={submit} />
      )}
      {view && desk === "network" && split && <Observer view={view.network} />}
      {view && desk === "authority" && <Authority view={view.authority} submit={submit} />}
      {view && desk === "network" && !split && <Network view={view.network} state={state} submit={submit} />}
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
                    <h3>{event.label}</h3>
                    <Identifier value={event.transaction ?? event.detail} />
                  </div>
                  <span className="block">Block {quantity.format(event.block)}</span>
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
    </Shell>
  );
}

// The index of the desks. Each desk is meant to be opened in its own window.
export async function DeskIndex() {
  const { state } = await load();
  return (
    <Shell name="Desks" online={Boolean(state)} synced={state?.roles?.network.block ?? null}>
      <div className="page-heading">
        <h1>Credit issuance demo</h1>
      </div>
      <p className="lede">
        One desk per role. Open each in its own window: a desk shows only what its role knows and can do, and follows the
        chain by itself. Every loan starts at the Originator desk.
      </p>
      {state && <Status state={state} roles={[]} all={false} />}
      <div className="desks">
        {Object.entries(desks).map(([path, { name, about, Icon }]) => (
          <a href={"/" + path} key={path}>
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
              <p>{about}</p>
            </article>
          </a>
        ))}
      </div>
    </Shell>
  );
}
