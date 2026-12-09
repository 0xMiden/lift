//! A fund pledges its bond to a lending pool, defaults, and the pool sells the bond.
//!
//! The pool is a private wallet and no party to the loan the bond stands for. Deposit and
//! liquidation are each one SWAP note, so each is atomic. The deadline is a rule the pool's
//! operator follows: the run waits for the chain to pass it before the pool sells.
use anyhow::{Context, Result, ensure};
use drex_credit::{
    faucets::bond_status,
    issuance::{Proposal, burn_note},
    sale::BondSale,
    tracker::{FUNGIBLE, Tracker, Whereabouts},
};
use miden_protocol::{account::AccountType, asset::AssetAmount, crypto::ecdh::ecgfp5::SecretKey};
use miden_standards::note::EncryptedAssetsIssuerKey;

use super::{
    Net, Stablecoin, balance, check, check_ledger, consume_request, follow, issuance::scd_account,
    non_fee_outputs, reached, sealed_by,
};

/// What the pool lends against the bond.
const LOAN: u64 = 800;
/// What the buyer pays the pool for the bond of the fund that defaulted.
const PRICE: u64 = 900;
/// How many blocks after the deposit the fund has to redeem the bond.
const TERM: u32 = 3;

/// The kernel's message when a transaction takes more of a fungible asset than the vault holds.
const ERR_AMOUNT_NOT_HELD: &str = "failed to remove the fungible asset from the vault since the amount of the asset in the vault is less than the amount to remove";
/// The kernel's message when a transaction takes a bond the vault does not hold.
const ERR_BOND_NOT_HELD: &str = "failed to remove non-existent non-fungible asset from the vault";

pub(super) async fn run(net: &mut Net) -> Result<()> {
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
    let mut pool = net.wallet("pool", AccountType::Private).await?;
    let mut buyer = net.wallet("investor", AccountType::Private).await?;
    let mut borrower = net.wallet("borrower", AccountType::Private).await?;
    let fees = net
        .fund(&[issuer.id, scd.id, fund.id, pool.id, buyer.id, borrower.id])
        .await?;
    let [
        issuer_fee,
        scd_fee,
        fund_fee,
        pool_fee,
        buyer_fee,
        borrower_fee,
    ] = fees.as_slice()
    else {
        anyhow::bail!("expected fee funding for six accounts");
    };
    let mut cash = Stablecoin::deploy(net, issuer, issuer_fee.clone()).await?;
    let mut money = Tracker::new(cash.faucet_id, first);
    let mut bonds = Tracker::new(scd.id, first);
    for id in [fund.id, pool.id, buyer.id] {
        bonds.know(id);
        money.know(id);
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

    net.claim(
        "scd-deploys-faucet",
        &mut scd,
        std::slice::from_ref(scd_fee),
    )
    .await?;
    let note = cash.mint(net, "mint-principal", fund.id, principal).await?;
    net.claim(
        "fund-receives-principal",
        &mut fund,
        &[fund_fee.clone(), note],
    )
    .await?;
    let note = cash
        .mint(net, "mint-interest", borrower.id, interest)
        .await?;
    net.claim(
        "borrower-receives-interest",
        &mut borrower,
        &[borrower_fee.clone(), note],
    )
    .await?;
    // one unit short of the loan
    let note = cash
        .mint(net, "mint-pool-capital", pool.id, LOAN - 1)
        .await?;
    net.claim("fund-pool", &mut pool, &[pool_fee.clone(), note])
        .await?;
    let note = cash
        .mint(net, "mint-purchase-price", buyer.id, PRICE)
        .await?;
    net.claim("fund-buyer", &mut buyer, &[buyer_fee.clone(), note])
        .await?;

    // THE LOAN THE BOND STANDS FOR
    // --------------------------------------------------------------------------------------------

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
    let bond = offer.bond();
    let item = bond.to_value_word();
    let fund_note = offer.bond_note(escrow_serial);
    bonds.expect(&fund_note);
    net.issue_credit(&mut scd, &terms, &offer, &mint, &escrow)
        .await?;
    let loan = net
        .issued_loan(&mint, &terms, first.into())
        .await?
        .context("no payment in the mint-request spend")?;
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
    let swap = net
        .post_loan_note("repay", id, &mut borrower, &terms.repayment(&mint)?)
        .await?;
    offer.validate_repayment(&swap, terms.burn_serial())?;

    // 1. DEPOSIT AND LOAN IN ONE TRANSACTION
    // --------------------------------------------------------------------------------------------

    let deposit = BondSale {
        seller_id: fund.id,
        buyer_id: pool.id,
        bond,
        stablecoin_faucet_id: cash.faucet_id,
        price: AssetAmount::new(LOAN)?,
        salt: rand::random(),
    };
    let listing = net
        .post_loan_note("offer-collateral", id, &mut fund, &deposit.sale_note()?)
        .await?;
    let payment = deposit.expected_payment_note()?;

    // One unit short, the pool's transaction does not execute, so nothing reaches the chain.
    let input = net.input(&mut pool, &listing).await?;
    let request = consume_request(
        vec![input],
        std::slice::from_ref(&listing),
        pool.id,
        &[],
        vec![payment.clone()],
    )?;
    net.rejected(
        "underfunded-deposit",
        &mut pool,
        request,
        ERR_AMOUNT_NOT_HELD,
    )
    .await?;
    let tip = net.tip().await?;
    follow(net, &mut bonds, &key, tip).await?;
    ensure!(
        matches!(bonds.whereabouts(item), Whereabouts::InNote(note) if note.sender == fund.id),
        "the bond must still be in the fund's offer"
    );
    check(
        "the short pool keeps its stablecoins",
        balance(&pool, asset).await?,
        AssetAmount::new(LOAN - 1)?,
    )?;
    // the borrower's repayment is the only amount in a note
    check_ledger(
        net,
        &cash,
        &mut money,
        tip,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("pool", &pool),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        repayment.as_u64(),
    )
    .await?;

    // with the loan amount, the same note fills
    let note = cash.mint(net, "mint-pool-top-up", pool.id, 1).await?;
    net.claim("pool-receives-top-up", &mut pool, &[note])
        .await?;
    let deposited = net
        .take_credit_note(
            "deposit-and-loan",
            id,
            &mut pool,
            &listing,
            std::slice::from_ref(&payment),
        )
        .await?;
    let deadline = deposited.block.as_u32() + TERM;

    // 2. VISIBILITY
    // --------------------------------------------------------------------------------------------

    follow(net, &mut bonds, &key, deposited.block).await?;
    check(
        "the originator's ledger names the pool",
        bonds.whereabouts(item),
        Whereabouts::Held(pool.id),
    )?;
    // the block holds only a commitment to the pool's new state
    net.verify_private_update(&pool, deposited.block).await?;
    let proceeds = sealed_by(&payment, &deposited.result)?;
    check_ledger(
        net,
        &cash,
        &mut money,
        deposited.block,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("pool", &pool),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        repayment.as_u64() + LOAN,
    )
    .await?;
    check(
        "authority's ledger: the loan amount is on its way to the fund",
        money.in_transit_to(fund.id, FUNGIBLE),
        LOAN,
    )?;
    check(
        "authority's ledger: the pool paid the loan amount",
        money.balance(pool.id, FUNGIBLE),
        0,
    )?;
    let paid = net
        .take_credit_note("claim-loan", id, &mut fund, &proceeds, &[])
        .await?;
    net.verify_private_update(&fund, paid.block).await?;
    check_ledger(
        net,
        &cash,
        &mut money,
        paid.block,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("pool", &pool),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        repayment.as_u64(),
    )
    .await?;
    check(
        "authority's ledger: the fund holds the loan amount",
        money.balance(fund.id, FUNGIBLE),
        LOAN as i64,
    )?;

    // 5. DEFAULT AND LIQUIDATION
    // --------------------------------------------------------------------------------------------

    // the fund does not redeem the bond, and the chain passes the deadline
    reached(net, (deadline + 1).into()).await?;
    ensure!(
        net.tip().await?.as_u32() > deadline,
        "the chain must be past the deadline"
    );
    println!("check  deadline {deadline} passed");
    let sale = BondSale {
        seller_id: pool.id,
        buyer_id: buyer.id,
        bond,
        stablecoin_faucet_id: cash.faucet_id,
        price: AssetAmount::new(PRICE)?,
        salt: rand::random(),
    };
    let listing = net
        .post_loan_note("offer-liquidation", id, &mut pool, &sale.sale_note()?)
        .await?;
    let price_note = sale.expected_payment_note()?;
    let bought = net
        .take_credit_note(
            "buy-collateral",
            id,
            &mut buyer,
            &listing,
            std::slice::from_ref(&price_note),
        )
        .await?;
    follow(net, &mut bonds, &key, bought.block).await?;
    check(
        "the originator's ledger names the buyer",
        bonds.whereabouts(item),
        Whereabouts::Held(buyer.id),
    )?;
    let proceeds = sealed_by(&price_note, &bought.result)?;
    net.take_credit_note("claim-liquidation-price", id, &mut pool, &proceeds, &[])
        .await?;
    check(
        "the pool holds the sale price",
        balance(&pool, asset).await?,
        AssetAmount::new(PRICE)?,
    )?;

    // the borrower's repayment goes to the buyer and to nobody else
    for (label, party) in [
        ("repayment-to-pool", &mut pool),
        ("repayment-to-fund", &mut fund),
    ] {
        let burn = burn_note(party.id, bond, terms.burn_serial())?;
        let input = net.input(party, &swap).await?;
        let request = consume_request(
            vec![input],
            std::slice::from_ref(&swap),
            party.id,
            &[],
            vec![burn],
        )?;
        net.rejected(label, party, request, ERR_BOND_NOT_HELD)
            .await?;
    }
    let burn = burn_note(buyer.id, bond, terms.burn_serial())?;
    let collected = net
        .take_credit_note(
            "accept-repayment",
            id,
            &mut buyer,
            &swap,
            std::slice::from_ref(&burn),
        )
        .await?;
    check(
        "the buyer collects principal and interest",
        balance(&buyer, asset).await?,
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
    follow(net, &mut bonds, &key, burned.block).await?;
    check(
        "SCD tracked the bond to burn",
        bonds.whereabouts(item),
        Whereabouts::Burned,
    )?;
    check(
        "the fund keeps the loan amount",
        balance(&fund, asset).await?,
        AssetAmount::new(LOAN)?,
    )?;
    check_ledger(
        net,
        &cash,
        &mut money,
        burned.block,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("pool", &pool),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        0,
    )
    .await
}
