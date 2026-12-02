import CreditDesk, { DeskIndex, deskIcon, desks, only } from "@lift/desk/credit";

export const dynamic = "force-dynamic";

export function generateMetadata() {
  // the tab carries the desk's name and, as its icon, the desk's colour
  return { title: `${desks[only]?.name ?? "Credit demo"} · LIFT`, icons: { icon: deskIcon(only) } };
}

// With a backend per role, this app is one role's desk. Otherwise it lists every desk.
export default async function Page({ searchParams }) {
  if (only) return <CreditDesk desk={only} example={await searchParams} />;
  return <DeskIndex query={await searchParams} />;
}
