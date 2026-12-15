import { revalidatePath } from "next/cache";
import {
  Activity,
  ArrowDownLeft,
  Banknote,
  Building2,
  ChevronDown,
  CircleAlert,
  FileText,
  Landmark,
  Layers,
  Wallet,
} from "lucide-react";
import { participantApi } from "./api";
import { Brand } from "./brand";
import { Operation, Refresh } from "./controls";
import { AccountLink, TransactionLink } from "./midenscan";
import { sentence } from "./terms";

const roles = {
  scd: {
    name: "SCD",
    title: "Loan origination",
    metric: "Agreed principal",
    Icon: Landmark,
    actions: ["verify", "settle", "deliver-claims"],
  },
  fidc: {
    name: "FIDC",
    title: "Fund portfolio",
    metric: "Available BRL balance",
    Icon: Layers,
    actions: ["reserve", "claim", "refund"],
  },
  debtor: {
    name: "Debtor",
    title: "My credit",
    metric: "Available BRL balance",
    Icon: Wallet,
    actions: ["accept", "claim"],
  },
  "ccb-issuer": {
    name: "CCB Issuer",
    title: "CCB issuance",
    metric: "Recent issuer transactions",
    Icon: FileText,
    actions: [],
  },
  "brl-issuer": {
    name: "BRL Issuer",
    title: "BRL treasury",
    metric: "BRL in circulation",
    Icon: Banknote,
    actions: [],
  },
};
const steps = {
  "await-reserve": "Awaiting reserve",
  verify: "Reserve received",
  "await-offer": "Awaiting offer",
  accept: "Offer received",
  "offer-prepared": "Awaiting acceptance",
  settle: "Acceptance received",
  "deliver-claims": "Settlement confirmed",
  reserve: "Ready for funding",
  "reserve-published": "Awaiting delivery",
  "consent-saved": "Awaiting delivery",
  "await-claim": "Awaiting delivery",
  claim: "Ready to claim",
  refund: "Ready to refund",
  refunded: "Refunded",
  "terms-differ": "Offer terms differ",
  done: "Complete",
  expired: "Expired",
};
const commands = {
  verify: "Verify reserve and send offer",
  settle: "Settle loan",
  "deliver-claims": "Deliver claims",
  reserve: "Fund reserve",
  accept: "Accept offer",
  refund: "Refund BRL",
};
const retries = {
  "reserve-published": ["reserve", "Resend reserve"],
  "offer-prepared": ["verify", "Resend offer"],
  "consent-saved": ["accept", "Resend consent"],
};
// Agreements a participant can act on come first, then those still under way, then the
// finished ones.
const finished = new Set(["done", "refunded", "expired"]);
function order(loans, role) {
  const rank = (loan) => (actionable(loan, role) ? 0 : finished.has(loan.step) ? 2 : 1);
  return [...loans].sort((one, other) => rank(one) - rank(other));
}
function actionable({ step }, role) {
  const [command] = retries[step] ?? [step];
  return roles[role].actions.includes(command);
}
// Amounts and block numbers in one locale, so that a page does not mix "1.000,00" and "1,000".
const quantity = new Intl.NumberFormat("en-US");
const moneyFormat = new Intl.NumberFormat("en-US", { style: "currency", currency: "BRL" });
function money(units) {
  // BRL has six base-unit decimals. Keep their full precision for fractional-cent agreements.
  const value = BigInt(units);
  if (value < 0n) return "−" + money(-value);
  const cents = (value % 1_000_000n).toString().padStart(6, "0").replace(/0+$/, "").padEnd(2, "0");
  return moneyFormat
    .formatToParts(value / 1_000_000n)
    .map((part) => (part.type === "fraction" ? cents : part.value))
    .join("");
}
function short(id) {
  return id.length > 18 ? id.slice(0, 9) + "…" + id.slice(-6) : id;
}

function Fact({ label, children }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}
// What each receipt of a participant records.
const receipts = {
  settlement: "Settled",
  "fidc-claim": "CCB claimed",
  "borrower-claim": "BRL payment claimed",
  refund: "BRL refunded",
};
function Receipt({ value }) {
  // Reserve receipts contain a note ID. The other receipts identify a confirmed transaction.
  const match = value.match(/^(settlement|fidc-claim|borrower-claim|refund) (0x[0-9a-f]{64}) block (\d+)$/i);
  if (match) {
    const [, operation, transaction, block] = match;
    return (
      <>
        {receipts[operation.toLowerCase()]} in transaction{" "}
        <TransactionLink value={transaction} label={<code className="identifier">{short(transaction)}</code>} />, block{" "}
        {quantity.format(Number(block))}
      </>
    );
  }
  const reserve = value.match(/^reserve (0x[0-9a-f]+) block (\d+)/i);
  if (reserve) {
    return (
      <>
        Reserve note <code className="identifier">{short(reserve[1])}</code> published in block{" "}
        {quantity.format(Number(reserve[2]))}
      </>
    );
  }
  return value;
}

function Agreement({ loan, role, submit }) {
  const { id, step } = loan;
  const [command, retryLabel] = retries[step] ?? [step];
  const canAct = actionable(loan, role);
  const claimLabel = role === "fidc" ? "Claim CCB" : "Claim BRL payment";
  const label = retryLabel ?? (command === "claim" ? claimLabel : commands[command]);
  return (
    <article className="record">
      <div className="record-top">
        <div className="record-name">
          <span className="tile">
            <FileText size={20} />
          </span>
          <div>
            <h3>CCB agreement</h3>
            <code>{short(id)}</code>
          </div>
        </div>
        <span className={"pill " + (canAct ? "ready" : "")}>{steps[step] ?? "In progress"}</span>
      </div>
      <div className="record-main">
        <div>
          <span className="caption">Principal</span>
          <strong>{money(loan.principal)}</strong>
        </div>
        {loan.maturity && (
          <div>
            <span className="caption">Maturity</span>
            <b>
              {new Date(loan.maturity * 1000).toLocaleDateString("en-GB", {
                day: "numeric",
                month: "short",
                year: "numeric",
                timeZone: "UTC",
              })}
            </b>
          </div>
        )}
        {role === "fidc" && (
          <div>
            <span className="caption">Refund from block</span>
            <b>{quantity.format(loan.refundBlock)}</b>
          </div>
        )}
      </div>
      <details>
        <summary>
          Agreement details <ChevronDown size={15} />
        </summary>
        <dl className="details">
          <Fact label="CCB identifier">
            <code className="identifier">{id}</code>
          </Fact>
          <Fact label="CCB issuer">
            <AccountLink value={loan.issuer} />
          </Fact>
          {loan.fund && (
            <Fact label="FIDC account">
              <AccountLink value={loan.fund} />
            </Fact>
          )}
          {loan.debtor && (
            <Fact label="Debtor account">
              <AccountLink value={loan.debtor} />
            </Fact>
          )}
          {loan.originator && (
            <Fact label="SCD account">
              <AccountLink value={loan.originator} />
            </Fact>
          )}
          {loan.installment && <Fact label="Single installment">{money(loan.installment)}</Fact>}
          {loan.acceptBefore != null && (
            <Fact label="Accept before block">{quantity.format(loan.acceptBefore)}</Fact>
          )}
          {loan.receipt && <Fact label="Latest receipt"><Receipt value={loan.receipt} /></Fact>}
        </dl>
      </details>
      <Operation submit={submit} id={id} command={command} label={canAct ? label : null} />
    </article>
  );
}

// The BRL issuer's own view. Its decryption key opens the private BRL notes, so it sees the
// sender, amount and spender of each note and a balance per account. No other app shows this.
function Tracking({ tracking }) {
  const { balances, notes } = tracking;
  return (
    <>
      <section aria-label="Holders">
        <div className="section-heading">
          <h2>Holders</h2>
        </div>
        {!balances.length ? (
          <div className="empty">
            <span className="tile">
              <Wallet size={21} />
            </span>
            <div>
              <h3>No account holds BRL yet</h3>
            </div>
          </div>
        ) : (
          <div className="activity">
            {balances.map((holder) => (
              <div className="activity-row" key={holder.account}>
                <span className="tile">
                  <Wallet size={18} />
                </span>
                <div>
                  <h3>{money(holder.balance)}</h3>
                  <AccountLink value={holder.account} />
                </div>
              </div>
            ))}
          </div>
        )}
      </section>
      <section aria-label="BRL notes">
        <div className="section-heading">
          <h2>BRL notes</h2>
        </div>
        {!notes.length ? (
          <div className="empty">
            <span className="tile">
              <Banknote size={21} />
            </span>
            <div>
              <h3>No BRL notes yet</h3>
            </div>
          </div>
        ) : (
          <div className="activity">
            {notes.map((note) => (
              <div className="activity-row" key={note.id}>
                <span className="tile">
                  {note.minted ? <Banknote size={18} /> : <ArrowDownLeft size={18} />}
                </span>
                <div>
                  <h3>
                    {money(note.amount)} {note.minted ? "issued" : "sent"}
                  </h3>
                  <span>
                    <AccountLink value={note.sender} label={<code className="identifier">{short(note.sender)}</code>} /> →{" "}
                    {note.spentBy ? (
                      <AccountLink value={note.spentBy} label={<code className="identifier">{short(note.spentBy)}</code>} />
                    ) : (
                      "not yet claimed"
                    )}
                  </span>
                </div>
                <span className="block">
                  {note.spentBy ? (
                    <TransactionLink value={note.transaction} label={`Claimed in block ${quantity.format(note.spentBlock)}`} />
                  ) : `Open since block ${quantity.format(note.block)}`}
                </span>
              </div>
            ))}
          </div>
        )}
      </section>
    </>
  );
}

export default async function Desk({ role }) {
  const { name, title, metric, Icon, actions } = roles[role];
  const issuer = actions.length === 0;
  let data, error;
  try {
    const result = await (await participantApi("/dashboard")).json();
    if (result.role !== role) throw new Error("This app is connected to a different participant.");
    data = result;
  } catch (cause) {
    error = cause.message;
  }

  async function submit(_, form) {
    "use server";
    const id = form.get("loan"),
      command = form.get("command");
    if (typeof id !== "string" || !/^0x[0-9a-f]{64}$/i.test(id) || !roles[role].actions.includes(command)) {
      return { ok: false, message: "Unknown participant operation." };
    }
    try {
      await participantApi(`/loans/${id}/${command}`, "POST");
    } catch (cause) {
      return { ok: false, message: sentence(cause.message) };
    }
    revalidatePath("/");
    return { ok: true, message: "Confirmed by your participant API." };
  }

  const records = data && (issuer ? data.transactions : data.loans);
  let amount = "—";
  if (data) {
    if (role === "scd") amount = money(data.loans.reduce((sum, loan) => sum + BigInt(loan.principal), 0n));
    else if (role === "ccb-issuer") amount = quantity.format(records.length);
    else amount = money(data.balance);
  }
  return (
    <>
      <header>
        <div className="bar">
          <Brand />
          <span className="divider" />
          <span className="participant">{name}</span>
          <span className={"connection " + (data ? "online" : "")}>
            <i />
            {data ? "Connected" : "Disconnected"}
          </span>
        </div>
      </header>
      <main>
        <div className="page-heading">
          <h1>{title}</h1>
          <Refresh />
        </div>
        {error && (
          <div className="notice" role="alert">
            <CircleAlert size={17} />
            {sentence(error)}
          </div>
        )}
        <section className="overview" aria-label="Account overview">
          <div className="hero">
            <span className="engraving" aria-hidden="true" />
            <div className="hero-content">
              <div className="hero-label">
                <Icon size={18} />
                {metric}
              </div>
              <div className="amount">{amount}</div>
              <div className="hero-foot">
                {data
                  ? issuer
                    ? `Activity from block ${quantity.format(data.fromBlock)}`
                    : `${records.length} registered agreement${records.length === 1 ? "" : "s"}`
                  : "Awaiting account data"}
              </div>
            </div>
          </div>
          <div className="account">
            <h2>
              <Building2 size={17} />
              {issuer ? "Issuer details" : "Account details"}
            </h2>
            <dl>
              <Fact label="Account ID">{data ? <AccountLink value={data.account} /> : "—"}</Fact>
              <Fact label="Confirmed block">{data ? quantity.format(data.block) : "—"}</Fact>
              {data?.maxSupply && <Fact label="Supply limit">{money(data.maxSupply)}</Fact>}
              {data?.tracking && (
                <>
                  <Fact label="Held by accounts">
                    {money(BigInt(data.tracking.circulating) - BigInt(data.tracking.openAmount))}
                  </Fact>
                  <Fact label="In unclaimed notes">{money(data.tracking.openAmount)}</Fact>
                  <Fact label="Tracked notes match supply">
                    {data.tracking.supplyMatches && !data.tracking.unread.length ? "Yes" : "No"}
                  </Fact>
                </>
              )}
            </dl>
          </div>
        </section>
        {data?.tracking && <Tracking tracking={data.tracking} />}
        <section aria-label={issuer ? "Issuer activity" : "Agreements"}>
          <div className="section-heading">
            <h2>{issuer ? "Issuer activity" : "Agreements"}</h2>
          </div>
          {!records?.length ? (
            <div className="empty">
              <span className="tile">{issuer ? <Activity size={21} /> : <FileText size={21} />}</span>
              <div>
                <h3>
                  {error ? "Data unavailable" : issuer ? "No recent transactions" : "No agreements yet"}
                </h3>
                {error && <p>Refresh when the participant API is available.</p>}
              </div>
            </div>
          ) : issuer ? (
            <div className="activity">
              {records.map((tx) => (
                <div className="activity-row" key={tx.id}>
                  <span className="tile">
                    <ArrowDownLeft size={18} />
                  </span>
                  <div>
                    <h3>Issuer transaction</h3>
                    <TransactionLink value={tx.id} />
                  </div>
                  <span className="block">Block {quantity.format(tx.block)}</span>
                </div>
              ))}
            </div>
          ) : (
            <div className="records">
              {order(records, role).map((loan) => (
                <Agreement key={loan.id} loan={loan} role={role} submit={submit} />
              ))}
            </div>
          )}
        </section>
      </main>
    </>
  );
}
