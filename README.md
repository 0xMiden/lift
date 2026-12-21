# LIFT · Credit issuance

This repository is a working demo of credit issuance on Miden, a blockchain that keeps balances and transfers private. A borrower authorizes a loan, a fund pays for it, and the lender (SCD) issues a CCB to the fund and pays the borrower in one transaction. The CCB can then be resold, repaid, frozen, seized or pledged to a lending pool, and a stablecoin issuer supervises the cash. The code says "bond" where LIFT says "CCB". They are the same thing.

## Start here

This section has three parts: run the demo, run the tests, and find the test for each thing LIFT asked for. Everything after it is reference material.

### 1. Run the full demo

#### What you need

- **Docker with Docker Compose, and 16 GB of memory for Docker.** The demo runs a local network (a node, three validators, a prover and the explorer), seven role backends that each prove their own transactions, and the lending pool's read-only backend. Everything is built inside Docker.
- **`git`, `make`, `bash` and `openssl`.** The launcher uses them on your machine.
- **Internet access for the first run.** The launcher fetches the pinned protocol, node and client sources from GitHub, and Docker pulls its base images.
- **A browser.**
- **The Rust toolchain 1.99.1**, only for the in-process tests in part 2. [`rust-toolchain.toml`](rust-toolchain.toml) pins it, so `rustup` installs it on first use. The demo itself does not need Rust on your machine.
- **Node.js**, only for the optional view tests (20.9 or later) and browser walks (22 or later, with Chrome). See [Verification](#verification).

The desks listen on ports 3210 and 3221 to 3229 of your machine, and the network's RPC on 57494. They must be free.

#### Start the demo

```sh
git clone https://github.com/0xMiden/lift.git
cd lift
git submodule update --init deps/protocol
./scripts/credit-v2 build-node            # once: builds the five images of the local network
make demo                                 # starts the network, the desks, the shared demo and the explorer
./scripts/credit-v2 credit-roles-claim    # waits until every account holds its starting balance
```

The last command ends with these lines. The desks are ready then.

```text
the creditor holds its starting balance
the investor holds its starting balance
the borrower holds its starting balance
the holder holds its starting balance
```

Everything runs in the Docker Compose project `lift-credit-v2-ccb`. Its data is under `.drex/credit-v2/` in the checkout and in Docker volumes.

#### How long it takes

Measured on an Apple M4 Pro laptop (12 cores, 24 GB) with Docker set to 4 CPUs and 16 GB.

| Step | First time | Later |
| --- | --- | --- |
| `./scripts/credit-v2 build-node` | About 11 minutes. Compiling the node takes 10 of them. | A few seconds |
| `make demo` | About 14 minutes. It compiles the role backends and builds the desks. | 5 to 9 minutes |
| `./scripts/credit-v2 credit-roles-claim` | Seconds to a few minutes | Seconds |

#### The desks

Each party has its own desk with its own backend, keys and wallet. Open each desk in its own window.

| Desk | Local URL | Who it is |
| --- | --- | --- |
| SCD (originator) | [localhost:3221](http://localhost:3221) | The lender. It proposes loans, issues CCBs, and can freeze or seize a CCB. |
| FIDC 1 (first fund) | [localhost:3222](http://localhost:3222) | A fund. It pays for loans and holds, sells or pledges CCBs. |
| FIDC 2 (second fund) | [localhost:3223](http://localhost:3223) | A second fund. It can pay for a loan or buy a CCB from FIDC 1. |
| Company A (borrower) | [localhost:3224](http://localhost:3224) | The borrower. It accepts terms, receives the loan and repays. |
| Stablecoin issuer (token authority) | [localhost:3225](http://localhost:3225) | The issuer of the cash. It sees balances and can block, freeze, confiscate and re-issue. |
| Company B (account holder) | [localhost:3226](http://localhost:3226) | An account outside the loans. The issuer's controls are shown on it. |
| Recovery account (forced transfer) | [localhost:3228](http://localhost:3228) | It receives what the issuer re-issues after a confiscation. |
| Lending pool (read-only) | [localhost:3229](http://localhost:3229) | An account without an operator that lends against a CCB. Its desk has no buttons. |
| Shared demo | [localhost:3210](http://localhost:3210) | All parties in one application, one page per party. It has no lending pool. |
| Explorer (Midenscan) | [explorer.localhost:3227](http://explorer.localhost:3227) | The public view of the chain: blocks, transactions and accounts. |

The accounts start with these stablecoin balances: FIDC 1 and FIDC 2 hold 1,000 each, Company A holds 50, Company B holds 500 and the lending pool holds 1,000.

#### Walk-through

Use the eight desks, not the shared demo. Each desk opens in the Business view, and the button labels below are the ones of that view.

How the desks behave:

- A button starts a real transaction on the local network. The desk's backend proves it, and the network puts it into a block. A block is produced every 12 seconds.
- A desk reports each step as running and then as done. It updates by itself. There is no need to reload.
- A step at one desk shows at the next desk a few seconds after its block.
- Wallets accept incoming payments and CCBs by themselves, so those steps have no button.

**A loan, a resale and the repayment**

| # | Desk | What to do | What to expect |
| --- | --- | --- | --- |
| 1 | SCD | Under **Propose a loan**, enter Principal `100` and Interest % `10`. Press **Send the terms**. | The loan appears as "Awaiting borrower authorization". Nothing is on the chain yet. |
| 2 | Company A | Press **Accept the terms**. | The loan shows "Authorized · awaiting funding". The borrower's authorization is on the chain. |
| 3 | SCD | Wait for "Authorized · choose a fund". Choose FIDC 1 under Fund and press **Offer loan**. | "Offered to the fund". |
| 4 | FIDC 1 | Wait for "Offered for funding". Press **Fund the loan**. | "Funds reserved for issuance". The fund's 100 are locked for this loan. |
| 5 | SCD | Nothing to press. SCD issues by itself once it sees the authorization and the reserved funds. Allow a few blocks. | SCD reports "Issue (automatic): done." FIDC 1 shows "Holds the bond · awaiting repayment". Company A shows "Principal received · repayment due" and holds 150. |
| 6 | FIDC 1 | Enter a Price, for example `100`, and press **Offer the bond to FIDC 2 (second fund)**. | "Offered for sale · awaiting the buyer". |
| 7 | FIDC 2 | Wait for "Bond offered to this fund · ready to buy". Press **Buy the bond**. | FIDC 2 shows "Holds the bond · awaiting repayment". FIDC 1 receives the price and lists the loan under **Sold**. |
| 8 | Company A | Press **Repay**. | "Payment sent · awaiting collection". SCD forwards the payment to the fund that holds the CCB now. |
| 9 | FIDC 2 | Wait for "Holds the bond · repayment ready to collect". Press **Accept the repayment**. | FIDC 2 receives 110 and returns the CCB to SCD. |
| 10 | SCD | Nothing to press. SCD burns the returned CCB. Open the **Repaid** tab. | "Repaid · bond cancelled". |

**The stablecoin controls**

The network itself executes each control of the issuer, so allow a few blocks per step.

| # | Desk | What to do | What to expect |
| --- | --- | --- | --- |
| 11 | Stablecoin issuer | Press **Open the supervisory view**. | The table fills with every account's balance. A line under it says "Adds up" once the balances match the public supply. |
| 12 | Stablecoin issuer | In the row of Company B, press **Block**. | The row shows "Blocked". |
| 13 | Company B | Enter amount `1` and press **Send a confidential payment**. | The desk reports the payment as refused: "This account is blocked. Nothing was sent." |
| 14 | Stablecoin issuer | In the row of Company B, enter `100` and press **Freeze**. | Frozen shows 100 and Available falls to 400. **Unfreeze** with the same amount undoes it. |
| 15 | Stablecoin issuer | In the row of Company B, keep `300` and press **Confiscate**. This works only while the account is blocked. | Confiscated shows 300. The supply falls by 300. |
| 16 | Stablecoin issuer | Press **Re-issue 300 to the recovery account**. | The supply is back. The Recovery account desk shows 300 once it has accepted them. |
| 17 | Stablecoin issuer | In the row of Company B, press **Unblock**. | Company B can pay again, from what is left available. |

**Freeze and seize a CCB**

First create a second loan: repeat steps 1 to 5 with FIDC 1 as the fund.

| # | Desk | What to do | What to expect |
| --- | --- | --- | --- |
| 18 | SCD | Open the **Issued** tab and press **Freeze CCB** on the loan. | SCD shows "CCB frozen". FIDC 1 shows "CCB frozen · transfers and collection paused" and cannot sell, pledge or collect. |
| 19 | SCD | Press **Unfreeze CCB**. | The loan continues as before. |
| 20 | SCD | Press **Freeze CCB** again and leave the CCB frozen for 20 blocks, about 4 minutes. | Until then SCD does not offer the seizure. Earlier transfers of the CCB must expire first. |
| 21 | SCD | Tick the confirmation that names FIDC 2 and press **Seize and replace CCB**. | The old CCB is disabled for good. FIDC 2 receives a replacement with the same terms and shows "Holds the bond · awaiting repayment". FIDC 1 lists the loan under **Closed**. |
| 22 | Company A, then FIDC 2 | Press **Repay**, then **Accept the repayment** at FIDC 2. | Only FIDC 2, the new holder, is paid. SCD burns the replacement. |

If Company A had already paid before the seizure, its desk offers **Recover repayment** 20 blocks after that payment. Press it, wait for the cash to return, then press **Repay**.

**The lending pool**

First create a third loan: repeat steps 1 to 5 with FIDC 1 as the fund.

| # | Desk | What to do | What to expect |
| --- | --- | --- | --- |
| 23 | FIDC 1 | Enter a Loan amount, for example `80`, and press **Borrow against the CCB**. | "Sent to the lending pool · awaiting its loan", then "Pledged to the lending pool". FIDC 1 receives 80. The Lending pool desk lists the CCB. This step is public. |
| 24a | FIDC 1 | To get the CCB back, press **Redeem the CCB** within 20 blocks, about 4 minutes. | FIDC 1 pays 81, the loan plus the pool's 2% fee rounded down, and holds the CCB again. |
| 24b | FIDC 2 | Or let the 20 blocks pass. Then press **Buy the CCB from the pool**. | FIDC 2 pays 81 and holds the CCB. FIDC 1 keeps the 80. |
| 25 | Company A, then the holder | Press **Repay**, then **Accept the repayment** at the fund that holds the CCB. | That fund is paid, and SCD burns the CCB. |

The reference sections explain each part in more detail: [Credit issuance on the network](#credit-issuance-on-the-network), [Freeze or seize a CCB](#freeze-or-seize-a-ccb) and [The lending pool](#the-lending-pool).

#### Stop and reset

Stop the demo. All data stays, and `make demo` starts it again where it was.

```sh
./scripts/credit-v2 credit-roles-down    # the eight desks and their backends
./scripts/credit-v2 credit-web-down      # the shared demo
./scripts/credit-v2 roles-down           # the network and the explorer
```

Reset the desks. This discards every party's wallet, keys and loans. The chain stays. The next start creates fresh parties with their starting balances.

```sh
./scripts/credit-v2 credit-roles-reset
make demo
./scripts/credit-v2 credit-roles-claim
```

The shared demo has its own reset: **Start a fresh scenario** on its [Network page](http://localhost:3210/network).

### 2. Run the tests

There are three kinds of tests.

- **In-process tests** run the notes and the token contracts on Miden's in-process chain, without a network or Docker. [Tests](crates/credit/tests)
- **Network scenarios** run the same flows as proven transactions against the local network. [Runner](crates/ccb-runner/src/credit)
- **Role tests** drive the seven role backends of the demo through their own APIs, restart some of them in the middle of a loan, and read the lending pool's public state. [Drivers](verification/credit-roles)

Times are from the machine described above.

**In-process tests.** About 3 minutes once the dependencies are compiled. The first build takes longer.

```sh
git submodule update --init deps/protocol
./scripts/prepare-credit-sdk.sh
cargo +1.99.1 test --locked -p drex-credit
```

A pass prints one result line per test file: 5 tests in `composability.rs`, 10 in `flow.rs` and 2 in `tracking.rs`.

```text
test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 40.71s
test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 28.01s
test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 24.74s
```

**Network scenarios.** About 50 minutes for all seven. They start the local network if it is not running.

```sh
./scripts/credit-v2 build-node    # once, as for the demo
./scripts/credit-v2 credit-e2e
```

Each scenario ends with its own line. A pass of all seven ends with the last of these.

```text
== bond passed ==
== escrow-reclaim passed ==
== confiscation passed ==
== tracking passed ==
== bond-tracking passed ==
== collateral passed ==
== pool passed ==
```

**Role tests.** They need the demo running with freshly started parties, so run them after `make demo` and before you click through the desks, or after a reset. The first command takes a few seconds. The second took about 35 minutes before the three `ccb-` stages were added.

```sh
./scripts/credit-v2 credit-roles-claim
./scripts/credit-v2 credit-roles-check     # keys, storage, API and desk isolation
./scripts/credit-v2 credit-roles-verify    # every scenario through the role APIs
```

The first check ends with `Provisioner isolation passed`. The second prints one line per stage and ends like this.

```text
passed: private-controls
passed: pool
passed: all stages
```

**Run a single test.**

```sh
# one in-process test, by file and name
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing

# one network scenario
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e
```

`CREDIT_SCENARIO` accepts `bond`, `escrow-reclaim`, `confiscation`, `tracking`, `bond-tracking`, `collateral`, `pool` and `all`.

The role tests cannot run a single stage. The stages build on each other and on restarts between them, so `credit-roles-verify` always runs all of them in this order: `setup`, `tracking`, `bond-open`, `bond-fund`, `bond-issue`, `bond-close`, `reclaim-open`, `reclaim-cancel`, `reclaim-close`, `sale`, `ccb-freeze`, `ccb-seize`, `ccb-recover`, `confiscation`, `private-controls`, `pool`. To read one stage, search the output for `passed: <stage>` and read upwards.

**Pinned revisions.** All tests and the demo use these.

| Component | Revision | Where it is pinned |
| --- | --- | --- |
| Miden protocol | `b542d8ea63b31556f76873982b84eea7bb09b881` | The submodule `deps/protocol` |
| Miden node | `cb483a65e9ad45cdfe5a1297fb2c8b779ede3053`, with [`deps/node-credit.patch`](deps/node-credit.patch) | [`scripts/prepare-credit-node.sh`](scripts/prepare-credit-node.sh) |
| Miden client | `706173c6c4d025c3deafdd59738db417b5c8c9f8`, with [`deps/client-credit.patch`](deps/client-credit.patch) | [`scripts/prepare-credit-sdk.sh`](scripts/prepare-credit-sdk.sh) |
| Rust | 1.99.1 | [`rust-toolchain.toml`](rust-toolchain.toml) |

### Evidence for the LIFT review (D8 to D10)

**Recorded results.** The [test run of 2026-12-16](docs/evidence/2026-12-16-f45ef69/RUN.md) has the full output of all three kinds of tests, with every test, scenario and stage by name, so the results can be read without running anything.

**The same tests with a block every 3 seconds.** The demo's network produces a block every 12 seconds. The [test run of 2026-12-21](docs/evidence/2026-12-21-f45ef69-3s/RUN.md) repeats all three kinds of tests on the same code with `MIDEN_NODE_BLOCK_INTERVAL=3s`. The in-process tests and the network scenarios passed on the first attempt. The role tests failed on their first run and passed on a second run with freshly enrolled roles. Both failures come from the shorter block time, and the record explains them:

- A transfer expires 20 blocks after its reference block. That is 60 seconds at 3 seconds a block. Four first proofs that ran at the same moment took 54 to 56 seconds and expired. The backends proved them again by themselves.
- SCD's backend refuses a freeze or a seizure if a block arrives while it reads the chain. The request then has to be sent again, and the test does not do that.

| | At 12 s a block (2026-12-16) | At 3 s a block (2026-12-21) |
| --- | --- | --- |
| Seven network scenarios | 2843 s | 1831 s |
| Role tests, 16 stages | 2633 s | 1547 s, in the run that passed |
| Issuance, from the fund's escrow to the issuance | 24 to 36 s | 21 to 24 s |
| Issuance, from the borrower's authorization until both hold their assets | 60 s | 51 s |
| Whole flow with a resale, from the authorization to the burn of the CCB | 204 s | 156 s |
| Repayment, from the borrower's repayment to the holder's collection | 24 s | 18 s |
| Seizure after a freeze (a wait of 20 blocks) | 252 s | 72 s |
| Proving one transaction, median and longest of 52 | 3.5 s and 20.1 s | 3.4 s and 13.5 s |

At 3 seconds a block a step waits for its proof, not for the block, so most times fall by a quarter or less.

This is part 3: where to find the tests LIFT asked for. The left column quotes LIFT's Development Scope v0.6. Each row names one test and what it asserts. The command that runs it is in the list under each table, by row number. All of them run the credit flow described under [Credit issuance on the network](#credit-issuance-on-the-network). The [older atomic CCB demo](#older-atomic-ccb-demo) is an earlier version for issuance only.

How to read the commands:

- An in-process command runs one test function. Some functions cover several cases in a row. The link then points to the line of the case.
- A network command runs one scenario. The cases inside it are named in the output.
- A role stage runs only as part of `./scripts/credit-v2 credit-roles-verify`, as explained in part 2.

A failure case passes when the transaction is refused and nothing has changed. The in-process tests compare every balance, every CCB holder and every spent note before and after each refused attempt.

**D8: atomic delivery versus payment**

| # | What LIFT asked for | Test | What the test asserts |
| --- | --- | --- | --- |
| 1 | "either all required legs settle together or none is finalized" | [`flow.rs`](crates/credit/tests/flow.rs#L1048) | One transaction signed by SCD consumes the borrower's request and the fund's escrow. It creates exactly two outputs: the CCB for the fund and the exact principal for the borrower. SCD keeps no cash. |
| 2 | The same, with the supervised stablecoin, through repayment | [`flow.rs`](crates/credit/tests/flow.rs#L797) | Issuance, the borrower's repayment and the return of the CCB each settle in one transaction. The fund never learns the borrower's account and cannot take the principal back. |
| 3 | The same, on the network | [`bond`](crates/ccb-runner/src/credit/bond.rs#L284) | The proven issuance transaction is included in a block. The fund holds the CCB, the borrower holds the exact principal, and SCD's balance is unchanged. |
| 4 | The same, through the role backends | [stage `bond-issue`](verification/credit-roles/drive.mjs#L252) | SCD issues once, by itself, after a restart. The transaction has the two inputs in order and two private outputs. |
| 5 | "failure scenarios, including incomplete ... transaction bundles": a request without an escrow | [`bond`, case `single-input-issuance`](crates/ccb-runner/src/credit/bond.rs#L228) | SCD's transaction with only the borrower's request is rejected. The request stays unspent and is used for the real issuance afterwards. |
| 6 | An incomplete bundle: an escrow without its request | [`bond`, case `single-input-issuance`](crates/ccb-runner/src/credit/bond.rs#L232) | SCD's transaction with only the fund's escrow is rejected. The escrow stays unspent. |
| 7 | "inconsistent, or unrelated transaction bundles": an escrow paired with another request | [`bond`, case `mismatched-escrow`](crates/ccb-runner/src/credit/bond.rs#L269) | The escrow of one loan together with the request of another loan is rejected. The escrow commits to its own request. |
| 8 | A second issuance of the same CCB | [`bond`, check `replayed Issue`](crates/ccb-runner/src/credit/bond.rs#L298) | Asking SCD to issue the same loan again returns the first transaction. No second transaction is made. |
| 9 | A second issuance, through the role backends | [stage `bond-close`](verification/credit-roles/drive.mjs#L376) | After a restart of SCD's backend, a request to issue the loan again is refused. |
| 10 | The fund reclaims its escrow when the loan is cancelled | [`escrow-reclaim`](crates/ccb-runner/src/credit/bond.rs#L189) | The borrower cancels a funded request. The fund takes its escrow back, and the CCB stays unissued. The role stages `reclaim-open`, `reclaim-cancel` and `reclaim-close` do the same through the backends, with SCD offline during the cancellation. |
| 11 | "invalid bundles must fail or revert without partial settlement": a repayment offered to an account without the CCB | [`flow.rs`, case 1](crates/credit/tests/flow.rs#L1443) | An account with enough cash and no CCB cannot take the repayment. Nothing changes. |
| 12 | A repayment offered to the holder of another CCB | [`flow.rs`, case 2](crates/credit/tests/flow.rs#L1457) | A fund that holds a different CCB of the same issuer cannot take the repayment. Nothing changes. |
| 13 | A buyer one unit short of the price | [`flow.rs`, underfunded buyer](crates/credit/tests/flow.rs#L1559) | A buyer that holds the price less one unit cannot fill the sale. The CCB stays in the sale note and no cash moves. |
| 14 | The same, on the network | [`bond-tracking`, case `underfunded-purchase`](crates/ccb-runner/src/credit/bond.rs#L425) | The underfunded purchase is rejected, and the CCB is still in the sale note. |
| 15 | A second fill of a sale note | [`flow.rs`, case 5](crates/credit/tests/flow.rs#L1626) | A second buyer with enough cash fills the sale note that is already spent. The chain refuses the block. Nothing changes. |
| 16 | The same, on the network | [`bond-tracking`, case `second-purchase`](crates/ccb-runner/src/credit/bond.rs#L470) | The node refuses the proven second purchase because the sale note is spent. |
| 17 | A second collection of a repayment | [`flow.rs`, case 6](crates/credit/tests/flow.rs#L1655) | The holder cannot collect twice. It no longer holds the CCB, and the chain refuses the same collection submitted again. |
| 18 | A seizure with a payment outstanding | [`flow.rs`](crates/credit/tests/flow.rs#L1767) | SCD seizes a CCB while the borrower's payment for it is waiting. Neither the old fund nor an early reclaim gets that cash. The borrower takes it back and pays the holder of the replacement once. |
| 19 | The same, through the role backends | [stages `ccb-freeze`, `ccb-seize` and `ccb-recover`](verification/credit-roles/drive.mjs#L675) | A freeze with a payment outstanding, a seizure, four backends restarted, the borrower's recovery of the first payment and one payment to the new holder. |
| 20 | "an assessment of composability", with "collateralization" and "controlled liquidation" | [`composability.rs`](crates/credit/tests/composability.rs#L1125) | A fund pledges two CCBs to a pool. Deposit and loan happen in one transaction. It redeems the first. It defaults on the second, the pool sells it, and the buyer collects the borrower's repayment. |
| 21 | Composability: a pool whose rules are its code | [`composability.rs`](crates/credit/tests/composability.rs#L1419) | The pool has no key and no operator. A CCB leaves it only by redemption or by a purchase from the deadline on, not through a script, a swap or the borrower's repayment. |
| 22 | A pledge the pool refuses | [`composability.rs`, refused pledges](crates/credit/tests/composability.rs#L1345) | The pool refuses a loan above its limit, a loan in another currency, a loan above what it holds and collateral that is not a CCB of SCD. A pool the issuer blocked cannot lend. An unfilled pledge returns to the fund. |
| 23 | A purchase from the pool before the deadline | [`composability.rs`, before the deadline](crates/credit/tests/composability.rs#L1543) | Before the deadline a buyer who pays the full amount is refused, and so is the depositor one unit short. Nothing changes. |
| 24 | The pool on the network | [`pool`](crates/ccb-runner/src/credit/pool.rs) and [`collateral`](crates/ccb-runner/src/credit/collateral.rs) | `pool`: the pool is a network account without a key. A pledge is redeemed, an early purchase is refused, and a purchase from the deadline on succeeds. `collateral`: a CCB is pledged for a loan in one transaction and sold after the deadline. |
| 25 | The pool, through the role backends | [stage `pool`](verification/credit-roles/drive.mjs#L768) | One CCB goes through four pledges. One is redeemed, the pool refuses two, and the second fund buys the CCB after the deadline. Every account is reconciled at each step. |
| 26 | Composability under SCD's controls | [`composability.rs`](crates/credit/tests/composability.rs#L1654) | A frozen CCB cannot enter the pool or leave it, even when the pledge or the redemption was already posted. |
| 27 | Composability with a list of allowed holders | [`composability.rs`](crates/credit/tests/composability.rs#L1693) | On a separate copy of the CCB contract with an allowlist, only listed accounts can receive a CCB. The demo does not use this. |

Commands, by row number:

```sh
cargo +1.99.1 test --locked -p drex-credit --test flow signed_scd_issues_the_fund_bond_and_the_exact_private_principal  # 1
cargo +1.99.1 test --locked -p drex-credit --test flow credit_issuance_and_repayment_with_the_policy_stablecoin  # 2
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e  # 3
./scripts/credit-v2 credit-roles-verify  # 4
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e  # 5
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e  # 6
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e  # 7
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e  # 8
./scripts/credit-v2 credit-roles-verify  # 9
CREDIT_SCENARIO=escrow-reclaim ./scripts/credit-v2 credit-e2e  # 10
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 11
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 12
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 13
CREDIT_SCENARIO=bond-tracking ./scripts/credit-v2 credit-e2e  # 14
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 15
CREDIT_SCENARIO=bond-tracking ./scripts/credit-v2 credit-e2e  # 16
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 17
cargo +1.99.1 test --locked -p drex-credit --test flow seizure_with_open_payment_requires_reclaim_and_pays_only_the_replacement_holder  # 18
./scripts/credit-v2 credit-roles-verify  # 19
cargo +1.99.1 test --locked -p drex-credit --test composability a_bond_is_pledged_redeemed_and_liquidated  # 20
cargo +1.99.1 test --locked -p drex-credit --test composability the_pool_releases_a_bond_only_by_its_rules  # 21
cargo +1.99.1 test --locked -p drex-credit --test composability an_unfilled_pledge_binds_the_lender_and_returns_to_the_depositor  # 22
cargo +1.99.1 test --locked -p drex-credit --test composability the_pool_releases_a_bond_only_by_its_rules  # 23
CREDIT_SCENARIO=pool ./scripts/credit-v2 credit-e2e  # 24
CREDIT_SCENARIO=collateral ./scripts/credit-v2 credit-e2e  # 24
./scripts/credit-v2 credit-roles-verify  # 25
cargo +1.99.1 test --locked -p drex-credit --test composability freezing_a_bond_stops_pending_pool_deposits_and_redemptions  # 26
cargo +1.99.1 test --locked -p drex-credit --test composability only_listed_accounts_take_the_bond  # 27
```

**D9: supervision and controls**

| # | What LIFT asked for | Test | What the test asserts |
| --- | --- | --- | --- |
| 28 | The token authority can "query token operations and wallet balances" | [`tracking.rs`](crates/credit/tests/tracking.rs#L699) | With its key and the public chain alone, the issuer rebuilds every account's balance. The balances match each wallet and add up to the supply. |
| 29 | The same, on the network | [`tracking`](crates/ccb-runner/src/credit/tracking.rs) | The issuer follows private stablecoin transfers between accounts from the blocks. |
| 30 | The same, through the role backends | [stage `tracking`](verification/credit-roles/drive.mjs#L289) | The issuer decrypts nothing until asked. Then its ledger matches every wallet's own balance and the supply. |
| 31 | "exceptional forced transfers or redemptions with detailed records" | [`flow.rs`](crates/credit/tests/flow.rs#L348) | The issuer blocks a holder, confiscates part of its balance and re-issues it to a recovery account. The supply falls and returns by exactly that amount. A blocked holder cannot send, and the confiscated amount cannot be spent. |
| 32 | The same, on the network | [`confiscation`](crates/ccb-runner/src/credit/confiscation.rs) | Freeze, block, confiscate and re-issue on a public holder and on a private one. |
| 33 | The same, through the role backends | [stage `confiscation`](verification/credit-roles/drive.mjs#L505) | Company B is blocked, part of its balance is confiscated and re-issued to the recovery account. The issuer's ledger is reconciled after each step. |
| 34 | "exercise freezing controls" | [`flow.rs`](crates/credit/tests/flow.rs#L598) | Freeze, block and confiscation hold on an account of which the chain stores only a commitment. One unit of a frozen amount cannot be sent, and the rest can. |
| 35 | The same, through the role backends | [stage `private-controls`](verification/credit-roles/drive.mjs#L546) | Freeze, unfreeze, block, confiscate and re-issue on the borrower's private account, with the ledger reconciled after each step. |
| 36 | These powers are separate from transaction submission | [`flow.rs`](crates/credit/tests/flow.rs#L344) | Each control is an instruction the issuer sends to the token contract from its own wallet. The issuer signs and submits nobody else's transaction. |
| 37 | Separation of the roles' keys and data | [`check-isolation.sh`](verification/credit-roles/check-isolation.sh) | Only the issuer's backend holds the key that opens stablecoin payments. Only SCD's backend holds the key that opens CCB transfers. Each backend answers only its own token, and each desk reaches only its own backend. |
| 38 | Refusals are the protocol's own | [`flow.rs`](crates/credit/tests/flow.rs#L75) | The messages by which the runner recognizes a refusal are the ones the protocol defines. |
| 39 | The fund's offer hides the borrower | [`flow.rs`](crates/credit/tests/flow.rs#L1123) | A fund can check everything it is offered without the borrower's account or the loan's private identifiers. |
| 40 | SCD follows each CCB | [`tracking.rs`](crates/credit/tests/tracking.rs#L246) | With its key and the public chain alone, SCD knows the holder of each CCB through private transfers. |
| 41 | SCD freezes and seizes a single CCB | [`flow.rs`](crates/credit/tests/flow.rs#L1726) and [`flow.rs`](crates/credit/tests/flow.rs#L1749) | The record of replacements of a seized CCB is read in order up to the current CCB, and a record that loops is rejected. The role stages `ccb-freeze`, `ccb-seize` and `ccb-recover` exercise the controls themselves. |

Commands, by row number:

```sh
cargo +1.99.1 test --locked -p drex-credit --test tracking ledgers_match_the_wallets_and_the_supply  # 28
CREDIT_SCENARIO=tracking ./scripts/credit-v2 credit-e2e  # 29
./scripts/credit-v2 credit-roles-verify  # 30
cargo +1.99.1 test --locked -p drex-credit --test flow issuer_blocks_confiscates_and_remints_through_notes  # 31
CREDIT_SCENARIO=confiscation ./scripts/credit-v2 credit-e2e  # 32
./scripts/credit-v2 credit-roles-verify  # 33
cargo +1.99.1 test --locked -p drex-credit --test flow issuer_controls_bind_a_private_holder  # 34
./scripts/credit-v2 credit-roles-verify  # 35
cargo +1.99.1 test --locked -p drex-credit --test flow issuer_blocks_confiscates_and_remints_through_notes  # 36
./scripts/credit-v2 credit-roles-check  # 37
cargo +1.99.1 test --locked -p drex-credit --test flow rejection_messages_are_the_protocol_ones  # 38
cargo +1.99.1 test --locked -p drex-credit --test flow a_saved_fund_offer_verifies_all_commitments_without_private_loan_identifiers  # 39
cargo +1.99.1 test --locked -p drex-credit --test tracking originator_tracks_private_bond_transfers  # 40
cargo +1.99.1 test --locked -p drex-credit --test flow ccb_replacement_chain  # 41
```

**D10: payment reconciliation**

| # | What LIFT asked for | Test | What the test asserts |
| --- | --- | --- | --- |
| 42 | "a CCB ownership transfer followed by payment reconciliation" | [`flow.rs`, the holder collects](crates/credit/tests/flow.rs#L1639) | After a sale, the buyer collects principal and interest and returns the CCB in the same transaction. The borrower's balance and the buyer's balance match the repayment. |
| 43 | The same, on the network | [`bond-tracking`](crates/ccb-runner/src/credit/bond.rs#L398) | A sale, the repayment to the new holder and the final burn, with SCD following the CCB to its burn. |
| 44 | The same, through the role backends | [stage `sale`](verification/credit-roles/drive.mjs#L449) | FIDC 1 sells the CCB before repayment. SCD's ledger names FIDC 2 as the holder, and FIDC 2 collects. |
| 45 | The payment "is attributed or routed to the CCB's current holder": refused to the seller after a sale | [`flow.rs`, case 4](crates/credit/tests/flow.rs#L1612) | The fund that sold the CCB cannot take the repayment. Nothing changes. |
| 46 | The same, on the network | [`bond-tracking`, case `repayment-to-seller`](crates/ccb-runner/src/credit/bond.rs#L452) | The seller's attempt to collect is rejected because it does not hold the CCB. |
| 47 | The same, through the role backends | [stage `sale`, the seller is refused](verification/credit-roles/drive.mjs#L485) | FIDC 1's request to accept the repayment is refused after the sale. |
| 48 | A repayment refused to an account without the CCB, on the network | [`bond`, case `repayment-without-bond`](crates/ccb-runner/src/credit/bond.rs#L393) | An account that does not hold the CCB cannot collect the repayment. |
| 49 | The payment follows the CCB after a seizure | [`flow.rs`](crates/credit/tests/flow.rs#L1767) | After SCD replaces a CCB, only the holder of the replacement is paid. |

Commands, by row number:

```sh
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 42
CREDIT_SCENARIO=bond-tracking ./scripts/credit-v2 credit-e2e  # 43
./scripts/credit-v2 credit-roles-verify  # 44
cargo +1.99.1 test --locked -p drex-credit --test flow sale_and_repayment_are_all_or_nothing  # 45
CREDIT_SCENARIO=bond-tracking ./scripts/credit-v2 credit-e2e  # 46
./scripts/credit-v2 credit-roles-verify  # 47
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e  # 48
cargo +1.99.1 test --locked -p drex-credit --test flow seizure_with_open_payment_requires_reclaim_and_pays_only_the_replacement_holder  # 49
```

### What is not built

SCD can [freeze or seize an individual CCB](#freeze-or-seize-a-ccb), and the CCB contract checks those restrictions whenever a CCB is sent or received. The stablecoin issuer controls cash. The following is not part of the demo.

- **No list of allowed CCB holders.** Only the test `only_listed_accounts_take_the_bond` uses an account allowlist, on a separate copy of the CCB contract.
- **No valuation of a CCB by the lending pool.** The loan terms are private, so the [lending pool](#the-lending-pool) lends up to a fixed amount per CCB regardless of its value.
- **The issuer's desk does not mint to the lending pool.**
- **The shared demo has no lending pool.**
- **No partial liens and no court deposits.** The CCB controls cover a whole CCB and one successor at a time.

## Reference

The sections from here on explain the current credit flow in detail. The [older atomic CCB demo](#older-atomic-ccb-demo) comes last.

## Credit issuance on the network

The demo follows Marti’s borrower-originated credit flow at protocol revision `b542d8ea63b31556f76873982b84eea7bb09b881`. SCD owns a public NFT faucet, its signing key and its bond-tracking key. The faucet accepts minting through the standard `MINT_ON_PAYMENT` script. The demo trusts the history of that policy. [Executable protocol test](https://github.com/0xMiden/protocol/blob/b542d8ea63b31556f76873982b84eea7bb09b881/crates/miden-testing/tests/scripts/credit_issuance.rs#L675)

| Step | Who acts | Result |
| --- | --- | --- |
| Propose | SCD | Sends private terms and a stable proposal ID to the borrower. |
| Accept terms | Borrower | Creates a private mint request and sends its details to SCD. The borrower can cancel before issuance. |
| Offer loan | SCD | Selects a fund after authorization confirms. The fund checks the faucet, principal, terms commitment and expected bond against the mint-note storage. |
| Fund loan | Fund | Reserves the principal in a private `ESCROW` and sends the sealed note to SCD. The fund can reclaim its unspent escrow. |
| Issue | SCD (automatic) | Once both inputs are confirmed and unspent, SCD signs a single transaction consuming `MINT_ON_PAYMENT` then `ESCROW`. Two private outputs deliver the bond to the fund and the exact principal to the borrower. SCD finishes with its starting stablecoin balance. |
| Claim | Fund and borrower | The fund derives the bond note from its escrow serial. The borrower follows its request nullifier to the issuing transaction and checks the payout and attachment against the committed note ID. Both wallets can claim automatically or manually. |
| Sell and repay | Borrower, SCD and current holder | The borrower submits a private repayment swap. SCD waits for any sale to settle, then relays the sealed swap to the holder. Its metadata identifies the borrower to that holder. The holder collects principal and interest and returns the bond in a public burn note. SCD signs the burn. |

### Freeze or seize a CCB

**SCD controls individual CCBs.** The stablecoin issuer controls cash. Its desk gets no loan, decision history or borrower instructions. To try the controls, open **Issued** at SCD after the fund claims its CCB.

1. Choose **Freeze CCB**. The CCB stays where it is. The [send policy](crates/credit/asm/scd_send_policy.masm) prevents a new sale, pledge or collection and keeps the encrypted tracking attachment on allowed transfers. The [receive policy](crates/credit/asm/scd_receive_policy.masm) also prevents a buyer from filling an earlier listing. SCD can finish burning a bond already returned for payment.
2. Choose **Unfreeze CCB** to resume the same loan. Alternatively, leave it frozen for 20 blocks so earlier transfer proofs can expire. SCD checks the holder and settlement again. A bond in delivery or in the lending pool cannot be seized. A freeze does not change the pool's own deadline. If the CCB is still frozen when that deadline passes, the funds' desks give the fund that pledged it the pool's term again once the freeze is lifted (see [The lending pool](#the-lending-pool)).
3. For a held or listed bond, confirm the other fund by name and choose **Seize and replace CCB**. One signed transaction permanently restricts the old NFT and issues a private replacement to that fund. The old NFT may remain in a wallet or listing. Each desk follows the [faucet’s replacement links](crates/credit/src/bond.rs) from the original terms. SCD’s Advanced view lists each decision, token and confirmation block.
4. The new fund claims the replacement. Principal and interest stay the same. If the borrower already set aside a payment, the borrower desk offers **Recover repayment** once the old payment is eligible. Wait for the cash to return, then repay. SCD forwards only the payment for the current CCB to its confirmed holder. Collection settles the debt, and SCD burns the returned replacement.

The desk creates [reclaimable payment swaps](crates/credit/src/issuance.rs) with a 20-block delay. The protocol allows the borrower to reclaim an unspent swap from its specified height. The demo offers recovery only for a superseded CCB. A freeze also pauses new payments in the desk. A cash-only note does not invoke the CCB policy. These controls cover a whole CCB and one successor at a time. They do not split proceeds across liens or implement court deposits.

### Run alongside the previous demo

The launcher provisions a new network and wallets in Compose project `lift-credit-v2-ccb`. The protocol pin includes [SWAP reclaim support](https://github.com/0xMiden/protocol/pull/4321) and the [replacement repayment test](https://github.com/0xMiden/protocol/pull/4355). Run `build-node` before starting the desks. Existing faucets lack these policies and existing payment notes cannot acquire a reclaim condition. Keep the previous project and its volumes for open loans. The launcher retains the same host ports as `lift-credit-v2`, so use a separate Docker host or free those ports before starting it.

If the demo runs on its own Docker daemon, its client configuration can live under `.drex/credit-v2/docker-client`. Select the demo context with `docker --config .drex/credit-v2/docker-client context use <context>`. The launcher uses this checkout’s configuration when `DOCKER_HOST`, `DOCKER_CONTEXT` and `DOCKER_CONFIG` are unset. Run the verification commands in sequence when they share a local prover host.

```sh
./scripts/credit-v2 build-node
CREDIT_SCENARIO=bond ./scripts/credit-v2 credit-e2e
./scripts/credit-v2 credit-e2e
./scripts/credit-v2 credit-roles-up
./scripts/credit-v2 credit-web-up
./scripts/credit-v2 credit-roles-check
./scripts/credit-v2 credit-roles-verify
./scripts/credit-v2 credit-browser-walks
```

The shared demo opens at [localhost:3210](http://localhost:3210). The seven isolated desks listen on 3221–3226 and 3228, and the lending pool's desk on 3229. Midenscan listens on 3227 and the RPC endpoint on 57494. The regular Make targets still accept the project and port variables.

`CREDIT_SCENARIO` accepts `bond`, `escrow-reclaim`, `bond-tracking`, `tracking`, `confiscation`, `collateral`, `pool` and `all`. The bond runner checks missing and mismatched inputs, exact payout, duplicate issuance, a repayment refused to an account without the bond and stablecoin supply. The reclaim scenario cancels a funded request and returns the escrow to the fund. Bond tracking follows a secondary sale through repayment to the new holder and the final burn, and checks that an underfunded purchase, a second purchase and a repayment to the seller are refused. The confiscation scenario freezes, blocks, confiscates and re-mints on a public holder and on a private one. The collateral scenario pledges the bond to a lending pool for a loan in one transaction, and after the deadline the pool sells the bond to a buyer, who collects the repayment. The pool scenario deploys the pool as a public network account without a key: the fund pledges and redeems, pledges again, a buyer's payment is refused before the deadline and executed from it, and the buyer collects.

### How an authority follows accounts

The stablecoin issuer and SCD each hold a decryption key for their own asset. The public key is in the corresponding faucet’s storage. SCD registers the expected initial bond note from the fund’s escrow serial. On later transfers, the faucet’s policy attaches the private note details encrypted to its authority. Each authority reads blocks in order and keeps a ledger by account. [Tracker](crates/credit/src/tracker.rs)

| What a block shows | What the ledger does |
| --- | --- |
| A note that carries the token is created. A public note shows its contents. A private one is decrypted, and accepted only if the decrypted details recompute the note's ID. | Debits the account that created it. A note the faucet created is a mint and debits nobody. The amount is in transit: to the account a P2ID note pays, or to nobody in particular for a note that whoever holds its details can take, such as a SWAP note. |
| A transaction reveals the note's nullifier. The block names the transaction's account. | Credits that account. If it is the faucet, the amount is burned. |

A P2ID note commits to its target. The authority can recognize a target in its customer directory, including the borrower receiving the principal. The escrow and repayment swap remain in transit until their confirmed spends.

## Credit issuance web demo

`./scripts/credit-v2 credit-web-up` serves the same flow as a web demo with one page per role. Nothing is scripted: the originator proposes loans with any terms, several loans can run side by side, and a role can act whenever it has seen what it needs on-chain or in a message. Every step that changes the chain is a real transaction on the network.

```sh
./scripts/credit-v2 credit-web-up     # network, drex-credit-api and the web app
./scripts/credit-v2 credit-web-down
```

Open each desk in its own window. A desk shows only what its role knows and can do. Every desk carries the name of its party and a colour of its own: a band across the top, the hero panel, the buttons and the browser tab's icon. Every loan starts at the originator's desk, where the terms are entered; they are assumed to have been agreed with the borrower outside the system. No desk has a refresh button: between steps the backend runs each role's SDK client sync and lets the role look at the chain every three seconds, and the pages poll, so a note created at one desk becomes visible and actionable at the desk that waits for it a few seconds after its block. Each desk shows the block it is synced to, and a sync error if there is one.

| Desk | Local URL | What the role sees and does |
| --- | --- | --- |
| Index | [Desks](http://localhost:3210/) | Links to the desks. |
| SCD (originator) | [Loan origination](http://localhost:3210/originator) | Issues CCBs against funded escrows, tracks the holder and signs freeze, release and seizure decisions. |
| FIDC 1 (first fund) | [FIDC 1 portfolio](http://localhost:3210/fund) | Checks offers, reserves funds, claims bonds, sells and collects. |
| FIDC 2 (second fund) | [FIDC 2 portfolio](http://localhost:3210/investor) | Can finance a loan or buy the first fund’s bond. |
| Company A (borrower) | [My credit](http://localhost:3210/borrower) | Accepts terms, receives the loan and repays. Recovers a pending payment if SCD replaces its CCB. |
| Stablecoin issuer (token authority) | [Stablecoin treasury](http://localhost:3210/authority) | Token supply and a table of accounts: balance, what is in transit to the account, blocked, frozen, confiscated, and what is available (the balance less what is frozen or confiscated). Nothing is decrypted until "Decrypt everything" is pressed. From then on it decrypts every block up to the chain tip and every new one, the table updates by itself, and a log lists the latest movements. Mints, blocks or unblocks accounts, freezes or unfreezes a chosen amount, confiscates and re-mints. It has no loan, no terms and no bond. |
| Company B (account holder) | [Company B and recovery accounts](http://localhost:3210/holder) | The public account the issuer seizes from, which tries to send, and the recovery account, which receives what was re-minted. |
| Network (observer) | [Network and timeline](http://localhost:3210/network) | Public state, every executed step with its transaction and block, which desk sent which kind of message to which, the test's scenarios as a guide, and the reset. |

**The parties.** The names are those of the CCB flow this demo belongs to, each with its role here in brackets. The identifiers in URLs, hostnames, the API, the Compose services and the scripts are unchanged (`originator`, `creditor` with the desk `fund`, `investor`, `borrower`, `authority`, `holder`, `recovery`, `network`). The desks take the names and the colours from [`frontends/ui/parties.js`](frontends/ui/parties.js), and the backends use the same names in what they report ([`Role::label`](crates/ccb-runner/src/credit/web/messages.rs)).

| Party | Role in the API | In the CCB flow | Colour |
| --- | --- | --- | --- |
| SCD (originator) | `originator` | The SCD (Sociedade de Crédito Direto), the lender that originates the loan and issues the CCB. | green `#11624e` |
| FIDC 1 (first fund) | `creditor` | The FIDC (Fundo de Investimento em Direitos Creditórios), the first buyer of the CCB. | blue `#1c4f9c` |
| FIDC 2 (second fund) | `investor` | The second holder ("Investor 2"), a fund that buys the CCB before it is repaid. | violet `#5d3a9e` |
| Company A (borrower) | `borrower` | The debtor: the company that takes the loan and signs the CCB. | orange `#9c4410` |
| Stablecoin issuer (token authority) | `authority` | The cash leg's token authority: it sees every operation in its token and can freeze, force a transfer or redeem. | red `#a3201d` |
| Company B (account holder) | `holder` | A holder of the stablecoin outside the loan, the subject of a freeze or a seizure. | magenta `#96226f` |
| Recovery account (forced transfer) | `recovery` | The account a forced transfer goes to: it receives what the authority re-mints after a confiscation. | olive `#6a5f0c` |
| Lending pool | none (`pool` as the target of the issuer's controls and as a desk, with a backend per role only) | Not a party of the CCB flow: an account without an operator that lends stablecoins against a CCB. | teal `#0a6b7c` |
| Network (observer) | none (`network` desk of the single-process demo) | What the network and anybody watching it sees. With a backend per role it is Midenscan. | slate `#3d4b5e` |

**Loan tabs.** Each desk opens on loans in progress. Repaid loans, sales, and cancelled or reclaimed loans appear under Repaid, Sold and Closed as applicable. SCD also shows Proposed and Issued. The borrower’s loan stays open until collection. A fund sees a superseded CCB under Closed. The selected tab stays open as the desk refreshes.

**Claiming.** By default wallets claim incoming payments, sale proceeds, the borrower’s principal and the fund’s bond automatically. With manual claiming enabled, use **Claim received notes**, **Take the loan** or **Claim bond**. SCD issues automatically when it has both the authorization and the funded escrow. Authorization, funding, sale, collection and each CCB restriction require an explicit action. Each role runs one action at a time.

**Held and available.** A desk with a wallet shows what the account holds and, next to it, what of that is available: the balance less what the issuer froze or confiscated, which the faucet's public storage records per account. Frozen and confiscated amounts are shown when there are any. Paying, funding a loan, buying a bond and repaying are bounded by the available amount, and a refusal names both numbers. If the transaction is refused by the stablecoin's policy all the same, for example because the account was blocked meanwhile, the step ends as "rejected" and nothing is submitted. If the faucet cannot be read, a desk still shows what its account holds, without the restrictions. The treasury's table has the balance, what is in transit, frozen, confiscated and available per account, and its totals and the "Adds up" line are of what the accounts hold.

**Confiscation.** The issuer confiscates no more than an account holds. It reads a public account's balance on-chain. A private account's it knows only from its ledger, so it can confiscate from one only while it decrypts and has caught up with the chain. The faucet itself would accept any amount, and the re-mint to the recovery account would then create stablecoins. Freezing more than a private account holds stays allowed: the faucet then also freezes what the account receives later.

A scenario starts with the two funds holding 1,000 stablecoins each, the borrower 50 and the holder 500 (`drex-credit-api --creditor-balance`, `--investor-balance`, `--borrower-balance`, `--holder-balance`). For a loan of 1,000 at 5%, SCD proposes the terms, the borrower authorizes them and SCD selects a fund. The fund reserves 1,000 and SCD automatically issues the bond and pays the borrower. After both wallets claim their outputs, the borrower repays 1,050, the holder collects and SCD burns the returned bond.

The shared backend, `drex-credit-api`, holds all role keys and serves the frontend over its private Compose network. Its active run directory contains the wallets, role checkpoints and submission journal. Restarting the backend resumes the active run. **Reset** on the network desk creates a fresh run on the same chain.

### Business and Advanced views

Business shows the proposal, authorization, funds reserved, issuance and collection. Each desk sees actions for its role. Advanced shows the SCD issuance as one locally signed transaction card with the two authenticated inputs and both private outputs. Stablecoin enforcement, encrypted tracking and wallet balances are available in the issuer’s desk.

### Roles and private messages

| Message | Sender → recipient | Contents |
| --- | --- | --- |
| `terms` | SCD → borrower | Private proposal, amounts and loan-specific randomness |
| `acceptance` | Borrower → SCD | Proposal ID and confirmed private mint request |
| `funding` | SCD → selected fund | Proposal ID, principal, interest, salt, selected fund and mint-note storage |
| `escrow` | Fund → SCD | Sealed escrow with the stablecoin issuer’s attachment |
| `cancelled` | SCD → fund | Cancellation observed for the proposal |
| `sale-offer` | Seller → buyer | Bond, sale price and sale-note details |
| `replacement` | SCD → receiving fund | Fund offer and private delivery of the replacement CCB |
| `reserve-collection` | SCD → current holder | Loan ID and current token to reserve |
| `collection-reserved` | Current holder → SCD | Confirmation for that loan ID and token |
| `repayment` | Borrower → SCD → reserving holder | Sealed repayment and the information to return the bond |
| `payment` | Issuer or payer → payee | Transfer details for the receiving wallet |
| `pledge-notice` | Fund that pledges a bond → the other fund | What a buyer of the bond gets in a `sale-offer`, without a sale: the fund's offer, which holds a commitment to the borrower and not its account, and the block of the pledge |

The fund’s offer, saved terms and issuance-stage cards omit the borrower’s account, mint serial and identifying transaction links. SCD tracks the bond from its initial note through encrypted transfer attachments. When repayment is ready, SCD asks the current holder to reserve its bond for collection. A fund that has already offered the bond for sale leaves collection to the buyer. A fund that reserves it can no longer sell it. Only then does SCD send that fund the repayment note, whose metadata identifies the borrower. The borrower hands that note to SCD and not to a fund. SCD named the borrower in the terms, so this route tells SCD nothing it did not know, and no fund learns the borrower before it collects.

### API

`GET /state` returns, per role, what that role knows and which actions it can take now, with the reason for each one it cannot; each role's sync (`sync.block`, `sync.error`); the step that is running; how each finished step ended (`confirmed`, `rejected` by the chain's rules, or `failed`); the delivered messages; and the log of transactions with their blocks. `POST /actions/<name>?<parameters>` starts one step and answers `202`, or `400` with the reason if the step is not valid now or another one is running.

| Action | Role | Parameters |
| --- | --- | --- |
| `propose-loan` | originator | `principal`, `interestPercent`, `borrower` (the demo has one) |
| `offer-loan` | originator | `loan`, `creditor` (`creditor` or `investor`) |
| `accept-terms`, `cancel-request`, `take-loan`, `repay`, `reclaim-repayment` | borrower | `loan` |
| `issue-bond` | originator | `loan` |
| `freeze-bond`, `unfreeze-bond` | originator | `loan`, optional `decision` (next order number, starting at 1) |
| `seize-bond` | originator | `loan`, `target` (the other fund), optional `decision` |
| `fund-loan`, `reclaim-escrow`, `claim-bond`, `accept-repayment`, `buy-bond` | a fund | `actor` (`creditor` or `investor`), `loan` |
| `offer-sale` | a fund | `actor`, `loan`, `price`. Each CCB token can be listed once. A replacement gets its own listing. |
| `pledge-bond` | a fund, with a backend per role | `actor`, `loan`, `amount` (default: 80% of the principal, at most the pool's cap) |
| `redeem-bond`, `buy-from-pool`, `collect-from-pool` | a fund, with a backend per role | `actor`, `loan` |
| `pay` | any account holder | `actor`, `amount`, `target` (without it, an account outside the demo). Refused between a fund and the borrower. |
| `claim` | any account holder | `actor` |
| `auto-claim`, `manual-claim` | any account holder | `actor`: whether the account consumes the notes addressed to it by itself (the default) or only when asked |
| `mint` | authority | `target`, `amount` |
| `block`, `unblock` | authority | `target`: a role, or `pool` |
| `freeze`, `unfreeze`, `confiscate` | authority | `target`, `amount` |
| `remint` | authority | `amount` (default: everything confiscated and not re-minted) |
| `decrypt` | authority | none: every block from the first to the chain tip, and from then on every new block |
| `stop-decrypting` | authority | none: discards the ledger, so that `decrypt` can be shown again |
| `reset` | | |

For a **secondary sale**, the seller offers the bond in a private SWAP with a private P2ID for the price. The buyer fills the sale. The borrower’s repayment commits to the BURN recipient, which lets the current bondholder collect and return the bond to SCD. [Sale notes](crates/credit/src/sale.rs)

[`verification/credit-web/drive.mjs`](verification/credit-web/drive.mjs) drives the API through the test's scenarios, a secondary sale and seizure of a listed CCB. It checks balances, supply, restricted amounts and the burned bond. After each step it compares the authority's ledger with every wallet's own balance and the supply, and the bond holder the originator reads from the chain with what the funds hold. It checks that no fund knows of a proposal the borrower has not accepted, that the terms went to the borrower alone, and that fund offers withhold the borrower’s account. The collecting holder can read the repayment sender. It switches every account to claiming by hand first, so that it sees each note in transit, and at the end lets one account claim a mint by itself. The API has no host port, so run it inside the web app's container.

```sh
docker exec -i <project>-credit-web-1 node - < verification/credit-web/drive.mjs
```

[`verification/credit-web/ui.mjs`](verification/credit-web/ui.mjs) walks the desks in headless Chrome: it clicks the real buttons at the originator's, the borrower's, the second fund's and the authority's desks and waits for each page to update by itself. The borrower's account takes the loan without a click.

```sh
node verification/credit-web/ui.mjs http://localhost:3210 <directory for screenshots>
```

## Credit issuance with one backend per role

`./scripts/credit-v2 credit-roles-up` runs the same flow with one backend process and one desk per role. Each backend runs under its own user with its own private volume and holds only its own keys: its wallet, its message identity and its API token. The stablecoin authority alone holds the issuer's decryption key and the wallet that controls the stablecoin faucet. The originator alone holds the key that opens private notes carrying a bond (`bond.key`) and the wallet that controls the bond faucet. Behaviour at the desks is the same as in the single-process demo above, which stays available as `./scripts/credit-v2 credit-web-up`.

```sh
./scripts/credit-v2 credit-roles-up       # network, enrolment, seven role desks, the pool's desk and Midenscan
./scripts/credit-v2 credit-roles-claim    # waits until every starting balance arrived; claims for an account that claims by hand
./scripts/credit-v2 credit-roles-check    # keys, storage, API and desk isolation
./scripts/credit-v2 credit-roles-verify   # every scenario through the role APIs, with a restart, forged messages and the lending pool
./scripts/credit-v2 credit-roles-down
./scripts/credit-v2 credit-roles-reset    # discard every role's wallet and state; the next up enrols fresh roles
```

| Desk | Local URL | Backend service | User |
| --- | --- | --- | --- |
| SCD (originator) | [3221](http://localhost:3221) | `credit-originator` | 11011 |
| FIDC 1 (first fund) | [3222](http://localhost:3222) | `credit-creditor` | 11012 |
| FIDC 2 (second fund) | [3223](http://localhost:3223) | `credit-investor` | 11013 |
| Company A (borrower) | [3224](http://localhost:3224) | `credit-borrower` | 11014 |
| Stablecoin issuer (token authority) | [3225](http://localhost:3225) | `credit-authority` | 11015 |
| Company B (account holder) | [3226](http://localhost:3226) | `credit-holder` | 11016 |
| Recovery account (forced transfer) | [3228](http://localhost:3228) | `credit-recovery` | 11017 |
| Lending pool (read-only) | [3229](http://localhost:3229) | `credit-pool` | 11018 |

Each backend runs `drex-credit-role serve <role>`. A desk runs the `credit` app with `CREDIT_DESK` set and serves its role at the root. It uses a dedicated network and a read-only API token to reach its backend. The backends publish no host port. The lending pool's backend runs `drex-credit-role serve-pool`: it is no role and holds no wallet, key or message identity. [Compose file](compose.credit-roles.yaml) · [Role backend](crates/ccb-runner/src/credit/web/role.rs) · [Pool backend](crates/ccb-runner/src/credit/web/pooldesk.rs)

Account IDs at the role desks open the corresponding record in a new tab. The single-process demo's timeline and the participant frontends' transaction receipts also link to their Midenscan records. [Local Midenscan](http://explorer.localhost:3227)

### Enrolment

Each role prepares itself in a one-shot container (`drex-credit-role bootstrap <role>`): it creates its wallet, message keys and API token in its own volume and publishes its contact. A provisioner that holds the genesis distributor and no role's key funds the seven wallets in one transaction and hands every role its directory of contacts: all seven for the originator, the authority, the account holder and the recovery account, and for a fund and the borrower all but each other. The authority deploys the stablecoin faucet and mints the starting balances. SCD’s transaction account is the public NFT faucet. Its enrollment keeps both signing and bond-tracking keys at SCD. A role and the provisioner exchange files in that role's enrolment volume, which no other role and no running backend mounts. [Enrolment](crates/ccb-runner/src/credit/web/enroll.rs)

The provisioner also creates the lending pool, deploys it with the distributor's fee asset and puts its account ID in every role's directory. The authority's bootstrap mints the pool's starting balance (`CREDIT_POOL_BALANCE`) to its own wallet and sends it on in a note addressed to the pool, because the network executes no minted note against the pool. `CREDIT_POOL_MAX_LOAN` is fixed when the pool is created: a different value needs `credit-roles-reset`. The pool's backend reads `pool.json`, which the provisioner leaves in a volume the backend mounts read-only: the pool, the two faucets and the two funds' accounts.

### Messages between backends

A role tells another something by `POST /messages` on the recipient's backend, with the envelope the LIFT participants use: signed with the sender's Ed25519 key and encrypted to the recipient's X25519 key, under its own domain. The envelope's tag names the kind of message and the role that claims to send it, and the signature covers the chain, the tag, the recipient's key and the payload. A backend opens an envelope only if that role may send that kind to it and the signature verifies under the key enrolled for that role. It then checks that the content is about the enrolled accounts. [Transport](crates/ccb-runner/src/credit/web/transport.rs)

The sender and recipient matrix is listed under **Roles and private messages**. Each recipient checks the signed sender and message kind. Receiving the same authenticated message twice leaves one business event. A **Fund loan** confirmation places the sealed escrow in the fund’s outbox. SCD verifies it against the selected fund and private offer, checks that both the borrower’s authorization and the escrow are confirmed and unspent, and issues automatically.

### The lending pool

The pool is a public network account. Nobody holds a key for it and nobody operates it: the network executes the notes addressed to it, and its code decides. Its terms are in its public storage and cannot change. [Pool](crates/credit/src/pool.rs) · [Rules](crates/credit/asm/collateral_pool.masm)

| Term | In the demo |
| --- | --- |
| Collateral | CCBs of SCD's faucet only |
| Time to redeem | 20 blocks from the reference block of the loan, about 4 minutes at 12 seconds a block |
| Fee | 2% of the loan (200 basis points), rounded down |
| Most it lends against one CCB | 900 (`CREDIT_POOL_MAX_LOAN`) |
| Starting balance | 1,000 stablecoins (`CREDIT_POOL_BALANCE`) |

A fund that holds a CCB chooses **Borrow against the CCB** and an amount. Its backend posts one public note with the CCB, the network executes it, and the pool takes the CCB, records the deal and pays the loan in a public note, which the fund's backend claims by itself. Until the deadline only that fund can pay the loan plus the fee and take the CCB back (**Redeem the CCB**). From the deadline on the pool sends the CCB to whoever pays that amount, and the other fund's desk offers **Buy the CCB from the pool**. The buyer then holds the CCB as after a sale and collects the borrower's repayment. The fund that pledged keeps the loan. The other fund knows the loan from a `pledge-notice`, and still learns the borrower's account only when it collects.

While SCD has a pledged CCB frozen, the pool cannot release it and the fund that pledged it cannot redeem. If the freeze is lifted before the deadline, the deadline stands. If the CCB is still frozen when the deadline passes, the fund would lose it without having had the chance to redeem, so the desks move the deadline they apply: the fund that pledged can redeem for the pool's term (20 blocks) from the block its desk sees the freeze lifted, and the other fund's desk offers the purchase only after that. This is a rule of the two fund desks, each from what it observed itself. The pool's code and its public deadline do not change, and the pool's desk shows the deadline as reached. A desk that was not running before the deadline does not know of the freeze and applies the pool's deadline.

While the pool holds a CCB, SCD's desk names the pool as its holder and asks nobody to collect: a repayment waits until a fund holds the CCB again. The stablecoin issuer's ledger has the pool like any account holder, and the issuer can block or unblock it and freeze or confiscate within its balance.

A fund's backend refuses a pledge above the pool's cap or balance before it sends anything. If the pool refuses on the ledger, for example because the issuer blocked it or froze its balance, the fund's desk shows the reason and the fund's backend takes the CCB back 15 blocks after the request, about 3 minutes. A payment the pool refuses returns the same way. A desk with manual claiming shows a button for each of these steps.

**What is public.** A sale between the funds is private. A pledge is not: the notes to and from the pool, the pool's balance, each deal with the account that pledged, the redemption amount and the deadline are public, and the fund's desk says so before it sends the CCB. The loan the CCB stands for and its borrower stay private.

**Limits.** The pool cannot value a CCB, because the loan terms are private: the cap per CCB stands in for a valuation. A loan must fit 32 bits. A purchase sent before the deadline is not lost: the network retries it and executes it a few blocks after the deadline, so the desks offer the purchase only from the deadline on. The pool's desk reads the chain and has no actions.

### State and restarts

Each isolated role keeps its own signing material, SDK store, private notes and message queues on its volume. The shared process keeps the same role state in its active run directory. A generated serial is saved before the transaction is submitted. The submission journal records the exact transaction, and restart reconciliation checks the SDK store and chain before submitting again.

A pending payment can still confirm during a freeze. The desk reconciles it using the original journal. If the SDK discards a payment or an unrecorded payment expires, the desk checks the chain for inclusion before retiring the journal. It checks the current CCB and its restrictions again before creating a new payment.

Envelopes enter the outbox with the role state and recipients recognize repeated delivery of the same authenticated message. A pledge or a payment to the lending pool derives its note from the fund's saved serial, a counter per loan and the saved request, so a restarted backend posts the same note and follows it on the chain.

Use the fresh project launcher for this migration. Previous wallet data and open loans belong to the deployment that created them.

When rolling out collection reservations to existing v2 desks, update both funds before SCD so they can acknowledge its requests.

### Desks on the internet

The local desks open on loopback. The v2 launcher can also serve the seven role desks, the pool's desk and Midenscan over HTTPS. On a host shared with the previous demo, give the new deployment its own hostname and free HTTP and HTTPS ports using `CREDIT_PUBLIC_HTTP_PORT` and `CREDIT_PUBLIC_HTTPS_PORT`. Keep the old URL available for its open loans. [Compose overlay](compose.credit-public.yaml)

```sh
export CREDIT_PUBLIC_DOMAIN=credit-v2.example.org
export CREDIT_DESK_ENV_FILE=/path/to/credit-v2-desk.env
# Supply CREDIT_EXPLORER_PASSWORD through the deployment environment.
./scripts/credit-v2 credit-public-up
./scripts/credit-v2 credit-public-check
./scripts/credit-v2 credit-public-down  # restore this project's loopback desks
```

`CREDIT_PUBLIC_DOMAIN` is the parent domain for the eight desk hostnames (listed as `originator.`, `fund.`, `investor.`, `borrower.`, `authority.`, `holder.`, `recovery.` and `pool.`) and the `network.` hostname for Midenscan. An sslip.io hostname such as `<a-b-c-d>.sslip.io` resolves to the server's public IPv4 address `a.b.c.d`. One Caddy container terminates TLS and obtains a certificate per hostname (HTTP-01 on port 80, Let's Encrypt first). `CREDIT_CADDY_OPTIONS="email you@example.org"` registers a contact and lets Caddy fall back to ZeroSSL. `CREDIT_CADDY_OPTIONS=local_certs` uses Caddy's CA for local checks. [Caddyfile](frontends/Caddyfile.credit)

`CREDIT_DESK_ENV_FILE` points to a file outside the repository with these two settings.

```dotenv
CREDIT_DESK_PASSWORD=...        # to sign in and take a desk
CREDIT_PRESENTER_PASSWORD=...   # to take over a desk somebody holds
```

**Sign-in and seat.** A desk is unusable until the visitor signs in with a display name and the desk password. A desk has one seat. Signing in takes it and sets a cookie for that desk's hostname (HttpOnly, SameSite=Strict, Secure over HTTPS). While the seat is taken, everybody else gets "This desk is in use by <name>" and nothing from the backend: the page and the desk's actions both check the seat on the server. The presenter password takes any seat over and ends the session that held it. A wrong password gets the same answer after the same delay whatever the state of the desk, and a desk looks at no more than ten wrong passwords a minute. Passwords are compared in constant time and never logged. [Seat](frontends/ui/seat.js)

**Nobody is signed out without asking.** A seat is given up by "Leave desk" or taken by a presenter, and by nothing else. There is no timeout: a closed page, a background tab whose timers the browser slows down, or a laptop that sleeps change nothing. The cookie is not a session cookie and lasts 400 days, so closing the browser does not give the seat up, and the same browser coming back still holds it. Each desk keeps its seat in a volume of its own (`credit-<role>-seat`, the file `CREDIT_SEAT_FILE`), so restarting or updating a desk signs nobody out. The file holds a display name and the SHA-256 of a session per seat, no password and no session. A holder who lost the cookie cannot get the seat back by itself: a presenter takes the desk over. Without `CREDIT_SEAT_FILE`, as on loopback where there is no sign-in at all, the seats would be in memory, and the desk's footer says so.

**Midenscan has a password of its own.** `CREDIT_EXPLORER_PASSWORD` is read from the environment of `./scripts/credit-v2 credit-public-up`, which refuses to start without it or if it equals the desk or the presenter password. At the Midenscan sign-in prompt, use `viewer` and that password. Multiple people can browse Midenscan at the same time. The password is separate because HTTP Basic authentication has no limit on wrong attempts: a password shared with the desks could be guessed at the explorer without the desks' limit. Caddy gets an Argon2id hash, and the password reaches the containers that hash and compare it on their standard input, never as an argument. Each `./scripts/credit-v2 credit-public-up` makes a new hash, so it restarts Caddy.

`./scripts/credit-v2 credit-roles-up`, `./scripts/credit-v2 credit-web-up` and `./scripts/credit-v2 frontends-up` leave Midenscan's frontend and API alone while the front door is up and say so. They bring the node and the indexer up to date. `./scripts/credit-v2 credit-roles-up` starts the desks without the overlay, so run `./scripts/credit-v2 credit-public-up` after it.

**What is reachable from the internet in this mode, and what protects it.**

| Reachable | Protection |
| --- | --- |
| Caddy on ports 80 and 443 | Port 80 handles the certificate challenge and redirects to HTTPS. Caddy serves the nine hostnames over TLS with HSTS and reaches the desks and Midenscan over dedicated networks. |
| The eight desks, through Caddy | Sign-in, one seat per desk, an attempt limit, and a 64 KB request limit. Desk pages have `Cache-Control: no-store`. |
| Midenscan and its GraphQL endpoint, through Caddy | HTTP Basic authentication over HTTPS with the explorer's own password, of which Caddy holds an Argon2id hash, and a 256 KB request limit. There is no limit on wrong attempts, which is why the password is not a desk's. |

Not reachable: the role backends and their tokens (a token goes from a backend to its own desk through a volume the two share and never leaves the server), the node's RPC, the provisioner, and every other service. The desks lose their host ports in this mode, so Caddy is the only container that publishes anything.

Whoever knows the desk password can take any free desk and act as that role, with real transactions on the demo chain. The password is shared by everyone invited. This is access control for a demo, not accounts.

### Verification

`./scripts/credit-v2 credit-roles-check` verifies role keys, storage, API authorization and peer isolation. For the lending pool's backend it checks that it holds no wallet, key or message identity, that it answers only its own token and has no action, and that nothing it serves or keeps holds the borrower's account. It inspects raw offers, saved state and each fund’s API, and checks the fund’s offer separately from the identity disclosed to the collecting holder.

`./scripts/credit-v2 credit-roles-verify` exercises automatic issuance when SCD restarts after funding, refusal of duplicate issuance after a second restart, cancellation while SCD is offline, escrow reclaim, and repayment to a second fund after a sale. It also checks CCB controls and compares the authority's ledger with the wallets and token supply.

- `ccb-freeze`, `ccb-seize` and `ccb-recover` exercise a freeze, unfreeze and a second freeze with a payment outstanding. Four desks restart after seizure. The borrower recovers the first payment and pays the new holder once.
- `confiscation` blocks Company B's public account, confiscates part of its balance, re-mints the seized amount to the recovery account, and unblocks Company B. The driver reconciles the ledger after confiscation, after the recovery account claims the re-mint, and after Company B's final payment.
- `private-controls` applies the same controls to the borrower's private account and adds freeze and unfreeze. The driver reconciles at the initial mint and claim, after the freeze, unfreeze and block, after the authority re-decrypts the chain, after confiscation and the recovery claim, and when the borrower claims after unblock. It also reconciles after both of the borrower's successful payments.
- `pool` takes one bond through four pledges. The fund redeems the first on time. The issuer freezes the pool's balance and later blocks the pool. Both times the pool refuses the pledge and the fund takes the bond back after 15 blocks. On the final pledge SCD freezes the CCB. Redemption, seizure and a new borrower payment are refused. SCD lifts the freeze and the borrower pays, leaving the payment pending. The freeze is lifted before the 20-block pool deadline, which stays as it is. Once it passes, the second fund buys the bond, collects the payment and returns the CCB for SCD to burn. The driver checks ownership and reconciles every account, including the pool.

In the fresh Compose project, the shared Advanced walk restarts the shared backend after automatic issuance and checks the loan’s full message history after the burn. The browser walks allow ten minutes for each transaction to be proved, confirmed and shown on its desk. Set `CREDIT_WALK_PROOF_SECONDS` to adjust that deadline.

The credit view regression tests render the production frontend against local state fixtures. Run them from the repository root.

```sh
npm --prefix frontends run build -w @lift/credit
node --test verification/credit-web/transaction-views.test.mjs   # includes the lending pool at the desks
```

With both web modes running, the browser walks exercise real loans through the Business and Advanced views. Advanced checks both issuance inputs and outputs, the automatic claims and the ordered handoffs. The shared Business walk freezes and releases a bond with a payment pending before the fund collects. Screenshots are saved in the project’s private `CREDIT_WALK_DIR`, which defaults to `.drex/credit-v2/roles-ccb/browser-walks` under the fresh launcher.

```sh
./scripts/credit-v2 credit-browser-walks
```

## Older atomic CCB demo

**This is the older demo.** Everything from here to the end of this document describes an earlier version that covers issuance only. A reviewer of D8 to D10 does not need it. The current flow is described under [Start here](#start-here).

This executable demonstrates a primary loan of 1,000 BRL. In a single Miden transaction, the SCD's NFT faucet consumes the FIDC's reserve, pays the debtor and mints the CCB into a note for the FIDC. The two wallets can claim their notes independently.

Prepare the pinned protocol and Rust client before building the workspace.

```sh
git submodule update --init deps/protocol
./scripts/prepare-credit-sdk.sh
```

```sh
make ccb-demo
```

Compose starts the FIDC, SCD and borrower from their individual images, funds the demo wallets and registers a synthetic agreement with each backend. The runner calls their APIs and confirms the reserve, settlement and both claims against public Miden RPC. A second loan exercises borrower rejection. Run `make roles-check roles-messages-check` to check volume isolation and API authentication. [Participant APIs](#settle-and-claim-through-the-apis)

## Participant frontends

Each participant has its own Next.js app that connects directly to its backend over HTTP. The SCD, FIDC and debtor apps use their existing wallet services. The two issuer apps use separate read-only HTTP services that query their own issuer account. All five apps run on loopback. `make frontends-up` enables token-free access on the three local participant APIs for the web demo.

```sh
make roles-up
make frontends-up
make demo-loan
```

| App | Local URL | What the participant can see or do |
| --- | --- | --- |
| SCD | [Loan origination](http://localhost:3101) | Review the agreed principal, debtor, fund and maturity. Verify the reserve, send the offer, settle and deliver the claims. |
| FIDC | [Fund portfolio](http://localhost:3102) | View its BRL balance, reserve terms and CCB. Fund the reserve, claim the CCB or refund an expired unspent reserve. |
| Debtor | [My credit](http://localhost:3103) | Review the SCD’s offer, installment and maturity. Accept and claim the BRL payment. |
| CCB Issuer | [CCB issuance](http://localhost:3104) | View confirmed transactions for the private CCB issuer over the last 256 blocks. These include account deployment and settlement. |
| BRL Issuer | [BRL treasury](http://localhost:3105) | View issued BRL supply and the supply limit. With the issuer's decryption key, also view each account's BRL balance and every BRL note with its sender, amount and the account that claimed it. |

For the walkthrough, fund the reserve in **FIDC**, refresh **SCD** and send the offer, then refresh **Debtor** and accept. In **SCD**, refresh, settle and deliver the claims. **FIDC** and **Debtor** can then refresh and claim independently. Use **Agreement details** to inspect each participant’s terms and receipts. After a failed delivery, the available action lets the participant resend or resume using its saved loan state. The CCB issuer’s private signing key stays with the SCD. The BRL issuer funds the demo during provisioning.

`make demo-loan` registers a fresh 1,000 BRL agreement with each of the three participant APIs. Run it again for a new walkthrough when the acceptance window closes. To stop the demo, run `make frontends-down` followed by `make roles-down`.

### Run one frontend independently

With Node.js 20.9 or later, install dependencies once with `cd frontends && npm ci`. Set the backend URL in `.env.local` inside the selected app’s directory under `frontends/apps/`.

```dotenv
PARTICIPANT_API_URL=http://127.0.0.1:<that-backend-port>
```

From `frontends/`, run `npm run dev -w @lift/scd` (or `@lift/fidc`, `@lift/debtor`, `@lift/ccb-issuer`, `@lift/brl-issuer`). Each workspace also has its own `build` and `start` commands. Compose supplies the backend URL automatically. Standalone issuer services run `drex-issuer-api ccb|brl --account <issuer-id> --genesis <chain-id>` with `LIFT_RPC_URL`. Add `--issuer-key <file> --state <private-directory>` to the BRL service to track balances. It then requires the bearer token it writes to `<private-directory>/api.token` on every route. [What the BRL issuer sees](#what-the-brl-issuer-sees)

## Work with local wallets

From the project root, start the Miden v0.18.3 network with Docker Compose, run the one-time LIFT setup, then issue a loan with Rust 1.99.1.

```sh
make up
make setup
cargo +1.99.1 run --release --locked -p drex-ccb-runner --bin drex-ccb-local
```

The native RPC listens on `127.0.0.1:57393`. `make up` starts the published Miden network. Once it is ready, `make setup` uses the local USDCx distributor to fund and deploy a BRL faucet, the SCD's private wallet and its private CCB faucet, two private funds and two private borrowers. The SCD wallet and CCB faucet each have their own signing key. Each fund receives 100,000 BRL. The loan uses the first fund and borrower. Setup saves the account files under `.drex/lift/accounts/`, and `make accounts` lists their IDs. It writes the BRL issuer's decryption key to the owner-only file `.drex/lift/accounts/.drex/faucet_brl.issuer.key`. Rerunning `make setup` resumes an interrupted setup or reports that the accounts are ready. Miden encodes account privacy in the account ID, so deployments with public SCD or CCB accounts require fresh account directories and fresh loan terms.

The issuer's mint policy pins the funding script. To start a separate demo alongside an existing one, use a different Compose project, RPC port and local directory.

```sh
export COMPOSE_PROJECT_NAME=lift-drex-fresh LIFT_RPC_PORT=57396 LIFT_DIR=.drex/lift-fresh
make up
make setup
cargo +1.99.1 run --release --locked -p drex-ccb-runner --bin drex-ccb-local -- \
  --rpc "http://127.0.0.1:$LIFT_RPC_PORT" --accounts "$LIFT_DIR/accounts" \
  --wallets "$LIFT_DIR/wallets" --loan-dir "$LIFT_DIR/loan"
```

## Follow the execution

The six sections of [the local-wallet example](crates/ccb-runner/src/bin/drex-ccb-local.rs) follow one loan in this order.

1. The executable connects the wallets and checks that the SCD owns the faucet and that the mint policy requires the reserve note's script, `funding.masm`.
2. The SCD and borrower agree on the proposed CCB and its terms. The demo sets one interest-free installment of 1,000 BRL, due 30 days after the reference block timestamp. Acceptance closes halfway through the reserve lifetime (60 blocks by default), and the FIDC can refund 120 blocks after that reference by default. The CCB is identified by its issuing faucet and salted document commitment.
3. The FIDC funds a private reserve for the exact BRL principal. Its spending rules include the CCB, refund block and digest of the proposed offer. A fresh nonce known to the SCD and borrower hides the borrower in that digest. After funding confirms, the FIDC gives the SCD its private note.
4. **LIFT steps 1 and 2.** The SCD verifies the private note against its agreed terms, checks inclusion and spend status, and records the block. It then signs the versioned offer and sends it to the borrower off-chain with a partial account snapshot. The borrower verifies the snapshot against the confirmed account commitment, reads the SCD's signing-key commitment, and checks the signature, their own account, all agreed terms and the acceptance cutoff. The borrower returns a signature over the offer commitment and payment terms. The SCD checks the returned signature and cutoff before authorizing the exact confirmed reserve and the private BRL payout.
5. The faucet executes the settlement. The funding note checks both loan signatures, the FIDC deposit, the deadline and the agreed assets and recipients. It creates the debtor's BRL note and the FIDC's CCB note together. The faucet's single-signature authentication authorizes the transaction summary. The SDK submits the proof with encrypted inputs for the validators through the standard RPC.
6. Each wallet claims its own note. The executable prints the confirmed transaction IDs and block numbers and checks that the debtor received 1,000 BRL and the fund received the NFT.

## Read the notes

A Miden note holds assets and specifies how an account can spend them. The demo creates three private notes. P2ID is Miden's standard pay-to-account-ID script, which lets the named account claim the note.

| Note | Created by | Assets in the note | Spending rule |
| --- | --- | --- | --- |
| FIDC reserve | FIDC | 1,000 BRL from the FIDC | The CCB faucet can settle before the refund block. The FIDC can reclaim an unspent reserve from that block onward. [funding.masm](crates/atomic-ccb/asm/funding.masm) |
| Debtor payment | CCB faucet | The 1,000 BRL from the reserve | Only the debtor can claim it. [P2ID construction](crates/atomic-ccb/src/loan.rs) |
| FIDC CCB | CCB faucet | The newly minted CCB NFT | Only the FIDC can claim it. [P2ID construction](crates/atomic-ccb/src/loan.rs) |

The two BRL notes also carry a public attachment that only the BRL issuer can decrypt. The attachment is part of a note's ID, so each wallet reads the ID of a BRL note from the transaction that created it and hands that sealed note to the next party. [What the BRL issuer sees](#what-the-brl-issuer-sees)

## What the BRL issuer sees

The BRL faucet's send policy runs whenever a transaction seals a note holding BRL. For a private note it encrypts the note's details to the issuer's public key in the faucet's storage and attaches the ciphertext. Minting, funding a reserve and settling each need the faucet's public state and a fresh encryption seed. Claiming BRL needs the faucet's state. These transactions expire 20 blocks after their reference block. [BRL faucet and sealed notes](crates/atomic-ccb/src/cash.rs)

With the decryption key and public RPC, the issuer reads the following from each block. [Tracker](crates/atomic-ccb/src/authority.rs)

- For every private BRL note, the amount, the account that created it, and its serial number, script root and storage commitment. These reproduce the note's ID and give its nullifier.
- For every such nullifier, the account whose transaction spent it and the block.
- From both, a balance per account. The balances and unspent notes add up to the faucet's public supply.

For one loan the issuer learns that the FIDC reserved 1,000 BRL, that the CCB faucet spent that reserve and created a 1,000 BRL note in the same transaction, and that the debtor's account claimed it. It can test a guess of a payment's recipient before the claim, because a P2ID storage commitment is a hash of the target account. The reserve's serial number is the FIDC's account and a salt, and the CCB note's serial is derived from it. The issuer still lacks the CCB's asset commitment, so it can neither open the CCB note nor compute its nullifier.

The issuer does not learn the CCB, its document, the offer, the maturity or the installment, and it sees no note of another token. Its key spends nothing. Everyone else sees what they saw before, plus the fact that a note carries an encrypted attachment. That marks which of the two settlement outputs holds the cash.

A note that is created and spent within one block never reaches a block, and neither does its attachment. The tracker lists such a note as unread and its supply check fails. The wallets here spend confirmed notes only.

## Verify the private handoffs

The local-wallet example coordinates the parties under one OS user. Its loan directory and role subdirectories use owner-only access. When running the roles separately, exchange only the corresponding files over a private authenticated channel.

- **FIDC → SCD.** After funding confirms, the SCD receives `scd/fidc-reserve.note`, containing the note's actual assets, private spending details and the attachment its funding transaction sealed it with. The public header identifies the FIDC as its creator. Using its own trusted RPC, the SCD verifies the Merkle inclusion proof, the chain, creator, reserve script, issuing faucet, CCB, BRL asset, exact principal, refund height and offer digest. It queries spend status through the confirmed height recorded in `scd/reserve-check.txt`. This is a point-in-time check that uses no FIDC key or wallet balance.
- **SCD → borrower.** The private `borrower/scd-offer.bin` contains the versioned offer, SCD public key and signature, and a partial snapshot of the private SCD account. The signed fields are the chain genesis, fresh offer nonce, SCD and borrower accounts, CCB issuer and identifier, cash asset and principal in base units, single installment amount, UTC maturity, acceptance cutoff and reserve refund block. The borrower compares them with their own agreed terms and authenticates the snapshot with the account's Merkle proof from the standard RPC. The FIDC identity, reserve note and private note openings stay outside this exchange.
- **Borrower → SCD.** The borrower returns `scd/borrower-acceptance.bin` off-chain. The SCD verifies that signature for the exact offer before the cutoff and records its receipt height. Its later settlement signature binds that acceptance, the actual reserve note ID and the private BRL recipient. The reserve script checks both approvals and creates the two outputs atomically. The installment is recorded in the offer for later repayment.

The following read-only commands can run outside the coordinator, without wallet keys. Supply the FIDC and loan identifiers from the SCD's own agreement. For the second command, use the borrower's independently agreed terms and run it before the acceptance cutoff.

```sh
cargo run --release --locked -p drex-ccb-runner --bin drex-ccb-local -- verify-reserve \
  --note <private-reserve-file> --genesis <chain-commitment> --fund <FIDC-account> \
  --issuer <CCB-faucet> --brl-faucet <BRL-faucet> --ccb <CCB-commitment> \
  --principal 1000000000 --refund-block <first-refundable-block> \
  --offer-commitment <agreed-offer-digest>

cargo run --release --locked -p drex-ccb-runner --bin drex-ccb-local -- verify-offer \
  --offer .drex/lift/loan/borrower/scd-offer.bin \
  --agreed-terms .drex/lift/loan/borrower/agreed-terms.bin
```

Start at `main` in the reserve script to follow the refund and settlement branches. `check_approvals` verifies the debtor's and the SCD's signatures through `approval.masm`. When the faucet mints the CCB, `mint_policy.masm` checks that the active note is running the compiled `funding.masm` script. [Reserve script](crates/atomic-ccb/asm/funding.masm) · [Signature verification](crates/atomic-ccb/asm/approval.masm) · [Mint policy](crates/atomic-ccb/asm/mint_policy.masm)

## Participant backends

`make roles-up` starts the local Miden chain and settlement relayer. Three bootstrap jobs prepare the wallets and enroll the same contact records used by independently deployed services. Those records bind each peer's messaging keys to its account and the SCD's CCB issuer. The SCD bootstrap generates the private CCB faucet and its signing key inside the SCD's own volume and shares the issuer ID with the provisioner for fee funding.

Each backend runs under a different Linux user ID with only its role's private volume mounted at `/var/lib/lift/roles/<role>/`. The provisioner writes the BRL issuer's decryption key to a separate volume that only the BRL issuer service and its auditor mount. Compose publishes port `57331` on a separate loopback port per backend. The wallet endpoints require `Authorization: Bearer <token>` by default, with a separate `api.token` in each role's volume. The web demo Compose file sets `LIFT_DEMO_API=1` on the local participant services. Run `make roles-up` to return to authenticated operation. `make roles-check` verifies access to private files, and `make roles-messages-check` checks API access for the active mode and verifies that private inboxes reject malformed messages.

`make roles-status` shows the services and queries public Miden RPC from a separate container. `make roles-down` stops the services and keeps the volumes. Use `ROLE_PROJECT`, `ROLE_RPC_PORT`, and `ROLE_DIR` to override the defaults of `lift-roles`, `57394`, and `.drex/roles`.

### Run a backend on its own host

Build `drex-fidc`, `drex-scd`, or `drex-borrower` for the participant you operate. Each binary provides `init`, `enroll`, and `serve`. Use a private network for the participant HTTP APIs.

1. Set `LIFT_RPC_URL` for the Miden chain. Get the expected genesis commitment and BRL faucet account ID from the network operator. Run `init` with a private state directory and the HTTP address that enrolled peers will use. On the FIDC host, this command writes `fidc.contact.json`.

   ```sh
   drex-fidc --state-dir /srv/lift/fidc init \
     --genesis "$GENESIS" --brl-faucet "$BRL_FAUCET" \
     --url http://fidc.internal:57331 > fidc.contact.json
   ```

   The contact contains the account ID, genesis, public messaging keys and address. The SCD contact also contains its CCB issuer account ID. Repeating `init` in the same directory reuses the wallet and messaging identity. Keep the state directory and the generated `api.token` on the participant's host.

2. Obtain published P2ID funding notes from the network's funding source. Rerun `init` with `--funding-note <file>` for each serialized Miden `Note` addressed to the wallet. Pass the fee and BRL notes together for the FIDC's initial funding. The SCD uses `--issuer-funding-note <file>` for the fee note addressed to its CCB issuer. An interrupted funding submission can resume using the same state and note files.

3. Exchange contact JSON over an authenticated channel. The FIDC and borrower import the SCD contact. The SCD imports the FIDC and borrower contacts together. These commands enroll the SCD contact and start the FIDC service.

   ```sh
   drex-fidc --state-dir /srv/lift/fidc enroll scd.contact.json
   drex-fidc --state-dir /srv/lift/fidc serve
   ```

With Docker BuildKit, build the participant you operate, for example with `docker build -f Dockerfile.roles --target fidc -t drex-fidc .`. The `fidc`, `scd` and `borrower` targets each compile their own backend. Compose uses these same targets. Run the same subcommands with a writable state mount at `/var/lib/lift/roles/<role>/`. The image uses that mount as its working directory and runs as UID `11001` for FIDC, `11002` for SCD, or `11003` for borrower. Existing Compose wallets can still start from their prepared state using the peer URL settings below.

| Setting | Purpose |
| --- | --- |
| `LIFT_LISTEN_ADDR` | Local socket address. Defaults to `0.0.0.0:57331`. |
| `LIFT_RPC_URL` | Miden RPC URL for the chain that funded the wallet. Defaults to `http://localhost:57291`. |
| `LIFT_SCD_URL` | SCD HTTP base URL for prepared Compose state. Set on the FIDC and borrower. |
| `LIFT_FIDC_URL`, `LIFT_BORROWER_URL` | FIDC and borrower HTTP base URLs for prepared Compose state. Set on the SCD. |
| `LIFT_RELAYER_URL` | Full HTTP submission endpoint for the settlement relayer. Set on the SCD. |

## Settle and claim through the APIs

Each frontend registers its independently agreed terms once with its own backend using `POST /loans`. `GET /dashboard` returns the agreements, available actions and confirmed receipts for that role. The body uses canonical Miden serialization. The FIDC takes `(genesis, LoanTerms)`, the SCD takes `(FIDC account ID, Offer)`, and the borrower takes its own `Offer`. All return the CCB asset ID as a hex word. Repeating registration with identical data returns the same ID. Different terms for an already registered CCB are rejected.

Use that ID for the following actions. All take an empty body. Each backend resolves the data it needs from its local agreement, wallet and signed peer inbox.

| Backend | Endpoint | Result |
| --- | --- | --- |
| FIDC | `POST /loans/{id}/reserve` | Funds the reserve, sends it to the SCD and returns the note ID and block. |
| FIDC | `POST /loans/{id}/refund` | Reclaims the unspent BRL reserve from the agreed refund block and returns the confirmed transaction receipt. |
| SCD | `POST /loans/{id}/verify` | Verifies the FIDC's reserve and sends the signed offer to the borrower. |
| Borrower | `POST /loans/{id}/accept` | Checks the offer and sends consent. A retry resends the same signature with the wallet's current account snapshot. |
| SCD | `POST /loans/{id}/settle` | Checks the consent signature and account witness, submits through the relayer and returns the transaction ID and block. |
| SCD | `POST /loans/{id}/deliver-claims` | Checks the confirmed settlement, delivers each private note and returns the settlement receipt. |
| Borrower and FIDC | `POST /loans/{id}/claim` | Claims the matching payment or CCB and returns the transaction ID and block. |
| SCD | `POST /loans/{id}/unsettled` | Checks whether this reserve is unspent through a confirmed block. |

In the demo, the provisioner registers the synthetic agreements over HTTP. It passes the genesis commitment, loan ID and service URLs to `drex-ccb-runner e2e` on stdin, including the API credentials in authenticated mode. The runner drives the same actions as the frontends. [E2E runner](crates/ccb-runner/src/e2e.rs)

The backends deliver the reserve, offer, acceptance, and claim notes directly to the relevant recipient over `POST /messages`. Each payload is signed with the sender's enrolled Ed25519 key and encrypted for the recipient with Miden's X25519 and XChaCha20-Poly1305 primitives. The recipient verifies the message and indexes it in its private inbox. The SCD records the confirmed height at which it verifies the consent. Once received in time, the same consent can be resent with a fresh account snapshot until settlement or refund. The SCD records the pending issuer update before sending the proof and validator-encrypted inputs to `LIFT_RELAYER_URL`. In Compose this defaults to `http://relayer:57332/submissions`. The relayer forwards the submission through public RPC. The SCD tracks delivery to the FIDC and borrower individually. Each recipient journals claims before submitting them and can resume after a restart.

Before upgrading a participant separately, run `make roles-compat-check COMPAT_REF=<deployed-git-revision>`. The check builds a peer against each revision's locked dependencies and exchanges all five signed and encrypted V1 message types in both directions. Use each backend with its matching frontend API. Delivery receipts retain the envelope IDs required by older frontends, and the borrower's authenticated `GET /public-key` supplies the account ID and public signing key required by older SCDs. To repeat the transaction scenarios on a running deployment, run `make roles-settlement-check`. Afterwards `make roles-authority-check` audits the chain as the BRL issuer. A container holding only the issuer's key and the RPC address must read every BRL note, see each spent by the expected account and match the FIDC's and debtor's wallet balances. It then runs one more loan and requires exactly that loan's reserve and payment to appear.

The check confirms that settlement spends the reserve and creates a 1,000 BRL payment for the borrower and a CCB for the FIDC. Retrying settlement and both claims must return the original confirmed receipts. A second loan changes the borrower's agreed principal by one base unit. The borrower rejects the offer, and the SCD verifies that its reserve stays unspent. [Local node and mixed-version results](verification/atomic-ccb/README.md#loan-apis-and-mixed-v1-deployments)

### Upgrade a participant with open loans

Keep the participant's state volume and have its frontend replay `POST /loans` with its original agreement. Where a reserve or signed offer already exists, the upgraded service matches it to the registration. The SCD can import an inbox consent before its cutoff, or recover one linked to an existing settlement authorization. A V1 inbox payload carries only the signature and snapshot. Upgrade and re-register before the cutoff when the old SCD has yet to authorize settlement. Replay the borrower's acceptance before the cutoff if its original snapshot is already stale. When the borrower lacks a local copy of the signature after the cutoff, the upgraded SCD can return the original signature from its timely receipt over the signed and encrypted peer channel. The borrower verifies the signature against its own agreement before sending its current snapshot. This lookup requires both the borrower and SCD to be upgraded. Continue at the loan's current stage. The FIDC's reserve action returns its original note and block when publication already confirmed.

When V1 created several reserves for one CCB, register the original agreement for the reserve you intend to settle or whose CCB you need to claim. Refund any other expired reserve via `POST /legacy-reserves/{offer-commitment}/refund`. The FIDC looks up the reserve in its own volume and uses the same transaction journal as the refund by CCB ID. For a new reserve, the FIDC requires a future refund block within the 65,535-block settlement expiration range at registration and funding.

On a running local roles project, `make roles-upgrade-check COMPAT_REF=<deployed-git-revision>` funds and accepts a loan using the older images, upgrades the three services one by one in their existing volumes, and settles using `drex-ccb-runner e2e --resume`. `make roles-recovery-check` interrupts a real RPC reply, restarts the borrower after admission, retries a discarded claim, turns off one recipient while the other collects, interleaves loans and refunds an expired reserve. The RPC proxy listens on the host loopback by default. On native Linux set `LIFT_TEST_PROXY_BIND` to the Docker host gateway address reachable from the borrower container. [Confirmed receipts](verification/atomic-ccb/README.md#recovery-and-upgrade-with-a-funded-reserve)

## Resume or refund

The local-wallet command gives each transacting account a separate persistent SDK store. Repeating the command with the same loan directory reuses confirmed transactions. If the node discards a stale proof, rerun with that directory while the reserve is still valid. To issue a different CCB, supply its document and a fresh loan directory.

```sh
cargo +1.99.1 run --release --locked -p drex-ccb-runner --bin drex-ccb-local -- --document path/to/ccb.pdf --loan-dir .drex/lift/loan-002
```

An FIDC with an unspent reserve can reclaim it from the agreed block onward by adding `--refund --loan-dir <directory>`. It needs its own wallet, the saved `fidc-reserve.note` and access to the original network.

## Network and verification

`make status` shows the services. `make network-demo` adds the upstream funding service, private note transport and Midenscan to the same chain, using the upstream host ports including port 80 for [Midenscan](http://explorer.localhost). `make down` stops the network and keeps its data. Use the same Docker context for all Make commands.

`make roles-midenscan-up` starts the explorer for the role network. Both credit demos and the participant frontends use it by default. Set `MIDENSCAN_URL` when serving a frontend against a different explorer. The indexer builds from a pinned Midenscan revision with a compatibility patch for this repository's Miden node. [Indexer build](explorer/Dockerfile)

The [integration tests](verification/atomic-ccb/tests/settlement.rs) run the production MASM on Miden's in-process chain, including rejected settlements and recovery of an expired reserve. Their BRL faucet is the one provisioning deploys. Further tests decrypt the chain as the issuer and track the balances, and run the wallets' transaction requests through SDK clients. [Issuer's view](verification/atomic-ccb/tests/authority.rs) · [Wallet requests](verification/atomic-ccb/tests/wallets.rs)

```sh
cargo +1.99.1 test --release --locked -p drex-atomic-ccb-verification
```

These tests and the isolated Compose run belong to the older atomic CCB demo. They verify primary issuance and all-or-nothing settlement, and that the BRL issuer can decrypt and track every BRL note. Freezing, seizure and a later repayment are not part of that demo. The current credit flow has its own tests for them. [Evidence for the LIFT review](#evidence-for-the-lift-review-d8-to-d10) The protocol's public note header identifies the account that created each note.
