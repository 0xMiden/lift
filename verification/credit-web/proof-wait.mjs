// Includes SDK execution, proving, confirmation and the receiving desk’s next sync.
export const proofWaitSeconds = Number(process.env.CREDIT_WALK_PROOF_SECONDS ?? 600);
if (!Number.isSafeInteger(proofWaitSeconds) || proofWaitSeconds <= 0) {
  throw new Error("CREDIT_WALK_PROOF_SECONDS must be a positive integer");
}
