import Desk from "@lift/desk/page";

export const dynamic = "force-dynamic";
export const metadata = { title: "Debtor · LIFT" };

export default function Page() {
  return <Desk role="debtor" />;
}
