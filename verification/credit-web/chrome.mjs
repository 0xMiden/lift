// The page survives a disconnected DevTools session. Only commands marked read-only may be
// retried if Chrome disconnects after receiving them.
import { once } from "node:events";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";

/** Connect to the Chrome process this walk started, even with other walks running. */
export async function launchChrome(profile, flags = []) {
  const binary = process.env.CHROME ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
  const chrome = spawn(binary, ["--headless=new", "--disable-gpu", "--remote-debugging-port=0",
    "--window-size=1280,1600", ...flags, `--user-data-dir=${profile}`, "about:blank"],
    { stdio: ["ignore", "ignore", "pipe"] });
  const signal = AbortSignal.timeout(20000);
  const lines = createInterface({ input: chrome.stderr, signal });
  async function findPage() {
    for await (const line of lines) {
      const address = /DevTools listening on ws:\/\/(127\.0\.0\.1:\d+)\//.exec(line)?.[1];
      if (!address) continue;
      while (!signal.aborted) {
        const response = await fetch(`http://${address}/json/list`, { signal });
        const page = (await response.json()).find(target => target.type === "page" && target.url === "about:blank");
        if (page) return chromeSession(page.webSocketDebuggerUrl);
        await sleep(100, undefined, { signal });
      }
    }
    throw new Error("Chrome did not announce a DevTools page");
  }
  try {
    const exited = once(chrome, "exit").then(([code]) => {
      throw new Error(`Chrome exited before opening its page (status ${code})`);
    });
    const session = await Promise.race([findPage(), exited]);
    await session.send("Page.enable");
    return { send: session.send, close() { session.close(); chrome.kill(); } };
  } catch (error) {
    chrome.kill();
    throw error;
  } finally {
    lines.close();
    chrome.stderr.resume();
  }
}

export function chromeSession(url) {
  let socket;
  let opening;
  let next = 0;
  function connect() {
    if (!socket || socket.readyState > WebSocket.OPEN) {
      socket = new WebSocket(url);
      const current = socket;
      opening = once(current, "open", { signal: AbortSignal.timeout(15000) })
        .then(() => current, error => { current.close(); throw error; });
    }
    return opening;
  }

  async function send(method, params = {}, readOnly = false) {
    for (let attempt = 0; ; attempt++) {
      const current = await connect();
      const id = ++next;
      const listeners = new AbortController();
      try {
        return await new Promise((resolve, reject) => {
          const options = { signal: listeners.signal };
          current.addEventListener("message", ({ data }) => {
            const reply = JSON.parse(data);
            if (reply.id !== id) return;
            if (reply.error) reject(new Error(reply.error.message));
            else resolve(reply);
          }, options);
          current.addEventListener("close", () => reject(new Error("Chrome disconnected")), options);
          AbortSignal.timeout(45000).addEventListener("abort",
            () => reject(new Error(`Chrome did not answer ${method}`)), options);
          current.send(JSON.stringify({ id, method, params }));
        });
      } catch (error) {
        if (current.readyState === WebSocket.OPEN || !readOnly || attempt > 0) throw error;
      } finally {
        listeners.abort();
      }
    }
  }
  return { send, close: () => socket?.close() };
}
