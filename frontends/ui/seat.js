import "server-only";
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { cookies, headers } from "next/headers";

// Who may use a desk that is reachable from outside the machine it runs on.
//
// With a desk password configured, a visitor signs in with a display name and the password.
// A desk has one seat: while it is taken, everybody else is told who holds it and gets nothing
// from the desk's backend. The seat is given up by leaving, or when its holder's page has not
// polled for a while. A second, presenter password takes any seat over. The network desk asks
// for the password and has no seat. Without a desk password the desk is open, as it is on a
// developer's loopback.
//
// The seat lives in this desk's server process: every desk is its own container, and a restart
// frees the seat.

const state = (globalThis.creditDeskSeat ??= { seats: {}, viewers: new Map(), failures: [] });

const TIMEOUT = Number(process.env.CREDIT_SEAT_TIMEOUT_SECONDS ?? 60) * 1000;
const VIEWER_TIMEOUT = 15 * 60 * 1000;
// A wrong password always costs this long, and only so many are looked at per minute.
const FAILURE_DELAY = 1200;
const FAILURES_PER_MINUTE = 10;
const REFUSED = "That password was not accepted.";

// A password from the environment, or from the file the environment names. It is never logged.
function secret(name) {
  if (process.env[name]) return process.env[name];
  const file = process.env[name + "_FILE"];
  if (!file) return null;
  try {
    return readFileSync(file, "utf8").trim() || null;
  } catch {
    return null;
  }
}
// Compare digests, so that neither the length nor the content of a password shows in timing.
function matches(given, expected) {
  const digest = (text) => createHash("sha256").update(String(text)).digest();
  const same = timingSafeEqual(digest(given), digest(expected ?? ""));
  return Boolean(expected) && same;
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export const locked = () => Boolean(secret("CREDIT_DESK_PASSWORD"));
const shared = (desk) => desk === "network";
// Desks on one host share its cookies, whatever their ports, so each desk names its own.
const cookieName = (desk) => `desk_session_${desk}`;

function expire() {
  const now = Date.now();
  for (const [desk, seat] of Object.entries(state.seats)) {
    if (now - seat.seen > TIMEOUT) delete state.seats[desk];
  }
  for (const [id, viewer] of state.viewers) {
    if (now - viewer.seen > VIEWER_TIMEOUT) state.viewers.delete(id);
  }
}

// The visitor's standing at this desk. `poll` marks the seat's holder as present: the desk's
// page calls it on every refresh.
//   open      no password is configured
//   seated    the visitor holds the seat, or is a signed-in viewer of the network desk
//   occupied  somebody else holds the seat
//   signin    the visitor has to sign in
export async function standing(desk, poll = false) {
  if (!locked()) return { mode: "open" };
  expire();
  const session = (await cookies()).get(cookieName(desk))?.value;
  if (shared(desk)) {
    const viewer = session && state.viewers.get(session);
    if (!viewer) return { mode: "signin" };
    if (poll) viewer.seen = Date.now();
    return { mode: "seated", name: viewer.name, shared: true };
  }
  const seat = state.seats[desk];
  if (!seat) return { mode: "signin" };
  if (session && matches(session, seat.id)) {
    if (poll) seat.seen = Date.now();
    return { mode: "seated", name: seat.name };
  }
  return { mode: "occupied", by: seat.name };
}

async function remember(desk, id) {
  const https = (await headers()).get("x-forwarded-proto") === "https";
  (await cookies()).set(cookieName(desk), id, { httpOnly: true, sameSite: "strict", secure: https, path: "/" });
}

// Sign in with a display name and the desk password, or the presenter password, which also
// takes a seat somebody else holds. A wrong password gets the same answer, after the same
// delay, whatever the state of the desk.
export async function signIn(desk, name, password) {
  if (!locked()) return { ok: true };
  const now = Date.now();
  state.failures = state.failures.filter((at) => now - at < 60_000);
  const throttled = state.failures.length >= FAILURES_PER_MINUTE;
  const presenter = matches(password, secret("CREDIT_PRESENTER_PASSWORD"));
  const member = matches(password, secret("CREDIT_DESK_PASSWORD"));
  if (throttled || !(presenter || member)) {
    state.failures.push(now);
    await sleep(FAILURE_DELAY);
    return { ok: false, message: REFUSED };
  }
  const shown = String(name ?? "")
    .replace(/[^\p{L}\p{N} .,'_-]/gu, "")
    .trim()
    .slice(0, 40);
  if (!shown) return { ok: false, message: "Enter a display name." };
  expire();
  const id = randomBytes(32).toString("hex");
  if (shared(desk)) {
    state.viewers.set(id, { name: shown, seen: now });
  } else {
    const held = state.seats[desk];
    if (held && !presenter) return { ok: false, message: `This desk is in use by ${held.name}.` };
    // a presenter's sign-in ends whatever session held the seat
    state.seats[desk] = { id, name: shown, seen: now };
  }
  await remember(desk, id);
  return { ok: true };
}

// Give the seat up. Only its holder can.
export async function leave(desk) {
  const jar = await cookies();
  const session = jar.get(cookieName(desk))?.value;
  if (session) {
    if (state.seats[desk] && matches(session, state.seats[desk].id)) delete state.seats[desk];
    state.viewers.delete(session);
    jar.delete(cookieName(desk));
  }
}
