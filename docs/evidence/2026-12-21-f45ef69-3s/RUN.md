# Test run of 2026-12-21, with a block every 3 seconds

This run repeats the [test run of 2026-12-16](../2026-12-16-f45ef69/RUN.md) on the same code, with the local network producing a block every 3 seconds instead of every 12. The in-process tests and the network scenarios passed on the first attempt. The role tests failed on their first run, for two reasons that both come from the shorter block time, and passed on a second run with freshly enrolled roles. Every attempt is recorded here, with its log.

| | |
| --- | --- |
| Revision tested | `f45ef69` ("Let SCD freeze and seize individual CCBs (#21)") |
| Later changes on `main` | `94c4a4d`, `89c17e3` and `5d82868` change `README.md` and `docs/evidence` only. The code and the tests are the same. |
| Miden protocol | `b542d8ea63b31556f76873982b84eea7bb09b881` (submodule `deps/protocol`) |
| Miden node | `cb483a65e9ad45cdfe5a1297fb2c8b779ede3053` with `deps/node-credit.patch` |
| Miden client | `706173c6c4d025c3deafdd59738db417b5c8c9f8` with `deps/client-credit.patch` |
| Rust | 1.99.1 |
| Start and end | 2026-12-21T13:01:25Z to 2026-12-21T15:02:33Z |
| Machine | Apple M4 Pro laptop, 12 cores, 24 GB, macOS 27.0.1 |
| Docker | Colima, server 29.5.2, client 29.6.2, Compose 5.3.1, 4 CPUs and 16 GB (16.7 GB reported) |
| Compose project | `lift-credit-v2-ccb`, block interval 3 s |

## What differs from the run of 2026-12-16

- **Block interval.** Every command ran with `MIDEN_NODE_BLOCK_INTERVAL=3s`. The scripts default to `12s`. Nothing else was changed: no code, no test and no timeout.
- **A new network.** The Docker machine of the earlier run no longer existed. This run built the node images and started a new chain. The earlier run used a chain that already existed.
- **Cold builds.** Step 1 compiled its dependencies, and step 2 built its image. Their durations include that, and the table says how much.
- **Time stamps.** Each line of the logs of steps 2 and 3 starts with the UTC time at which the line was printed.

## Steps

| Step | Command | Result | Passed | Duration | Log |
| --- | --- | --- | --- | --- | --- |
| 1 | `cargo +1.99.1 test --locked -p drex-credit` | passed | 17 of 17 tests | 230 s, of which 134 s compiling | [1-cargo-test.log](1-cargo-test.log) |
| 2 | `./scripts/credit-v2 credit-e2e` | passed | 7 of 7 scenarios | 2783 s: 952 s to build the image and start the new network, then 1831 s (30 min 31 s) for the scenarios | [2-credit-e2e.log](2-credit-e2e.log) |
| 3a, run 1 | `./scripts/credit-v2 credit-roles-reset` | done | not a test | under 1 s | [log](3a-run1-credit-roles-reset.log) |
| 3b, run 1 | `./scripts/credit-v2 credit-roles-up` | started | not a test | 650 s, with the image build | [log](3b-run1-credit-roles-up.log) |
| 3c, run 1 | `./scripts/credit-v2 credit-roles-check` | passed | ends with "Provisioner isolation passed" | 23 s | [log](3c-run1-credit-roles-check.log) |
| 3d, run 1, attempt 1 | `./scripts/credit-v2 credit-roles-verify` | **failed** | stopped in `setup` | 152 s | [log](3d-run1-attempt1-credit-roles-verify.log) |
| 3d, run 1, attempt 2 | same | **failed** | 10 stages passed, stopped in `ccb-freeze` | 740 s | [log](3d-run1-attempt2-credit-roles-verify.log) |
| 3d, run 1, attempt 3 | same | **failed** | stopped in `setup` | 4 s | [log](3d-run1-attempt3-credit-roles-verify.log) |
| 3a, run 2 | `./scripts/credit-v2 credit-roles-reset` | done | not a test | 11 s | [log](3a-run2-credit-roles-reset.log) |
| 3b, run 2 | `./scripts/credit-v2 credit-roles-up` | started | not a test | 230 s | [log](3b-run2-credit-roles-up.log) |
| 3c, run 2 | `./scripts/credit-v2 credit-roles-check` | passed | ends with "Provisioner isolation passed" | 8 s | [log](3c-run2-credit-roles-check.log) |
| 3d, run 2 | `./scripts/credit-v2 credit-roles-verify` | passed | 16 of 16 stages, 346 checks and 75 expected refusals printed | 1547 s (25 min 47 s) | [log](3d-run2-credit-roles-verify.log) |

Before step 2, `./scripts/credit-v2 build-node` built the five node images in 756 s. It is not a test.

Durations next to those of 2026-12-16:

| Step | At 12 s a block | At 3 s a block |
| --- | --- | --- |
| 2, the seven scenarios | 2843 s | 1831 s, without the image build and the network start |
| 3d, the role tests | 2633 s | 1547 s, in the run that passed |

A block comes four times as often, and the tests took about two thirds of the time. The rest of the time is proving and the tests' own waits, which do not depend on the block interval.

## The three failed attempts of the role tests

**Attempt 1: the starting claims expired.** A transfer of the stablecoin or of a CCB expires 20 blocks after its reference block (`TRANSFER_EXPIRATION` in `crates/credit/src/bond.rs`). That is 240 s at 12 s a block and 60 s at 3 s a block. After enrolment, four account holders each claim their starting balance on their own, at the same moment, and each proof is the first one that its backend makes. The four proofs took 54 to 56 s together on 4 CPUs, and the node refused all four:

```
claim failed: submitting creditor-claims-notes, 56s after executing it at reference block 835: ... invalid request parameters (transaction expired)
```

Each backend claimed again by itself, and all four claims were in block 898. That was about three minutes later, after the 120 s that the test waits for a starting balance. In run 2 the same four claims did not expire: three were in block 1259 and one in block 1260.

**Attempt 2: the freeze was refused while a block arrived.** This attempt started when the claims had landed. Ten stages passed, from `setup` to `sale`. In `ccb-freeze`, SCD's backend answered the freeze with "catching up the CCB tracker". Before it signs a freeze or a seizure, the backend reads the chain up to the newest block and then requires that no newer block exists (`check_order` in `crates/ccb-runner/src/credit/web/originator.rs`). If a block arrives in between, it refuses, and the request has to be sent again. The test does not send it again. At 3 s a block this happens four times as often as at 12 s. In run 2 the same stage passed.

**Attempt 3: state left by attempt 2.** Attempt 2 stopped in the middle of a stage that switches off automatic claiming for one account. The `setup` stage expects freshly enrolled roles and stopped at once. This has nothing to do with the block time. Run 2 therefore started with `credit-roles-reset`.

What this means for a network with 3 s blocks: a party has 60 s, less two blocks, to prove and submit a transfer, and a slow or busy machine can miss that. The backends prove again by themselves, so no asset was lost and no state was wrong. The freeze and the seizure need a retry when a block arrives while the backend catches up.

## Results by name

Steps 1 and 2: all 17 in-process tests and all 7 network scenarios (`bond`, `escrow-reclaim`, `confiscation`, `tracking`, `bond-tracking`, `collateral`, `pool`) passed. The names of the tests are those in the [run of 2026-12-16](../2026-12-16-f45ef69/RUN.md#results-by-name).

Step 3d:

| Name | Run 1 | Run 2 |
| --- | --- | --- |
| Role stage `setup` | failed in attempt 1, passed in attempt 2, failed in attempt 3 | pass |
| Role stage `tracking` | pass (attempt 2) | pass |
| Role stage `bond-open` | pass (attempt 2) | pass |
| Role stage `bond-fund` | pass (attempt 2) | pass |
| Role stage `bond-issue` | pass (attempt 2) | pass |
| Role stage `bond-close` | pass (attempt 2) | pass |
| Role stage `reclaim-open` | pass (attempt 2) | pass |
| Role stage `reclaim-cancel` | pass (attempt 2) | pass |
| Role stage `reclaim-close` | pass (attempt 2) | pass |
| Role stage `sale` | pass (attempt 2) | pass |
| Role stage `ccb-freeze` | failed (attempt 2) | pass |
| Role stage `ccb-seize` | not reached | pass |
| Role stage `ccb-recover` | not reached | pass |
| Role stage `confiscation` | not reached | pass |
| Role stage `private-controls` | not reached | pass |
| Role stage `pool` | not reached | pass |
| Role check between stages: duplicate escrow acknowledged once | pass (attempt 2) | pass |
| Role check between stages: forged messages rejected (`check-forgery`, four roles) | pass (attempt 2) | pass |

The log of run 2 lists 93 transactions of the roles and 20 that the network executed, the same numbers as on 2026-12-16. All are in a block.

## Time between steps of the flow

These are read from the block numbers in the log of step 3d, run 2. One block is 3 s. The test drives the roles one after the other and waits for each to see the previous step, so these are the times of a scripted flow on one machine, not the fastest possible.

| What | Blocks | At 3 s a block | On 2026-12-16, at 12 s a block |
| --- | --- | --- | --- |
| Private payment between the funds: from the block with the payment to the block in which the receiver claims it (two payments) | 4 and 7 | 12 and 21 s | 1 and 2 blocks, 12 and 24 s |
| Issuance: from the block with the fund's escrow to the block with the issuance (three issuances) | 7, 8 and 8 | 21 to 24 s | 2 to 3 blocks, 24 to 36 s |
| Issuance, end to end: from the borrower's authorization until the fund holds the CCB and the borrower the principal | 17 | 51 s | 5 blocks, 60 s |
| Whole flow with a resale: from the authorization to the burn of the CCB | 52 | 156 s | 17 blocks, 204 s |
| Repayment: from the borrower's repayment to the holder's collection (two repayments) | 6 and 6 | 18 s | 2 blocks, 24 s |
| After a resale: from the purchase to the new holder's collection | 7 | 21 s | 2 blocks, 24 s |
| Seizure: from the freeze to the seizure, which waits 20 blocks | 24 | 72 s | 21 blocks, 252 s |
| From a transaction's reference block to its block, over the 52 transactions below | median 3, 2 to 7 | median 9 s, 6 to 21 s | not recorded |

With a block every 3 s, a step no longer waits for the block. It waits for the proof: a transaction that takes 8 s to prove spans three blocks. That is why the times in seconds fall by a quarter or less, although the block comes four times as often. The seizure is the exception. Its wait is a number of blocks, so it falls from about four minutes to about one.

## Proving time per transaction

Each role backend measures how long it takes to prove each of its own transactions and keeps that in its transaction record (`proof.millis`). The numbers below were read from the seven role backends' own APIs right after step 3d of run 2. The limits are those of the run of 2026-12-16: only the last 30 transactions of a backend, role tests only, proving only.

| Kind of transaction | Proved by | Count | Median | Maximum |
| --- | --- | --- | --- | --- |
| `accept-repayment` | investor | 2 | 4.6 s | 4.7 s |
| `authorize-loan` | borrower | 1 | 3.1 s | 3.1 s |
| `borrower-claims-notes` | borrower | 3 | 3.4 s | 3.4 s |
| `borrower-sends-payment` | borrower | 2 | 8.3 s | 8.4 s |
| `burn-bond` | originator | 2 | 3.9 s | 3.9 s |
| `buy-from-pool` | investor | 1 | 3.2 s | 3.2 s |
| `claim-bond` | creditor, investor | 2 | 4.0 s | 4.3 s |
| `claim-pool-loan` | creditor | 2 | 3.2 s | 3.3 s |
| `creditor-claims-notes` | creditor | 1 | 3.2 s | 3.2 s |
| `freeze-bond` | originator | 1 | 3.9 s | 3.9 s |
| `fund-loan` | creditor | 1 | 8.2 s | 8.2 s |
| `holder-claims-notes` | holder | 1 | 11.8 s | 11.8 s |
| `holder-sends-payment` | holder | 1 | 8.4 s | 8.4 s |
| `issue-credit` | originator | 1 | 13.5 s | 13.5 s |
| `issuer-sends-block-note` | authority | 2 | 3.4 s | 3.5 s |
| `issuer-sends-confiscate-note` | authority | 1 | 3.1 s | 3.1 s |
| `issuer-sends-freeze-note` | authority | 2 | 3.4 s | 3.4 s |
| `issuer-sends-mint-to-borrower` | authority | 3 | 3.2 s | 3.5 s |
| `issuer-sends-mint-to-creditor` | authority | 1 | 3.5 s | 3.5 s |
| `issuer-sends-mint-to-recovery` | authority | 1 | 3.2 s | 3.2 s |
| `issuer-sends-unblock-note` | authority | 3 | 3.2 s | 3.4 s |
| `issuer-sends-unfreeze-note` | authority | 2 | 3.3 s | 3.5 s |
| `pledge-bond` | creditor | 4 | 3.2 s | 3.3 s |
| `reclaim-pledge` | creditor | 2 | 3.2 s | 3.3 s |
| `reclaim-repayment` | borrower | 1 | 3.4 s | 3.4 s |
| `recovery-claims-notes` | recovery | 2 | 3.2 s | 3.3 s |
| `redeem-bond` | creditor | 1 | 3.2 s | 3.2 s |
| `repay` | borrower | 2 | 8.4 s | 8.6 s |
| `take-loan` | borrower | 1 | 4.2 s | 4.2 s |
| `take-pool-bond` | creditor, investor | 2 | 3.3 s | 3.5 s |
| `unfreeze-bond` | originator | 1 | 4.1 s | 4.1 s |
| **All** | | **52** | **3.4 s** | **13.5 s** |

44 of the 52 took under 5 s. On 2026-12-16 the median was 3.5 s and the longest 20.1 s, so the block interval does not change the proving time. Run 1 was slower: the 33 transactions its backends held after attempt 2 had a median of 5.8 s and a longest of 24.6 s (an issuance). We did not find out why.

## Redactions

The logs were searched for tokens, passwords, keys, e-mail addresses, IP addresses and local paths that contain a user name.

- **Redacted:** the home directory in `1-cargo-test.log`, 16 times, replaced by `<home>`.
- **Nothing else was changed.** No API token of a role backend is in any log. The only long hexadecimal strings without a `0x` prefix are Docker image digests.
