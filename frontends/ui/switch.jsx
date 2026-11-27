import { revalidatePath } from "next/cache";
import { redirect } from "next/navigation";
import { viewLabels, VIEWS } from "./terms";
import { addressOf, rememberView, viewLocked } from "./view";

// Keep the visitor's choice of view. Where the page's address named a view, the address wins
// over the cookie, so the visitor is sent to the same page with the chosen view in its address.
async function choose(form) {
  "use server";
  const chosen = await rememberView(form.get("view"));
  const path = form.get("path");
  if (chosen && form.get("pinned") === "1" && typeof path === "string" && /^\/[a-z]{0,24}$/.test(path)) {
    const rest = form.get("rest");
    const params = new URLSearchParams(typeof rest === "string" ? rest.slice(0, 200) : "");
    params.set("view", chosen);
    redirect(`${path}?${params}`);
  }
  revalidatePath("/", "layout");
}

// The switch between the two views, in a desk's header. It is a form, so it works before the
// page's scripts have loaded, and it needs no seat: it is on the sign-in page too.
export function ViewSwitch({ view, path, query }) {
  if (viewLocked()) return null;
  const address = addressOf(path, query);
  return (
    <form action={choose} className="view-switch" role="group" aria-label="View">
      <input type="hidden" name="path" value={address.path} />
      <input type="hidden" name="rest" value={address.rest} />
      {address.pinned && <input type="hidden" name="pinned" value="1" />}
      {VIEWS.map((name) => (
        <button key={name} name="view" value={name} aria-pressed={name === view}>
          {viewLabels[name]}
        </button>
      ))}
    </form>
  );
}
