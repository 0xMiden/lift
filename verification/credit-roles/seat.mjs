// Check the desks' sign-in and seat in headless Chrome, with visitors in separate browser
// contexts: a wrong password is refused the same way whatever the desk's state, a second
// visitor gets neither the page nor the desk's actions, and a presenter takes a seat over.
//
// Nobody is signed out without asking. The seat's holder closes its page and stays away for
// longer than the old timeout, comes back in a new browser window that has only its cookie,
// and, if the script is told how, the desk's container is restarted: the holder still has the
// seat each time, and the visitor who waits never gets it. The seat is given up by "Leave
// desk" and by nothing else.
//
// Midenscan, at the `network` hostname, has no seat. It answers nobody without its own
// password: the script asks for its front page and its GraphQL endpoint without credentials,
// with the desk password, and, if CREDIT_EXPLORER_PASSWORD is set, with the right one. Needs
// Node 22 or later.
//
//   CREDIT_DESK_PASSWORD=… CREDIT_PRESENTER_PASSWORD=… \
//     node seat.mjs 'https://{desk}.desk.localhost:8443' <directory for the browser profile>
//
// CREDIT_SEAT_AWAY_SECONDS is how long the holder stays away (75 by default: the seat used to
// free itself after 60). CREDIT_SEAT_RESTART is a shell command that restarts the fund's desk,
// for example `docker compose … restart credit-creditor-web`. Without it that check is skipped,
// and the script says so. The passwords are read from the environment and never printed.
import { execSync, spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import https from "node:https";
import http from "node:http";

const [pattern, out] = process.argv.slice(2);
const password = process.env.CREDIT_DESK_PASSWORD;
const presenter = process.env.CREDIT_PRESENTER_PASSWORD;
const away = Number(process.env.CREDIT_SEAT_AWAY_SECONDS ?? 75);
const restart = process.env.CREDIT_SEAT_RESTART;
if (!pattern || !out || !password || !presenter) throw new Error("usage: see the head of this file");
const url = (desk) => pattern.replace("{desk}", desk);
const port = 9348;
const binary = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const chrome = spawn(binary, [
  "--headless=new", "--disable-gpu", `--remote-debugging-port=${port}`, "--window-size=1280,1400",
  // the local check uses Caddy's own certificate authority
  "--ignore-certificate-errors", "--user-data-dir=" + out + "/chrome-profile", "about:blank",
], { stdio: "ignore" });
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

let version;
for (let i = 0; i < 50 && !version; i++) {
  await sleep(200);
  try { version = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json(); } catch {}
}
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((resolve) => (ws.onopen = resolve));
let next = 0;
const waiting = new Map();
ws.onmessage = (message) => {
  const data = JSON.parse(message.data);
  if (data.id && waiting.has(data.id)) { waiting.get(data.id)(data); waiting.delete(data.id); }
};
const send = (method, params = {}, sessionId) => new Promise((resolve, reject) => {
  const id = ++next;
  waiting.set(id, (data) => (data.error ? reject(new Error(`${method}: ${data.error.message}`)) : resolve(data.result)));
  ws.send(JSON.stringify({ id, method, params, sessionId }));
});

/// A visitor with its own cookies: one page in a browser context of its own. `cookie` is a
/// cookie the visitor's browser kept from an earlier visit.
async function visitor(cookie) {
  const { browserContextId } = await send("Target.createBrowserContext");
  if (cookie) await send("Storage.setCookies", { cookies: [cookie], browserContextId });
  const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  await send("Page.enable", {}, sessionId);
  await send("Network.enable", {}, sessionId);
  const js = async (expression) => {
    const result = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
    if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  };
  const text = () => js("document.body.innerText");
  return {
    js,
    text,
    // the advanced view is pinned in the address: a desk opens in the business view
    open: async (desk, view = "?view=advanced") => { await send("Page.navigate", { url: url(desk) + "/" + view }, sessionId); await sleep(2500); },
    away: () => send("Page.navigate", { url: "about:blank" }, sessionId),
    shot: async (name) => {
      const { data } = await send("Page.captureScreenshot", { format: "png", captureBeyondViewport: true }, sessionId);
      writeFileSync(`${out}/seat-${name}.png`, Buffer.from(data, "base64"));
    },
    cookies: async (desk) => (await send("Network.getCookies", { urls: [url(desk) + "/"] }, sessionId)).cookies,
    /// Fill the sign-in form and submit it. Returns how long the desk took to answer.
    signIn: async (name, secret) => {
      const started = Date.now();
      await js(`(() => {
        const form = document.querySelector('input[name="password"]').form;
        const set = (field, value) => {
          const input = form.querySelector('[name="' + field + '"]');
          Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, value);
          input.dispatchEvent(new Event("input", { bubbles: true }));
        };
        set("name", ${JSON.stringify(name)});
        set("password", ${JSON.stringify(secret)});
        form.requestSubmit();
      })()`);
      for (let i = 0; i < 100; i++) {
        await sleep(200);
        const page = await text();
        if (!/Checking…/.test(page) && (/not accepted|in use by|At this desk|Signed in:|Enter a display name/.test(page))) break;
      }
      await sleep(500);
      return Date.now() - started;
    },
    until: async (what, test, seconds = 60) => {
      for (let i = 0; i < seconds; i++) {
        if (test(await text())) return console.log("ok   " + what);
        await sleep(1000);
      }
      throw new Error("timed out: " + what + "\n" + (await text()).slice(0, 900));
    },
  };
}
const expect = (what, condition) => {
  if (!condition) throw new Error("failed: " + what);
  console.log("ok   " + what);
};
const data = (page) => /Stablecoin balance/.test(page);

try {
  const [alice, bob] = [await visitor(), await visitor()];

  // Use the same CREDIT_VIEW_DEFAULT and CREDIT_VIEW_LOCK as the desks being checked.
  const defaultView = process.env.CREDIT_VIEW_DEFAULT === "advanced" ? "advanced" : "business";
  const viewLocked = process.env.CREDIT_VIEW_LOCK === "1";
  const pressed = () => alice.js(`[...document.querySelectorAll(".view-switch button")].map((b) => b.innerText.trim() + ":" + b.getAttribute("aria-pressed")).join(",")`);
  const choose = async (view) => { await alice.js(`[...document.querySelectorAll(".view-switch button")].find((b) => b.innerText.trim() === ${JSON.stringify(view)}).click()`); await sleep(2000); };
  const checkSignIn = async (what, view) => {
    const page = await alice.text();
    const form = await alice.js(`Boolean(document.querySelector('input[type="password"][name="password"]')?.form)`);
    expect(`${what} shows the sign-in and no backend data`, form && /Take this desk/.test(page) && !data(page) && !/0x[0-9a-f]{30}/i.test(page));
    const footer = await alice.js(`document.querySelector("footer")?.innerText ?? ""`);
    const layout = view === "advanced" ? "This desk has its own backend process" : "This desk runs on a system of its own";
    expect(`${what} shows the ${view} layout`, footer.startsWith(layout));
    if (viewLocked) {
      expect(`${what} has no view switch`, await alice.js(`!document.querySelector(".view-switch")`));
    } else {
      expect(`${what} selects ${view} in the view switch`, (await pressed()) === `Business:${view === "business"},Advanced:${view === "advanced"}`);
    }
  };
  for (const view of ["business", "advanced"]) {
    await alice.open("fund", `?view=${view}`);
    await checkSignIn(`the sign-in page pinned to ${view}`, viewLocked ? defaultView : view);
  }
  await alice.open("fund", "");
  await checkSignIn("the unpinned sign-in page", defaultView);
  let page = await alice.text();
  expect("the sign-in page names the desk's party", /FIDC 1 \(first fund\)/.test(page));
  await alice.shot("signin");

  // The switch needs no seat: a visitor's choice is a cookie that says nothing but the view's name.
  if (!viewLocked) {
    await alice.shot("signin-switch");
    const labels = { business: "Business", advanced: "Advanced" };
    const business = "Business:true,Advanced:false";
    const advanced = "Business:false,Advanced:true";
    await alice.open("borrower", "");
    const borrowerDefault = await pressed();
    expect("the other desk opens in a default view", borrowerDefault === business || borrowerDefault === advanced);
    const other = borrowerDefault === business ? "business" : "advanced";
    const view = other === "business" ? "advanced" : "business";
    const choice = view === "advanced" ? advanced : business;
    await alice.open("fund", "");

    // Use a separate cookie to check whether the browser accepts this parent domain.
    const fundHost = new URL(url("fund")).hostname;
    const borrowerHost = new URL(url("borrower")).hostname;
    const domain = (process.env.CREDIT_PUBLIC_DOMAIN ?? "").toLowerCase();
    const probeDomain = domain && fundHost.endsWith("." + domain) && borrowerHost.endsWith("." + domain);
    const probe = "seat_view_domain_probe=1";
    const scope = `; Domain=${domain}; Path=/`;
    if (probeDomain) await alice.js(`document.cookie = ${JSON.stringify(probe + scope)}`);

    if (defaultView === view) {
      await choose(labels[other]);
      await checkSignIn(`switching to ${other}`, other);
    }
    await choose(labels[view]);
    await checkSignIn(`switching to ${view}`, view);
    await sleep(5000);
    expect("the choice survives the page's own updates", (await pressed()) === choice);
    await alice.open("borrower", "");
    const shared = probeDomain && await alice.js(`document.cookie.split("; ").includes(${JSON.stringify(probe)})`);
    if (probeDomain) await alice.js(`document.cookie = ${JSON.stringify(probe + scope + "; Max-Age=0")}`);
    if (shared || fundHost === borrowerHost) {
      expect("the choice made at one desk is carried to the other desk", (await pressed()) === choice);
    } else {
      expect("the other desk keeps its default when cookies are scoped by host", (await pressed()) === borrowerDefault);
    }
    await alice.open("fund", "");
    expect("the choice is kept for the desk it was made at", (await pressed()) === choice);
    await alice.open("fund", `?view=${other}`);
    expect("a view in the address wins over the choice", (await pressed()) === borrowerDefault);
    await choose(labels[view]);
    expect("switching on a page whose address names a view moves the address", (await pressed()) === choice && await alice.js("new URLSearchParams(location.search).get('view')") === view);
    await alice.open("fund", "");
    await choose(labels[other]);
    expect("and the visitor switches back", (await pressed()) === borrowerDefault);
  }
  await alice.open("fund");
  const wrongFree = await alice.signIn("Alice", "not-the-password");
  const refusedFree = (await alice.text()).match(/That password was not accepted\./)?.[0];
  expect("a wrong password is refused, after a delay", Boolean(refusedFree) && wrongFree >= 1000);

  await alice.signIn("Alice", password);
  await alice.until("the right password takes the seat and shows the desk", (text) => /At this desk:\s*Alice/.test(text) && data(text));
  const [cookie] = (await alice.cookies("fund")).filter((candidate) => candidate.name.startsWith("desk_session"));
  expect("the session cookie is HttpOnly, SameSite=Strict and, over HTTPS, Secure",
    cookie.httpOnly && cookie.sameSite === "Strict" && cookie.secure === url("fund").startsWith("https"));
  expect("the cookie is named for this desk", cookie.name === "desk_session_fund");
  expect("the cookie outlives the browser: it is no session cookie and lasts about 400 days",
    cookie.session === false && cookie.expires - Date.now() / 1000 > 390 * 24 * 60 * 60);

  await alice.open("borrower");
  expect("a seat at one desk is no seat at another", /Take this desk/.test(await alice.text()));
  await alice.open("fund");

  await bob.open("fund");
  page = await bob.text();
  expect("a second visitor sees only who holds the desk", /This desk is in use by Alice\./.test(page) && !data(page));
  await bob.signIn("Bob", "not-the-password");
  const refusedTaken = (await bob.text()).match(/That password was not accepted\./)?.[0];
  expect("a wrong password gets the same answer when the desk is taken", refusedTaken === refusedFree);
  await bob.signIn("Bob", password);
  page = await bob.text();
  expect("the right desk password does not take a held seat", /This desk is in use by Alice\./.test(page) && !data(page) && !/At this desk/.test(page));

  // This check uses the payment form in the advanced layout.
  if (!viewLocked || defaultView === "advanced") {
    // The desk's actions are checked on the server too. Alice sends a step the backend refuses
    // without doing anything, and Bob replays the very same request with his own cookies.
    await alice.js(`(() => {
      window.recorded = [];
      const original = window.fetch;
      window.fetch = (input, init) => {
        if (init?.method === "POST") {
          window.recorded.push({
            url: String(input),
            headers: Object.fromEntries(new Headers(init.headers).entries()),
            fields: init.body instanceof FormData ? [...init.body.entries()] : null,
            body: typeof init.body === "string" ? init.body : null,
          });
        }
        return original(input, init);
      };
      const button = [...document.querySelectorAll("button")].find((b) => b.innerText.trim().startsWith("Send in a private note"));
      const input = button.form.querySelector('[name="amount"]');
      input.removeAttribute("max");
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, "999999999999");
      input.dispatchEvent(new Event("input", { bubbles: true }));
      button.form.requestSubmit();
    })()`);
    await alice.until("the seat's holder reaches the backend, which answers", (text) => /must be between 1 and/.test(text), 20);
    const request = await alice.js("window.recorded.at(-1)");
    expect("the step was recorded as a server action", Boolean(request?.headers["next-action"]) && Boolean(request.fields));
    const replay = `(async () => {
      const request = ${JSON.stringify(request)};
      const body = new FormData();
      for (const [name, value] of request.fields) body.append(name, value);
      const headers = { ...request.headers };
      delete headers["content-type"];
      const response = await fetch(request.url, { method: "POST", headers, body });
      return response.status + " " + (await response.text());
    })()`;
    const replayed = await bob.js(replay);
    expect("the same request with a second visitor's cookies is stopped at the desk, before the backend",
      /This desk is in use by Alice\./.test(replayed) && !/must be between/.test(replayed));
    const control = await alice.js(replay);
    expect("and with the holder's cookies it reaches the backend", /must be between 1 and/.test(control));
  }

  // Nothing but its holder gives a seat up. The holder closes its page and stays away for
  // longer than a seat used to last. The visitor who waits is still told who holds the desk.
  await alice.away();
  console.log(`     the holder's page is closed; ${away}s pass`);
  for (let waited = 0; waited < away; waited += 5) {
    await sleep(5000);
    page = await bob.text();
    if (!/This desk is in use by Alice\./.test(page) || data(page)) throw new Error(`the seat was given up after ${waited + 5}s without its holder asking`);
  }
  expect(`the seat is still its holder's after ${away}s without a page`, true);
  await bob.signIn("Bob", password);
  expect("and the desk password still does not take it", /This desk is in use by Alice\./.test(await bob.text()));
  await alice.open("fund");
  await alice.until("the holder comes back to its desk without signing in again", (text) => /At this desk:\s*Alice/.test(text) && data(text), 20);

  // The same browser after it was closed: a new window that has nothing but the kept cookie.
  const kept = await visitor({ name: cookie.name, value: cookie.value, domain: cookie.domain, path: cookie.path,
    secure: cookie.secure, httpOnly: cookie.httpOnly, sameSite: cookie.sameSite, expires: cookie.expires });
  await kept.open("fund");
  await kept.until("a browser that kept the cookie still holds the seat", (text) => /At this desk:\s*Alice/.test(text) && data(text), 20);

  // A restart of the desk loses nothing: the seats are in the desk's own volume.
  if (restart) {
    execSync(restart, { stdio: "ignore" });
    console.log("     the fund's desk was restarted");
    for (let i = 0; i < 90; i++) {
      await sleep(2000);
      await alice.open("fund");
      if (/At this desk|Take this desk|in use by/.test(await alice.text())) break;
    }
    page = await alice.text();
    expect("after a restart of the desk its holder still has the seat", /At this desk:\s*Alice/.test(page) && data(page));
    await bob.open("fund");
    page = await bob.text();
    expect("and everybody else is still kept out", /This desk is in use by Alice\./.test(page) && !data(page));
  } else {
    console.log("skip the restart of the desk: set CREDIT_SEAT_RESTART to a command that restarts it");
  }

  // release on leaving
  await alice.js(`[...document.querySelectorAll("button")].find((b) => b.innerText.trim() === "Leave desk").click()`);
  await alice.until("leaving frees the seat", (text) => /Take this desk/.test(text) && !data(text), 20);
  await bob.until("and the waiting visitor's page shows the free desk by itself", (text) => /Take this desk/.test(text) && !/in use by/.test(text), 20);
  await kept.open("fund");
  expect("the session that left opens the desk for nobody any more", /Take this desk/.test(await kept.text()) && !data(await kept.text()));
  await bob.signIn("Bob", password);
  await bob.until("the next visitor takes the seat", (text) => /At this desk:\s*Bob/.test(text) && data(text));
  await bob.js(`[...document.querySelectorAll("button")].find((b) => b.innerText.trim() === "Leave desk").click()`);
  await bob.until("and leaves it", (text) => /Take this desk/.test(text) && !data(text), 20);
  await alice.open("fund");

  // presenter takeover
  await alice.signIn("Alice", password);
  await alice.until("Alice holds the seat again", (text) => /At this desk:\s*Alice/.test(text));
  await bob.open("fund");
  await bob.signIn("Presenter", presenter);
  await bob.until("the presenter password takes the held seat", (text) => /At this desk:\s*Presenter/.test(text) && data(text));
  await alice.until("and ends the previous session", (text) => /This desk is in use by Presenter\./.test(text) && !data(text), 20);
  await bob.js(`[...document.querySelectorAll("button")].find((b) => b.innerText.trim() === "Leave desk").click()`);
  await bob.until("the presenter leaves", (text) => /Take this desk/.test(text), 20);

  // Midenscan behind the front door: nothing without its password, and the desk password is
  // not its password.
  const explorer = new URL(url("network"));
  const explorerPassword = process.env.CREDIT_EXPLORER_PASSWORD;
  const ask = (path, credentials, body) => new Promise((resolve, reject) => {
    const local = explorer.hostname.endsWith(".localhost");
    const request = (explorer.protocol === "https:" ? https : http).request({
      // a name under .localhost is this machine, whatever the resolver says
      host: local ? "127.0.0.1" : explorer.hostname, servername: explorer.hostname, port: explorer.port || undefined,
      path, method: body ? "POST" : "GET", rejectUnauthorized: !local,
      headers: {
        Host: explorer.host,
        ...(body && { "Content-Type": "application/json" }),
        ...(credentials && { Authorization: "Basic " + Buffer.from(credentials).toString("base64") }),
      },
    }, (response) => { response.resume(); response.on("end", () => resolve(response.statusCode)); });
    request.on("error", reject);
    request.end(body);
  });
  const query = JSON.stringify({ query: "{__typename}" });
  expect("Midenscan gives an unsigned visitor nothing", (await ask("/")) === 401 && (await ask("/graphql", null, query)) === 401);
  expect("the desk password does not open Midenscan",
    (await ask("/", "viewer:" + password)) === 401 && (await ask("/graphql", "viewer:" + presenter, query)) === 401);
  if (explorerPassword) {
    expect("its own password does", (await ask("/", "viewer:" + explorerPassword)) === 200 && (await ask("/graphql", "viewer:" + explorerPassword, query)) === 200);
  } else {
    console.log("skip Midenscan with its password: set CREDIT_EXPLORER_PASSWORD");
  }
  console.log("seat passed");
} finally {
  ws.close();
  chrome.kill();
}
