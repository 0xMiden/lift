"use client";

import { useActionState, useTransition } from "react";
import { useRouter } from "next/navigation";
import { ArrowRight, RefreshCw } from "lucide-react";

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
