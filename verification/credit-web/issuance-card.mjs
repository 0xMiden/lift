import assert from "node:assert/strict";
import { setTimeout as wait } from "node:timers/promises";
import { proofWaitSeconds } from "./proof-wait.mjs";

export function readIssuanceCard(js) {
  return js(`(() => {
    const group = Array.from(document.querySelectorAll('.tx-group[data-code="issue-bond.confirmed"]'))
      .sort((a, b) => Number(b.dataset.step) - Number(a.dataset.step))[0];
    if (!group) return null;
    return {
      step: Number(group.dataset.step),
      label: group.querySelector('h3')?.textContent,
      cards: Array.from(group.querySelectorAll('.tx-card'), card => card.dataset.kind),
      inputs: Array.from(group.querySelectorAll('.tx-consumed .tx-note summary .tx-badge:first-child'), badge => badge.textContent),
      outputs: Array.from(group.querySelectorAll('.tx-created .tx-note:not(.fee)'), note => [
        note.querySelector('summary .tx-badge')?.textContent, note.querySelector('summary .private')?.textContent
      ])
    };
  })()`, true);
}

export async function verifyNewIssuanceCard(js, previous) {
  for (let attempt = 0; attempt < proofWaitSeconds; attempt++) {
    const card = await readIssuanceCard(js);
    if (card && card.step > (previous?.step ?? 0)) {
      assert.match(card.label, /Issue \(automatic\)/);
      assert.deepEqual(card.cards, ["own"], "SCD must sign a single issuance transaction");
      assert.deepEqual(card.inputs, ["MINT_ON_PAYMENT", "ESCROW"]);
      assert.deepEqual(card.outputs, [["P2ID", "private"], ["P2ID", "private"]]);
      return;
    }
    await wait(1000);
  }
  throw new Error("SCD did not show a new confirmed issuance transaction");
}
