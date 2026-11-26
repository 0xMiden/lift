"""Audit the BRL token as its issuer: one decryption key and the public RPC.

Run after roles-settlement-check with the same Compose arguments as roles-up. The auditor
container mounts the issuer's key read-only and nothing else. It must read every BRL note on
the chain, see each spent by the expected account and arrive at the balances the wallets
report. A fresh loan must then add exactly its reserve and its payment.
"""
import json
import os
import subprocess
import sys
from urllib.request import ProxyHandler, Request, build_opener

HTTP = build_opener(ProxyHandler({}))
KEY = "/var/lib/lift/issuers/brl/issuer.key"
ENROLLMENTS = "/var/lib/lift/enrollment"
PRINCIPAL = 1_000_000_000  # 1,000 BRL in base units.
FUND_BALANCE = 100_000_000_000  # The FIDC's initial 100,000 BRL.


def run(args, *, data=None, check=True):
    result = subprocess.run(args, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=900)
    if check and result.returncode != 0:
        raise RuntimeError(f"{' '.join(args[-6:])} failed:\n{result.stderr.decode()}\n{result.stdout.decode()}")
    return result


class Demo:
    def __init__(self, compose):
        self.compose = compose
        self.rpc = os.environ.get("LIFT_RPC_URL", "http://sequencer:57291")
        ids = self.provision("issuer-accounts", "--enrollments", ENROLLMENTS).decode().split()
        self.genesis, self.ccb, self.brl = ids

    def provision(self, *args, data=None):
        return run(self.compose + ["run", "--rm", "--no-deps", "-T", "--entrypoint", "drex-provision-roles",
                                   "provision-roles", *args], data=data).stdout

    def auditor(self, *args, entrypoint=None, check=True):
        command = self.compose + ["run", "--rm", "--no-deps", "-T"]
        if entrypoint:
            command += ["--entrypoint", entrypoint]
        return run(command + ["authority-audit", *args], check=check)

    def audit(self):
        """The issuer's view of the chain through its tip."""
        view = json.loads(self.auditor("brl", "--account", self.brl, "--genesis", self.genesis,
                                       "--issuer-key", KEY, "--audit").stdout)
        assert view["role"] == "brl-issuer" and view["account"] == self.brl, view
        return view

    def dashboard(self, role):
        """A participant's own wallet view, read through its API."""
        port = run(self.compose + ["exec", "-T", role, "sh", "-ec",
                                   'address=${LIFT_LISTEN_ADDR:-0.0.0.0:57331}; printf "%s" "${address##*:}"'])
        address = run(self.compose + ["port", role, port.stdout.decode()]).stdout.decode().strip()
        token = run(self.compose + ["exec", "-T", role, "cat", "api.token"]).stdout.decode().strip()
        request = Request(f"http://{address}/dashboard", headers={"Authorization": "Bearer " + token})
        with HTTP.open(request, timeout=300) as response:
            return json.loads(response.read())

    def loan(self):
        """Register a 1,000 BRL agreement and drive it through settlement and both claims."""
        scenario = self.provision("demo-agreements", "--rpc", self.rpc, "--enrollments", ENROLLMENTS,
                                  "--borrower-base-units", str(PRINCIPAL))
        output = run(self.compose + ["run", "--rm", "--no-deps", "-T", "e2e", "--rpc", self.rpc, "e2e"],
                     data=scenario).stdout.decode()
        receipts = {}
        for line in output.splitlines():
            fields = line.split()
            if len(fields) == 4 and fields[0] == "reserve":
                receipts["reserve"] = (fields[1], int(fields[3]))
            elif len(fields) == 5 and fields[1] == "confirmed":
                receipts[fields[0]] = (fields[2], int(fields[4]))
        assert set(receipts) == {"reserve", "settlement", "borrower-claim", "fidc-claim"}, output
        return receipts


def check_view(view, wallets, brl, ccb):
    """Everything the issuer reads must agree with the public supply and the wallets."""
    fidc, borrower = wallets["fidc"]["account"], wallets["debtor"]["account"]
    tracking = view["tracking"]
    assert tracking["supplyMatches"], "tracked BRL differs from the faucet's public supply"
    assert tracking["unread"] == [], tracking["unread"]
    assert tracking["circulating"] == view["balance"], (tracking["circulating"], view["balance"])
    assert tracking["throughBlock"] >= view["block"], (tracking["throughBlock"], view["block"])

    notes = tracking["notes"]
    mints = [note for note in notes if note["minted"]]
    assert len(mints) == 1, mints
    mint = mints[0]
    assert (mint["sender"], int(mint["amount"]), mint.get("spentBy")) == (brl, FUND_BALANCE, fidc), mint
    for note in notes:
        spender = note.get("spentBy")
        if note["sender"] == fidc:
            # A reserve is settled by the CCB faucet, refunded to the FIDC or still open.
            assert spender in (None, ccb, fidc), note
        elif note["sender"] == ccb:
            # The CCB faucet only pays the borrower.
            assert spender in (None, borrower), note
        else:
            assert note is mint, note
        assert (spender is None) == ("spentBlock" not in note), note

    balances = {row["account"]: int(row["balance"]) for row in tracking["balances"]}
    assert set(balances) <= {fidc, borrower, ccb}, balances
    assert balances.get(ccb, 0) == 0, balances
    for role, account in (("fidc", fidc), ("debtor", borrower)):
        reported = int(wallets[role]["balance"])
        assert balances.get(account, 0) == reported, (role, balances.get(account, 0), reported)
    unspent = sum(int(note["amount"]) for note in notes if "spentBy" not in note)
    assert int(tracking["openAmount"]) == unspent, (tracking["openAmount"], unspent)
    assert sum(balances.values()) + unspent == int(view["balance"]), (balances, unspent, view["balance"])
    return balances, {note["id"]: note for note in notes}


def main():
    demo = Demo(sys.argv[1:])
    run(demo.compose + ["build", "authority-audit"])

    # Any other key is refused before it reads a block: the public faucet encrypts to one key.
    refused = demo.auditor(
        "-ec", f'head -c 40 /dev/zero | tr "\\000" "\\001" > /tmp/other.key; exec drex-issuer-api brl '
        f'--account {demo.brl} --genesis {demo.genesis} --issuer-key /tmp/other.key --audit',
        entrypoint="sh", check=False)
    assert refused.returncode != 0 and b"does not match the key in the BRL faucet" in refused.stderr, \
        refused.stderr.decode()
    print("Auditor refused a key the BRL faucet does not encrypt to")

    def wallets():
        views = {role: demo.dashboard(service) for role, service in (("fidc", "fidc"), ("debtor", "borrower"))}
        assert views["fidc"]["role"] == "fidc" and views["debtor"]["role"] == "debtor", views
        return views

    before, notes_before = check_view(demo.audit(), wallets(), demo.brl, demo.ccb)
    print(f"Issuer key read {len(notes_before)} BRL notes. Balances match the FIDC and debtor wallets")

    receipts = demo.loan()
    views = wallets()
    fidc, borrower = views["fidc"]["account"], views["debtor"]["account"]
    after, notes_after = check_view(demo.audit(), views, demo.brl, demo.ccb)
    new = [notes_after[note] for note in notes_after if note not in notes_before]
    assert set(notes_before) <= set(notes_after) and len(new) == 2, new
    reserve = notes_after.get(receipts["reserve"][0])
    assert reserve is not None, (receipts, new)
    (payment,) = [note for note in new if note is not reserve]

    settlement, settled_at = receipts["settlement"]
    claim, claimed_at = receipts["borrower-claim"]
    expected_reserve = {
        "id": receipts["reserve"][0], "sender": fidc, "minted": False, "amount": str(PRINCIPAL),
        "block": receipts["reserve"][1], "spentBy": demo.ccb, "spentBlock": settled_at, "transaction": settlement,
    }
    assert reserve == expected_reserve, (reserve, expected_reserve)
    expected_payment = {
        "id": payment["id"], "sender": demo.ccb, "minted": False, "amount": str(PRINCIPAL),
        "block": settled_at, "spentBy": borrower, "spentBlock": claimed_at, "transaction": claim,
    }
    assert payment == expected_payment, (payment, expected_payment)
    assert after.get(fidc, 0) == before.get(fidc, 0) - PRINCIPAL, (before, after)
    assert after.get(borrower, 0) == before.get(borrower, 0) + PRINCIPAL, (before, after)
    print(f"reserve {reserve['id']} of 1,000 BRL from the FIDC, spent by the CCB faucet in block {settled_at}")
    print(f"payment {payment['id']} of 1,000 BRL from the CCB faucet, spent by the debtor in block {claimed_at}")
    print("The loan added exactly these two BRL notes. Tracked balances match both wallets and the supply")


if __name__ == "__main__":
    main()
