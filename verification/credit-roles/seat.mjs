// Check the desks' sign-in and seat in headless Chrome, with two visitors in separate browser
// contexts: a wrong password is refused the same way whatever the desk's state, a second
// visitor gets neither the page nor the desk's actions, the seat is released on leaving and
// when its holder's page stops polling, a presenter takes a seat over, and the network desk
// takes any number of signed-in viewers. Needs Node 22 or later.
//
//   CREDIT_DESK_PASSWORD=… CREDIT_PRESENTER_PASSWORD=… CREDIT_SEAT_TIMEOUT_SECONDS=20 \
//     node seat.mjs 'https://{desk}.desk.localhost:8443' <directory for the browser profile>
//
// The passwords are read from the environment and never printed.
import { spawn } from "node:child_process";

const [pattern, out] = process.argv.slice(2);
const password = process.env.CREDIT_DESK_PASSWORD;
const presenter = process.env.CREDIT_PRESENTER_PASSWORD;
const timeout = Number(process.env.CREDIT_SEAT_TIMEOUT_SECONDS ?? 60);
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

/// A visitor with its own cookies: one page in a browser context of its own.
async function visitor() {
  const { browserContextId } = await send("Target.createBrowserContext");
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
    open: async (desk) => { await send("Page.navigate", { url: url(desk) + "/" }, sessionId); await sleep(2500); },
    away: () => send("Page.navigate", { url: "about:blank" }, sessionId),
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

  await alice.open("fund");
  let page = await alice.text();
  expect("an unsigned visitor gets the sign-in and nothing from the backend", /Take this desk/.test(page) && !data(page));
  const wrongFree = await alice.signIn("Alice", "not-the-password");
  const refusedFree = (await alice.text()).match(/That password was not accepted\./)?.[0];
  expect("a wrong password is refused, after a delay", Boolean(refusedFree) && wrongFree >= 1000);

  await alice.signIn("Alice", password);
  await alice.until("the right password takes the seat and shows the desk", (text) => /At this desk:\s*Alice/.test(text) && data(text));
  const [cookie] = (await alice.cookies("fund")).filter((candidate) => candidate.name.startsWith("desk_session"));
  expect("the session cookie is HttpOnly, SameSite=Strict and, over HTTPS, Secure",
    cookie.httpOnly && cookie.sameSite === "Strict" && cookie.secure === url("fund").startsWith("https"));
  expect("the cookie is named for this desk", cookie.name === "desk_session_fund");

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

  // release when the holder's page stops polling
  await alice.away();
  console.log(`     the holder's page is closed; waiting up to ${timeout + 15}s for the seat`);
  await bob.until("the seat frees itself and the waiting page shows it", (text) => /Take this desk/.test(text) && !/in use by/.test(text), timeout + 15);
  await bob.signIn("Bob", password);
  await bob.until("the next visitor takes the seat", (text) => /At this desk:\s*Bob/.test(text) && data(text));
  await alice.open("fund");
  page = await alice.text();
  expect("the earlier session no longer opens the desk", /This desk is in use by Bob\./.test(page) && !data(page));

  // release on leaving
  await bob.js(`[...document.querySelectorAll("button")].find((b) => b.innerText.trim() === "Leave desk").click()`);
  await bob.until("leaving frees the seat", (text) => /Take this desk/.test(text) && !data(text), 20);
  await alice.until("and the waiting visitor's page shows the free desk by itself", (text) => /Take this desk/.test(text), 20);

  // presenter takeover
  await alice.signIn("Alice", password);
  await alice.until("Alice holds the seat again", (text) => /At this desk:\s*Alice/.test(text));
  await bob.open("fund");
  await bob.signIn("Presenter", presenter);
  await bob.until("the presenter password takes the held seat", (text) => /At this desk:\s*Presenter/.test(text) && data(text));
  await alice.until("and ends the previous session", (text) => /This desk is in use by Presenter\./.test(text) && !data(text), 20);
  await bob.js(`[...document.querySelectorAll("button")].find((b) => b.innerText.trim() === "Leave desk").click()`);
  await bob.until("the presenter leaves", (text) => /Take this desk/.test(text), 20);

  // the network desk: the password, and no seat
  await alice.open("network");
  expect("the network desk asks for the password", /Sign in/.test(await alice.text()) && !/Chain tip/.test(await alice.text()));
  await alice.signIn("Alice", password);
  await alice.until("the first viewer is in", (text) => /Signed in:\s*Alice/.test(text) && /Chain tip/.test(text));
  await bob.open("network");
  await bob.signIn("Bob", password);
  await bob.until("a second viewer is in at the same time", (text) => /Signed in:\s*Bob/.test(text) && /Chain tip/.test(text));
  await alice.open("network");
  expect("and the first viewer still is", /Signed in:\s*Alice/.test(await alice.text()));
  console.log("seat passed");
} finally {
  ws.close();
  chrome.kill();
}
