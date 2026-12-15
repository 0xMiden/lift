import { Step } from "./controls";

// The stablecoin issuer's table of accounts, in both views (./business.jsx, ./credit.jsx).
//
// Each account is a group of two rows: its numbers, and under them the controls the issuer has
// over it, across the whole table. Side by side, the controls took most of the table's width
// and squeezed the names into a word per line. A group is an `activity-row`, so that a control
// is found by the row of the account it acts on.
//
// `rows` are the accounts with their amounts as BigInts, `totals` the ledger's totals or
// nothing, `name` renders an account's first cell, `balance` its balance, and `words` holds
// what the two views say differently: the columns' explanations and the line of payments to
// unnamed recipients.

const quantity = new Intl.NumberFormat("en-US");
const units = (amount) => (amount == null ? "—" : quantity.format(amount));
const COLUMNS = 6;

// The issuer's controls over one of the demo's accounts. While any step runs, the backend
// offers no action at all, so every control stays where it is and is disabled rather than
// taken away: the table does not change shape with each step. An account outside the demo
// has no controls.
function Controls({ row, submit }) {
  if (!row.role) return null;
  const can = (name) => row.actions.includes(name);
  const toggle = row.blocked ? { name: "unblock", label: "Unblock" } : { name: "block", label: "Block" };
  return (
    <tr className="row-controls">
      <td colSpan={COLUMNS}>
        {/* the buttons say what they do, and this says to whom */}
        <span className="sr-only">{row.name}: </span>
        <div className="row-actions">
          <Step
            submit={submit}
            name={toggle.name}
            label={toggle.label}
            buttons={[{ ...toggle, disabled: !can(toggle.name) }]}
            fields={{ target: row.role }}
            secondary
          />
          <Step
            submit={submit}
            fields={{ target: row.role }}
            buttons={[
              { name: "freeze", label: "Freeze", disabled: !can("freeze") },
              { name: "unfreeze", label: "Unfreeze", disabled: !can("unfreeze") },
            ]}
            secondary
          >
            <input type="number" name="amount" min="1" defaultValue="1" aria-label={`Amount to freeze or unfreeze for ${row.name}`} required />
          </Step>
          <Step
            submit={submit}
            name="confiscate"
            label="Confiscate"
            buttons={[{ name: "confiscate", label: "Confiscate", disabled: !can("confiscate") }]}
            fields={{ target: row.role }}
            secondary
          >
            <input type="number" name="amount" min="1" defaultValue="300" aria-label={`Amount to confiscate from ${row.name}`} required />
          </Step>
        </div>
      </td>
    </tr>
  );
}

export function AccountsTable({ rows, totals, submit, name, balance, words }) {
  return (
    <div className="activity ledger">
      <table>
        <thead>
          <tr>
            <th>Account</th>
            <th className="number" title={words.balance}>Balance</th>
            <th className="number" title={words.inTransit}>In transit to it</th>
            <th className="number" title={words.frozen}>Frozen</th>
            <th className="number" title={words.confiscated}>Confiscated</th>
            <th className="number" title={words.available}>Available</th>
          </tr>
        </thead>
        {rows.map((row) => (
          <tbody className="activity-row" key={row.account}>
            <tr>
              <td>{name(row)}</td>
              <td className="number">{balance(row)}</td>
              <td className="number">{units(row.inTransit)}</td>
              <td className="number">{units(row.frozen)}</td>
              <td className="number">{units(row.confiscated)}</td>
              <td className="number">{units(row.available)}</td>
            </tr>
            <Controls row={row} submit={submit} />
          </tbody>
        ))}
        {totals && (
          <tfoot>
            {totals.inTransitUnnamed > 0n && (
              <tr>
                <td>{words.unnamed}</td>
                <td className="number" />
                <td className="number">{units(totals.inTransitUnnamed)}</td>
                <td className="number" />
                <td className="number" />
                <td className="number" />
              </tr>
            )}
            {/* the totals are of what the accounts hold, which is what the line under the table adds up */}
            <tr>
              <td>
                <b>Total</b>
              </td>
              <td className="number">{units(totals.held)}</td>
              <td className="number">{units(totals.inTransit)}</td>
              <td className="number">{units(rows.reduce((sum, row) => sum + row.frozen, 0n))}</td>
              <td className="number">{units(totals.confiscated)}</td>
              <td className="number" />
            </tr>
          </tfoot>
        )}
      </table>
    </div>
  );
}
