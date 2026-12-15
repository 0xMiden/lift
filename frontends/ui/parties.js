// The parties of the credit demo as a person reads them, and each desk's colour. This is the
// one place for both. The backends use the same names in what they report
// (`Role::label` in crates/ccb-runner/src/credit/web/messages.rs).
//
// A name is "who it stands for in the CCB flow (its role here)". The identifiers in URLs,
// hostnames, the API and the scripts stay as they are: originator, creditor (desk `fund`),
// investor, borrower, authority, holder, recovery, network. The lending pool (`pool`) is no role:
// it is an account without an operator, with a read-only desk.
export const names = {
  originator: "SCD (originator)",
  creditor: "FIDC 1 (first fund)",
  investor: "FIDC 2 (second fund)",
  borrower: "Company A (borrower)",
  authority: "Stablecoin issuer (token authority)",
  holder: "Company B (account holder)",
  recovery: "Recovery account (forced transfer)",
  pool: "Lending pool",
  network: "Network (observer)",
  system: "Demo",
};

// One accent per desk, far enough apart in hue to tell nine windows apart at a glance.
// `accent` carries white text (buttons, the desk's name) and is text on white itself: each is
// at least 5.5:1 against white. `deep` and `mid` are the hero panel's gradient, `tint` the
// light background of icons, `rule` the hero's engraving and the focus ring.
export const palette = {
  originator: { accent: "#11624e", deep: "#103e34", mid: "#185b49", tint: "#e9f3ec", rule: "#7daf93" },
  fund: { accent: "#1c4f9c", deep: "#12305f", mid: "#235aaa", tint: "#e8eff9", rule: "#86a7dc" },
  investor: { accent: "#5d3a9e", deep: "#392267", mid: "#6a46ad", tint: "#efeaf8", rule: "#ab93d8" },
  borrower: { accent: "#9c4410", deep: "#632a08", mid: "#ab5116", tint: "#f9ede4", rule: "#dba377" },
  authority: { accent: "#a3201d", deep: "#661210", mid: "#b22d28", tint: "#fae9e8", rule: "#df9390" },
  holder: { accent: "#96226f", deep: "#5d1344", mid: "#a52e7d", tint: "#f8e8f2", rule: "#d68fbd" },
  recovery: { accent: "#6a5f0c", deep: "#433c06", mid: "#786c12", tint: "#f4f1dd", rule: "#c0b56a" },
  pool: { accent: "#0a6b7c", deep: "#06414c", mid: "#0f7c8f", tint: "#e4f2f4", rule: "#7fb9c3" },
  network: { accent: "#3d4b5e", deep: "#252e3b", mid: "#4a596e", tint: "#eaedf1", rule: "#9aa7b8" },
};

// The desk's colours as the CSS variables the stylesheet reads.
export function accent(desk) {
  const colours = palette[desk] ?? palette.originator;
  return {
    "--green": colours.accent,
    "--accent-deep": colours.deep,
    "--accent-mid": colours.mid,
    "--accent-tint": colours.tint,
    "--accent-rule": colours.rule,
  };
}

// A browser tab's icon in the desk's colour, with the first letter of its party.
export function tabIcon(desk, name) {
  const colours = palette[desk];
  if (!colours) return null;
  const letter = (name ?? "").trim().charAt(0).toUpperCase();
  const svg =
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><rect width="32" height="32" rx="7" fill="${colours.accent}"/>` +
    `<text x="16" y="23" font-family="Arial, sans-serif" font-size="19" font-weight="700" text-anchor="middle" fill="#fff">${letter}</text></svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}
