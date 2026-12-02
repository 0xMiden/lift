import "server-only";
import { readFile } from "node:fs/promises";

// A backend that requires a token hands it to its own frontend in a file only the two share.
async function authorization() {
  const file = process.env.PARTICIPANT_API_TOKEN_FILE;
  if (!file) return {};
  return { Authorization: `Bearer ${(await readFile(file, "utf8")).trim()}` };
}

export class MissingReceiptError extends Error {}
export class ParticipantConfigurationError extends Error {}

export async function participantApi(path, method = "GET") {
  const base = process.env.PARTICIPANT_API_URL;
  if (!base) throw new ParticipantConfigurationError("Set PARTICIPANT_API_URL to connect this app to its backend.");
  let endpoint, options;
  try {
    endpoint = new URL(path.slice(1), base.endsWith("/") ? base : base + "/");
    if (!["http:", "https:"].includes(endpoint.protocol) || endpoint.username || endpoint.password) {
      throw new Error("Invalid participant API endpoint.");
    }
    options = {
      method,
      headers: new Headers(await authorization()),
      cache: "no-store",
      redirect: "error",
      signal: AbortSignal.timeout(method === "GET" ? 20_000 : 420_000),
    };
  } catch {
    throw new ParticipantConfigurationError("The participant API configuration is invalid.");
  }
  let response;
  try {
    response = await fetch(endpoint, options);
  } catch {
    if (method === "GET") throw new Error("The participant API could not be reached.");
    throw new MissingReceiptError(
      "The API did not return a receipt. Refresh to check the operation before retrying.",
    );
  }
  if (!response.ok) {
    const reason = (await response.text()).trim().slice(0, 300);
    throw new Error(
      response.status === 400 && reason ? reason : "The participant API could not complete this request.",
    );
  }
  return response;
}
