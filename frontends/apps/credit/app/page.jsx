import CreditDesk, { DeskIndex, desks, only } from "@lift/desk/credit";

export const dynamic = "force-dynamic";

export function generateMetadata() {
  return { title: `${desks[only]?.name ?? "Credit demo"} · LIFT` };
}

// With a backend per role, this app is one role's desk. Otherwise it lists every desk.
export default async function Page({ searchParams }) {
  if (only) return <CreditDesk desk={only} example={await searchParams} />;
  return <DeskIndex />;
}
