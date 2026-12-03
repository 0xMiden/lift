// The page survives a disconnected DevTools session. Only commands marked read-only may be
// retried if Chrome disconnects after receiving them.
import { once } from "node:events";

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
