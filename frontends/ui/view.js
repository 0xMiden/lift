import "server-only";
import { cookies, headers } from "next/headers";
import { VIEWS } from "./terms";

// Which of the two views a visitor gets: `business` or `advanced` (see ./terms).
//
// In this order: `?view=` in the address, the visitor's cookie, CREDIT_VIEW_DEFAULT of this
// desk's container, `business`. With CREDIT_VIEW_LOCK=1 the desk shows its default to everybody
// and has no switch.
//
// The cookie is no secret and gives nothing away: it holds the view's name and when it was
// chosen. On one host, such as a developer's loopback, the desks share their cookies whatever
// their ports, so one choice covers every desk. Behind the front door each desk is a hostname
// of its own under CREDIT_PUBLIC_DOMAIN. There the choice is kept twice: in a cookie of the
// desk's own host, which a browser always takes, and in one for the whole domain, which
// carries the choice to the other desks where the browser takes it (it does not for a domain
// that is a public suffix). The newer of the two counts.

const valid = (view) => (VIEWS.includes(view) ? view : null);
const fallback = valid(process.env.CREDIT_VIEW_DEFAULT) ?? "business";
const HOST_COOKIE = "desk_view";
const DOMAIN_COOKIE = "desk_view_all";
// As long as a browser keeps a cookie.
const COOKIE_SECONDS = 400 * 24 * 60 * 60;

export const viewLocked = () => process.env.CREDIT_VIEW_LOCK === "1";

function kept(value) {
  const [view, at] = String(value ?? "").split(".");
  return valid(view) ? { view, at: Number(at) || 0 } : null;
}

// The view of this request. `query` is the page's search parameters.
export async function currentView(query) {
  if (viewLocked()) return fallback;
  const asked = valid(typeof query?.view === "string" ? query.view : null);
  if (asked) return asked;
  const jar = await cookies();
  const choices = [kept(jar.get(HOST_COOKIE)?.value), kept(jar.get(DOMAIN_COOKIE)?.value)].filter(Boolean);
  choices.sort((one, other) => other.at - one.at);
  return choices[0]?.view ?? fallback;
}

// Keep the visitor's choice. Returns the view, or nothing if it is none or the desk is locked.
export async function rememberView(view) {
  const chosen = valid(view);
  if (!chosen || viewLocked()) return null;
  const request = await headers();
  const https = request.get("x-forwarded-proto") === "https";
  const host = (request.get("x-forwarded-host") ?? request.get("host") ?? "").split(":")[0].toLowerCase();
  const domain = (process.env.CREDIT_PUBLIC_DOMAIN ?? "").toLowerCase();
  const value = `${chosen}.${Date.now()}`;
  const options = { httpOnly: true, sameSite: "lax", secure: https, path: "/", maxAge: COOKIE_SECONDS };
  const jar = await cookies();
  jar.set(HOST_COOKIE, value, options);
  if (domain && host.endsWith("." + domain)) jar.set(DOMAIN_COOKIE, value, { ...options, domain });
  return chosen;
}

// The page's address without `view`, for the switch to come back to, and whether the address
// named a view. `path` is the page's path and `query` its search parameters.
export function addressOf(path, query) {
  const rest = new URLSearchParams();
  for (const [key, value] of Object.entries(query ?? {})) {
    if (key !== "view" && typeof value === "string") rest.set(key, value);
  }
  return { path, rest: rest.toString(), pinned: valid(query?.view) != null };
}
// The same parameters as a query string that keeps a view the address named.
export function withView(params, query) {
  const all = new URLSearchParams(params);
  if (valid(query?.view)) all.set("view", query.view);
  return `?${all}`;
}
