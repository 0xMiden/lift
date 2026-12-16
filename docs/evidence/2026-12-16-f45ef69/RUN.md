# Test run of 2026-12-16

All three kinds of tests of the credit flow were run once, in order, on one machine. Every step passed on the first attempt. Nothing was retried. The logs in this folder are the full output of each step.

| | |
| --- | --- |
| Revision tested | `f45ef69` (`f45ef69e` on `main`, "Let SCD freeze and seize individual CCBs (#21)") |
| Later changes on `main` | `94c4a4d` and `89c17e3` change `README.md` only. The code and the tests are the same. |
| Miden protocol | `b542d8ea63b31556f76873982b84eea7bb09b881` (submodule `deps/protocol`) |
| Miden node | `cb483a65e9ad45cdfe5a1297fb2c8b779ede3053` with `deps/node-credit.patch` |
| Miden client | `706173c6c4d025c3deafdd59738db417b5c8c9f8` with `deps/client-credit.patch` |
| Rust | 1.99.1 |
| Start and end | 2026-12-16T15:46:03Z to 2026-12-16T17:37:50Z |
| Machine | Apple M4 Pro laptop, 12 cores, 24 GB, macOS 27.0.1 |
| Docker | Colima, server 29.5.2, client 29.6.2, Compose 5.3.1, 4 CPUs and 16 GB (16.7 GB reported) |
| Compose project | `lift-credit-v2-ccb`, block interval 12 s |

## Steps

| Step | Command | Result | Passed | Duration | Log |
| --- | --- | --- | --- | --- | --- |
| 1 | `cargo +1.99.1 test --locked -p drex-credit` | passed | 17 of 17 tests | 176 s (2 min 56 s) | [1-cargo-test.log](1-cargo-test.log) |
| 2 | `./scripts/credit-v2 credit-e2e` | passed | 7 of 7 scenarios | 2843 s (47 min 23 s) | [2-credit-e2e.log](2-credit-e2e.log) |
| 3a | `./scripts/credit-v2 credit-roles-reset` | done | not a test | 1 s | [3a-credit-roles-reset.log](3a-credit-roles-reset.log) |
| 3b | `./scripts/credit-v2 credit-roles-up` | started | not a test | 285 s (4 min 45 s) | [3b-credit-roles-up.log](3b-credit-roles-up.log) |
| 3c | `./scripts/credit-v2 credit-roles-check` | passed | ends with "Provisioner isolation passed" | 14 s | [3c-credit-roles-check.log](3c-credit-roles-check.log) |
| 3d | `./scripts/credit-v2 credit-roles-verify` | passed | 16 of 16 stages, 346 checks and 75 expected refusals printed | 2633 s (43 min 53 s) | [3d-credit-roles-verify.log](3d-credit-roles-verify.log) |

Notes on the steps:

- **Step 1** ran with the dependencies already compiled. A first build takes longer.
- **Step 2** ran on the local network that already existed. It started its stopped containers.
- **Step 3a** is not in the list of tests. The role tests need freshly enrolled parties, so the role volumes were reset once before step 3b. The chain and the explorer were kept.
- **Where it ran.** The in-process tests ran in a new checkout of `f45ef69`. Steps 2 and 3 were launched from another checkout of the same commit, which holds the local network's data.

## Results by name

| Kind | Name | Result |
| --- | --- | --- |
| In-process test, `composability.rs` | `a_bond_is_pledged_redeemed_and_liquidated` | pass |
| In-process test, `flow.rs` | `a_saved_fund_offer_verifies_all_commitments_without_private_loan_identifiers` | pass |
| In-process test, `composability.rs` | `an_unfilled_pledge_binds_the_lender_and_returns_to_the_depositor` | pass |
| In-process test, `flow.rs` | `ccb_replacement_chain_preserves_issuance_order_and_final_restriction` | pass |
| In-process test, `flow.rs` | `ccb_replacement_chain_rejects_cycles` | pass |
| In-process test, `flow.rs` | `credit_issuance_and_repayment_with_the_policy_stablecoin` | pass |
| In-process test, `composability.rs` | `freezing_a_bond_stops_pending_pool_deposits_and_redemptions` | pass |
| In-process test, `flow.rs` | `issuer_blocks_confiscates_and_remints_through_notes` | pass |
| In-process test, `flow.rs` | `issuer_controls_bind_a_private_holder` | pass |
| In-process test, `tracking.rs` | `ledgers_match_the_wallets_and_the_supply` | pass |
| In-process test, `composability.rs` | `only_listed_accounts_take_the_bond` | pass |
| In-process test, `tracking.rs` | `originator_tracks_private_bond_transfers` | pass |
| In-process test, `flow.rs` | `rejection_messages_are_the_protocol_ones` | pass |
| In-process test, `flow.rs` | `sale_and_repayment_are_all_or_nothing` | pass |
| In-process test, `flow.rs` | `seizure_with_open_payment_requires_reclaim_and_pays_only_the_replacement_holder` | pass |
| In-process test, `flow.rs` | `signed_scd_issues_the_fund_bond_and_the_exact_private_principal` | pass |
| In-process test, `composability.rs` | `the_pool_releases_a_bond_only_by_its_rules` | pass |
| Network scenario | `bond` | pass |
| Network scenario | `escrow-reclaim` | pass |
| Network scenario | `confiscation` | pass |
| Network scenario | `tracking` | pass |
| Network scenario | `bond-tracking` | pass |
| Network scenario | `collateral` | pass |
| Network scenario | `pool` | pass |
| Role stage | `setup` | pass |
| Role stage | `tracking` | pass |
| Role stage | `bond-open` | pass |
| Role stage | `bond-fund` | pass |
| Role stage | `bond-issue` | pass |
| Role stage | `bond-close` | pass |
| Role stage | `reclaim-open` | pass |
| Role stage | `reclaim-cancel` | pass |
| Role stage | `reclaim-close` | pass |
| Role stage | `sale` | pass |
| Role stage | `ccb-freeze` | pass |
| Role stage | `ccb-seize` | pass |
| Role stage | `ccb-recover` | pass |
| Role stage | `confiscation` | pass |
| Role stage | `private-controls` | pass |
| Role stage | `pool` | pass |
| Role check between stages | duplicate escrow acknowledged once | pass |
| Role check between stages | forged messages rejected (`check-forgery`, four roles) | pass |

## Proving time per transaction

Each role backend measures how long it takes to prove each of its own transactions and keeps that in its transaction record (`proof.millis`, set in `crates/ccb-runner/src/credit/mod.rs` and stored by `crates/ccb-runner/src/credit/record.rs`). The numbers below were read from the seven role backends' own APIs right after step 3d.

Limits of these numbers:

- **Only recent transactions.** A backend shows at most its last 30 transactions, and a backend that the role tests restarted may show fewer than it proved. The table covers 52 transactions, not every transaction of the run.
- **Role tests only.** The scenario runner of step 2 measures the same time but keeps it in memory and writes it nowhere, so step 2 has no proving times.
- **Proving only.** The time excludes executing the transaction and waiting for its block. Transactions the network executes itself are not included.

| Kind of transaction | Proved by | Count | Median | Maximum |
| --- | --- | --- | --- | --- |
| `accept-repayment` | investor | 2 | 4.3 s | 4.6 s |
| `authorize-loan` | borrower | 1 | 3.1 s | 3.1 s |
| `borrower-claims-notes` | borrower | 3 | 3.4 s | 3.4 s |
| `borrower-sends-payment` | borrower | 2 | 8.5 s | 8.8 s |
| `burn-bond` | originator | 2 | 4.2 s | 4.5 s |
| `buy-from-pool` | investor | 1 | 3.5 s | 3.5 s |
| `claim-bond` | creditor, investor | 2 | 4.6 s | 4.9 s |
| `claim-pool-loan` | creditor | 2 | 3.2 s | 3.3 s |
| `creditor-claims-notes` | creditor | 1 | 3.2 s | 3.2 s |
| `freeze-bond` | originator | 1 | 3.9 s | 3.9 s |
| `fund-loan` | creditor | 1 | 8.8 s | 8.8 s |
| `holder-claims-notes` | holder | 1 | 16.3 s | 16.3 s |
| `holder-sends-payment` | holder | 1 | 8.9 s | 8.9 s |
| `issue-credit` | originator | 1 | 20.1 s | 20.1 s |
| `issuer-sends-block-note` | authority | 2 | 3.1 s | 3.2 s |
| `issuer-sends-confiscate-note` | authority | 1 | 3.6 s | 3.6 s |
| `issuer-sends-freeze-note` | authority | 2 | 3.4 s | 3.4 s |
| `issuer-sends-mint-to-borrower` | authority | 3 | 3.3 s | 3.5 s |
| `issuer-sends-mint-to-creditor` | authority | 1 | 2.9 s | 2.9 s |
| `issuer-sends-mint-to-recovery` | authority | 1 | 3.1 s | 3.1 s |
| `issuer-sends-unblock-note` | authority | 3 | 3.3 s | 3.4 s |
| `issuer-sends-unfreeze-note` | authority | 2 | 3.5 s | 3.9 s |
| `pledge-bond` | creditor | 4 | 3.4 s | 3.9 s |
| `reclaim-pledge` | creditor | 2 | 3.4 s | 3.5 s |
| `reclaim-repayment` | borrower | 1 | 3.7 s | 3.7 s |
| `recovery-claims-notes` | recovery | 2 | 3.2 s | 3.3 s |
| `redeem-bond` | creditor | 1 | 4.0 s | 4.0 s |
| `repay` | borrower | 2 | 8.9 s | 9.1 s |
| `take-loan` | borrower | 1 | 4.2 s | 4.2 s |
| `take-pool-bond` | creditor, investor | 2 | 3.5 s | 3.6 s |
| `unfreeze-bond` | originator | 1 | 3.8 s | 3.8 s |
| **All** | | **52** | **3.5 s** | **20.1 s** |

## Redactions

The logs were searched for tokens, passwords, keys, e-mail addresses, IP addresses and local paths that contain a user name.

- **Redacted:** the home directory in `1-cargo-test.log`, 16 times, replaced by `<home>`. It appeared in the paths of the compiled test binaries.
- **Nothing else was changed.** No API token of a role backend is in any log. The only long hexadecimal strings without a `0x` prefix are Docker image digests. The word "token" appears only in volume names and in the phrase "token supply".
