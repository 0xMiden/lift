// The words the business view of a credit desk never shows: the vocabulary of the ledger
// underneath. This is the one list. `business.mjs` reads every desk's text against it.
//
// "Block", "blocked" and "unblock" are what the stablecoin issuer does to an account, and they
// stay. What is banned is a block of the chain: a block number, "in block", "blocks".
export const banned = [
  ["note", /\bnotes?\b/i],
  ["on-chain or off-chain", /\b(on|off)-chain\b/i],
  ["chain", /\b(block)?chains?\b/i],
  ["a block of the chain", /\bblocks?\s+[0-9]|\b(in|at|of|per|every|each|new|latest|first|few|the) blocks?\b|\bblocks\s+(are|hold|read|with)\b|\bblock (number|height)\b|\bchain tip\b/i],
  ["faucet", /\bfaucets?\b/i],
  ["mint", /\b(re-?)?mint(s|ed|ing)?\b/i],
  ["burn", /\bburn(s|ed|ing)?\b/i],
  ["nullifier", /\bnullifiers?\b/i],
  ["commitment", /\bcommitments?\b/i],
  ["vault", /\bvaults?\b/i],
  ["NFT", /\bNFTs?\b/i],
  ["transaction", /\btransactions?\b/i],
  ["SWAP", /\bswaps?\b/i],
  ["P2ID", /\bP2IDE?\b/i],
  ["RECIPIENT", /\bRECIPIENT\b/],
  ["decrypt", /\bdecrypt(s|ed|ing|ion)?\b/i],
  ["proving", /\bprov(ed|ing)\b|\bproofs?\b/i],
  ["nonce", /\bnonces?\b/i],
  ["an identifier in hex", /0x[0-9a-f]{8}/i],
  ["synced at block", /synced at/i],
];

// The banned words in `text`, each with the text around it.
export function offences(text) {
  return banned.flatMap(([name, pattern]) => {
    const found = pattern.exec(text);
    return found ? [`${name}: "…${text.slice(Math.max(0, found.index - 40), found.index + found[0].length + 40).replace(/\s+/g, " ")}…"`] : [];
  });
}
