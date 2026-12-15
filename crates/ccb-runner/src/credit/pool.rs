//! A fund pledges its bond to a lending pool that is a network account, redeems it, pledges it
//! again and defaults, and another fund buys the bond from the pool.
//!
//! Nobody holds a key for the pool (see [`drex_credit::pool`]): the network transaction builder
//! executes the public notes addressed to it. The pool's rules are tested in-process
//! (`crates/credit/tests/composability.rs`). This run shows what only a network can: the
//! deployment, that the network executes and refuses by those rules, and that the ledgers of
//! the originator and of the stablecoin authority follow an account without a store.
use anyhow::{Context, Result, ensure};
use drex_credit::{
    faucets::bond_status,
    issuance::{Proposal, burn_note},
    pool::{self, Pledge, PoolTerms, Release},
    tracker::{Tracker, Whereabouts},
};
use miden_protocol::{
    account::{AccountId, AccountType},
    asset::AssetAmount,
    block::BlockNumber,
    crypto::ecdh::ecgfp5::SecretKey,
    note::Note,
};
use miden_standards::note::EncryptedAssetsIssuerKey;
use tokio::time::{Instant, sleep};

use super::{
    NETWORK_TIMEOUT, Net, POLL, Stablecoin, balance, check, check_ledger_with, follow,
    is_rejection, issuance::scd_account, reached,
};
use crate::ledger::Actor;

/// What the pool lends against the bond.
const LOAN: u64 = 800;
/// The pool's terms: the blocks the fund has to redeem the bond, the fee in basis points and
/// the most it lends against one bond.
const TERM: u32 = 20;
const FEE: u16 = 200;
const MAX_LOAN: u32 = 900;
/// What takes the bond out of the pool: the loan and 2 %.
const REDEMPTION: u64 = LOAN + LOAN * FEE as u64 / 10_000;
/// How many blocks the network has to execute a pledge before the fund can take it back.
const ACCEPT_WITHIN: u32 = 15;
/// How many blocks after the deadline a payer can take back a payment the pool did not accept.
const RECLAIM_AFTER: u32 = 40;

/// The stablecoin authority's ledger against every wallet, the pool's public vault and the
/// supply.
async fn check_money(
    net: &Net,
    cash: &Stablecoin,
    money: &mut Tracker,
    through: BlockNumber,
    [scd, fund, provider, borrower, buyer]: [&Actor; 5],
    pool: AccountId,
    in_transit: u64,
) -> Result<()> {
    let wallets = [
        ("scd", scd),
        ("fund", fund),
        ("provider", provider),
        ("borrower", borrower),
        ("buyer", buyer),
    ];
    check_ledger_with(
        net,
        cash,
        money,
        through,
        &wallets,
        &[("pool", pool)],
        in_transit,
    )
    .await
}

/// Wait until the network has tried the note against the pool and failed, and return the error
/// of its last attempt. The chain must not have reached `deadline` by then.
async fn refused_before(net: &Net, note: &Note, deadline: u32) -> Result<String> {
    let timeout = Instant::now() + NETWORK_TIMEOUT;
    loop {
        if let Some(error) = net.network_refusal(note.id()).await {
            ensure!(
                net.tip().await?.as_u32() < deadline,
                "the chain reached the deadline {deadline} before the network tried the note"
            );
            return Ok(error);
        }
        ensure!(
            Instant::now() < timeout,
            "the network did not try note {} within {NETWORK_TIMEOUT:?}",
            note.id()
        );
        sleep(POLL).await;
    }
}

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
    // funds the pool: with the fee asset at its deployment, and with the stablecoins it lends
    let mut provider = net
        .wallet("liquidity-provider", AccountType::Private)
        .await?;
    let mut buyer = net.wallet("investor", AccountType::Private).await?;
    let mut borrower = net.wallet("borrower", AccountType::Private).await?;
    let fees = net
        .fund(&[
            issuer.id,
            scd.id,
            fund.id,
            provider.id,
            buyer.id,
            borrower.id,
        ])
        .await?;
    let [
        issuer_fee,
        scd_fee,
        fund_fee,
        provider_fee,
        buyer_fee,
        borrower_fee,
    ] = fees.as_slice()
    else {
        anyhow::bail!("expected fee funding for six accounts");
    };
    let mut cash = Stablecoin::deploy(net, issuer, issuer_fee.clone()).await?;
    let mut money = Tracker::new(cash.faucet_id, first);
    let mut bonds = Tracker::new(scd.id, first);
    net.claim(
        "scd-deploys-faucet",
        &mut scd,
        std::slice::from_ref(scd_fee),
    )
    .await?;
    let id = rand::random();
    let proposal = Proposal {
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
    let principal = proposal.principal.as_u64();
    let repayment = proposal.repayment_amount()?;
    // the fund also pays the pool's fee when it redeems the bond
    for (label, party, fee, amount) in [
        ("pool-capital", &mut provider, provider_fee, LOAN),
        (
            "principal",
            &mut fund,
            fund_fee,
            principal + REDEMPTION - LOAN,
        ),
        (
            "interest",
            &mut borrower,
            borrower_fee,
            repayment.as_u64() - principal,
        ),
        ("purchase-price", &mut buyer, buyer_fee, REDEMPTION),
    ] {
        let note = cash
            .mint(net, &format!("mint-{label}"), party.id, amount)
            .await?;
        net.claim(&format!("receive-{label}"), party, &[fee.clone(), note])
            .await?;
    }

    // THE POOL: A NETWORK ACCOUNT WITHOUT A KEY
    // --------------------------------------------------------------------------------------------

    let terms = PoolTerms {
        stablecoin_faucet_id: cash.faucet_id,
        collateral_faucet_id: scd.id,
        term: TERM,
        fee: FEE,
        max_loan: MAX_LOAN,
    };
    let account = pool::create_pool(rand::random(), terms, net.fee_faucet)?;
    let pool = net
        .deploy_network_account("pool", &mut provider, account)
        .await?;
    check(
        "the pool's terms are in its public storage",
        PoolTerms::of(&net.public_account(pool).await?)?,
        terms,
    )?;
    for id in [fund.id, provider.id, buyer.id, pool] {
        bonds.know(id);
        money.know(id);
    }
    // anyone funds the pool: a public P2ID note that names it as its network target
    let funding = pool::funding_note(provider.id, pool, cash.asset(LOAN)?.into(), rand::random())?;
    let (funding, sent) = net
        .post_network_note("provider-funds-pool", id, &mut provider, &funding, pool)
        .await?;
    net.network_transaction("pool-receives-capital", &funding, pool, sent)
        .await?;

    // THE LOAN THE BOND STANDS FOR
    // --------------------------------------------------------------------------------------------

    let mint = net
        .post_loan_note(
            "authorize-loan",
            id,
            &mut borrower,
            &proposal.mint_request(rand::random())?,
        )
        .await?;
    let offer = proposal.offer(fund.id, &mint)?;
    offer.validate(scd.id, cash.faucet_id)?;
    let escrow_serial = rand::random();
    let escrow = net
        .post_loan_note("fund-loan", id, &mut fund, &offer.escrow(escrow_serial)?)
        .await?;
    let bond = offer.bond();
    let item = bond.to_value_word();
    let fund_note = offer.bond_note(escrow_serial);
    bonds.expect(&fund_note);
    net.issue_credit(&mut scd, &proposal, &offer, &mint, &escrow)
        .await?;
    let loan = net
        .issued_loan(&mint, &proposal, first.into())
        .await?
        .context("no payment in the mint-request spend")?;
    net.take_credit_note("take-loan", id, &mut borrower, &loan, &[])
        .await?;
    net.take_credit_note("claim-bond", id, &mut fund, &fund_note, &[])
        .await?;
    let swap = net
        .post_loan_note("repay", id, &mut borrower, &proposal.repayment(&mint)?)
        .await?;
    offer.validate_repayment(&swap, proposal.burn_serial())?;
    // the borrower's repayment stays in its note until the last holder collects it
    let owed = repayment.as_u64();

    // PLEDGE AND REDEMPTION, THEN PLEDGE, DEFAULT AND PURCHASE FROM THE DEADLINE ON
    // --------------------------------------------------------------------------------------------

    for (round, redeems) in [("redemption", true), ("purchase", false)] {
        // The network executes the deposit: the pool takes the bond, records the deal and pays
        // the loan in a public note, which the fund claims.
        let pledge = Pledge {
            depositor: fund.id,
            pool,
            bond,
            stablecoin_faucet_id: cash.faucet_id,
            loan: AssetAmount::new(LOAN)?,
            accept_by: net.tip().await?.as_u32() + ACCEPT_WITHIN,
            salt: rand::random(),
        };
        let (deposit, posted) = net
            .post_network_note(
                &format!("{round}-pledge-bond"),
                id,
                &mut fund,
                &pledge.deposit_note()?,
                pool,
            )
            .await?;
        let (_, lent) = net
            .network_transaction(&format!("{round}-pool-lends"), &deposit, pool, posted)
            .await?;
        follow(net, &mut bonds, &key, lent).await?;
        check(
            "the originator's ledger names the pool",
            bonds.whereabouts(item),
            Whereabouts::Held(pool),
        )?;
        let deadline = pool::deal(&net.public_account(pool).await?, bond)?
            .context("the pool recorded no deal")?
            .deadline;
        // the pool counts the term from the reference block of the network's transaction
        ensure!(
            (posted.as_u32() + TERM..lent.as_u32() + TERM).contains(&deadline),
            "the deadline {deadline} is not {TERM} blocks after the loan in block {lent}"
        );
        println!("check  the pool lent in block {lent} and set the deadline {deadline}");
        let parties = [&scd, &fund, &provider, &borrower, &buyer];
        check_money(net, &cash, &mut money, lent, parties, pool, owed + LOAN).await?;
        net.take_credit_note(
            &format!("{round}-claim-loan"),
            id,
            &mut fund,
            &pledge.loan_note()?,
            &[],
        )
        .await?;

        // The payer offers the loan and the fee for the bond. The pool accepts that from the
        // fund at once, and from anybody else from the deadline on.
        let payer = if redeems { &mut fund } else { &mut buyer };
        let release = Release {
            payer: payer.id,
            pool,
            bond,
            stablecoin_faucet_id: cash.faucet_id,
            payment: AssetAmount::new(REDEMPTION)?,
            reclaim_at: deadline + RECLAIM_AFTER,
            salt: rand::random(),
        };
        let (payment, posted) = net
            .post_network_note(
                &format!("{round}-pay-pool"),
                id,
                payer,
                &release.release_note()?,
                pool,
            )
            .await?;
        if !redeems {
            let refusal = refused_before(net, &payment, deadline).await?;
            ensure!(
                is_rejection(
                    &anyhow::anyhow!("{refusal}"),
                    pool::ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE
                ),
                "the pool refused the early payment for another reason: {refusal}"
            );
            println!("check  before the deadline the network refused the buyer's payment");
            reached(net, deadline.into()).await?;
        }
        let (_, released) = net
            .network_transaction(&format!("{round}-pool-releases"), &payment, pool, posted)
            .await?;
        ensure!(
            (released.as_u32() < deadline) == redeems,
            "{round} in block {released} is on the wrong side of the deadline {deadline}"
        );
        println!("check  {round} in block {released}, deadline {deadline}");
        let payer = if redeems { &mut fund } else { &mut buyer };
        let taken = net
            .take_credit_note(
                &format!("{round}-take-bond"),
                id,
                payer,
                &release.return_note()?,
                &[],
            )
            .await?;
        let payer = payer.id;
        follow(net, &mut bonds, &key, taken.block).await?;
        check(
            "the originator's ledger names the payer",
            bonds.whereabouts(item),
            Whereabouts::Held(payer),
        )?;
        let parties = [&scd, &fund, &provider, &borrower, &buyer];
        check_money(net, &cash, &mut money, taken.block, parties, pool, owed).await?;
    }

    // THE BUYER COLLECTS THE BORROWER'S REPAYMENT
    // --------------------------------------------------------------------------------------------

    let burn = burn_note(buyer.id, bond, proposal.burn_serial())?;
    net.take_credit_note(
        "accept-repayment",
        id,
        &mut buyer,
        &swap,
        std::slice::from_ref(&burn),
    )
    .await?;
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
    // the fund redeemed the first loan and kept the second, and the pool earned its fee twice
    check(
        "the fund keeps the second loan",
        balance(&fund, asset).await?,
        AssetAmount::new(LOAN)?,
    )?;
    check(
        "the buyer collects principal and interest",
        balance(&buyer, asset).await?,
        repayment,
    )?;
    let parties = [&scd, &fund, &provider, &borrower, &buyer];
    check_money(net, &cash, &mut money, burned.block, parties, pool, 0).await?;
    check(
        "authority's ledger: the pool holds both payments less the second loan",
        money.balance(pool, drex_credit::tracker::FUNGIBLE),
        (2 * REDEMPTION - LOAN) as i64,
    )
}
