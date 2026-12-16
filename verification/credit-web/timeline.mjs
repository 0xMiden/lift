// The network desk lists transactions newest first. Other actions of the same loan may occur
// between the two.
export const issuanceAndReceipt = /Company A \(borrower\): takes the loan[\s\S]*SCD \(originator\): issues the bond and the principal/;
export const collectionAndBurn = /SCD \(originator\): burns the bond[\s\S]*FIDC 2 \(second fund\): accepts the repayment/;

export function readTimeline(js) {
  return js(`Array.from(document.querySelectorAll('[aria-label="Timeline"] .activity-row'), row => ({
    transaction: row.querySelector('a[href*="/tx/"]')?.textContent.trim(),
    label: row.querySelector("h3")?.innerText,
    loan: row.getAttribute("data-loan") ?? undefined,
  })).filter(row => row.transaction)`, true);
}

// The labels of one loan's transactions after a checkpoint. Another loan can issue or
// collect in the same period, and its events must not complete this loan's pair.
export function timelineSince(rows, transaction, loan) {
  const end = rows.findIndex(row => row.transaction === transaction);
  // A missing checkpoint means the page is still loading or the process changed.
  if (end < 0) return "";
  return rows.slice(0, end).filter(row => row.loan === loan).map(row => row.label).join("\n");
}
