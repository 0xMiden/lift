import { Lock } from "lucide-react";
import { AccountLink, TransactionLink } from "./midenscan";
import { PastStep, Playback } from "./playback";

// The transactions behind each step, for the advanced view: one card per record a backend
// reports (`TxRecord` in crates/ccb-runner/src/credit/record.rs). A card reads from left to
// right: the notes the transaction consumed and the account before it, the transaction, the
// notes it created and the account after it.
//
// A record holds only what the desk's backend has. Where it says so (`known` on a note,
// `details` on an account), the card says "unknown to this desk" and shows nothing made up.
//
// A transaction's ID and its account link to Midenscan (./midenscan), as the rest of the
// advanced view does. A note does not: the explorer has no page to link a private note to.
//
// The cards are complete as they stand. Their animation is CSS only (ui/views.css) and plays
// inside an element with the class `tx-play`, which ./playback sets.

const quantity = new Intl.NumberFormat("en-US");
// How long ago a step may have finished for its cards to play by themselves.
const FRESH_SECONDS = 20;
// How many earlier steps a desk lists under the latest.
const EARLIER = 12;
// A group with more cards than this, such as the provisioning, is listed without animation.
const ANIMATED = 2;

function short(id) {
  return id && id.length > 16 ? id.slice(0, 8) + "…" + id.slice(-4) : id;
}
const UNKNOWN = "unknown to this desk";

function assetText(asset) {
  if (asset.asset === "nft") return "bond (NFT)";
  const amount = asset.amount == null ? "" : quantity.format(BigInt(asset.amount)) + " ";
  return amount + (asset.asset === "fee" ? "fee asset" : "stablecoins");
}
function assetsText(note) {
  if (!note.assets) return `contents ${UNKNOWN}`;
  return note.assets.length ? note.assets.map(assetText).join(" + ") : "no asset";
}
function noteSentence(note) {
  if (note.known === "nullifier") return `a private note ${UNKNOWN}`;
  const kind = note.fee ? "the fee note" : `a ${note.noteType ?? ""} ${note.script ?? ""} note`.replace(/\s+/g, " ");
  return `${kind} with ${assetsText(note)}`;
}

function Row({ label, children }) {
  return (
    <div>
      <dt>{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}

// One note. `side` is `in` or `out`. `linked` marks the note that one card of a step created
// and the next consumed.
function NoteChip({ note, side, index, linked }) {
  const only = note.known === "nullifier";
  const script = note.script ?? (note.known === "full" ? "custom script" : null);
  const sealed = (note.attachments ?? []).length > 0 && note.noteType === "private";
  const classes = ["tx-note", side === "in" ? "consumed" : "", note.fee ? "fee" : "", linked ? "linked" : ""];
  return (
    <details className={classes.filter(Boolean).join(" ")} style={{ "--i": index }}>
      <summary>
        {note.fee ? <span className="tx-badge fee">fee</span> : script && <span className="tx-badge">{script}</span>}
        {note.known === "partial" && <span className="tx-badge unknown">script {UNKNOWN}</span>}
        {note.network && <span className="tx-badge network">for the network</span>}
        {note.noteType && <span className={"tx-badge " + note.noteType}>{note.noteType}</span>}
        <span className="tx-what">{only ? `Private note, ${UNKNOWN}` : assetsText(note)}</span>
        {sealed && (
          <span className="tx-sealed" title="Carries an encrypted attachment">
            <Lock size={11} /> encrypted attachment
          </span>
        )}
        {note.derived && <span className="tx-badge unknown">derived by this desk</span>}
        {note.id && <code>{short(note.id)}</code>}
      </summary>
      <dl className="tx-facts">
        {note.derived && <Row label="Known because">This desk derives the note itself. The block shows only its header.</Row>}
        {note.known === "header" && (
          <Row label="Contents">
            {note.noteType === "public"
              ? `Script, recipient and assets are ${UNKNOWN}: the note was consumed in the block that created it, which then holds only what the transaction's header says of it.`
              : `Script, recipient and assets are ${UNKNOWN}: the block holds a private note's header only.`}
          </Row>
        )}
        {note.known === "partial" && <Row label="Script">The recipient's script is {UNKNOWN}: this desk paid a recipient it was given as a digest.</Row>}
        {only && <Row label="Note">Its ID, sender and contents are {UNKNOWN}: a block shows the nullifier of a consumed private note and nothing else.</Row>}
        {note.id && <Row label="Note ID"><code>{note.id}</code></Row>}
        {note.nullifier && <Row label="Nullifier"><code>{note.nullifier}</code></Row>}
        {note.sender && <Row label="Sender"><code>{note.sender}</code></Row>}
        {note.recipientDigest && <Row label="Recipient digest"><code>{note.recipientDigest}</code></Row>}
        {note.scriptRoot && <Row label="Script root"><code>{note.scriptRoot}</code></Row>}
        {note.tag != null && <Row label="Tag">{note.tag}</Row>}
        {note.createdBlock != null && <Row label="Created in block">{quantity.format(note.createdBlock)}</Row>}
        {(note.assets ?? []).map((asset) => (
          <Row key={asset.faucet + (asset.value ?? "")} label={asset.asset === "nft" ? "Bond from faucet" : asset.asset === "fee" ? "Fee asset of faucet" : "Token of faucet"}>
            <code>{asset.faucet}</code>
          </Row>
        ))}
        {(note.attachments ?? []).map((attachment, at) => (
          <Row key={at} label={`Attachment, scheme ${attachment.scheme}`}>
            {attachment.words ? `${attachment.words.length} word(s)` : `content ${UNKNOWN}`}
          </Row>
        ))}
      </dl>
    </details>
  );
}

function vaultLine(change, after) {
  const name = change.asset === "nft" ? "bond (NFT)" : change.asset === "fee" ? "fee asset" : "stablecoins";
  const value = after ? change.after : change.before;
  if (change.asset === "nft") return `${name}: ${value == null ? "not held" : "held"}`;
  const amount = BigInt(value ?? 0);
  if (!after) return `${name}: ${quantity.format(amount)}`;
  const delta = amount - BigInt(change.before ?? 0);
  return `${name}: ${quantity.format(amount)} (${delta >= 0n ? "+" : "−"}${quantity.format(delta < 0n ? -delta : delta)})`;
}

// The account before or after the transaction.
function AccountBox({ account, after, index, rejected }) {
  const state = after ? account.after : account.before;
  const full = account.details === "full";
  return (
    <div className="tx-account" style={{ "--i": index }}>
      <span className="tx-caption">
        {account.public ? "Public" : "Private"} account {after ? "after" : "before"}
        {!after && account.new ? " (new)" : ""}
      </span>
      {/* the transaction's own account, which is this desk's or a faucet: never another party's */}
      <AccountLink value={account.id} label={<code title={account.id}>{short(account.id)}</code>} />
      {state ? (
        <>
          <span>
            commitment <code title={state.commitment}>{short(state.commitment)}</code>
          </span>
          {state.nonce != null && <span>nonce {quantity.format(state.nonce)}</span>}
        </>
      ) : (
        <span>{rejected ? "unchanged" : `state ${UNKNOWN}`}</span>
      )}
      {full && account.vault ? (
        account.vault.map((change) => <span key={change.asset + change.faucet + (change.before ?? "")}>{vaultLine(change, after)}</span>)
      ) : !rejected || !full ? (
        <span className="tx-unknown">
          {full ? `vault changes ${UNKNOWN}` : `nonce and vault ${UNKNOWN}: the block holds commitments only`}
        </span>
      ) : null}
    </div>
  );
}

function Arrow({ second }) {
  return (
    <svg className={"tx-arrow" + (second ? " second" : "")} viewBox="0 0 40 16" aria-hidden="true">
      <path d="M1 8 H36 M30 3 L37 8 L30 13" pathLength="1" />
    </svg>
  );
}

// The steps whose single transaction both consumes notes and creates the notes that settle the
// other side: SCD's issuance, the purchase of a bond and the collection of a repayment. Only
// these are marked as atomic. Every other transaction moves one side only.
const ATOMIC_ACTIONS = new Set(["issue-bond", "buy-bond", "accept-repayment"]);
const actionOf = (step) => (step?.code ?? "").split(".")[0];
export const isAtomic = (record) => record.kind === "own" && ATOMIC_ACTIONS.has(record.action);

function summaryOf(record, omission) {
  const account = `${record.account.public ? "public" : "private"} account ${short(record.account.id)}`;
  const list = (notes) => (notes.length ? notes.map(noteSentence).join("; ") : "no note");
  if (record.kind === "rejected") {
    if (omission) return `Rejected transaction of ${account}. ${omission} Reason: ${record.rejection}. Nothing was submitted.`;
    return `Rejected transaction of ${account}: it would have consumed ${list(record.inputs)}. Reason: ${record.rejection}. Nothing was submitted.`;
  }
  const who = record.kind === "network" ? "executed by the network" : "executed by this party";
  return `Transaction ${short(record.id)} in block ${record.block}, ${who}, on ${account}. Consumed: ${list(record.inputs)}. Created: ${list(record.outputs)}.${isAtomic(record) ? " Atomic: all of it happened, or none." : ""}`;
}

// One transaction. `at` is its place in its step, which delays its animation, and `linked` the
// IDs of the notes it shares with a neighbour.
export function TxCard({ record, at = 0, linked = new Set() }) {
  const rejected = record.kind === "rejected";
  const omission = rejected && record.omittedInputs > 0
    ? `${quantity.format(record.omittedInputs)} input notes omitted because the request exceeded the transaction input limit.`
    : null;
  const proof = record.proof;
  const atomic = isAtomic(record);
  const classes = ["tx-card", record.kind];
  return (
    <article className={classes.join(" ")} style={{ "--tx-start": `${at * 2.4}s` }} data-step={record.step} data-kind={record.kind}>
      <p className="sr-only">{summaryOf(record, omission)}</p>
      {atomic && (
        <svg className="tx-frame" aria-hidden="true" preserveAspectRatio="none">
          <rect x="1" y="1" rx="12" pathLength="1" />
        </svg>
      )}
      <div className="tx-side tx-consumed">
        <h4>Consumed</h4>
        {record.inputs.map((note, index) => (
          <NoteChip key={note.nullifier ?? note.id ?? index} note={note} side="in" index={index} linked={linked.has(note.id)} />
        ))}
        {!record.inputs.length && <span className="tx-none">{omission ?? "No note"}</span>}
        <AccountBox account={record.account} index={record.inputs.length} rejected={rejected} />
      </div>
      <Arrow />
      <div className="tx-centre">
        <span className="tx-kind">
          {rejected ? "Rejected" : record.kind === "network" ? "Executed by the network" : "Transaction"}
        </span>
        {record.id && <TransactionLink value={record.id} label={<code title={record.id}>{short(record.id)}</code>} />}
        {rejected ? (
          <>
            <span className="tx-reason">{record.rejection}</span>
            <span>Nothing was submitted</span>
          </>
        ) : (
          <>
            <span>Block {quantity.format(record.block)}</span>
            {proof?.local && <span>{proof.millis == null ? "Proved on this desk" : `Proved on this desk in ${(proof.millis / 1000).toFixed(1)} s`}</span>}
            {!proof && record.kind === "network" && <span>Proved by the network</span>}
            {atomic && <span className="tx-atomic">atomic</span>}
          </>
        )}
      </div>
      <Arrow second />
      <div className="tx-side tx-created">
        <h4>Created</h4>
        {rejected ? (
          <span className="tx-none">Nothing: no note, and the account is unchanged</span>
        ) : (
          <>
            {record.outputs.map((note, index) => (
              <NoteChip key={note.id ?? index} note={note} side="out" index={index} linked={linked.has(note.id)} />
            ))}
            {!record.outputs.length && <span className="tx-none">No note</span>}
            <AccountBox account={record.account} after index={record.outputs.length} />
          </>
        )}
      </div>
    </article>
  );
}

// What a step consisted of, from its `shape`.
function shapeBadge(step) {
  const shape = step?.shape;
  const count = shape?.transactions;
  if (count == null) return [null, ""];
  if (count === 0 && shape?.rejected) return ["Rejected · nothing was submitted", "warn"];
  if (count === 0) {
    const messages = shape?.messages ?? 0;
    return [messages ? `No transaction · ${messages} message${messages === 1 ? "" : "s"}` : "No transaction", ""];
  }
  if (count === 1) {
    if (shape.kinds?.[0] === "network") return ["1 transaction · executed by the network", "ready"];
    return [ATOMIC_ACTIONS.has(actionOf(step)) ? "1 transaction · atomic" : "1 transaction", "ready"];
  }
  if (count === 2 && shape.second === "network") {
    return ["2 transactions · the second is executed by the network", "sealed"];
  }
  return [`${count} transactions`, "sealed"];
}

// A finished step with its transactions, oldest first.
function StepGroup({ step, records, actor }) {
  const [badge, tone] = shapeBadge(step);
  const animated = records.length <= ANIMATED;
  return (
    <div className="tx-group" data-step={step.id} data-code={step.code}>
      <div className="tx-group-top">
        <h3>
          {actor ? `${actor}: ` : ""}
          {step.label}
        </h3>
        {badge && <span className={"pill tx-shape " + tone}>{badge}</span>}
      </div>
      {records.map((record, at) => {
        const next = records[at + 1];
        const previous = records[at - 1];
        const shared = (one, other) =>
          one && other ? one.outputs.map((note) => note.id).filter((id) => id && other.inputs.some((input) => input.id === id)) : [];
        const passed = shared(record, next);
        const linked = new Set([...passed, ...shared(previous, record)]);
        return (
          <div key={record.id ?? `${record.step}-${record.seq}`}>
            <TxCard record={record} at={animated ? at : 0} linked={linked} />
            {next && (
              <div className="tx-connector" style={{ "--tx-start": `${animated ? (at + 1) * 2.4 : 0}s` }}>
                <svg viewBox="0 0 16 30" aria-hidden="true">
                  <path d="M8 1 V26 M3 20 L8 27 L13 20" pathLength="1" />
                </svg>
                {passed.length ? (
                  <span>
                    Note <code>{short(passed[0])}</code> is an output of the first transaction and the input of the second.
                    {next.kind === "network" && " The network executes the second when it picks the note up, so the two are not atomic."}
                  </span>
                ) : (
                  <span>A separate transaction follows.</span>
                )}
              </div>
            )}
          </div>
        );
      })}
      {!records.length && step.shape?.transactions === 0 && !step.shape?.rejected && (
        <p className="tx-none">
          {step.shape?.messages
            ? "This step put nothing on the chain. It produced outgoing messages for other desks."
            : "This step put nothing on the chain."}
        </p>
      )}
      {!records.length && step.shape?.transactions > 0 && (
        <p className="tx-none">The records of this step's transactions are no longer kept.</p>
      )}
    </div>
  );
}

// The latest step of this desk as cards, and the earlier ones collapsed. `steps` are the
// finished steps the desk may describe, oldest first, `records` the transaction records it
// may show. `actors` names the party of a step, where the desk shows several parties' steps.
export function Transactions({ steps, records, actors, title = "Transactions of the latest step" }) {
  const groups = [...steps]
    .reverse()
    .slice(0, EARLIER + 1)
    .map((step) => ({
      step,
      records: records.filter((record) => record.step === step.id).sort((one, other) => one.seq - other.seq || (one.block ?? 0) - (other.block ?? 0)),
    }));
  if (!groups.length) return null;
  const [latest, ...earlier] = groups;
  const fresh = Date.now() / 1000 - latest.step.finishedAt < FRESH_SECONDS;
  const actor = (step) => actors?.[step.role] ?? null;
  return (
    <section aria-label="Transactions" className="tx-section">
      <div className="section-heading">
        <h2>{title}</h2>
      </div>
      <Playback key={latest.step.id} play={fresh && latest.records.length <= ANIMATED}>
        <StepGroup step={latest.step} records={latest.records} actor={actor(latest.step)} />
      </Playback>
      {earlier.length > 0 && (
        <div className="tx-earlier">
          {earlier.map(({ step, records: of }) => (
            <PastStep
              key={step.id}
              summary={
                <>
                  {actor(step) ? `${actor(step)}: ` : ""}
                  {step.label} <span className={"pill " + shapeBadge(step)[1]}>{shapeBadge(step)[0]}</span>
                </>
              }
            >
              <StepGroup step={step} records={of} actor={actor(step)} />
            </PastStep>
          ))}
        </div>
      )}
    </section>
  );
}
