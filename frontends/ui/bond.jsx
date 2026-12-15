import { Lock, RotateCcw } from "lucide-react";
import { names } from "./parties";

export function BondDecision({ name, loan }) {
  if (!["freeze-bond", "unfreeze-bond", "seize-bond"].includes(name)) return null;
  const decision = (loan.bondOrders?.length ?? 0) + 1;
  return (
    <>
      <input type="hidden" name="decision" value={decision} />
      {name === "seize-bond" && <SeizureConsent key={decision} loan={loan} />}
    </>
  );
}

// The fund is fixed by the tracked holder, and checked again by SCD at submission.
function SeizureConsent({ loan }) {
  const target = { creditor: "investor", investor: "creditor" }[loan.bond?.role];
  return (
    <label className="seizure-consent">
      <input type="checkbox" name="target" value={target} required />
      <span>
        I confirm permanent seizure and delivery of the replacement CCB to <b>{names[target]}</b>.
        The original terms stay in force.
      </span>
    </label>
  );
}

export function BondNotice({ loan, role, advanced }) {
  const issuer = role === "originator";
  const borrower = role === "borrower";
  const paused = loan.bondFrozen && loan.statusCode === "bond-frozen";
  const recovering = loan.reclaimAt != null;
  let message;
  if (recovering) {
    message = <>Your payment is still set aside for the previous CCB. Recover it before paying the replacement.
      {advanced && <> Recovery starts at block {loan.reclaimAt}.</>}</>;
  } else if (paused) {
    if (issuer && (loan.bond?.pool || loan.bond?.state === "to-pool")) {
      message = "Seizure is unavailable while this CCB backs a pool loan. Unfreeze it to allow its return.";
    } else if (issuer && !["held", "offered"].includes(loan.bond?.state)) {
      message = "Unfreeze this CCB to let the fund receive it. SCD can only seize a CCB held or listed by a fund.";
    } else if (issuer && !loan.actions.includes("seize-bond")) {
      message = advanced && loan.seizeAfter
        ? `Waiting for earlier transfers to expire. SCD can check for seizure from block ${loan.seizeAfter}.`
        : "SCD will check any earlier transfers before making seizure available.";
    } else if (borrower && loan.repaymentPending) {
      message = "Your payment is still set aside. Wait for SCD to lift the freeze or issue a replacement.";
    } else {
      message = "This freeze pauses transfers and collection for this CCB only. The loan amount and interest stay the same.";
    }
  } else if (loan.bondGeneration > 0 && !["closed", "sold", "repaid"].includes(loan.stage)) {
    message = borrower
      ? "Your loan continues on the same terms. Any new payment will go to the holder of the replacement CCB."
      : "This replacement carries the original principal and interest. The previous CCB is permanently disabled.";
  } else {
    return null;
  }

  return (
    <div className={`bond-notice${paused || recovering ? " paused" : ""}`}>
      {paused ? <Lock size={16} aria-hidden /> : <RotateCcw size={16} aria-hidden />}
      <span>{message}</span>
    </div>
  );
}
