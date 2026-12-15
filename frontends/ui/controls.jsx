"use client";

import { useActionState, useEffect, useState, useTransition } from "react";
import { useRouter } from "next/navigation";
import { ArrowRight, RefreshCw } from "lucide-react";
import { pledgeDefault, pledgeLimit } from "./terms";

export function Refresh() {
  const router = useRouter();
  const [pending, start] = useTransition();
  return (
    <button className="refresh" disabled={pending} onClick={() => start(() => router.refresh())}>
      <RefreshCw size={15} className={pending ? "spinning" : ""} />
      {pending ? "Refreshing…" : "Refresh"}
    </button>
  );
}

export function Operation({ submit, id, command, label }) {
  const [result, action, pending] = useActionState(submit, null);
  return (
    <form action={action} className="operation">
      <input type="hidden" name="loan" value={id} />
      <input type="hidden" name="command" value={command} />
      {label && (
        <button className="primary" disabled={pending}>
          {pending ? "Processing…" : label}
          <ArrowRight size={16} />
        </button>
      )}
      {!pending && result && (
        <span role="status" className={result.ok ? "success" : "error"}>
          {result.message}
        </span>
      )}
    </form>
  );
}

// Reload the page's server data on a timer, so a step taken at one desk shows at the others.
export function AutoRefresh({ seconds }) {
  const router = useRouter();
  useEffect(() => {
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") router.refresh();
    }, seconds * 1000);
    return () => clearInterval(timer);
  }, [router, seconds]);
  return null;
}

// One step of the credit demo: a button, the parameters it sends and what the API answered.
export function Step({ submit, name, label, fields, reason, secondary, children, buttons = [{ name, label }] }) {
  const [result, action, pending] = useActionState(submit, null);
  return (
    <form action={action} className="operation step">
      {/* Keep implicit submission from choosing a restriction action. */}
      {!name && <button type="submit" hidden disabled />}
      {name && <input type="hidden" name="$action" value={name} />}
      {Object.entries(fields ?? {}).map(([key, value]) => (
        <input type="hidden" key={key} name={key} value={value} />
      ))}
      {children}
      {buttons.map((button) => (
        <button
          key={button.name}
          name={name ? undefined : "$action"}
          value={button.name}
          className={secondary ? "refresh" : "primary"}
          disabled={pending || Boolean(reason) || button.disabled}
          title={reason ?? ""}
        >
          {pending && name ? "Starting…" : button.label}
          {!secondary && <ArrowRight size={16} />}
        </button>
      ))}
      {reason && <span className="hint">{reason}</span>}
      {!pending && result && !result.ok && (
        <span role="status" className={result.unconfirmed ? "hint" : "error"}>
          {result.message}
        </span>
      )}
    </form>
  );
}

// Sign in at a desk with a display name and a password.
export function SignIn({ submit, label }) {
  const [result, action, pending] = useActionState(submit, null);
  return (
    <form action={action} className="operation step">
      <label>
        Your name
        <input type="text" name="name" maxLength={40} autoComplete="off" required />
      </label>
      <label>
        Password
        <input type="password" name="password" autoComplete="off" required />
      </label>
      <button className="primary" disabled={pending}>
        {pending ? "Checking…" : label}
        <ArrowRight size={16} />
      </button>
      {!pending && result && !result.ok && (
        <span role="alert" className="error">
          {result.message}
        </span>
      )}
    </form>
  );
}

// Give the desk's seat up.
export function Leave({ submit }) {
  const [result, action, pending] = useActionState(submit, null);
  return (
    <form action={action}>
      <button className="refresh" disabled={pending}>Leave desk</button>
      {!pending && result && !result.ok && (
        <span role="alert" className="error">{result.message}</span>
      )}
    </form>
  );
}

// Lists under tabs with a count each. The chosen tab is this component's own state, so it
// stays chosen while the page reloads its data around it. `tabs` are { id, label, count,
// panel }, with the panel rendered on the server.
export function Tabs({ tabs, label }) {
  const [chosen, choose] = useState(tabs[0].id);
  const current = tabs.find((tab) => tab.id === chosen) ?? tabs[0];
  return (
    <div className="tabs">
      <div className="tablist" role="tablist" aria-label={label}>
        {tabs.map((tab) => (
          <button
            key={tab.id}
            type="button"
            role="tab"
            id={`tab-${tab.id}`}
            aria-selected={tab.id === current.id}
            aria-controls={`panel-${tab.id}`}
            onClick={() => choose(tab.id)}
          >
            {tab.label}
            <span className="count">{tab.count}</span>
          </button>
        ))}
      </div>
      <div role="tabpanel" id={`panel-${current.id}`} aria-labelledby={`tab-${current.id}`}>
        {current.panel}
      </div>
    </div>
  );
}

// The one thing a fund chooses when it borrows against a bond.
export function PledgeAmount({ label, pool, loan }) {
  return (
    <label>
      {label}
      <input type="number" name="amount" min="1" max={pledgeLimit(pool)} defaultValue={pledgeDefault(pool, loan)} required />
    </label>
  );
}
