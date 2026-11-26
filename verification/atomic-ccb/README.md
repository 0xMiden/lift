# Verification of LIFT atomic CCB issuance

[The integration tests](tests/settlement.rs) execute the production funding note and mint policy on Miden's local `MockChain`. Miden generates and verifies a STARK for every transaction submitted for inclusion. The mock builds the blocks. Run the tests from the workspace root using the [verification command](../../README.md#network-and-verification).

After the FIDC deposit confirms, the SCD checks the private reserve with an independent RPC client. The tests cover an unpublished, spent, expired, underfunded or mismatched note. The SCD signs its offer after this check. The borrower verifies the SCD and the proposed terms and returns a signature tied to the canonical offer. Cases cover changes to the principal, installment, maturity, borrower and nonce, a different signer and the exact cutoff block. The on-chain verifier also rejects consent for a different offer on the same CCB. [Execution order](../../crates/ccb-runner/src/bin/drex-ccb-local.rs)

One faucet transaction consumes the deposit, mints the CCB into a private note for the FIDC and creates the debtor's private note for the full principal. The tests check the IDs of both outputs, each recipient's separate claim and their final balances.

The BRL faucet in these tests is built by the function provisioning uses, and the fund's balance comes from a mint and a claim. Its send policy encrypts each private BRL note to the issuer. [The issuer tests](tests/authority.rs) read the chain with only that key. They decrypt the mint, the reserve and the payment, recompute each ID and nullifier, find no attachment on the CCB note and nothing under another key, and track the FIDC and debtor balances through both claims and a refund against the faucet's supply. [The wallet test](tests/wallets.rs) runs the backends' transaction requests through SDK clients against an in-process node, journals each transaction as the backends do, recovers the sealed payment from the chain by the reserve's nullifier and compares the tracking service's report with the wallets.

The failure cases change each signed field independently, supply an SCD signature for another consent or deposit, and replace the private payment opening. A deposit one base unit short has its own valid approvals. Its amount check fails after the mint instruction, and the chain keeps the reserve unspent, the CCB unissued and both outputs absent. Other cases exercise expiry and refund, the designated funding account, the BRL note's spending rule, standalone minting and duplicate issuance. Block construction also rejects a second submission of the same settlement proof.

## Local node evidence

On 21 November 2026, a fresh Miden v0.18.3 network confirmed the FIDC deposit in block 86. The SCD verified private reserve `0x53255f23523bee7a0edb8f97500330da756c2fd293e4d31bf5d19e268385674d` at that height, signed offer `0x6b00defbc4fb9aa1627b0a2ab3ed88b336e3ba458a7fc58c77e7af7c2883f0bc` and received the borrower's acceptance in the same block interval. The acceptance cutoff was block 139 and the refund block was 199.

The standalone borrower verifier authenticated the offer in block 91. The standalone SCD verifier found the reserve available at block 95. In block 96, transaction `0x784ffb9656f2f8fee40ab9ca5f91796bc9c5bb889eea4accecdf70ec4823054e` consumed that reserve, disbursed 1,000 BRL to the borrower (LIFT step 5) and assigned the CCB to the FIDC (step 6) through two private notes. Repeating the reserve check after settlement returned `reserve is already spent`.

| Recipient | Confirmed credit | Output note | Claim block |
| --- | --- | --- | --- |
| Borrower | 1,000 BRL | `0x0ae6536da97b6ce9b570a13ff19f7f2f8c769fa96ec8062312f7b1cdb67fc5cc` | 99 |
| FIDC | One CCB NFT | `0xbd73b3790b267caf5e706398c16895aba8bd5afc10be772f482ec5edaf2fd350` | 101 |

## Isolated settlement on the local node

On 22 November 2026, `make roles-settlement-check` ran with fresh participant wallets on a separate copy of an initialized Miden v0.18.3 chain. The matching reserve `0x1f78da830a92d8959f9e977b1ff5d041dcaf255b09e3c003f6345b99514a4ddc` confirmed in block 253. The SCD checked that one confirmed transaction consumed it and created both agreed notes. Each recipient verified its credit in its own wallet. The launcher confirmed all three receipts through public RPC.

| Operation | Confirmed transaction | Block |
| --- | --- | --- |
| Atomic settlement | `0x0107064302f0e1e744c3fad3638eb19a1fbdc1a99ebd58d1095ea5ce9a80b88f` | 258 |
| Borrower claims 1,000 BRL | `0x900ae2644229de3a4c419c87f4bffdad13eb8754671dd3a47c441c1979b99796` | 262 |
| FIDC claims the agreed CCB NFT | `0x86a8e70f3a5feb858b03ca89d6c0319ac207031817c1f1f580e4b8995052dcf3` | 266 |

The borrower rejected a second offer after its independently supplied principal differed by one base unit. The node confirmed reserve `0x82ff2dafccaf7d3598f5833fbe3d1c0f18d3e2991f6a595a6128db6e76e545f0` in block 270. The SCD verified that it remained unspent and the issuer created zero private outputs through that block.

## Settlement through the relayer

On 22 November 2026, `make roles-settlement-check` passed on the existing isolated Miden v0.18.3 chain. The relayer ran as UID `11005` with a read-only image and zero data mounts. The captured stdin decoded to the proof, one input commitment, two private output headers, one public output, and a validator key ID with ciphertext. Re-encoding reproduced the incoming bytes. The relayer logged only `settlement submitted at node tip 747`.

| Operation | Confirmed transaction | Block |
| --- | --- | --- |
| Atomic settlement | `0x7604dc87e7caf1aaf8cc0104fe3b6a4ec4a776ce945f64df9c47e06791f1b8e2` | 748 |
| Borrower claims 1,000 BRL | `0x286ac8d441cefdf333ca05f2091c04220a9d0523239f2332051c5afd81a4d391` | 752 |
| FIDC claims the agreed CCB NFT | `0xf26bdf1867550455cb1219ecb54d96da893398b7d5b211e47aec7da4c128e50b` | 755 |

The borrower rejected the mismatched offer. The SCD verified that its reserve remained unspent and the issuer created zero private outputs through block 759.

## Direct HTTP relayer

On 24 November 2026, the isolation, messaging and settlement checks passed on a fresh Compose chain running Miden v0.18.3. The chain used the packaged validator storage key fixture after the live key ceremony failed to acknowledge completion. The runner received its scenario on stdin and verified each receipt against the public chain.

| Operation | Confirmed transaction | Block |
| --- | --- | --- |
| Atomic settlement | `0x3a3a37d5cd85878df26999b0adb495dee1560967fc45315007414644ca208231` | 92 |
| Borrower claims 1,000 BRL | `0xb644fc095873d364d98a3d3acda35011871a3b1903a120ac1b617c246d17bb95` | 95 |
| FIDC claims the agreed CCB NFT | `0xa92eb814bcddf816d8d180852c46720ff747510ae1f6c0488135e37962f9ecdd` | 99 |

Retries returned the original receipts. The borrower rejected the mismatched offer, and at block 103 the SCD verified that its reserve remained unspent and the issuer had created zero private outputs for it.

A fault injection run dropped the relayer's HTTP response after admission and the SCD's HTTP response after confirmation. Settlement confirmed in block 124 and the two claims confirmed in blocks 127 and 130. The proxy observed one request to the relayer.

## Independently started backends

On 24 November 2026, the Compose demo prepared fresh wallets on a Miden v0.18.3 chain using the packaged validator storage key fixture. An injected borrower bootstrap exit code of 7 prevented the three API services from starting. A subsequent `make roles-up` reused the prepared state and passed the isolation, messaging and settlement checks, including rejection of mismatched terms. The Miden RPC alias came from a Compose environment file.

The same images then started directly with `docker run` and only their own prepared volumes. The FIDC, SCD and borrower used the DNS names `fund-peer`, `origin-peer` and `debtor-peer` and listener ports `58141`, `58142` and `58143`. HTTP clients drove the loan through the three APIs with the E2E runner and bootstrap containers stopped. The reserve, offer, acceptance and both claim messages appeared in their intended recipients' inboxes. A separate client confirmed the settlement and both claims through public RPC.

| Operation | Confirmed transaction | Block |
| --- | --- | --- |
| Atomic settlement | `0x8ae59ac8e1c31c614a21e7dd4ec831a7445618c1b15c6499c400f7937433c868` | 493 |
| Borrower claims 1,000 BRL | `0xb538b4bf3273df17db054ed3b8dd0b7576a1e682a1f73bb2925b2b7d8a11b0ff` | 499 |
| FIDC claims the agreed CCB NFT | `0xf4fc7ab7ba984771c5d5b9c59993dd58e65e430e0e5ecd7d21fea2ec40633c26` | 503 |

## Loan APIs and mixed V1 deployments

On 26 November 2026, `make demo` ran on a fresh Miden v0.18.3 Compose chain. Each participant registered its own agreement. The runner drove the actions by CCB ID and verified the reserve in block 1317. Retries returned the original settlement and claim receipts. On a second loan, a difference of one base unit caused the borrower to reject the offer and the SCD to reject settlement. The reserve remained unspent and the issuer created zero private outputs through block 1337.

Two further loans used participant services built from `8407ab1206436c2787ef5aa744f01803f3fd74a2` alongside the new services on the same chain. Each frontend used its own backend's API. Recreating the services preserved the registered agreements. Each new backend accepted an identical registration and rejected changed terms for the same CCB. Public RPC confirmed settlement and both claims in all three configurations.

| Participant versions | Settlement transaction | Settlement block | Borrower claim block | FIDC claim block |
| --- | --- | ---: | ---: | ---: |
| All new | `0x19951e66907d783ae7f09363ba4b8a66032f735b3fe9a7cfd948220c44c53679` | 1324 | 1329 | 1333 |
| New SCD, previous FIDC and borrower | `0xf9a3e81afcf1d2717c906a8e7b2b60d3afeb872d4da0eea75c1c6948ca1f5965` | 1362 | 1366 | 1370 |
| Previous SCD, new FIDC and borrower | `0x1537830573d21bbb3e2e1efb098768dcf4f4fc978ffe4dae3a9c934ce10f6900` | 1394 | 1398 | 1402 |

`make roles-compat-check` also exchanged all five signed and encrypted V1 message types in both directions using separate builds of these revisions. `make roles-check roles-messages-check` passed the volume isolation, token and inbox checks. [Compatibility check](../roles/check-compatibility.sh)

## Recovery and upgrade with a funded reserve

On 26 November 2026, `make roles-recovery-check` ran against a local Miden v0.18.3 chain. The FIDC collected with the borrower stopped. The SCD still reported a second, rejected loan's reserve as unspent while the first loan settled. The RPC proxy held an admitted claim's reply while the borrower process was killed. The restarted service returned the same confirmed receipt and RPC showed one claim transaction. A separate claim was rejected before reaching the node. After expiration and restart, a new transaction consumed that note once. A loan accepted before its cutoff settled after it, using the original signature and a refreshed account snapshot following a claim on another loan. The FIDC later refunded the rejected reserve. Registration over HTTP also rejected an unenrolled account and allowed a valid correction after an invalid acceptance window.

| Recovery check | Confirmed transaction | Block |
| --- | --- | ---: |
| FIDC collects while the borrower is stopped | `0x9338a34a54b5b3d4461d9adcfb0391858c781fe55892edb04db5ba53d91f9c78` | 490 |
| Borrower claim recovered after process kill | `0x21887121900ba9480155f7a3538c35d161f813ede2d1d096dbbbf2c1d0bb61b6` | 497 |
| Settlement with the refreshed snapshot | `0x4b0356f188f0e92f464545f0536a0400d89ceaa0e895b9704b7f0d92b49f3e91` | 511 |
| Borrower claim after discard | `0x0b12c0fbae6e0d36e325b1164e3a3604555c9d19500d397c17420f6c5cf8baba` | 547 |
| FIDC refund | `0xeb75d8ad6ac71cf8f50d797367f74ad9cf774a7fe720eedd334e8e0e3b3f11e1` | 550 |

`make roles-upgrade-check` used `8407ab1206436c2787ef5aa744f01803f3fd74a2` to publish reserve `0x17926f3006a0ed7120c4bf6bc3bdae66de36c6e49bdcd77de64f43e758d26037` in block 570 and accept its offer. Each service was then updated in place and registered its original agreement. The FIDC returned the original reserve ID and block. The new SCD resumed from consent in the existing inbox. `drex-ccb-runner e2e --resume` and public RPC confirmed the settlement and both claims.

| Operation after the upgrade | Confirmed transaction | Block |
| --- | --- | ---: |
| Settlement of the original reserve | `0x115568e004d5fe4c846eecc5a7da2fb54e0fb5031e072b03d15d75c5d974fb09` | 595 |
| Borrower claim | `0x9337c75276dd7c15553ba0ab11391387e27f006a35481db6137e4e219bfc2017` | 599 |
| FIDC claim | `0x1278943a624147994a93d0fc8f09094d7ab204218127476aef23869c3d1a0f35` | 603 |
