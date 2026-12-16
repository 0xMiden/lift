// The network desk lists transactions newest first. Other actions may occur between the two.
export const issuanceAndReceipt = /Company A \(borrower\): takes the loan[\s\S]*SCD \(originator\): issues the bond and the principal/;
export const collectionAndBurn = /SCD \(originator\): burns the bond[\s\S]*FIDC 2 \(second fund\): accepts the repayment/;

export function readTimeline(js) {
  return js(`Array.from(document.querySelectorAll('[aria-label="Timeline"] .activity-row'), row => ({
    transaction: row.querySelector('a[href*="/tx/"]')?.textContent.trim(),
    label: row.querySelector("h3")?.innerText,
  })).filter(row => row.transaction)`, true);
}

export function timelineSince(rows, transaction) {
  const end = rows.findIndex(row => row.transaction === transaction);
  // A missing checkpoint means the page is still loading or the process changed.
  if (end < 0) return "";
  return rows.slice(0, end).map(row => row.label).join("\n");
}
