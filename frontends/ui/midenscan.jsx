const base = (process.env.MIDENSCAN_URL || "http://explorer.localhost:3127").replace(/\/+$/, "");

function ExplorerLink({ path, title, children }) {
  return (
    <a className="explorer-link" href={base + path} target="_blank" rel="noopener noreferrer" title={title}>
      {children}
    </a>
  );
}

export function AccountLink({ value, label }) {
  const content = label ?? <code className="identifier">{value}</code>;
  if (!/^0x[0-9a-f]{30}$/i.test(value)) return content;
  return <ExplorerLink path={`/account/${value.toLowerCase()}`} title={`View ${value} on Midenscan`}>{content}</ExplorerLink>;
}

export function TransactionLink({ value, label }) {
  const content = label ?? <code className="identifier">{value}</code>;
  if (!/^0x[0-9a-f]{64}$/i.test(value)) return content;
  return <ExplorerLink path={`/tx/${value.toLowerCase()}`} title={`View ${value} on Midenscan`}>{content}</ExplorerLink>;
}
