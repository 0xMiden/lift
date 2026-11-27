import { notFound } from "next/navigation";
import CreditDesk, { deskIcon, desks, only } from "@lift/desk/credit";

export const dynamic = "force-dynamic";

export async function generateMetadata({ params }) {
  const { desk } = await params;
  return { title: `${desks[desk]?.name ?? "Credit demo"} · LIFT`, icons: { icon: deskIcon(desk) } };
}

// One standalone page per desk. A desk shows only what its role knows and can do.
export default async function Page({ params, searchParams }) {
  const { desk } = await params;
  // one role's app serves only that role's desk, at its root
  if (only || !Object.hasOwn(desks, desk)) notFound();
  return <CreditDesk desk={desk} example={await searchParams} />;
}
