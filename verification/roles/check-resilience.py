"""Drive the participant APIs and confirm their recovery against the local chain."""
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener


ROLES = ("fidc", "scd", "borrower")
HTTP = build_opener(ProxyHandler({}))


def run(args, *, data=None, timeout=450):
    for attempt in range(3):
        result = subprocess.run(args, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=timeout)
        if not (result.returncode and b"failed to pull OCI resource" in result.stderr
                and b"TLS handshake timeout" in result.stderr and attempt < 2):
            break
        time.sleep(1)
    if result.returncode != 0:
        raise RuntimeError(f"{args[0]} {args[-1]} failed:\n{result.stderr.decode()}\n{result.stdout.decode()}")
    return result.stdout


def wait_for(check, description, timeout=240):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(1)
    raise RuntimeError(f"timed out waiting for {description}")


class Demo:
    def __init__(self, compose, work):
        self.compose = compose
        self.work = work
        self.rpc = os.environ.get("LIFT_RPC_URL", "http://sequencer:57291")
        self.host_rpc = "http://127.0.0.1:" + os.environ["LIFT_RPC_PORT"]
        self.project = compose[compose.index("--project-name") + 1]
        metadata = json.loads(run(["cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"]))
        self.binaries = Path(metadata["target_directory"]) / "release"

    def override(self, name, services):
        file = self.work / f"{name}.json"
        file.write_text(json.dumps({"services": services}))
        return self.compose + ["-f", str(file)]

    def up(self, *roles, compose=None):
        run((compose or self.compose) + ["up", "--detach", "--wait", "--wait-timeout", "420",
            "--no-deps", "--no-build", *roles])

    def configure(self, *roles, compose=None):
        run((compose or self.compose) + ["up", "--detach", "--wait", "--wait-timeout", "420",
            "--no-deps", "--no-build", "--force-recreate", *roles])

    def fixture(self, *, amount=1000000000, accept_in=120, refund_in=240):
        output = run(self.compose + ["run", "--rm", "--no-deps", "-T", "--entrypoint", "drex-provision-roles",
            "provision-roles", "demo-agreements", "--rpc", self.rpc, "--enrollments", "/var/lib/lift/enrollment",
            "--borrower-base-units", str(amount), "--accept-in", str(accept_in), "--refund-in", str(refund_in), "--fixture"])
        return Loan(self, json.loads(output))

    def container(self, role):
        ids = run(["docker", "ps", "--quiet", "--filter", f"label=com.docker.compose.project={self.project}",
                   "--filter", f"label=com.docker.compose.service={role}"]).decode().split()
        assert len(ids) == 1, (role, ids)
        return ids[0]

    def start(self, container):
        run(["docker", "start", container])
        wait_for(lambda: run(["docker", "inspect", "--format", "{{.State.Health.Status}}", container]).strip()
                 == b"healthy", "the restarted participant's health check")

    def url(self, role):
        return "http://" + run(["docker", "port", self.container(role), "57331"]).decode().strip()

    def launcher(self, *args):
        return run([str(self.binaries / "drex-network-status"), "--rpc", self.host_rpc, *args]).decode().strip()

    def height(self):
        return int(self.launcher().split()[-1])

    def transactions(self, account, after):
        return [tuple(line.split()) for line in self.launcher("transactions", account, str(after)).splitlines()]

    def acceptance_inbox(self):
        return run(["docker", "exec", self.container("scd"), "ls", "-1",
                    "/var/lib/lift/roles/scd/loan/inbox/acceptance"]).splitlines()

    def confirm(self, receipt, stage):
        label, transaction, block_label, block = receipt.split()
        assert (label, block_label) == (stage, "block"), receipt
        self.launcher("confirm", transaction, block)
        print(receipt, flush=True)
        return transaction, block


class Loan:
    def __init__(self, demo, fixture):
        self.demo = demo
        self.scenario = fixture["scenario"]
        self.id = self.scenario["loan"]
        self.accounts = dict(zip(ROLES, fixture["accounts"]))
        self.agreements = dict(zip(ROLES, map(bytes, fixture["agreements"])))
        self.accept_before = fixture["accept_before"]
        self.refund_height = fixture["refund_height"]

    def post(self, role, path, data=b"", *, failure=None):
        request = Request(self.demo.url(role) + path, data=data, method="POST", headers={
            "Authorization": "Bearer " + self.scenario[role]["token"], "Content-Type": "application/octet-stream",
        })
        try:
            with HTTP.open(request, timeout=320) as response:
                body = response.read().decode()
        except HTTPError as error:
            body = error.read().decode()
            if error.code != 400 or failure is None or failure not in body:
                raise RuntimeError(f"{role} {path} returned {error.code}: {body}") from error
            return body
        assert failure is None, f"{role} {path} unexpectedly succeeded"
        return body

    def register(self, *roles):
        for role in roles:
            assert self.post(role, "/loans", self.agreements[role]) == self.id

    def action(self, role, verb, *, failure=None):
        return self.post(role, f"/loans/{self.id}/{verb}", failure=failure)

    def confirm_retry(self, role, verb, stage):
        receipt = self.action(role, verb)
        assert self.action(role, verb) == receipt
        return self.demo.confirm(receipt, stage)

    def accept(self):
        self.action("fidc", "reserve")
        self.action("scd", "verify")
        self.action("borrower", "accept")


def arm_fault(control, mode):
    (control / "observed").unlink(missing_ok=True)
    (control / "next").write_text(mode)


def recovery(demo):
    proxy = demo.binaries / "examples/rpc-fault-proxy"
    bind = os.environ.get("LIFT_TEST_PROXY_BIND", "127.0.0.1")
    control = demo.work / "fault"
    control.mkdir()
    with subprocess.Popen([str(proxy), f"{bind}:0", demo.host_rpc, str(control)], stdout=subprocess.PIPE, text=True) as relay:
        try:
            port = int(relay.stdout.readline())
            borrower_proxy = demo.override("borrower-proxy", {"borrower": {
                "extra_hosts": ["host.docker.internal:host-gateway"],
                "environment": {"LIFT_RPC_URL": f"http://host.docker.internal:{port}"},
            }})
            demo.configure("borrower", compose=borrower_proxy)
            recovery_cases(demo, control)
        finally:
            try:
                demo.up(*ROLES)
            finally:
                relay.terminate()


def recovery_cases(demo, control):
    first = demo.fixture()
    # The FIDC/SCD account bytes are left in the original canonical form for the real register call.
    scd = first.agreements["scd"]
    wrong_fund = bytes.fromhex(first.accounts["borrower"][2:])
    assert scd[:len(wrong_fund)] == bytes.fromhex(first.accounts["fidc"][2:])
    first.post("scd", "/loans", wrong_fund + scd[len(wrong_fund):], failure="account differs from the enrolled fidc")
    for role in ("scd", "borrower"):
        data = first.agreements[role]
        assert int.from_bytes(data[-4:], "little") == first.refund_height
        first.post(role, "/loans", data[:-4] + first.accept_before.to_bytes(4, "little"),
                   failure="acceptance must close before refund")
    fidc = first.agreements["fidc"]
    assert int.from_bytes(fidc[-36:-32], "little") == first.refund_height
    distant_refund = (demo.height() + 70000).to_bytes(4, "little")
    first.post("fidc", "/loans", fidc[:-36] + distant_refund + fidc[-32:],
               failure="refund block exceeds the settlement expiration range")
    first.register(*ROLES)
    first.accept()

    rejected = demo.fixture(amount=1000000001, refund_in=65, accept_in=40)
    rejected.register(*ROLES)
    reserve = rejected.action("fidc", "reserve").split()[1]
    rejected.action("scd", "verify")
    rejected.action("borrower", "accept", failure="offer differs from the borrower's agreed terms")
    rejected.action("fidc", "refund", failure="reserve is refundable from block")

    second = demo.fixture(accept_in=35, refund_in=180)
    second.register(*ROLES)
    second.accept()
    borrower = demo.container("borrower")
    run(["docker", "stop", borrower])
    first.confirm_retry("scd", "settle", "settlement")
    first.action("scd", "deliver-claims", failure="delivering the borrower's payment")
    first.confirm_retry("fidc", "claim", "fidc-claim")
    assert rejected.action("scd", "unsettled").startswith(f"reserve {reserve} unspent through block ")
    print("Unsettled reserve stayed available while another loan settled and the FIDC collected", flush=True)
    demo.start(borrower)
    first.action("scd", "deliver-claims")

    after = demo.height()
    arm_fault(control, "hold")
    with ThreadPoolExecutor(max_workers=1) as pool:
        claim = pool.submit(first.action, "borrower", "claim")
        wait_for(lambda: (control / "observed").is_file() or claim.done(), "admission of the first claim")
        if not (control / "observed").is_file():
            raise RuntimeError(f"claim completed without the configured RPC fault: {claim.result()}")
        assert (control / "observed").read_text() == "admitted, response held"
        run(["docker", "kill", "--signal", "KILL", borrower])
        assert claim.exception(timeout=30) is not None
    account = first.accounts["borrower"]
    original = wait_for(lambda: demo.transactions(account, after), "confirmation of the claim before restart")
    assert len(original) == 1
    demo.start(borrower)
    assert first.confirm_retry("borrower", "claim", "borrower-claim") == original[0]
    assert demo.transactions(account, after) == original
    print("Confirmed the original claim after killing the service before the RPC reply", flush=True)

    wait_for(lambda: demo.height() >= second.accept_before, "the second loan's acceptance cutoff")
    second.action("scd", "settle", failure="")  # The snapshot predates the first confirmed claim.
    second.action("borrower", "accept")
    second.confirm_retry("scd", "settle", "settlement")
    second.action("scd", "deliver-claims")
    second.confirm_retry("fidc", "claim", "fidc-claim")
    print("Settled the second loan after its cutoff with the original consent and a fresh snapshot", flush=True)

    after = demo.height()
    arm_fault(control, "reject")
    second.action("borrower", "claim", failure="")
    assert (control / "observed").read_text() == "rejected before reaching the node"
    # The claim transaction expires after 20 blocks. Start from a block after the attempted send.
    expired = demo.height() + 20
    wait_for(lambda: demo.height() >= expired, "expiration of the rejected claim")
    assert demo.transactions(account, after) == []
    run(["docker", "stop", borrower])
    demo.start(borrower)
    receipt = second.confirm_retry("borrower", "claim", "borrower-claim")
    assert demo.transactions(account, after) == [receipt]
    print("Reclaimed the unspent note after a discarded transaction and service restart", flush=True)

    wait_for(lambda: demo.height() >= rejected.refund_height, "the rejected loan's refund window")
    rejected.confirm_retry("fidc", "refund", "refund")
    rejected.action("scd", "unsettled", failure="reserve is already spent")


def legacy_images(demo, ref):
    short = run(["git", "rev-parse", "--short=7", ref]).decode().strip()
    images = {role: f"{demo.project}-legacy-{role}:{short}" for role in ROLES}
    if all(subprocess.run(["docker", "image", "inspect", image], stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL).returncode == 0 for image in images.values()):
        return images
    source = demo.work / "legacy-source"
    source.mkdir()
    archive = run(["git", "archive", ref])
    run(["tar", "-x", "-C", str(source)], data=archive)
    for role, image in images.items():
        run(["docker", "build", "-f", str(source / "Dockerfile.roles"), "--target", role, "-t", image, str(source)],
            timeout=1200)
    return images


def upgrade(demo):
    ref = run(["git", "rev-parse", "--verify", os.environ["COMPAT_REF"] + "^{commit}"]).decode().strip()
    images = legacy_images(demo, ref)
    legacy = demo.override("legacy", {role: {"image": image} for role, image in images.items()})
    loan = demo.fixture(accept_in=65, refund_in=220)
    try:
        demo.configure(*ROLES, compose=legacy)
        # V1 could leave several openings for the same CCB. Only one is the loan to migrate.
        fidc = loan.agreements["fidc"]
        assert int.from_bytes(fidc[-36:-32], "little") == loan.refund_height
        abandoned = bytearray(fidc)
        abandoned[-36:-32] = (0).to_bytes(4, "little")
        abandoned[-32] ^= 1
        loan.post("fidc", "/reserves", bytes(abandoned), failure="reserve refund window has opened")
        extra = bytearray(fidc)
        extra_refund = demo.height() + 45
        extra[-36:-32] = extra_refund.to_bytes(4, "little")
        extra[-32] ^= 2
        old_reserve = loan.post("fidc", "/reserves", bytes(extra)).split()[1]
        funding = loan.post("fidc", "/reserves", loan.agreements["fidc"]).split()
        reserve, block, reserve_message = funding[1], funding[3], funding[-1]
        old_offer = loan.agreements["scd"][len(bytes.fromhex(loan.accounts["fidc"][2:])):]
        signed = loan.post("scd", f"/reserves/{loan.accounts['fidc']}/{reserve_message}/verify", old_offer).split()[-1]
        loan.post("borrower", f"/offers/{signed}/accept", loan.agreements["borrower"])
        print(f"Revision {ref} funded reserve {reserve} in block {block} and accepted its offer", flush=True)

        for role in ("scd", "borrower"):
            demo.configure(role)
            loan.register(role)

        unaccepted = demo.fixture(accept_in=25, refund_in=160)
        unaccepted.register("scd", "borrower")
        unaccepted.post("fidc", "/reserves", unaccepted.agreements["fidc"])
        unaccepted.action("scd", "verify")

        # The V1 borrower sent its signature without saving it locally. Move the account
        # forward with a different loan before refreshing that original consent.
        other = demo.fixture()
        other.register("scd", "borrower")
        other.post("fidc", "/reserves", other.agreements["fidc"])
        other.action("scd", "verify")
        other.action("borrower", "accept")
        other.confirm_retry("scd", "settle", "settlement")
        other.action("scd", "deliver-claims")
        other.confirm_retry("borrower", "claim", "borrower-claim")

        cutoff = max(loan.accept_before, unaccepted.accept_before)
        wait_for(lambda: demo.height() >= cutoff, "the acceptance cutoffs")
        inbox = demo.acceptance_inbox()
        unaccepted.action("borrower", "accept", failure="offer expired and the SCD could not return a prior consent")
        assert demo.acceptance_inbox() == inbox, "late acceptance sent a consent signature"
        unaccepted.action("scd", "settle", failure="no matching acceptance message for this loan")
        print("The first late acceptance left the SCD's acceptance inbox unchanged", flush=True)
        loan.action("scd", "settle", failure="")
        assert loan.action("borrower", "accept").startswith("accepted offer at block ")
        loan.action("scd", "settle")
        loan.action("scd", "deliver-claims")

        # The legacy FIDC still has a second reserve for the same CCB. Register the
        # agreement that settled so the FIDC can claim its outstanding CCB.
        demo.configure("fidc")
        loan.register("fidc")
        resumed = loan.action("fidc", "reserve").split()
        assert (resumed[1], resumed[3]) == (reserve, block)
        report = run(demo.compose + ["run", "--rm", "--no-deps", "-T", "e2e", "--rpc", demo.rpc, "e2e", "--resume"],
                     data=json.dumps(loan.scenario).encode()).decode()
        print(report, end="", flush=True)
        print(f"Settled the original reserve {reserve} after the cutoff and claimed its CCB after upgrading the FIDC", flush=True)

        wait_for(lambda: demo.height() >= extra_refund, "the additional V1 reserve's refund window")
        legacy_refund = f"/legacy-reserves/0x{extra[-32:].hex()}/refund"
        receipt = loan.post("fidc", legacy_refund)
        assert loan.post("fidc", legacy_refund) == receipt
        demo.confirm(receipt, "refund")
        print(f"Refunded the additional V1 reserve {old_reserve}", flush=True)
    finally:
        demo.up(*ROLES)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="lift-resilience-") as directory:
        {"recovery": recovery, "upgrade": upgrade}[sys.argv[1]](Demo(sys.argv[2:], Path(directory)))
