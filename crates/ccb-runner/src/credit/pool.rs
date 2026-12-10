//! A fund pledges its bond to a lending pool that is a network account, redeems it, pledges it
//! again and defaults, and another fund buys the bond from the pool.
//!
//! Nobody operates the pool and nobody holds a key for it (see [`drex_credit::pool`]). The
//! network transaction builder executes the notes addressed to it, and its code decides: it
//! lends against a bond of the SCD's faucet, sets the deadline and the fee, returns the bond to
//! the fund for the loan and the fee before the deadline, and from the deadline on sends it to
//! whoever pays that amount. Every note the pool takes or creates is public.
use anyhow::{Context, Result, ensure};
use drex_credit::{
    faucets::bond_status,
    issuance::{Proposal, burn_note},
    pool::{self, Deal, Pledge, PoolTerms, Release},
    tracker::{FUNGIBLE, NoteKind, Tracker, Whereabouts},
};
use miden_protocol::{
    account::{AccountId, AccountType},
    asset::{AssetAmount, NonFungibleAsset},
    block::BlockNumber,
    crypto::ecdh::ecgfp5::SecretKey,
    note::Note,
};
use miden_standards::note::EncryptedAssetsIssuerKey;
use tokio::time::{Instant, sleep};

use super::{
    NETWORK_TIMEOUT, Net, POLL, Stablecoin, balance, check, check_ledger_with, consume_request,
    follow, issuance::scd_account, non_fee_outputs, reached, sealed_by, send_request,
};
use crate::ledger::Actor;

/// What the pool lends against the bond.
const LOAN: u64 = 800;
/// The pool's terms: how many blocks the fund has to redeem the bond, the pool's fee in basis
/// points and the most it lends against one bond.
const TERM: u32 = 20;
const FEE: u16 = 200;
const MAX_LOAN: u32 = 900;
/// What takes the bond out of the pool: the loan and 2 %.
const REDEMPTION: u64 = LOAN + LOAN * FEE as u64 / 10_000;
/// How many blocks the network has to execute a pledge before the fund can take it back.
const ACCEPT_WITHIN: u32 = 15;
/// How many blocks after the deadline a payer can take back a payment the pool did not accept.
const RECLAIM_AFTER: u32 = 40;

/// The kernel's message when a transaction takes a bond the vault does not hold.
const ERR_BOND_NOT_HELD: &str = "failed to remove non-existent non-fungible asset from the vault";

/// The parties of the run and what they follow.
struct Run<'a> {
    net: &'a mut Net,
    cash: Stablecoin,
    scd: Actor,
    fund: Actor,
    provider: Actor,
    buyer: Actor,
    borrower: Actor,
    pool: AccountId,
    bond: NonFungibleAsset,
    /// The originator's decryption key and its ledger of the bond.
    key: SecretKey,
    bonds: Tracker,
    /// The stablecoin authority's ledger.
    money: Tracker,
}

impl Run<'_> {
    /// The originator reads the chain up to `through` and names where the bond is.
    async fn tracked(&mut self, through: BlockNumber) -> Result<Whereabouts<'_>> {
        follow(self.net, &mut self.bonds, &self.key, through).await?;
        Ok(self.bonds.whereabouts(self.bond.to_value_word()))
    }

    /// The stablecoin authority's ledger against every wallet, the pool's public vault and the
    /// supply.
    async fn check_money(&mut self, through: BlockNumber, in_transit: u64) -> Result<()> {
        check_ledger_with(
            self.net,
            &self.cash,
            &mut self.money,
            through,
            &[
                ("scd", &self.scd),
                ("fund", &self.fund),
                ("provider", &self.provider),
                ("borrower", &self.borrower),
                ("buyer", &self.buyer),
            ],
            &[("pool", self.pool)],
            in_transit,
        )
        .await
    }

    async fn pool_cash(&self) -> Result<u64> {
        Ok(self
            .net
            .public_account(self.pool)
            .await?
            .vault()
            .get_balance(self.cash.asset_id())?
            .as_u64())
    }

    /// The deal under which the pool holds the bond, from the pool's public state.
    async fn deal(&self) -> Result<Option<Deal>> {
        pool::deal(&self.net.public_account(self.pool).await?, self.bond)
    }

    /// The fund posts the public deposit note and the network executes it: the pool takes the
    /// bond and pays the loan in one transaction. The fund then claims the loan, which is in a
    /// public note. Returns the deal the pool recorded.
    async fn pledge(&mut self, round: &str, in_transit: u64) -> Result<Deal> {
        let pledge = Pledge {
            depositor: self.fund.id,
            pool: self.pool,
            bond: self.bond,
            stablecoin_faucet_id: self.cash.faucet_id,
            loan: AssetAmount::new(LOAN)?,
            accept_by: self.net.tip().await?.as_u32() + ACCEPT_WITHIN,
            salt: rand::random(),
        };
        let deposit = pledge.deposit_note()?;
        let request = send_request(std::slice::from_ref(&deposit), self.fund.id, &[self.pool])?;
        let posted = self
            .net
            .submit(&format!("{round}-pledge-bond"), &mut self.fund, request)
            .await?;
        ensure!(
            sealed_by(&deposit, &posted.result)? == deposit,
            "the deposit note must reach the chain as derived"
        );
        let pool_before = self.pool_cash().await?;
        let fund_before = balance(&self.fund, self.cash.asset_id()).await?.as_u64();
        let fund = self.fund.id;
        ensure!(
            matches!(
                self.tracked(posted.block).await?,
                Whereabouts::InNote(note)
                    if note.sender == fund && note.kind == NoteKind::Other && !note.private
            ),
            "the bond must be in the fund's public deposit note"
        );
        println!("check  the originator's ledger: the bond is in the fund's deposit note");

        let (_, lent) = self
            .net
            .network_transaction(
                &format!("{round}-pool-lends"),
                &deposit,
                self.pool,
                posted.block,
            )
            .await?;
        println!(
            "check  {round}: deposit note in block {}, executed by the network in block {lent}",
            posted.block
        );
        let pool = self.pool;
        check(
            "the originator's ledger names the pool",
            self.tracked(lent).await?,
            Whereabouts::Held(pool),
        )?;
        let deal = self.deal().await?.context("the pool recorded no deal")?;
        check("the deal names the fund", deal.depositor, self.fund.id)?;
        check(
            "the pool set the redemption amount: the loan and 2 %",
            deal.redemption,
            AssetAmount::new(REDEMPTION)?,
        )?;
        // the pool counts the term from the reference block of its transaction
        ensure!(
            deal.deadline >= posted.block.as_u32() + TERM && deal.deadline < lent.as_u32() + TERM,
            "the deadline {} is not {TERM} blocks after the loan in block {lent}",
            deal.deadline
        );
        println!("check  the pool set the deadline: block {}", deal.deadline);

        // the loan is in the public note the pledge derives
        let loan = pledge.loan_note()?;
        let on_chain = self
            .net
            .rpc()
            .get_note_by_id(loan.id())
            .await
            .context("the pool did not create the loan note")?;
        ensure!(
            on_chain.metadata() == loan.metadata() && loan.metadata().is_public(),
            "the loan note differs from the derived one"
        );
        check(
            "the pool paid the loan out of its vault",
            self.pool_cash().await?,
            pool_before - LOAN,
        )?;
        self.check_money(lent, in_transit + LOAN).await?;
        check(
            "authority's ledger: the loan is on its way to the fund",
            self.money.in_transit_to(self.fund.id, FUNGIBLE),
            LOAN,
        )?;
        let claimed = self
            .net
            .claim(
                &format!("{round}-fund-claims-loan"),
                &mut self.fund,
                &[loan],
            )
            .await?;
        check(
            "the fund holds the loan",
            balance(&self.fund, self.cash.asset_id()).await?.as_u64(),
            fund_before + LOAN,
        )?;
        self.check_money(claimed.block, in_transit).await?;
        Ok(deal)
    }

    /// `payer` posts the public release note that pays `payment` for the bond.
    async fn pay(
        &mut self,
        label: &str,
        by_fund: bool,
        payment: u64,
        reclaim_at: u32,
    ) -> Result<(Release, Note, BlockNumber)> {
        let payer = if by_fund {
            &mut self.fund
        } else {
            &mut self.buyer
        };
        let release = Release {
            payer: payer.id,
            pool: self.pool,
            bond: self.bond,
            stablecoin_faucet_id: self.cash.faucet_id,
            payment: AssetAmount::new(payment)?,
            reclaim_at,
            salt: rand::random(),
        };
        let note = release.release_note()?;
        let request = send_request(std::slice::from_ref(&note), payer.id, &[self.pool])?;
        let posted = self.net.submit(label, payer, request).await?;
        ensure!(
            sealed_by(&note, &posted.result)? == note,
            "the release note must reach the chain as derived"
        );
        Ok((release, note, posted.block))
    }

    /// The network executes the release note: the pool takes the payment and sends the bond to
    /// the payer, who claims it from a public note.
    async fn released(
        &mut self,
        label: &str,
        by_fund: bool,
        release: &Release,
        note: &Note,
        from: BlockNumber,
        in_transit: u64,
    ) -> Result<BlockNumber> {
        let pool_before = self.pool_cash().await?;
        let (_, block) = self
            .net
            .network_transaction(&format!("{label}-pool-releases"), note, self.pool, from)
            .await?;
        check(
            "the pool closed the deal",
            self.deal().await?.is_none(),
            true,
        )?;
        check(
            "the pool holds the payment",
            self.pool_cash().await?,
            pool_before + release.payment.as_u64(),
        )?;
        let (pool, payer) = (self.pool, release.payer);
        ensure!(
            matches!(
                self.tracked(block).await?,
                Whereabouts::InNote(note)
                    if note.sender == pool
                        && note.kind == NoteKind::P2id
                        && note.target == Some(payer)
                        && !note.private
            ),
            "the bond must be on its way from the pool to the payer"
        );
        println!(
            "check  the originator's ledger: the bond is on its way from the pool to the payer"
        );
        self.check_money(block, in_transit).await?;

        let returned = release.return_note()?;
        let on_chain = self
            .net
            .rpc()
            .get_note_by_id(returned.id())
            .await
            .context("the pool did not create the note that returns the bond")?;
        ensure!(
            on_chain.metadata() == returned.metadata() && returned.metadata().is_public(),
            "the note that returns the bond differs from the derived one"
        );
        let payer_actor = if by_fund {
            &mut self.fund
        } else {
            &mut self.buyer
        };
        let claimed = self
            .net
            .claim(&format!("{label}-takes-bond"), payer_actor, &[returned])
            .await?;
        check(
            "the originator's ledger names the payer",
            self.tracked(claimed.block).await?,
            Whereabouts::Held(payer),
        )?;
        Ok(block)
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

    // THE POOL: A NETWORK ACCOUNT WITHOUT A KEY
    // --------------------------------------------------------------------------------------------

    let terms = PoolTerms {
        stablecoin_faucet_id: cash.faucet_id,
        collateral_faucet_id: scd.id,
        term: TERM,
        fee: FEE,
        max_loan: MAX_LOAN,
    };
    let capital = cash
        .mint(net, "mint-pool-capital", provider.id, LOAN)
        .await?;
    net.claim(
        "provider-receives-capital",
        &mut provider,
        &[provider_fee.clone(), capital],
    )
    .await?;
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
    let request = send_request(std::slice::from_ref(&funding), provider.id, &[pool])?;
    let sent = net
        .submit("provider-funds-pool", &mut provider, request)
        .await?;
    net.network_transaction("pool-receives-capital", &funding, pool, sent.block)
        .await?;

    // THE LOAN THE BOND STANDS FOR
    // --------------------------------------------------------------------------------------------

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
    let interest = repayment.as_u64() - principal;
    // the fund also pays the pool's fee when it redeems the bond
    let note = cash
        .mint(
            net,
            "mint-principal",
            fund.id,
            principal + REDEMPTION - LOAN,
        )
        .await?;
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
    let note = cash
        .mint(net, "mint-purchase-price", buyer.id, REDEMPTION)
        .await?;
    net.claim("fund-buyer", &mut buyer, &[buyer_fee.clone(), note])
        .await?;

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
    let claimed = net
        .take_credit_note("claim-bond", id, &mut fund, &fund_note, &[])
        .await?;
    let swap = net
        .post_loan_note("repay", id, &mut borrower, &proposal.repayment(&mint)?)
        .await?;
    offer.validate_repayment(&swap, proposal.burn_serial())?;

    let mut run = Run {
        net,
        cash,
        scd,
        fund,
        provider,
        buyer,
        borrower,
        pool,
        bond,
        key,
        bonds,
        money,
    };
    let fund_id = run.fund.id;
    check(
        "initial bond holder",
        run.tracked(claimed.block).await?,
        Whereabouts::Held(fund_id),
    )?;
    // the borrower's repayment is the only amount in a note
    let tip = run.net.tip().await?;
    run.check_money(tip, repayment.as_u64()).await?;

    // 1. PLEDGE, LOAN AND REDEMPTION BEFORE THE DEADLINE
    // --------------------------------------------------------------------------------------------

    let deal = run.pledge("first", repayment.as_u64()).await?;
    // the fund pays the loan and the fee, and the pool sends the bond back
    let (release, note, posted) = run
        .pay(
            "fund-pays-redemption",
            true,
            REDEMPTION,
            deal.deadline + RECLAIM_AFTER,
        )
        .await?;
    let redeemed = run
        .released(
            "redemption",
            true,
            &release,
            &note,
            posted,
            repayment.as_u64(),
        )
        .await?;
    ensure!(
        redeemed.as_u32() < deal.deadline,
        "the fund must redeem before the deadline"
    );
    println!(
        "check  redeemed in block {redeemed}, before the deadline {}",
        deal.deadline
    );
    check(
        "the fund paid the loan and the fee",
        balance(&run.fund, asset).await?,
        AssetAmount::ZERO,
    )?;
    check(
        "the pool earned its fee",
        run.pool_cash().await?,
        REDEMPTION,
    )?;

    // 2. PLEDGE AGAIN, DEFAULT, AND PURCHASE FROM THE DEADLINE ON
    // --------------------------------------------------------------------------------------------

    let deal = run.pledge("second", repayment.as_u64()).await?;
    let deadline = deal.deadline;
    // The buyer pays the loan and the fee before the deadline. It is not the depositor, so the
    // network's transaction does not execute, and the pool keeps the bond.
    let (purchase, purchase_note, posted) = run
        .pay(
            "buyer-pays-early",
            false,
            REDEMPTION,
            deadline + RECLAIM_AFTER,
        )
        .await?;
    let refusal = run.refused_before(&purchase_note, deadline).await?;
    println!(
        "check  before the deadline the network did not execute the buyer's payment: {refusal}"
    );
    ensure!(
        super::is_rejection(
            &anyhow::anyhow!("{refusal}"),
            pool::ERR_ONLY_DEPOSITOR_BEFORE_DEADLINE
        ),
        "the pool refused the early payment for another reason: {refusal}"
    );
    check(
        "the pool still holds the bond under the deal",
        run.deal().await?,
        Some(deal),
    )?;
    let pool_id = run.pool;
    let tip = run.net.tip().await?;
    check(
        "the originator's ledger still names the pool",
        run.tracked(tip).await?,
        Whereabouts::Held(pool_id),
    )?;
    // the early payment is the second amount in a note
    run.check_money(tip, repayment.as_u64() + REDEMPTION)
        .await?;

    // the fund does not redeem the bond, and the chain reaches the deadline
    reached(run.net, deadline.into()).await?;
    println!("check  deadline {deadline} reached");
    // the same note now executes: whoever pays the loan and the fee takes the bond
    let bought = run
        .released(
            "purchase",
            false,
            &purchase,
            &purchase_note,
            posted,
            repayment.as_u64(),
        )
        .await?;
    ensure!(
        bought.as_u32() >= deadline,
        "the pool must not sell before the deadline"
    );
    println!("check  bought in block {bought}, from the deadline {deadline} on");
    check(
        "the pool holds both payments less the second loan",
        run.pool_cash().await?,
        2 * REDEMPTION - LOAN,
    )?;

    // 3. THE BUYER COLLECTS THE BORROWER'S REPAYMENT
    // --------------------------------------------------------------------------------------------

    let Run {
        net,
        cash,
        mut scd,
        mut fund,
        provider,
        mut buyer,
        borrower,
        mut bonds,
        mut money,
        key,
        ..
    } = run;
    // the first fund no longer holds the bond, and the pool's code has no way to collect
    let burn = burn_note(fund.id, bond, proposal.burn_serial())?;
    let input = net.input(&mut fund, &swap).await?;
    let request = consume_request(
        vec![input],
        std::slice::from_ref(&swap),
        fund.id,
        &[],
        vec![burn],
    )?;
    net.rejected("repayment-to-fund", &mut fund, request, ERR_BOND_NOT_HELD)
        .await?;
    let burn = burn_note(buyer.id, bond, proposal.burn_serial())?;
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
        "the fund keeps the second loan",
        balance(&fund, asset).await?,
        AssetAmount::new(LOAN)?,
    )?;
    check_ledger_with(
        net,
        &cash,
        &mut money,
        burned.block,
        &[
            ("scd", &scd),
            ("fund", &fund),
            ("provider", &provider),
            ("borrower", &borrower),
            ("buyer", &buyer),
        ],
        &[("pool", pool)],
        0,
    )
    .await?;
    check(
        "the pool's terms did not change",
        PoolTerms::of(&net.public_account(pool).await?)?,
        terms,
    )
}

impl Run<'_> {
    /// Wait until the network has tried the note against the pool and failed, and return the
    /// error of its last attempt. The chain must not have reached `deadline` by then.
    async fn refused_before(&mut self, note: &Note, deadline: u32) -> Result<String> {
        let timeout = Instant::now() + NETWORK_TIMEOUT;
        loop {
            let status = self.net.rpc().get_network_note_status(note.id()).await;
            if let Ok(info) = &status
                && info.attempt_count > 0
                && let Some(error) = &info.last_error
            {
                let tip = self.net.tip().await?.as_u32();
                ensure!(
                    tip < deadline,
                    "the chain reached the deadline {deadline} before the network tried the note"
                );
                ensure!(
                    self.net
                        .spent_at(note.nullifier(), 0u32.into())
                        .await?
                        .is_none(),
                    "the network executed the early payment"
                );
                return Ok(format!(
                    "{} attempts by block {tip}, last error: {error}",
                    info.attempt_count
                ));
            }
            ensure!(
                Instant::now() < timeout,
                "the network did not try note {} within {NETWORK_TIMEOUT:?}",
                note.id()
            );
            sleep(POLL).await;
        }
    }
}
