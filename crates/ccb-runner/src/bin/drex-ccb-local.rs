//! Run one CCB loan against a Miden node. Follow main() from top to bottom.
//! The example coordinates the parties locally. Each transacting account uses its own SDK store.
#[path = "local/exchange.rs"]
mod exchange;

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use drex_atomic_ccb::{
    cash::{fresh_seal_seed, same_details},
    contracts::CcbContracts,
    loan::{LoanTerms, open_reserve, private_brl_note},
    offer::{Offer, decode_message},
};
use drex_borrower::verify_offer;
use drex_ccb_runner::{
    files::{lock_directory, private_dir, save},
    ledger::{Ledger, sealed, verify_credit},
    reserve::{ReserveVerifier, read_client},
    setup,
    state::Agreement,
};
use drex_fidc::refund_principal;
use drex_participant::wallet::policy_faucets;
use drex_scd::settlement_request;
use miden_client::transaction::TransactionRequestBuilder;
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{AccountId, auth::AuthSecretKey},
    asset::{FungibleAsset, NonFungibleAsset},
    note::Note,
    utils::serde::{Deserializable, Serializable},
};
use miden_standards::tx_script::SendNotesTransactionScript;

const PRINCIPAL: u64 = 1_000_000_000; // 1,000 BRL at six decimal places.
const EXAMPLE_CCB: &[u8] = b"CCB-001|BRL 1000.000000";

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    if let Some(Command::Setup { funding_account }) = &options.command {
        return setup::run(&options.rpc, &options.accounts, funding_account).await;
    }

    if let Some(Command::VerifyReserve(args)) = &options.command {
        return args.run(&options.rpc).await;
    }

    if let Some(Command::VerifyOffer {
        offer,
        agreed_terms,
    }) = &options.command
    {
        let expected: Offer = decode_message(&fs::read(agreed_terms)?)?;
        let signed = decode_message(&fs::read(offer)?)?;
        let rpc = read_client(&options.rpc, expected.genesis).await?;
        let block = verify_offer(&rpc, &expected, &signed).await?;
        println!(
            "CCB {}, principal {} base units of {}, single installment {}, maturity {} (Unix UTC), accept before block {}, refund from block {}.",
            expected.bond.to_value_word(),
            expected.principal.amount(),
            expected.principal.id(),
            expected.installment,
            expected.maturity_unix,
            expected.accept_before,
            expected.refund_height
        );
        println!(
            "Verified SCD offer {} for borrower {} at block {block}.",
            expected.commitment(),
            expected.borrower
        );
        return Ok(());
    }

    // 1. Connect to the ledger. The FIDC holds the BRL, the debtor has a private wallet,
    // and the public SCD wallet owns the faucet that will issue the CCB.
    let _loan_lock = lock_directory(&options.loan_dir)?;
    let ledger = Ledger::connect(&options.rpc, &options.loan_dir).await?;
    let expected_genesis = fs::read_to_string(options.accounts.join(".drex/genesis"))?;
    ensure!(
        expected_genesis.trim() == ledger.genesis.to_hex(),
        "unexpected loan network"
    );
    let _wallet_lock = lock_directory(&options.wallets.join(ledger.genesis.to_hex()))?;
    let reserve_file = options.loan_dir.join("fidc-reserve.note");
    let fund_file = wallet_file(&options.accounts, "fund_1.mac")?;
    let mut fund = ledger.actor(&options.wallets, &fund_file).await?;
    if options.refund {
        let opening = fs::read(&reserve_file).context("reading the FIDC reserve opening")?;
        let reserve = Note::read_from_bytes(&opening)?;
        let principal = refund_principal(fund.id, &reserve)?;
        let input = ledger.input(&mut fund, &reserve).await?;
        let request = TransactionRequestBuilder::new()
            .explicit_input_notes([(input, None)])
            .foreign_accounts(policy_faucets([&reserve], fund.id)?)
            .build()?;
        let refunded = ledger
            .transaction("refund", &mut fund, request, &[])
            .await?;
        return verify_credit(&refunded, principal);
    }

    let debtor_file = wallet_file(&options.accounts, "borrower_1.mac")?;
    let scd_file = wallet_file(&options.accounts, "ccb_issuer.mac")?;
    let faucet_file = wallet_file(&options.accounts, "ccb_faucet.mac")?;
    signer(&faucet_file).context("the CCB faucet needs a transaction signing key")?;
    let scd = scd_file.account().id();
    ensure!(scd.is_private(), "settlement requires a private SCD");
    let scd_key = signer(&scd_file)?;
    let debtor_key = signer(&debtor_file)?;
    let brl = brl_faucet_id(&options.accounts)?;
    let contracts = CcbContracts::compile(brl)?;
    let mut debtor = ledger.actor(&options.wallets, &debtor_file).await?;
    let mut faucet = ledger.actor(&options.wallets, &faucet_file).await?;
    contracts.verify_issuer(&faucet.account().await?, scd)?;
    println!("1. Connected the wallets and verified that the SCD owns the issuing faucet.");

    // 2. Agree on the CCB, BRL principal and deadline. The SCD prepares each party's
    // private note opening. The CCB itself identifies the instrument for both wallets.
    let document = match &options.document {
        Some(path) => fs::read(path)?,
        None => EXAMPLE_CCB.to_vec(),
    };
    let tip = fund.client.get_latest_block_header().await?;
    let height = tip.block_num().as_u32();
    let (offer, payout, fund_opening) = Agreement {
        principal: FungibleAsset::new(brl, PRINCIPAL)?,
        issuer: faucet.id,
        scd,
        fund: fund.id,
        debtor: debtor.id,
    }
    .prepare(
        &options.loan_dir,
        ledger.genesis,
        &document,
        &tip,
        options.refund_after,
        &contracts,
    )?;
    let borrower_dir = options.loan_dir.join("borrower");
    private_dir(&borrower_dir)?;
    let agreed_terms = borrower_dir.join("agreed-terms.bin");
    if !agreed_terms.try_exists()? {
        save(&agreed_terms, &offer.to_bytes())?;
    }
    let terms = offer.loan_terms();
    println!(
        "2. CCB {} for 1,000 BRL, refundable from block {}.",
        terms.bond.to_value_word(),
        terms.refund_height
    );

    // 3. The FIDC deposits the principal before the debtor signs the formalization.
    // Its wallet only needs the economic terms and its own opening. The reserve has
    // no debtor address or BRL payment destination. The fund can refund it after expiry.
    let reserve_opening = terms.reserve_recipient(&contracts, fund.id, &fund_opening)?;
    let deposit = private_brl_note(fund.id, reserve_opening.digest(), terms.principal)?;
    let prepared = open_reserve(deposit.clone(), &reserve_opening)?;
    // Keep the opening before the BRL moves. A rerun must not replace a funded reserve.
    match fs::read(&reserve_file) {
        Ok(bytes) => ensure!(
            same_details(&prepared, Note::read_from_bytes(&bytes)?.header()),
            "the saved reserve belongs to a different agreement"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            save(&reserve_file, &prepared.to_bytes())?
        }
        Err(error) => return Err(error.into()),
    }
    let send =
        SendNotesTransactionScript::new(&fund.account().await?.code_interface(), &[deposit])?;
    // Sending BRL runs the BRL faucet's policy. It encrypts the reserve's details to the
    // issuer, so it needs the faucet's state, the reserve's spending rules and a seed.
    let request = TransactionRequestBuilder::new()
        .custom_script(send.tx_script().clone())
        .script_arg(send.tx_script_args())
        .expected_output_recipients([reserve_opening.clone()])
        .foreign_accounts(policy_faucets([&prepared], fund.id)?)
        .ies_seal_seed(fresh_seal_seed())
        .build()?;
    if !options.loan_dir.join("funding.transaction").exists() {
        ensure!(
            terms.refund_height.saturating_sub(height) >= 4,
            "too few blocks remain to fund the reserve and submit settlement before expiry"
        );
    }
    let funding = ledger
        .transaction(
            "funding",
            &mut fund,
            request,
            std::slice::from_ref(&prepared),
        )
        .await?;
    // The issuer's attachment is part of the reserve's ID. The FIDC hands over the sealed note.
    let reserve = sealed(&funding, &prepared)?;
    save(&reserve_file, &reserve.to_bytes())?;
    println!(
        "3. The FIDC funded private note {} with 1,000 BRL.",
        reserve.id()
    );

    let agreed_payment = terms.payment_receipt(debtor.id, &payout)?;
    let ccb = terms.bond_receipt(&fund_opening)?;
    let outputs = [agreed_payment.clone(), ccb.clone()];
    let settlement = if let Some(confirmed) = ledger
        .confirmed_settlement(&mut faucet, reserve.id(), &outputs)
        .await?
    {
        confirmed
    } else {
        let scd_dir = options.loan_dir.join("scd");
        private_dir(&scd_dir)?;
        let scd_note = scd_dir.join("fidc-reserve.note");
        if !scd_note.try_exists()? {
            save(&scd_note, &fs::read(&reserve_file)?)?;
        }
        let handoff: Note = decode_message(&fs::read(scd_note)?)?;
        let scd_rpc = read_client(&options.rpc, ledger.genesis).await?;
        let verifier = ReserveVerifier {
            genesis: ledger.genesis,
            contracts: &contracts,
            fund: fund.id,
            terms,
        };
        let checked = verifier.verify(&scd_rpc, &handoff).await?;
        ensure!(handoff.id() == reserve.id(), "verified a different reserve");
        save(
            &scd_dir.join("reserve-check.txt"),
            format!("{} {} {}\n", ledger.genesis, handoff.id(), checked).as_bytes(),
        )?;
        println!("SCD verified reserve {} at block {checked}.", handoff.id());
        // 4. The two signatures on the offer are exchanged privately, after the reserve check.
        let debtor_approval = exchange::exchange(
            &options.loan_dir,
            &scd_rpc,
            &offer,
            checked.as_u32(),
            scd_key,
            scd_file.account(),
            debtor_key,
        )
        .await?;
        let scd_approval = debtor_approval.authorize_deposit(scd_key, handoff.id(), &payout);
        println!(
            "4. The SCD authorized settlement for the accepted offer, reserve and private payout."
        );

        // 5. Atomic settlement. The faucet signs the transaction and the SDK submits the proof.
        // funding.masm checks the reserve's sender and BRL, the debtor's destination and signature,
        // and the SCD owner's signature as it consumes the reserve.
        // It mints the CCB into the fund's note and puts the full BRL principal in the debtor's note.
        // Both notes must match the agreement. If any condition fails, the reserve stays unspent.
        println!(
            "5. Faucet settlement consumes the reserve and creates both private notes together."
        );
        let input = ledger.input(&mut faucet, &reserve).await?;
        let request = settlement_request(
            input,
            &agreed_payment,
            &ccb,
            (&debtor.account().await?).into(),
            scd_file.account().into(),
            (debtor_approval, scd_approval),
        )?;
        ledger
            .transaction("settlement", &mut faucet, request, &outputs)
            .await?
    };
    // The debtor receives the payment as the settlement sealed it.
    let payment = sealed(&settlement, &agreed_payment)?;
    println!(
        "Settlement {} created both notes:\n  Debtor BRL {}\n  FIDC CCB   {}",
        settlement.id(),
        payment.id(),
        ccb.id()
    );

    // 6. Independent claims. Each wallet receives only its own note opening and fetches
    // the inclusion proof from the node. Either wallet can claim first.
    println!("6. The debtor claims the BRL. The FIDC claims the CCB in its own transaction.");
    let input = ledger.input(&mut debtor, &payment).await?;
    let request = TransactionRequestBuilder::new()
        .explicit_input_notes([(input, None)])
        .foreign_accounts(policy_faucets([&payment], debtor.id)?)
        .build()?;
    let paid = ledger
        .transaction("debtor-claim", &mut debtor, request, &[])
        .await?;
    verify_credit(&paid, terms.principal)?;
    let input = ledger.input(&mut fund, &ccb).await?;
    let request = TransactionRequestBuilder::new()
        .explicit_input_notes([(input, None)])
        .build()?;
    let delivered = ledger
        .transaction("fidc-claim", &mut fund, request, &[])
        .await?;
    ensure!(
        delivered
            .account_patch()
            .vault()
            .updated_assets()
            .any(|a| a == terms.bond.into()),
        "FIDC did not receive the CCB"
    );
    println!("Confirmed: 1,000 BRL credited to the debtor, and the CCB NFT delivered to the FIDC.");
    Ok(())
}

fn wallet_file(dir: &Path, name: &str) -> Result<AccountFile> {
    AccountFile::read(dir.join(name))
        .with_context(|| format!("loading {name} from {}", dir.display()))
}

fn brl_faucet_id(dir: &Path) -> Result<AccountId> {
    let manifest = fs::read_to_string(dir.join("accounts.tsv"))?;
    let (_, id) = manifest
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find(|(name, _)| *name == "faucet_brl")
        .context("BRL faucet missing from accounts.tsv")?;
    Ok(AccountId::from_hex(id)?)
}

fn signer(file: &AccountFile) -> Result<&AuthSecretKey> {
    let [key] = file.auth_secret_keys() else {
        anyhow::bail!("expected one signer in this wallet file")
    };
    Ok(key)
}

#[derive(Parser)]
#[command(about = "Issue and settle a private CCB on the local LIFT network")]
struct Options {
    /// Native gRPC endpoint of the LIFT network.
    #[arg(long, global = true, default_value = "http://127.0.0.1:57393")]
    rpc: String,
    /// Directory containing the LIFT account files.
    #[arg(long, global = true, default_value = ".drex/lift/accounts")]
    accounts: PathBuf,
    /// One directory per loan. Reuse it to resume the same operation.
    #[arg(long, default_value = ".drex/lift/loan")]
    loan_dir: PathBuf,
    /// Persistent private wallet state shared across loans on this chain.
    #[arg(long, default_value = ".drex/lift/wallets")]
    wallets: PathBuf,
    /// CCB document to commit into the NFT. Defaults to the CCB-001 example.
    #[arg(long)]
    document: Option<PathBuf>,
    /// Reserve lifetime in blocks. Funding needs one block and settlement needs three more.
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u16).range(4..))]
    refund_after: u16,
    /// After expiry, return an unspent reserve to the FIDC using its own saved note.
    #[arg(long)]
    refund: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Check a private reserve using the SCD's RPC and independently agreed terms.
    VerifyReserve(ReserveArgs),
    /// Verify a private proposal using the borrower's agreed terms and the public SCD account.
    VerifyOffer {
        #[arg(long)]
        offer: PathBuf,
        #[arg(long)]
        agreed_terms: PathBuf,
    },
    /// Deploy and fund the LIFT accounts on a running network.
    Setup {
        /// Account file for the local USDCx distributor.
        #[arg(long)]
        funding_account: PathBuf,
    },
}

#[derive(clap::Args)]
struct ReserveArgs {
    #[arg(long)]
    note: PathBuf,
    #[arg(long)]
    genesis: String,
    #[arg(long)]
    fund: String,
    #[arg(long)]
    issuer: String,
    #[arg(long)]
    brl_faucet: String,
    /// Salted CCB commitment (hex word).
    #[arg(long)]
    ccb: String,
    /// Exact deposit in base units.
    #[arg(long)]
    principal: u64,
    #[arg(long)]
    refund_block: u32,
    #[arg(long)]
    offer_commitment: String,
}

impl ReserveArgs {
    async fn run(&self, url: &str) -> Result<()> {
        let genesis = Word::try_from(self.genesis.as_str())?;
        let brl = AccountId::from_hex(&self.brl_faucet)?;
        let contracts = CcbContracts::compile(brl)?;
        let verifier = ReserveVerifier {
            genesis,
            contracts: &contracts,
            fund: AccountId::from_hex(&self.fund)?,
            terms: LoanTerms {
                principal: FungibleAsset::new(brl, self.principal)?,
                bond: NonFungibleAsset::from_parts(
                    AccountId::from_hex(&self.issuer)?,
                    Word::try_from(self.ccb.as_str())?,
                ),
                refund_height: self.refund_block,
                offer_commitment: Word::try_from(self.offer_commitment.as_str())?,
            },
        };
        let note: Note = decode_message(&fs::read(&self.note)?)?;
        let height = verifier
            .verify(&read_client(url, genesis).await?, &note)
            .await?;
        println!(
            "Verified reserve {} on {genesis} at block {height}.",
            note.id()
        );
        Ok(())
    }
}
