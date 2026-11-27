import "server-only";
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { cookies, headers } from "next/headers";

// Who may use a desk that is reachable from outside the machine it runs on.
//
// With a desk password configured, a visitor signs in with a display name and the password.
// A desk has one seat: while it is taken, everybody else is told who holds it and gets nothing
// from the desk's backend. A second, presenter password takes any seat over. Without a desk
// password the desk is open, as it is on a developer's loopback.
//
// Nobody is signed out without asking. A seat is given up by "Leave desk" or taken by a
// presenter, and by nothing else: not by time, not by a closed or sleeping page, not by a
// closed browser, and not by a restart of the desk. The session cookie outlives the browser,
// so the same browser coming back still holds its seat. With CREDIT_SEAT_FILE set, the seats
// are kept in that file, which the desk reads when it starts. The file holds each session's
// SHA-256 and display name, never the session itself and never a password.

const FILE = process.env.CREDIT_SEAT_FILE || null;
// As long as a browser keeps a cookie: Chrome caps a cookie's life at 400 days.
const COOKIE_SECONDS = 400 * 24 * 60 * 60;
// A wrong password always costs this long, and only so many are looked at per minute.
const FAILURE_DELAY = 1200;
const FAILURES_PER_MINUTE = 10;
const REFUSED = "That password was not accepted.";

// Seats by desk, each as { key, name, since }, where `key` is the SHA-256 of the session in the
// visitor's cookie.
function load() {
  const fresh = { seats: {}, failures: [] };
  if (!FILE) return fresh;
  try {
    const saved = JSON.parse(readFileSync(FILE, "utf8"));
    return { seats: saved.seats ?? {}, failures: [] };
  } catch {
    // no file yet: nobody has signed in since the volume was created
    return fresh;
  }
}
const state = (globalThis.creditDeskSeat ??= load());

// Write the seats next to the file and move them into place, so a crash leaves the old file.
function persist() {
  if (!FILE) return;
  try {
    mkdirSync(dirname(FILE), { recursive: true });
    const draft = `${FILE}.${process.pid}.tmp`;
    writeFileSync(draft, JSON.stringify({ seats: state.seats }), { mode: 0o600 });
    renameSync(draft, FILE);
  } catch (cause) {
    // the seats stay in memory, and a restart of this desk would lose them
    console.error(`The desk's seats could not be saved: ${cause.code ?? cause.message}`);
  }
}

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
const digest = (text) => createHash("sha256").update(String(text)).digest();
// Compare digests, so that neither the length nor the content of a password shows in timing.
function matches(given, expected) {
  const same = timingSafeEqual(digest(given), digest(expected ?? ""));
  return Boolean(expected) && same;
}
const keyOf = (session) => digest(session).toString("hex");
// Whether the session in a visitor's cookie is the one a seat was given to.
function holds(session, seat) {
  const expected = Buffer.from(String(seat?.key ?? ""), "hex");
  const given = digest(session ?? "");
  return Boolean(session) && expected.length === given.length && timingSafeEqual(given, expected);
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export const locked = () => Boolean(secret("CREDIT_DESK_PASSWORD"));
// Whether the seats survive a restart of this desk.
export const durable = () => Boolean(FILE);
// Desks on one host share its cookies, whatever their ports, so each desk names its own.
const cookieName = (desk) => `desk_session_${desk}`;

// The visitor's standing at this desk.
//   open      no password is configured
//   seated    the visitor holds the seat
//   occupied  somebody else holds the seat
//   signin    the visitor has to sign in
export async function standing(desk) {
  if (!locked()) return { mode: "open" };
  const session = (await cookies()).get(cookieName(desk))?.value;
  const seat = state.seats[desk];
  if (!seat) return { mode: "signin" };
  if (holds(session, seat)) return { mode: "seated", name: seat.name };
  return { mode: "occupied", by: seat.name };
}

async function remember(desk, id) {
  const https = (await headers()).get("x-forwarded-proto") === "https";
  (await cookies()).set(cookieName(desk), id, {
    httpOnly: true,
    sameSite: "strict",
    secure: https,
    path: "/",
    // not a session cookie: closing the browser does not give the seat up
    maxAge: COOKIE_SECONDS,
  });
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
  const id = randomBytes(32).toString("hex");
  const entry = { key: keyOf(id), name: shown, since: now };
  const held = state.seats[desk];
  if (held && !presenter) return { ok: false, message: `This desk is in use by ${held.name}.` };
  // a presenter's sign-in ends whatever session held the seat
  state.seats[desk] = entry;
  persist();
  await remember(desk, id);
  return { ok: true };
}

// Give the seat up. Only its holder can.
export async function leave(desk) {
  const jar = await cookies();
  const session = jar.get(cookieName(desk))?.value;
  if (session) {
    if (holds(session, state.seats[desk])) delete state.seats[desk];
    persist();
    jar.delete(cookieName(desk));
  }
}
