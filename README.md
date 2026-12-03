# LIFT · Atomic CCB issuance

This executable demonstrates a primary loan of 1,000 BRL. In a single Miden transaction, the SCD's NFT faucet consumes the FIDC's reserve, pays the debtor and mints the CCB into a note for the FIDC. The two wallets can claim their notes independently. [LIFT scope and kickoff](https://midengroup.slack.com/archives/C0CFQ5R27K2/p1794574051225069)

Prepare the pinned protocol and Rust client before building the workspace.

```sh
git submodule update --init deps/protocol
./scripts/prepare-credit-sdk.sh
```

## Run the demo

```sh
make demo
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

## Credit issuance test flow on the network

`drex-credit-e2e` runs the scenarios of the protocol's credit issuance test ([protocol PR 4277](https://github.com/0xMiden/protocol/pull/4277), and the bond tracking of [protocol PR 4284](https://github.com/0xMiden/protocol/pull/4284)) against a running network instead of the in-process chain. It is separate from the atomic CCB flow above and shares only the chain and the USDCx distributor with it. Every scenario creates its own wallets and faucets, prints the transaction and block of each step and exits non-zero on the first mismatch.

```sh
make credit-e2e                               # all four, inside the roles Compose project
make credit-e2e CREDIT_SCENARIO=confiscation  # bond, confiscation, tracking, bond-tracking or all
```

Against a network that is already up, run the binary on the host with the distributor's account file and a fresh state directory.

```sh
cargo +1.99.1 run --release --locked -p drex-ccb-runner --bin drex-credit-e2e -- \
  --rpc "http://127.0.0.1:$ROLE_RPC_PORT" --funding-account <distributor.genesis.mac> \
  --state .drex/credit/run-001 all
```

| Scenario | Protocol test | What runs on the network |
| --- | --- | --- |
| `bond` | `credit_issuance_and_repayment` | The originator's MINT note makes its network NFT faucet mint the bond into a private SWAP note. The creditor, which knows the loan without the borrower, fills it and the principal goes into a private note for the RECIPIENT the originator and the borrower agreed on. The borrower consumes that note and repays in a private SWAP note whose payback is a public BURN note, which the faucet consumes. The creditor recognizes the repayment note by its contents. |
| `confiscation` | `stablecoin_confiscation_and_remint` | The issuer blocks a holder, confiscates 300 of its 500 stablecoins, re-mints them to a recovery account and unblocks the holder. The holder can then send 200 and no more, and the issuer decrypts that note. |
| `tracking` | `issuer_tracks_private_stablecoin_transfers` | With its decryption key and the public RPC only, the issuer reads a payment and the payment back from the blocks and sees each note's nullifier spent. The test pays between the creditor and the borrower. Here a fund and the borrower never pay each other by account, so the two payments run between two funds. |
| `bond-tracking` | `issuer_tracks_private_bond_transfers` | The bond faucet encrypts private notes that carry a bond to the originator's key. The faucet mints the bond into the issue note, which carries no attachment and which the originator derives from the terms. The creditor transfers the bond to a second fund in a private P2ID note. The originator decrypts that note from its block, computes its nullifier and sees it spent by the second fund, which collects the repayment and returns the bond in the BURN note. |

The parties run in one process with a separate SDK store and key store each. The originator, creditor, borrower and issuer wallets are private, so the runner checks each one's own copy against the commitment in the block. Both faucets are network accounts that their owner deploys at runtime: the owner funds the new account with USDCx in a public P2ID note and the account's first transaction consumes it. From then on only the network transaction builder executes against them. [Runner](crates/ccb-runner/src/credit/mod.rs) · [Terms and derived notes](crates/credit/src/terms.rs)

Three things differ from the protocol test, each because of the real network.

- **The stablecoin faucet is a network account.** The issuer acts by sending MINT, blocklist and supply restriction notes from its wallet. Those notes are bound to the faucet, and a wallet creating one asks the faucet for the note's fee through the fee manager that only the network account component installs. The network supplies no encryption seed, so the faucet mints into public P2ID notes. Token, policies and manager components are the test's. [Faucets](crates/credit/src/faucets.rs)
- **The bond scenario uses that stablecoin**, where the test uses an asset without a faucet. The loan note and the repayment note therefore carry the issuer's attachment, which is part of a note's ID. The borrower and the creditor derive each note from the terms, recognize it on-chain by its contents and accept it only if the derived details and the on-chain attachment reproduce the on-chain ID.

- **The bond faucet's send policy is a stand-in for [protocol PR 4283](https://github.com/0xMiden/protocol/pull/4283)**, which is open. The network transaction builder executes a network faucet without an encryption seed, so with the standard encrypted assets policy of the pinned protocol revision the faucet could not mint the bond into a private note. PR 4283 makes that policy return no attachment for the notes the faucet creates itself. Until the pin includes it, [`bond_send_policy.masm`](crates/credit/asm/bond_send_policy.masm) does the same check (is the transaction's own account the faucet?) and then runs the pinned policy unchanged. The faucet's mint policy lets only the originator mint, as the PR requires, because minted notes carry no attachment. With PR 4283 in the pin the faucet uses `SendPolicy::with_encrypted_assets` and the file goes.

- **The creditor pays a note RECIPIENT, not an account.** In the test all three parties hold the terms, and the loan note is a P2ID note for the borrower's account ID. Here only the originator and the borrower hold the terms. The fund gets the amounts, the bond and the recipient of the loan note, in which the borrower is behind a commitment the fund cannot open. See [What a fund learns](#what-a-fund-learns-and-how-it-pays).

The stablecoin's send policy is the test's `stablecoin_send_policy`, compiled from the same source. [Send policy](crates/credit/asm/stablecoin_send_policy.masm) · [In-process tests](crates/credit/tests/flow.rs)

### How an authority follows accounts

Each token has an authority with a decryption key: the issuer for the stablecoin and the originator for the bonds. The faucet's public storage holds the public key, and the faucet's send policy attaches the details of every private note that carries the token, encrypted to it. The authority reads blocks in order and keeps a ledger per account. [Tracker](crates/credit/src/tracker.rs)

| What a block shows | What the ledger does |
| --- | --- |
| A note that carries the token is created. A public note shows its contents. A private one is decrypted, and accepted only if the decrypted details recompute the note's ID. | Debits the account that created it. A note the faucet created is a mint and debits nobody. The amount is in transit: to the account a P2ID note pays, or to nobody in particular for a note that whoever holds its details can take, such as a SWAP note. |
| A transaction reveals the note's nullifier. The block names the transaction's account. | Credits that account. If it is the faucet, the amount is burned. |

A P2ID note's details hold a commitment to the target, not the target, so the ledger names the target only if it is an account the authority was told of or one that has had a transaction. A loan note's target is behind a commitment with a blinding, so the ledger counts its amount as in transit to nobody it can name, and credits the borrower when the borrower consumes the note. The faucet's own private notes carry no attachment, so the originator registers the issue note it derived from the terms. A confiscated amount stays in the holder's balance and leaves the supply, so at rest balances plus what is in transit, less what the faucet records as confiscated, is the token supply. The scenarios assert this and that the ledger's balance of every wallet is the wallet's own. A note created and consumed inside one batch never reaches a block and would be missed. The flows here consume only notes that are in a block. [In-process tests](crates/credit/tests/tracking.rs)

## Credit issuance web demo

`make credit-web-up` serves the same flow as a web demo with one page per role. Nothing is scripted: the originator proposes loans with any terms, several loans can run side by side, and a role can act whenever it has seen what it needs on-chain or in a message. Every step that changes the chain is a real transaction on the network.

```sh
make credit-web-up     # network, drex-credit-api and the web app
make credit-web-down
```

Open each desk in its own window. A desk shows only what its role knows and can do. Every desk carries the name of its party and a colour of its own: a band across the top, the hero panel, the buttons and the browser tab's icon. Every loan starts at the originator's desk, where the terms are entered; they are assumed to have been agreed with the borrower outside the system. No desk has a refresh button: between steps the backend runs each role's SDK client sync and lets the role look at the chain every three seconds, and the pages poll, so a note created at one desk becomes visible and actionable at the desk that waits for it a few seconds after its block. Each desk shows the block it is synced to, and a sync error if there is one.

| Desk | Local URL | What the role sees and does |
| --- | --- | --- |
| Index | [Desks](http://localhost:3110/) | Links to the desks. |
| SCD (originator) | [Loan origination](http://localhost:3110/originator) | Enters the terms of a loan (principal, interest, borrower, fund), which sends them to the borrower, and issues the bond of a loan the borrower accepted. For each loan it shows who holds the bond now, or which note it is in, or that it is burned. It reads that from the chain with its own key: nobody reports a sale to it. |
| FIDC 1 (first fund) | [FIDC 1 portfolio](http://localhost:3110/fund) | Its balance, the loans it was asked to finance and the bonds it holds. Funds a loan, accepts the repayment, offers a bond to the second fund. It is shown no borrower and no loan the borrower has not accepted. |
| FIDC 2 (second fund) | [FIDC 2 portfolio](http://localhost:3110/investor) | The same as the first fund. It learns of a loan only when it is asked to finance it or offered the bond, and collects the repayment of a bond it bought. |
| Company A (borrower) | [My credit](http://localhost:3110/borrower) | Its balance and the terms proposed to it. Accepts terms, receives the loan, repays. |
| Stablecoin issuer (token authority) | [Stablecoin treasury](http://localhost:3110/authority) | Token supply and a table of accounts: balance, what is in transit to the account, blocked, frozen, confiscated, and what is available (the balance less what is frozen or confiscated). Nothing is decrypted until "Decrypt everything" is pressed. From then on it decrypts every block up to the chain tip and every new one, the table updates by itself, and a log lists the latest movements. Mints, blocks or unblocks accounts, freezes or unfreezes a chosen amount, confiscates and re-mints. It has no loan, no terms and no bond. |
| Company B (account holder) | [Company B and recovery accounts](http://localhost:3110/holder) | The public account the issuer seizes from, which tries to send, and the recovery account, which receives what was re-minted. |
| Network (observer) | [Network and timeline](http://localhost:3110/network) | Public state, every executed step with its transaction and block, which desk sent which kind of message to which, the test's scenarios as a guide, and the reset. |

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
| Network (observer) | none (`network` desk of the single-process demo) | What the network and anybody watching it sees. With a backend per role it is Midenscan. | slate `#3d4b5e` |

**Loans under tabs.** Every desk that lists loans sorts them under tabs with a count each, and opens on those in progress. A fund and the borrower have "In progress" and "Repaid", and a fund that sold a bond has "Sold". The originator has "In progress", "Proposed" (no bond yet), "Issued" and "Repaid" (the bond is burned). The chosen tab stays chosen while the page updates itself.

**Claiming.** An account consumes the notes addressed to it by itself, a few seconds after they are on-chain and it holds their details: a mint, a payment, the price of a bond it sold, and for the borrower the loan note. Consuming such a note is no decision. Each desk with a wallet shows "Automatic claiming: on" with a switch. Switched off, the notes wait for "Claim received notes" and "Take the loan". Accepting terms, funding a loan, buying a bond, repaying and accepting a repayment are decisions and always need their button. A role runs one step at a time: its account claims only when no step somebody asked for is running or waiting, a step asked for while it claims is refused with "Another step is running" and can be asked for again, and a claim that did not go through (a blocked account's, for example) is tried again after 90 seconds and not every few seconds. A transaction that moves the stablecoin expires 20 blocks after the block it was executed against. An automatic claim syncs, executes, proves and submits in one go, like the step a person starts.

**Held and available.** A desk with a wallet shows what the account holds and, next to it, what of that is available: the balance less what the issuer froze or confiscated, which the faucet's public storage records per account. Frozen and confiscated amounts are shown when there are any. Paying, funding a loan, buying a bond and repaying are bounded by the available amount, and a refusal names both numbers. If the transaction is refused by the stablecoin's policy all the same, for example because the account was blocked meanwhile, the step ends as "rejected" and nothing is submitted. If the faucet cannot be read, a desk still shows what its account holds, without the restrictions. The treasury's table has the balance, what is in transit, frozen, confiscated and available per account, and its totals and the "Adds up" line are of what the accounts hold.

**Confiscation.** The issuer confiscates no more than an account holds. It reads a public account's balance on-chain. A private account's it knows only from its ledger, so it can confiscate from one only while it decrypts and has caught up with the chain. The faucet itself would accept any amount, and the re-mint to the recovery account would then create stablecoins. Freezing more than a private account holds stays allowed: the faucet then also freezes what the account receives later.

A scenario starts with the two funds holding 1,000 stablecoins each, the borrower 50 and the holder 500 (`drex-credit-api --creditor-balance`, `--investor-balance`, `--borrower-balance`, `--holder-balance`). With those, the bond scenario of the test is: propose 1,000 at 5% to the first fund, accept at the borrower's desk, issue, fund, repay, accept the repayment. The borrower's account takes the loan by itself. The authority mints whatever else a walkthrough needs.

**This is a demo. One backend process, `drex-credit-api`, plays every party and holds all of their keys, exactly as `drex-credit-e2e` does.** It has no authentication and no host port: only the web app reaches it, on the Compose network, and the app is published on loopback. The scenario lives in memory. A restart of the backend, like the reset at the network desk, provisions a fresh scenario on the same chain, which takes about twenty transactions and a few minutes. One step runs at a time: a single worker executes the steps and, between them, the syncs, so a sync never runs while a transaction of the same client is in flight.

### Two views: business and advanced

Every desk has a switch in its header, also on its sign-in page: **Business** and **Advanced**. A desk opens in the business view.

The **business view** is for somebody who knows credit and not the ledger underneath. It names no note, block, faucet, transaction, vault or nullifier, shows no identifier and no block number, and a party's name is its identity. A loan has a reference such as `CCB-492527`, which is the same at every desk. It says "Accept incoming payments" for claiming notes, "Send a confidential payment" for a private note, "issue" and "re-issue" for mint and re-mint, a bond "is cancelled" where it is burned, "Open the supervisory view" for decrypting, "Up to date" for the block a desk is synced to, and "settling… usually under a minute" while a step runs. Block, freeze and confiscate keep their words, and so do "stablecoin" and "bond (CCB)". Atomicity is said in plain words under the outcome of a step: "Bond received and loan paid out in a single, indivisible operation" for funding a loan, "Requested; confirmed by the registry a moment later" for a step of two transactions of which the network executes the second, "Outgoing messages only. Nothing was registered publicly." for a message-only step. The words are in [`frontends/ui/terms.js`](frontends/ui/terms.js) and the pages in [`frontends/ui/business.jsx`](frontends/ui/business.jsx). None of them is made from a backend's prose: a loan's status comes from its `statusCode`, the outcome of a step from its `code`, `facts` and `shape`, and the reason a button is disabled from the action's `reasonCode`.

The **advanced view** is the desks as described in this document, in the vocabulary of the protocol, and under each desk's status line the **transactions of its latest step** as cards, with its earlier steps collapsed below. A card reads from left to right: the notes the transaction consumed and the account before it, the transaction with its block and how long this desk took to prove it, the notes it created and the account after it, with the change of each asset in the vault. A frame around the card says that the transaction is atomic. A step's badge says what the step consisted of: "1 transaction · atomic", "2 transactions · not atomic: the second is executed by the network", with the note that is an output of the first and the input of the second marked on both cards, or "No transaction · 2 messages". The message count covers successful handoffs within one process or successful outbox writes when roles run separately. A transaction the chain's rules rejected is a card with what it would have consumed, the reason, and "Nothing was submitted". A card plays once when its step has just finished (the notes come in and are consumed, the transaction pulses, its frame closes, what it created comes out), "Replay" plays it again, and an earlier step plays when it is opened. The animation is CSS only, the card is complete without it, and it does not run for a visitor who asked for reduced motion.

A card shows only what the desk's backend has, and says **"unknown to this desk"** for the rest:

| On the card | Unknown to this desk | Why |
| --- | --- | --- |
| The account of a transaction the network executed (a faucet minting or burning a bond) | Nonce and what changed in the vault | The desk read the transaction from a block, which holds the account's commitments before and after and nothing else. |
| A private note created by a transaction the network executed | Script, recipient and assets | A block holds a private note's header. The exception is the bond's issue note at the originator, which the originator derives from the terms: its card shows the note in full, marked "derived by this desk". |
| A private note consumed by a transaction the network executed, other than the note this desk sent | Everything but the nullifier | A block shows the nullifier of a consumed private note. |
| A note a transaction of this desk created for a recipient it holds only as a digest | The recipient's script | The desk never had the script. Its card shows the assets and "script unknown to this desk". The note a fund pays a loan's principal into is not such a note: the fund holds the whole recipient, a `BLINDED_PAYMENT` whose target is behind a commitment, so its card shows the note in full and still not who is paid. |
| A note at a fund's desk that another account created | The sender | Not unknown, but not shown: the repayment note a fund consumes was created by the borrower's account, and a fund is not told who borrows. A fund's records name the sender of a note only where it is the fund itself. |

**Which view a visitor gets** is decided in this order: `?view=business` or `?view=advanced` in the address, the visitor's cookie, `CREDIT_VIEW_DEFAULT` of the desk's container, `business`. The switch is a form that sets the cookie, so it works without scripts, needs no seat and survives the page's own updates. The cookie holds the view's name and when it was chosen, and nothing else. On one host the desks share their cookies whatever their ports, so one choice covers every desk. Behind the front door each desk is a hostname of its own, and the choice is kept in two cookies: one for the desk's hostname and one for `CREDIT_PUBLIC_DOMAIN`, which carries the choice to the other desks. The newer of the two counts. `CREDIT_VIEW_LOCK=1` makes a desk show its default to everybody and takes the switch away. The verification walks pin `?view=advanced` or `?view=business` in the address.

For the views the API reports, next to what it reported before: on every finished step an `id`, a `code` (`fund-loan.confirmed`), `facts` (who, to whom, which loan, how much, the blocks and transactions, `automatic` for a step an account took by itself, `rejection` and `rejectionCode`) and a `shape` (`{"transactions": 2, "second": "network", "kinds": ["own", "network"]}`); in each role's state `transactions`, its newest 30 transaction records, each with the `step` it belongs to; on each loan a `statusCode` for its `status`, finer than the `stage` its tab reads; on each action a `reasonCode` for its `reason`. A step an account takes by itself, such as an automatic claim, is a step with an id of its own, so its transaction is recorded with it. The records are kept in memory.

### Roles and messages

Each role is a struct in its own module that owns its wallet, its SDK store and what it knows. The desk that runs them reads no role's state. A role learns from a counterparty only through a message value handed from the sender to the recipient, and from the chain. These hand-overs are where the signed and encrypted peer messages of the LIFT roles go when each role runs in its own process. [Messages](crates/ccb-runner/src/credit/web/messages.rs) · [Desk and HTTP API](crates/ccb-runner/src/credit/web/mod.rs)

| Message | From | To | Content |
| --- | --- | --- | --- |
| `terms` | Originator | Borrower | The loan's terms, from which the two derive every note. No fund is sent them, and a fund's backend rejects them from anybody. |
| `acceptance` | Borrower | Originator | The loan the borrower accepts. The originator issues only then. |
| `funding` | Originator | The fund it chose, once the borrower accepted | The loan without the borrower: the amounts, the bond and what the fund needs to fill the issue note and the repayment note. |
| `sale-offer` | Fund holding a bond | The other fund | What the seller knows of the loan, the price and salt of the sale, and the block from which to watch for the repayment. |
| `payment` | Authority, or any payer | The account paid, never between a fund and the borrower | The details of a note: a mint's public P2ID note, or a private payment, which the chain does not hold. |

The authority receives no message. In this version an acceptance is a plain value, not a signature.

### What a fund learns, and how it pays

The terms name the borrower, so only the originator and the borrower hold them. A fund hears of a loan when the borrower has accepted it, and gets this and nothing else ([`BondTerms`](crates/credit/src/terms.rs)): the originator's, the bond faucet's, the stablecoin's and its own account; principal and interest; the bond's commitment; the serial numbers of the issue, repayment and BURN notes; the tag of the loan note, which is derived from the terms' salt and not from an account; and the recipient of the loan note as a serial number and one word, the commitment to its target. It does not get the borrower's account or the salt. The same goes to a second fund that is offered the bond.

**The fund pays the principal to a note RECIPIENT.** The issue SWAP note's storage holds the RECIPIENT digest of the loan note, as before. What changed is the note behind the digest. A P2ID note's storage is its target's account ID, so whoever creates one knows whom it pays. The loan note uses [`blinded_payment.masm`](crates/credit/asm/blinded_payment.masm) instead, which is P2ID with the target behind a commitment: its storage is `hash([target_suffix, target_prefix, 0, 0], BLINDING)`, and the blinding is derived from the terms' salt, so the originator and the borrower agree on the recipient by agreeing on the terms. The borrower consumes the note by putting the opening of the commitment into its transaction's advice, and the script also requires that the consuming account is the target. [Payment by RECIPIENT](crates/credit/src/payment.rs)

Why the fund is given the commitment and not the digest alone, at the pinned protocol revision:

- A transaction can create a private note from a RECIPIENT digest alone. The stablecoin's send policy then has to attach the note's details for the issuer, and it reads the three values the digest hashes (serial number, script root, storage commitment) from the advice. Without them the transaction does not execute.
- With exactly those three values the transaction executes but cannot be proven: once the advice opens a RECIPIENT, the prover's host refuses a note whose script it does not find there (`note script should be in the advice provider at proving time`), and with the script it rebuilds the recipient from the note's storage. So whoever creates such a note holds all of it: serial number, script and storage.
- So the fund cannot be kept from the note's storage, and the storage must not name the borrower. With a salted commitment in it, it does not.

What that reveals to the fund: the script, which is public and the same for every loan; a serial number; and a commitment it cannot test against the account IDs it knows, because it lacks the blinding. It holds the whole note and cannot take the principal back, since it can neither open the commitment nor be the target. The originator, who knows the blinding, can still not take it either.

What stays visible, to the fund and to everybody else, because the chain shows it: the account that consumes a note executes a transaction that reveals the note's nullifier, and a block names the account of every transaction. The fund created the loan note, can compute its nullifier and can therefore read from the chain which account took the loan. And the metadata of every note, private ones included, names its sender, so the repayment note names the borrower's account to anyone who can tell that it is a repayment note, which the fund can. The fund's backend does neither lookup and keeps neither: it finds the repayment note by its contents, stores the block it is in, and reads the note's metadata from that block again when it fills it. What it shows and what it saves of its loans hold no account of the borrower, and `make credit-roles-check` and `make credit-roles-verify` assert that. After it filled a repayment note, its wallet's own store holds that note, sender included.

**No direct channel between a fund and the borrower.** The originator stands between them. Neither is handed the other's contact at enrolment, so a fund's `peers.json` holds no key, no address and no account of the borrower, and the borrower's none of a fund; a backend does not start on a directory that names more than its role may know. Neither accepts a `payment` message from the other, whoever signed it, and neither seals one for the other. A payment by name ("Send in a private note") between a fund and the borrower is refused: a fund's desk offers the other fund and an outside account, the borrower's an outside account. Payments between the two funds, to and from the account holder and the recovery account, to an outside account, and mints from the issuer to anybody are as before. What passes between a fund and the borrower is on-chain only: the loan note and the repayment note, neither of which names an account in what the other is told.

A fund cannot check that the bond's commitment is the one of the amounts it was told: the commitment hashes the full terms under their salt. It takes the originator's word for it, as it does for the borrower's existence. It does check on-chain that the faucet minted exactly the issue note it derived, and that filling it created exactly the loan note for the recipient it was given.

The stablecoin issuer opens the loan note like every note that holds its token and sees the amount. It cannot name the note's target either, and learns the borrower when the borrower consumes the note. Its ledger still adds up: balances, plus what is in transit, less what is confiscated, is the supply.

### API

`GET /state` returns, per role, what that role knows and which actions it can take now, with the reason for each one it cannot; each role's sync (`sync.block`, `sync.error`); the step that is running; how each finished step ended (`confirmed`, `rejected` by the chain's rules, or `failed`); the delivered messages; and the log of transactions with their blocks. `POST /actions/<name>?<parameters>` starts one step and answers `202`, or `400` with the reason if the step is not valid now or another one is running.

| Action | Role | Parameters |
| --- | --- | --- |
| `propose-loan` | originator | `principal`, `interestPercent`, `creditor` (`creditor` or `investor`), `borrower` (the demo has one) |
| `accept-terms`, `take-loan`, `repay` | borrower | `loan` |
| `issue-bond` | originator | `loan` |
| `fund-loan`, `accept-repayment`, `buy-bond` | a fund | `actor` (`creditor` or `investor`), `loan` |
| `offer-sale` | a fund | `actor`, `loan`, `price` |
| `pay` | any account holder | `actor`, `amount`, `target` (without it, an account outside the demo). Refused between a fund and the borrower. |
| `claim` | any account holder | `actor` |
| `auto-claim`, `manual-claim` | any account holder | `actor`: whether the account consumes the notes addressed to it by itself (the default) or only when asked |
| `mint` | authority | `target`, `amount` |
| `block`, `unblock` | authority | `target` |
| `freeze`, `unfreeze`, `confiscate` | authority | `target`, `amount` |
| `remint` | authority | `amount` (default: everything confiscated and not re-minted) |
| `decrypt` | authority | none: every block from the first to the chain tip, and from then on every new block |
| `stop-decrypting` | authority | none: discards the ledger, so that `decrypt` can be shown again |
| `reset` | | |

The **secondary sale** is not in the protocol's test. The seller puts the bond into a private SWAP note that asks for the price, with a private P2ID payback, and the buyer fills it. The repayment note fixes the BURN note's recipient and not its sender, so whoever holds the bond fills it. [Sale notes](crates/credit/src/sale.rs)

[`verification/credit-web/drive.mjs`](verification/credit-web/drive.mjs) drives the API through the test's scenarios and a secondary sale and checks balances, supply, restricted amounts and the burned bond. After each step it compares the authority's ledger with every wallet's own balance and the supply, and the bond holder the originator reads from the chain with what the funds hold. It checks that no fund knows of a proposal the borrower has not accepted, that the terms went to the borrower alone, and that nothing a fund is shown holds the borrower's account. It switches every account to claiming by hand first, so that it sees each note in transit, and at the end lets one account claim a mint by itself. The API has no host port, so run it inside the web app's container.

```sh
docker exec -i <project>-credit-web-1 node - < verification/credit-web/drive.mjs
```

[`verification/credit-web/ui.mjs`](verification/credit-web/ui.mjs) walks the desks in headless Chrome: it clicks the real buttons at the originator's, the borrower's, the second fund's and the authority's desks and waits for each page to update by itself. The borrower's account takes the loan without a click.

```sh
node verification/credit-web/ui.mjs http://localhost:3110 <directory for screenshots>
```

## Credit issuance with one backend per role

`make credit-roles-up` runs the same flow with one backend process and one desk per role. Each backend runs under its own user with its own private volume and holds only its own keys: its wallet, its message identity and its API token. The stablecoin authority alone holds the issuer's decryption key and the wallet that controls the stablecoin faucet. The originator alone holds the key that opens private notes carrying a bond (`bond.key`) and the wallet that controls the bond faucet. Behaviour at the desks is the same as in the single-process demo above, which stays available as `make credit-web-up`.

```sh
make credit-roles-up       # network, enrolment, seven role desks and Midenscan
make credit-roles-claim    # waits until every starting balance arrived; claims for an account that claims by hand
make credit-roles-check    # keys, storage, API and desk isolation
make credit-roles-verify   # every scenario through the role APIs, with a restart and forged messages
make credit-roles-down
make credit-roles-reset    # discard every role's wallet and state; the next up enrols fresh roles
```

| Desk | Local URL | Backend service | User |
| --- | --- | --- | --- |
| SCD (originator) | [3121](http://localhost:3121) | `credit-originator` | 11011 |
| FIDC 1 (first fund) | [3122](http://localhost:3122) | `credit-creditor` | 11012 |
| FIDC 2 (second fund) | [3123](http://localhost:3123) | `credit-investor` | 11013 |
| Company A (borrower) | [3124](http://localhost:3124) | `credit-borrower` | 11014 |
| Stablecoin issuer (token authority) | [3125](http://localhost:3125) | `credit-authority` | 11015 |
| Company B (account holder) | [3126](http://localhost:3126) | `credit-holder` | 11016 |
| Recovery account (forced transfer) | [3128](http://localhost:3128) | `credit-recovery` | 11017 |

Each backend runs `drex-credit-role serve <role>`. A desk runs the `credit` app with `CREDIT_DESK` set and serves its role at the root. It uses a dedicated network and a read-only API token to reach its backend. The backends publish no host port. [Compose file](compose.credit-roles.yaml) · [Role backend](crates/ccb-runner/src/credit/web/role.rs)

Account IDs at the role desks open the corresponding record in a new tab. The single-process demo's timeline and the participant frontends' transaction receipts also link to their Midenscan records. [Local Midenscan](http://explorer.localhost:3127)

### Enrolment

Each role prepares itself in a one-shot container (`drex-credit-role bootstrap <role>`): it creates its wallet, message keys and API token in its own volume and publishes its contact. A provisioner that holds the genesis distributor and no role's key funds the seven wallets in one transaction and hands every role its directory of contacts: all seven for the originator, the authority, the account holder and the recovery account, and for a fund and the borrower all but each other. The authority deploys the stablecoin faucet and the originator the bond faucet, each from its own wallet, and the authority mints the starting balances. A role and the provisioner exchange files in that role's enrolment volume, which no other role and no running backend mounts. [Enrolment](crates/ccb-runner/src/credit/web/enroll.rs)

### Messages between backends

A role tells another something by `POST /messages` on the recipient's backend, with the envelope the LIFT participants use: signed with the sender's Ed25519 key and encrypted to the recipient's X25519 key, under its own domain. The envelope's tag names the kind of message and the role that claims to send it, and the signature covers the chain, the tag, the recipient's key and the payload. A backend opens an envelope only if that role may send that kind to it and the signature verifies under the key enrolled for that role. It then checks that the content is about the enrolled accounts. [Transport](crates/ccb-runner/src/credit/web/transport.rs)

| Message | Accepted from | By |
| --- | --- | --- |
| `terms` | originator | borrower |
| `acceptance` | borrower | originator |
| `funding` | originator | a fund |
| `sale-offer` | a fund | the other fund |
| `payment` | authority (a mint), or any account holder | any other account holder, except that a fund accepts none from the borrower and the borrower none from a fund |

The authority accepts no message. A fund accepts the terms from nobody, and the originator's backend does not seal them for a fund: a role seals only what it may send. The originator answers an acceptance with the `funding` message to the fund it chose, and an acceptance that arrives twice is answered twice, which the fund ignores. A role seals a message into its outbox before sending it and sends it again until the recipient acknowledges it, and a recipient applies an envelope once, so a backend that is down or in the middle of a step only delays a message.

### State and restarts

A backend saves what its role knows to `role-state.json` in its volume after every step and every message: its loans with their terms and the notes it found (a fund: what it was told of each loan and the block of the repayment note, with no copy of that note), the notes it was told about and has not claimed, whether its account claims by itself, the envelopes it applied, and for the authority its read cursor, its ledger if it decrypts, its mints and what it confiscated and has not re-minted. The originator saves its ledger of the bonds. The wallet's SDK store, the outbox and the inbox are in the same volume. A restart resumes from there.

A step that is running when its backend stops is not resumed, and its transaction is not journalled for replay. The wallet's store keeps the transaction and the next sync settles it. From the chain the role then recovers that a MINT note was already sent, that a fund holds a bond it paid for, that a loan note was consumed and which notes in its inbox were claimed. It does not recover a repayment or a sale note sent just before the stop, a repayment accepted just before the stop, or the amount of a confiscation whose re-mint is pending. The list of finished steps and the transaction log shown at a desk are in memory and start empty.

Different roles act at the same time. One step runs at a time per role.

`make credit-roles-up` updates a running deployment by stopping the backends, rebuilding the images and starting the backends and desks on their existing volumes.

If the deployment predates [the desk and wallet changes in PR #6](https://github.com/0xMiden/lift/pull/6), run `make credit-roles-reset` before updating, even if the deployment has no saved loans. Older wallets saved their inboxes in a different format, including empty inboxes. Some older deployments also have a bond faucet without its send policy or have loan records and notes the current backends cannot read. The reset discards the credit role wallets and their state. The next `make credit-roles-up` enrols fresh roles with new faucets on the same chain.

### Desks on the internet

The local desks are published on loopback and open without a sign-in. `make credit-public-up` serves the desks and Midenscan over HTTPS for people on other machines. It uses the three settings below. [Compose overlay](compose.credit-public.yaml)

```sh
CREDIT_PUBLIC_DOMAIN=203-0-113-7.sslip.io CREDIT_DESK_ENV_FILE=/path/to/credit-desk.env \
  CREDIT_EXPLORER_PASSWORD=... make credit-public-up
make credit-public-check   # the isolation check, with the front door's part
make credit-public-down    # back to loopback without a sign-in
```

`CREDIT_PUBLIC_DOMAIN` is the parent domain for the seven desk hostnames (listed as `originator.`, `fund.`, `investor.`, `borrower.`, `authority.`, `holder.`, and `recovery.`) and the `network.` hostname for Midenscan. An sslip.io hostname such as `<a-b-c-d>.sslip.io` resolves to the server's public IPv4 address `a.b.c.d`. One Caddy container terminates TLS and obtains a certificate per hostname (HTTP-01 on port 80, Let's Encrypt first). `CREDIT_CADDY_OPTIONS="email you@example.org"` registers a contact and lets Caddy fall back to ZeroSSL. `CREDIT_CADDY_OPTIONS=local_certs` uses Caddy's CA for local checks. [Caddyfile](frontends/Caddyfile.credit)

`CREDIT_DESK_ENV_FILE` points to a file outside the repository with these two settings.

```dotenv
CREDIT_DESK_PASSWORD=...        # to sign in and take a desk
CREDIT_PRESENTER_PASSWORD=...   # to take over a desk somebody holds
```

**Sign-in and seat.** A desk is unusable until the visitor signs in with a display name and the desk password. A desk has one seat. Signing in takes it and sets a cookie for that desk's hostname (HttpOnly, SameSite=Strict, Secure over HTTPS). While the seat is taken, everybody else gets "This desk is in use by <name>" and nothing from the backend: the page and the desk's actions both check the seat on the server. The presenter password takes any seat over and ends the session that held it. A wrong password gets the same answer after the same delay whatever the state of the desk, and a desk looks at no more than ten wrong passwords a minute. Passwords are compared in constant time and never logged. [Seat](frontends/ui/seat.js)

**Nobody is signed out without asking.** A seat is given up by "Leave desk" or taken by a presenter, and by nothing else. There is no timeout: a closed page, a background tab whose timers the browser slows down, or a laptop that sleeps change nothing. The cookie is not a session cookie and lasts 400 days, so closing the browser does not give the seat up, and the same browser coming back still holds it. Each desk keeps its seat in a volume of its own (`credit-<role>-seat`, the file `CREDIT_SEAT_FILE`), so restarting or updating a desk signs nobody out. The file holds a display name and the SHA-256 of a session per seat, no password and no session. A holder who lost the cookie cannot get the seat back by itself: a presenter takes the desk over. Without `CREDIT_SEAT_FILE`, as on loopback where there is no sign-in at all, the seats would be in memory, and the desk's footer says so.

**Midenscan has a password of its own.** `CREDIT_EXPLORER_PASSWORD` is read from the environment of `make credit-public-up`, which refuses to start without it or if it equals the desk or the presenter password. At the Midenscan sign-in prompt, use `viewer` and that password. Multiple people can browse Midenscan at the same time. The password is separate because HTTP Basic authentication has no limit on wrong attempts: a password shared with the desks could be guessed at the explorer without the desks' limit. Caddy gets an Argon2id hash, and the password reaches the containers that hash and compare it on their standard input, never as an argument. Each `make credit-public-up` makes a new hash, so it restarts Caddy.

`make credit-roles-up`, `make credit-web-up` and `make frontends-up` leave Midenscan's frontend and API alone while the front door is up and say so. They bring the node and the indexer up to date. `make credit-roles-up` starts the desks without the overlay, so run `make credit-public-up` after it.

**What is reachable from the internet in this mode, and what protects it.**

| Reachable | Protection |
| --- | --- |
| Caddy on ports 80 and 443 | Port 80 handles the certificate challenge and redirects to HTTPS. Caddy serves the eight hostnames over TLS with HSTS and reaches the desks and Midenscan over dedicated networks. |
| The seven desks, through Caddy | Sign-in, one seat per desk, an attempt limit, and a 64 KB request limit. Desk pages have `Cache-Control: no-store`. |
| Midenscan and its GraphQL endpoint, through Caddy | HTTP Basic authentication over HTTPS with the explorer's own password, of which Caddy holds an Argon2id hash, and a 256 KB request limit. There is no limit on wrong attempts, which is why the password is not a desk's. |

Not reachable: the role backends and their tokens (a token goes from a backend to its own desk through a volume the two share and never leaves the server), the node's RPC, the provisioner, and every other service. The desks lose their host ports in this mode, so Caddy is the only container that publishes anything.

Whoever knows the desk password can take any free desk and act as that role, with real transactions on the demo chain. The password is shared by everyone invited. This is access control for a demo, not accounts.

### Verification

`make credit-roles-check` runs [`check-isolation.sh`](verification/credit-roles/check-isolation.sh). It checks that neither what a fund's API shows nor what a fund saved of its loans holds the borrower's account, with the borrower's own saved loans as the control, and that a fund's contacts do not name the borrower and the borrower's name no fund. Inside each backend it checks the user, that the role's own wallet, keys and token are there and that no other role's state can be entered or is mounted, that only the authority holds `issuer.key` and only the originator `bond.key`, and that the API answers 401 without a token and with another role's token, 200 with its own, and 400 to a message that is no envelope. Inside each desk it checks that only the token volume is mounted, read-only, and that no other backend and not the node can be reached. The provisioner mounts no role's state, and what it exchanged with the roles holds no key.

`make credit-roles-verify` runs [`drive.sh`](verification/credit-roles/drive.sh), which calls each role's API with that role's own token from a container on the backends' network: the four account holders have claimed their starting balances by themselves, then payments by name between a fund and the borrower, refused in both directions, and tracking between the two funds, switched to claiming by hand, with the authority's desk before and after it decrypts, a loan up to its funding, a restart of the borrower's, the originator's and the authority's backends, the rest of the loan, the account holder telling a fund of a loan, which it may not (once under its own role and once claiming to be the originator) and sealing payments as the fund for the borrower and as the borrower for the fund, which each rejects, while the funds and the borrower hold no contact of each other and refuse to seal a payment, a secondary sale in which the borrower's account takes the loan by itself, and the seizure. For every loan it checks that no fund knows of it before the borrower accepted, and after each step that nothing in a fund's state holds the borrower's account. At rest after each step it compares the authority's ledger with every wallet's own balance and with the supply, and the bond holder the originator reads from the chain with what the funds hold. It also stops the decryption and starts it again, which must give the same ledger from the first block. [`ui.mjs`](verification/credit-roles/ui.mjs) clicks a full loan, a secondary sale and a seizure through the seven desks in headless Chrome, reads the authority's accounts table and the originator's bond holder, and follows the holder's account link to the local Midenscan. Behind the front door it signs in at each desk. [`seat.mjs`](verification/credit-roles/seat.mjs) checks the sign-in and the seat with two visitors in separate browser contexts: a wrong password refused the same way whether the desk is free or taken, a second visitor kept from the page and, by replaying the holder's own request with the other visitor's cookies, from the desk's actions, a seat that stays its holder's while the holder's page is closed for longer than the old timeout, in a new browser window that has only the cookie and across a restart of the desk, release on leaving and presenter takeover.

```sh
node verification/credit-roles/ui.mjs http://localhost <directory for screenshots>
```

The credit view regression tests render the production frontend against local state fixtures. Run them from the repository root.

```sh
npm --prefix frontends run build -w @lift/credit
node --test verification/credit-web/transaction-views.test.mjs
```

The walk reads the advanced view. Beside what it checked before, it reads the transaction cards: one card framed as atomic after "Fund the loan", a group of two cards joined by the MINT note after a bond is issued, a card for an automatic claim, and a rejected transfer's card that created nothing. [`business.mjs`](verification/credit-roles/business.mjs) walks a whole loan in the business view: propose, accept, issue, fund, receive, repay, collect, and a blocked account's refused payment. After every step, and at every desk before the loan, once it is funded and once it is repaid, it reads the desk's text, its tooltips and its labels against the words in [`banned-terms.mjs`](verification/credit-roles/banned-terms.mjs), the one list of what the business view never shows. It works on both layouts:

```sh
node verification/credit-roles/business.mjs http://localhost <directory for screenshots>
node verification/credit-roles/business.mjs http://localhost:3110 <directory for screenshots> single
```

## Network and verification

`make status` shows the services. `make network-demo` adds the upstream funding service, private note transport and Midenscan to the same chain, using the upstream host ports including port 80 for [Midenscan](http://explorer.localhost). `make down` stops the network and keeps its data. Use the same Docker context for all Make commands.

`make roles-midenscan-up` starts the explorer for the role network. Both credit demos and the participant frontends use it by default. Set `MIDENSCAN_URL` when serving a frontend against a different explorer. The indexer builds from a pinned Midenscan revision with a compatibility patch for this repository's Miden node. [Indexer build](explorer/Dockerfile)

The [integration tests](verification/atomic-ccb/tests/settlement.rs) run the production MASM on Miden's in-process chain, including rejected settlements and recovery of an expired reserve. Their BRL faucet is the one provisioning deploys. Further tests decrypt the chain as the issuer and track the balances, and run the wallets' transaction requests through SDK clients. [Issuer's view](verification/atomic-ccb/tests/authority.rs) · [Wallet requests](verification/atomic-ccb/tests/wallets.rs)

```sh
cargo +1.99.1 test --release --locked -p drex-atomic-ccb-verification
```

The isolated Compose run verifies primary issuance and all-or-nothing settlement (D8). The BRL issuer can decrypt and track every BRL note. Freezing, seizure and supply restrictions, the remaining composability and privacy assessments (D9), and reconciliation of a later payment to the current holder after a transfer (D10) remain open. The protocol's public note header identifies the account that created each note. [LIFT development scope, D8–D10](https://midengroup.slack.com/files/U0BML2EQVQS/F0CHF1WKBD4/lift_learning_____development_scope_v0.6.pdf)
