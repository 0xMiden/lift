import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const [role, borrower, source] = process.argv.slice(2);
const data = JSON.parse(readFileSync(0, "utf8"));
assert.match(borrower, /^0x[0-9a-f]{30}$/i);
const hidden = borrower.slice(2).toLowerCase();
function privateOffer(value) {
  assert.ok(!JSON.stringify(value).toLowerCase().includes(hidden), `${role} exposes the borrower in ${source}`);
}

if (source === "saved") {
  for (const loan of data.party) {
    const { repayment, ...offer } = loan;
    privateOffer(offer);
    if (repayment) assert.equal(repayment.sender.toLowerCase().replace(/^0x/, ""), hidden);
  }
} else if (source === "api") {
  const loans = data.roles[role].loans;
  for (const loan of loans) {
    assert.ok(!("borrower" in loan) && !("accepted" in loan));
    if (loan.repaymentSender) {
      assert.equal(loan.repaymentSeen, true);
      assert.equal(loan.repaymentSender, borrower);
    }
  }
  const publicState = JSON.stringify(data, function (key, value) {
    if (key === "repaymentSender" && this.repaymentSeen) return undefined;
    if (key === "sender" && this.script === "SWAP" && loans.some((l) => l.repaymentSender === value)) return undefined;
    return value;
  });
  privateOffer(publicState);
} else {
  assert.equal(source, "contacts");
  privateOffer(data);
}
