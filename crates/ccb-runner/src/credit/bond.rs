//! Borrower authorization and creditor escrow settle together at the signing SCD faucet.
use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use drex_credit::{
    faucets::bond_status,
    issuance::{Proposal, burn_note},
    sale::BondSale,
    tracker::{Tracker, Whereabouts},
};
use miden_client::rpc::domain::account::GetAccountRequest;
use miden_protocol::{
    Word,
    account::AccountType,
    asset::{AssetAmount, NonFungibleAsset},
    block::BlockNumber,
    crypto::ecdh::ecgfp5::SecretKey,
    note::{Note, Nullifier},
};
use miden_standards::note::EncryptedAssetsIssuerKey;

use super::{
    Net, Stablecoin, balance, check, check_ledger, consume_request, follow, issuance::scd_account,
    non_fee_outputs, sealed_by,
};
use crate::ledger::Actor;

/// The kernel's `ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND`: a SWAP note asks for a bond
/// that its consumer does not hold.
const ERR_BOND_NOT_HELD: &str = "failed to remove non-existent non-fungible asset from the vault";
/// The kernel's `ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW`: a SWAP note asks
/// for more stablecoins than its consumer holds.
const ERR_PRICE_NOT_HELD: &str = "failed to remove the fungible asset from the vault since the \
                                  amount of the asset in the vault is less than the amount to \
                                  remove";
/// The node's `StateConflict::NullifiersAlreadyExist`: a proven transaction consumes a note that
/// the chain already spent.
const ERR_NOTE_SPENT: &str = "nullifiers already exist";

#[derive(Debug, PartialEq)]
struct SettlementState {
    accounts: Vec<(&'static str, Word)>,
    submitting_wallet: Word,
    spent_at: BTreeMap<Nullifier, Option<BlockNumber>>,
}

/// `party` does not hold `bond` and tries to take the repayment `swap`. The SWAP script moves the
/// bond into the BURN note before it hands over the stablecoins, so the transaction does not
/// execute.
async fn repayment_refused(
    net: &mut Net,
    label: &str,
    party: &mut Actor,
    swap: &Note,
    bond: NonFungibleAsset,
    burn_serial: Word,
) -> Result<()> {
    let input = net.input(party, swap).await?;
    let request = consume_request(
        vec![input],
        std::slice::from_ref(swap),
        party.id,
        &[],
        vec![burn_note(party.id, bond, burn_serial)?],
    )?;
    net.rejected(label, party, request, ERR_BOND_NOT_HELD).await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Issue,
    Reclaim,
    Sale,
}

pub(super) async fn run(net: &mut Net, outcome: Outcome) -> Result<()> {
    let first = net.tip().await?.as_u32();
    let key = SecretKey::with_rng(&mut rand::rng());
    let mut scd = net
        .party(
            "scd",
            &scd_account(EncryptedAssetsIssuerKey::new(key.public_key()))?,
        )
        .await?;
    let issuer = net.wallet("issuer", AccountType::Private).await?;
    let mut fund = net.wallet("creditor", AccountType::Private).await?;
    let mut buyer = net.wallet("investor", AccountType::Private).await?;
    let mut borrower = net.wallet("borrower", AccountType::Private).await?;
    let fees = net
        .fund(&[issuer.id, scd.id, fund.id, borrower.id, buyer.id])
        .await?;
    let [issuer_fee, scd_fee, fund_fee, borrower_fee, buyer_fee] = fees.as_slice() else {
        anyhow::bail!("expected fee funding for five accounts");
    };
    let mut cash = Stablecoin::deploy(net, issuer, issuer_fee.clone()).await?;
    let mut money = Tracker::new(cash.faucet_id, first);
    let mut bonds = Tracker::new(scd.id, first);
    for id in [fund.id, buyer.id] {
        bonds.know(id);
    }
    let id = rand::random();
    let terms = Proposal {
        id,
        faucet: scd.id,
        borrower: borrower.id,
        cash: cash.faucet_id,
        principal: AssetAmount::new(1000)?,
        interest_percent: 5,
        salt: rand::random(),
        private_seed: rand::random(),
    };
    let asset = cash.asset_id();
    let principal = terms.principal.as_u64();
    let repayment = terms.repayment_amount()?;
    let interest = repayment.as_u64() - principal;
    let purchase = 900;
    net.claim(
        "scd-deploys-faucet",
        &mut scd,
        std::slice::from_ref(scd_fee),
    )
    .await?;
    let capital = cash.mint(net, "mint-principal", fund.id, principal).await?;
    net.claim(
        "fund-receives-principal",
        &mut fund,
        &[fund_fee.clone(), capital],
    )
    .await?;
    let interest_note = cash
        .mint(net, "mint-interest", borrower.id, interest)
        .await?;
    net.claim(
        "borrower-receives-interest",
        &mut borrower,
        &[borrower_fee.clone(), interest_note],
    )
    .await?;
    let mut capital = vec![buyer_fee.clone()];
    if outcome == Outcome::Sale {
        // one unit short of the price, until the buyer's first fill of the sale was rejected
        capital.push(
            cash.mint(net, "mint-purchase-price", buyer.id, purchase - 1)
                .await?,
        );
    }
    net.claim("fund-buyer", &mut buyer, &capital).await?;

    let mint = net
        .post_loan_note(
            "authorize-loan",
            id,
            &mut borrower,
            &terms.mint_request(rand::random())?,
        )
        .await?;
    let offer = terms.offer(fund.id, &mint)?;
    offer.validate(scd.id, cash.faucet_id)?;
    let escrow_serial = rand::random();
    let escrow = net
        .post_loan_note("fund-loan", id, &mut fund, &offer.escrow(escrow_serial)?)
        .await?;
    ensure!(
        escrow.has_attachments(),
        "escrow lacks the stablecoin issuer attachment"
    );
    let bond = offer.bond();
    let item = bond.to_value_word();
    let fund_note = offer.bond_note(escrow_serial);
    bonds.expect(&fund_note);
    let wallets = [
        ("scd", &scd),
        ("fund", &fund),
        ("borrower", &borrower),
        ("buyer", &buyer),
    ];
    check_ledger(
        net,
        &cash,
        &mut money,
        net.tip().await?,
        &wallets,
        principal,
    )
    .await?;
    let before = balance(&scd, asset).await?;
    let start = first.into();

    if outcome == Outcome::Reclaim {
        net.take_credit_note("cancel-request", id, &mut borrower, &mint, &[])
            .await?;
        ensure!(
            net.issued_loan(&mint, &terms, start).await?.is_none(),
            "cancelled request produced a loan"
        );
        let spent = net
            .take_credit_note("reclaim-escrow", id, &mut fund, &escrow, &[])
            .await?;
        check(
            "reclaimed principal",
            balance(&fund, asset).await?,
            terms.principal,
        )?;
        check(
            "reclaim leaves the bond unissued",
            bond_status(&net.public_account(scd.id).await?, item)?,
            "not issued",
        )?;
        return check_ledger(
            net,
            &cash,
            &mut money,
            spent.block,
            &[
                ("scd", &scd),
                ("fund", &fund),
                ("borrower", &borrower),
                ("buyer", &buyer),
            ],
            0,
        )
        .await;
    }

    for (note, reason) in [
        (
            &mint,
            "MINT_ON_PAYMENT note must be consumed together with an ESCROW note and no other note",
        ),
        (
            &escrow,
            "ESCROW note must be consumed together with its sibling note and no other note",
        ),
    ] {
        let input = net.input(&mut scd, note).await?;
        let request =
            consume_request(vec![input], std::slice::from_ref(note), scd.id, &[], vec![])?;
        net.rejected("single-input-issuance", &mut scd, request, reason)
            .await?;
    }
    if outcome == Outcome::Issue {
        let other_terms = Proposal {
            id: rand::random(),
            salt: rand::random(),
            private_seed: rand::random(),
            ..terms
        };
        let other = net
            .post_loan_note(
                "authorize-other-loan",
                other_terms.id,
                &mut borrower,
                &other_terms.mint_request(rand::random())?,
            )
            .await?;
        let notes = [other.clone(), escrow.clone()];
        let inputs = vec![
            net.input(&mut scd, &other).await?,
            net.input(&mut scd, &escrow).await?,
        ];
        let request = consume_request(
            inputs,
            &notes,
            scd.id,
            &[],
            vec![other_terms.loan_note(&other)?],
        )?;
        net.rejected(
            "mismatched-escrow",
            &mut scd,
            request,
            "the first input note does not have the storage commitment the ESCROW note commits to",
        )
        .await?;
        net.take_credit_note(
            "cancel-other-request",
            other_terms.id,
            &mut borrower,
            &other,
            &[],
        )
        .await?;
    }
    let issued = net
        .issue_credit(&mut scd, &terms, &offer, &mint, &escrow)
        .await?;
    check(
        "signed faucet balance after issuing",
        balance(&scd, asset).await?,
        before,
    )?;
    check(
        "on-chain NFT issuance",
        bond_status(&net.public_account(scd.id).await?, item)?,
        "issued",
    )?;
    check(
        "replayed Issue",
        net.issue_credit(&mut scd, &terms, &offer, &mint, &escrow)
            .await?
            .result
            .id(),
        issued.result.id(),
    )?;
    check_ledger(
        net,
        &cash,
        &mut money,
        issued.block,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        principal,
    )
    .await?;
    let loan = net
        .issued_loan(&mint, &terms, start)
        .await?
        .context("no payment in the mint-request spend")?;
    ensure!(loan.has_attachments(), "loan has no stablecoin attachment");
    net.take_credit_note("take-loan", id, &mut borrower, &loan, &[])
        .await?;
    let claimed = net
        .take_credit_note("claim-bond", id, &mut fund, &fund_note, &[])
        .await?;
    follow(net, &mut bonds, &key, claimed.block).await?;
    check(
        "initial bond holder",
        bonds.whereabouts(item),
        Whereabouts::Held(fund.id),
    )?;
    check(
        "borrower receives exact principal",
        balance(&borrower, asset).await?,
        repayment,
    )?;
    let swap = net
        .post_loan_note("repay", id, &mut borrower, &terms.repayment(&mint)?)
        .await?;
    let accounts = [
        ("scd", scd.id),
        ("fund", fund.id),
        ("borrower", borrower.id),
        ("buyer", buyer.id),
        ("issuer", cash.issuer.id),
        ("stablecoin faucet", cash.faucet_id),
    ];
    // Account commitments cover the bond and native fees as well as stablecoins. Read the
    // submitting wallet's store too, since it can change before the node commits anything.
    let settlement_state = async |net: &Net, party: &Actor, notes: &[&Note]| -> Result<_> {
        let mut commitments = Vec::with_capacity(accounts.len());
        for (name, id) in accounts {
            let (_, proof) = net.rpc().get_account(GetAccountRequest::new(id)).await?;
            commitments.push((name, proof.account_commitment()));
        }
        let nullifiers = notes.iter().map(|note| note.nullifier()).collect();
        Ok(SettlementState {
            accounts: commitments,
            submitting_wallet: party.account().await?.to_commitment(),
            spent_at: net
                .rpc()
                .get_nullifier_commit_heights(nullifiers, start)
                .await?,
        })
    };
    macro_rules! check_rollback {
        ($label:expr, $before:expr, $party:expr, $notes:expr) => {{
            check(
                &format!("{} leaves settlement state unchanged", $label),
                settlement_state(net, $party, $notes).await?,
                $before,
            )?;
            check_ledger(
                net,
                &cash,
                &mut money,
                net.tip().await?,
                &[
                    ("scd", &scd),
                    ("fund", &fund),
                    ("borrower", &borrower),
                    ("buyer", &buyer),
                ],
                repayment.as_u64(),
            )
            .await?
        }};
    }
    let notes = [&swap];
    let label = "repayment-without-bond";
    let before = settlement_state(net, &buyer, &notes).await?;
    repayment_refused(net, label, &mut buyer, &swap, bond, terms.burn_serial()).await?;
    check_rollback!(label, before, &buyer, &notes);

    if outcome == Outcome::Sale {
        let sale = BondSale {
            seller_id: fund.id,
            buyer_id: buyer.id,
            bond,
            stablecoin_faucet_id: cash.faucet_id,
            price: AssetAmount::new(purchase)?,
            salt: rand::random(),
        };
        let listing = net
            .post_loan_note("offer-sale", id, &mut fund, &sale.sale_note()?)
            .await?;
        follow(net, &mut bonds, &key, net.tip().await?).await?;
        ensure!(
            matches!(bonds.whereabouts(item), Whereabouts::InNote(_)),
            "SCD must wait while the bond is for sale"
        );
        let price_note = sale.expected_payment_note()?;
        let input = net.input(&mut buyer, &listing).await?;
        let request = consume_request(
            vec![input],
            std::slice::from_ref(&listing),
            buyer.id,
            &[],
            vec![price_note.clone()],
        )?;
        let notes = [&swap, &listing];
        let label = "underfunded-purchase";
        let before = settlement_state(net, &buyer, &notes).await?;
        net.rejected(label, &mut buyer, request, ERR_PRICE_NOT_HELD)
            .await?;
        check_rollback!(label, before, &buyer, &notes);
        follow(net, &mut bonds, &key, net.tip().await?).await?;
        ensure!(
            matches!(bonds.whereabouts(item), Whereabouts::InNote(_)),
            "a rejected purchase must leave the bond in the sale note"
        );
        let top_up = cash.mint(net, "mint-purchase-top-up", buyer.id, 1).await?;
        net.claim("buyer-receives-top-up", &mut buyer, &[top_up])
            .await?;
        let bought = net
            .take_credit_note(
                "buy-bond",
                id,
                &mut buyer,
                &listing,
                std::slice::from_ref(&price_note),
            )
            .await?;
        follow(net, &mut bonds, &key, bought.block).await?;
        let proceeds = sealed_by(&price_note, &bought.result)?;
        net.take_credit_note("claim-sale-price", id, &mut fund, &proceeds, &[])
            .await?;
        // the seller gave up the bond and with it the repayment
        let label = "repayment-to-seller";
        let before = settlement_state(net, &fund, &notes).await?;
        repayment_refused(net, label, &mut fund, &swap, bond, terms.burn_serial()).await?;
        check_rollback!(label, before, &fund, &notes);
        // The seller holds the price again, so a second fill of its sale note executes and
        // proves. The node refuses it: the note is spent.
        let second_price = BondSale {
            buyer_id: fund.id,
            ..sale
        }
        .expected_payment_note()?;
        let request = consume_request(
            vec![net.spent_input(&listing).await?],
            std::slice::from_ref(&listing),
            fund.id,
            &[],
            vec![second_price],
        )?;
        let label = "second-purchase";
        let before = settlement_state(net, &fund, &notes).await?;
        net.refused(label, &mut fund, request, ERR_NOTE_SPENT)
            .await?;
        check_rollback!(label, before, &fund, &notes);
        follow(net, &mut bonds, &key, net.tip().await?).await?;
    }
    let holder = if outcome == Outcome::Sale {
        &mut buyer
    } else {
        &mut fund
    };
    check(
        "SCD delivers to the settled holder",
        bonds.whereabouts(item),
        Whereabouts::Held(holder.id),
    )?;
    check(
        "holder learns the repayment sender",
        swap.metadata().sender(),
        terms.borrower,
    )?;
    offer.validate_repayment(&swap, terms.burn_serial())?;
    let burn = burn_note(holder.id, bond, terms.burn_serial())?;
    let collected = net
        .take_credit_note(
            "accept-repayment",
            id,
            holder,
            &swap,
            std::slice::from_ref(&burn),
        )
        .await?;
    check(
        "holder collects principal and interest",
        balance(holder, asset).await?,
        repayment,
    )?;
    ensure!(
        non_fee_outputs(&collected.result).len() == 1
            && sealed_by(&burn, &collected.result)? == burn,
        "collection must return the bond in the agreed public BURN note"
    );
    let burned = net
        .take_credit_note("burn-bond", id, &mut scd, &burn, &[])
        .await?;
    check(
        "faucet burned the NFT",
        bond_status(&net.public_account(scd.id).await?, item)?,
        "burned",
    )?;
    check(
        "borrower paid the agreed amount",
        balance(&borrower, asset).await?,
        AssetAmount::ZERO,
    )?;
    follow(net, &mut bonds, &key, burned.block).await?;
    check(
        "SCD tracked the bond to burn",
        bonds.whereabouts(item),
        Whereabouts::Burned,
    )?;
    check_ledger(
        net,
        &cash,
        &mut money,
        burned.block,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        0,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use miden_protocol::errors::tx_kernel::{
        ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW,
        ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND,
    };

    /// The runner recognizes a rejection by its message, without the protocol's testing feature.
    #[test]
    fn rejection_messages_are_the_protocol_ones() {
        assert_eq!(
            super::ERR_BOND_NOT_HELD,
            ERR_VAULT_NON_FUNGIBLE_ASSET_TO_REMOVE_NOT_FOUND.message()
        );
        assert_eq!(
            super::ERR_PRICE_NOT_HELD,
            ERR_VAULT_FUNGIBLE_ASSET_AMOUNT_LESS_THAN_AMOUNT_TO_WITHDRAW.message()
        );
    }
}
