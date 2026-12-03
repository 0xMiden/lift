//! Deploy the demo faucets and fund the three independently registered wallets.
mod participant;

pub use participant::bootstrap;

use std::{collections::BTreeSet, fs, io::ErrorKind, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::{
    loan::ccb_asset,
    messages::{Contact, Role},
    offer::{Offer, decode_message},
};
use drex_participant::{
    API_TOKEN_FILE,
    bootstrap::CCB_USER_FAUCET,
    config::{demo_api, role_api_url},
    http::HttpClient,
    peers::{ContactFile, exchanges_messages},
};
use miden_client::rpc::NodeRpcClient;
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{AccountId, AccountType},
    asset::FungibleAsset,
    note::Note,
    utils::serde::Serializable,
};
use serde::Serialize;
use tokio::time::{interval, timeout};

use crate::{
    e2e::{Participant, Scenario},
    files::{lock_directory, save, save_enrollment, save_issuer_key},
    handoff::{
        CHAIN, CLAIM, CONTACTS, Chain, Funding, HANDOFF_TIMEOUT, ISSUER_FUNDING,
        ISSUER_REGISTRATION, IssuerRegistration, REGISTRATION, Registration, receive,
    },
    ledger::Ledger,
    reserve::read_client,
    setup::{
        FUND_BALANCE, claim_seed_notes, distribute_fees, fee_faucet, issuer_key_path,
        load_or_create_brl_faucet, mint_payment,
    },
};

const BRL_FAUCET: &str = "faucet-brl";

pub async fn run(
    rpc: &str,
    state: &Path,
    enrollments: &Path,
    funding_account: &Path,
    issuer_key: Option<&Path>,
) -> Result<()> {
    let _lock = lock_directory(state)?;
    let ledger = Ledger::connect(rpc, state).await?;
    let genesis = state.join("genesis");
    if genesis.try_exists()? {
        ensure!(
            fs::read(&genesis)? == ledger.genesis.to_bytes(),
            "bootstrap state belongs to a different chain"
        );
    } else {
        save(&genesis, &ledger.genesis.to_bytes())?;
    }

    let brl = load_or_create_brl_faucet(state, BRL_FAUCET)?;
    let brl_id = brl.account().id();
    if let Some(path) = issuer_key {
        // Hand the decryption key to the BRL issuer's own volume. No participant mounts it.
        save_issuer_key(path, &fs::read(issuer_key_path(state, BRL_FAUCET))?)?;
    }
    let chain: Chain = (ledger.genesis, brl_id);
    for role in Role::ALL {
        save_enrollment(
            &enrollments.join(role.name()).join(CHAIN),
            &chain.to_bytes(),
        )?;
    }
    let (fidc, fidc_keys) = enrolled_wallet(
        enrollments,
        ledger.genesis,
        Role::Fidc,
        AccountType::Private,
    )
    .await?;
    let (scd, scd_keys) =
        enrolled_wallet(enrollments, ledger.genesis, Role::Scd, AccountType::Private).await?;
    let (issuer_chain, owner, issuer): IssuerRegistration = receive(
        &enrollments.join(Role::Scd.name()).join(ISSUER_REGISTRATION),
        HANDOFF_TIMEOUT,
    )
    .await?;
    ensure!(
        issuer_chain == ledger.genesis && owner == scd && issuer.is_private() && issuer != scd,
        "unexpected CCB issuer registration"
    );
    let (borrower, borrower_keys) = enrolled_wallet(
        enrollments,
        ledger.genesis,
        Role::Borrower,
        AccountType::Private,
    )
    .await?;
    ensure!(
        fidc != borrower,
        "FIDC and borrower must have separate wallets"
    );
    let contacts = [fidc_keys, scd_keys, borrower_keys];
    ensure!(
        contacts.iter().enumerate().all(|(index, keys)| {
            contacts[..index]
                .iter()
                .all(|previous| keys.0 != previous.0 && keys.1 != previous.1)
        }),
        "participants must have distinct messaging keys"
    );
    let participants = [("fidc", fidc), ("scd", scd), ("borrower", borrower)];
    let contacts = Role::ALL
        .into_iter()
        .zip(participants)
        .zip(contacts)
        .map(|((role, (_, account)), keys)| {
            Ok((
                role,
                ContactFile::new(
                    role,
                    ledger.genesis,
                    account,
                    keys,
                    role_api_url(role)?,
                    (role == Role::Scd).then_some(issuer),
                ),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    for role in Role::ALL {
        let peers: Vec<_> = contacts
            .iter()
            .filter(|(peer, _)| exchanges_messages(role, *peer))
            .map(|(_, contact)| contact)
            .collect();
        save_enrollment(
            &enrollments.join(role.name()).join(CONTACTS),
            &serde_json::to_vec(&peers)?,
        )?;
    }

    let wallets = state.join("wallets");
    let distributor =
        AccountFile::read(funding_account).context("loading the USDCx distributor")?;
    let mut distributor = ledger.actor(&wallets, &distributor).await?;
    let fee_faucet = fee_faucet(&distributor.client).await?;
    let fees = distribute_fees(
        &ledger,
        state,
        &mut distributor,
        fee_faucet,
        [(BRL_FAUCET, brl_id), (CCB_USER_FAUCET, issuer)]
            .into_iter()
            .chain(participants),
    )
    .await?;
    let [brl_fee, ccb_fee, participant_fees @ ..] = fees.as_slice() else {
        unreachable!("both faucets were included in the distribution");
    };

    let brl_payment = mint_payment(
        &state.join("fidc.brl.note"),
        brl.account(),
        fidc,
        FungibleAsset::new(brl_id, FUND_BALANCE)?,
    )?;
    let mut brl_actor = ledger.actor(&wallets, &brl).await?;
    // The mint seals the note with the BRL issuer's attachment. The FIDC claims that note.
    let minted = claim_seed_notes(
        &ledger,
        "deploy-brl",
        &mut brl_actor,
        [brl_fee],
        std::slice::from_ref(&brl_payment),
    )
    .await?;
    let [brl_payment] = minted.as_slice() else {
        unreachable!("the mint creates one note");
    };

    for ((role, _), fees) in participants.into_iter().zip(participant_fees) {
        let brl = (role == "fidc").then(|| brl_payment.clone());
        let issuer = (role == "scd").then_some(issuer);
        let enrollment = enrollments.join(role);
        let funding: Funding = (fees.clone(), brl, issuer);
        save_enrollment(&enrollment.join(CLAIM), &funding.to_bytes())?;
        if issuer.is_some() {
            save_enrollment(&enrollment.join(ISSUER_FUNDING), &ccb_fee.to_bytes())?;
        }
        // Serialize the local demo's wallet proofs by waiting for the chain to record each spend.
        let extra_note = funding.1.as_ref().or(issuer.map(|_| ccb_fee));
        wait_for_funding(ledger.rpc(), &funding.0, extra_note)
            .await
            .with_context(|| format!("waiting for {role} to claim its funding"))?;
    }
    Ok(())
}

/// Public identifiers for the two issuer APIs.
pub async fn issuer_accounts(enrollments: &Path) -> Result<(Word, AccountId, AccountId)> {
    let scd = enrollments.join(Role::Scd.name());
    let (genesis, brl): Chain = receive(&scd.join(CHAIN), HANDOFF_TIMEOUT).await?;
    let (network, _, ccb): IssuerRegistration =
        receive(&scd.join(ISSUER_REGISTRATION), HANDOFF_TIMEOUT).await?;
    ensure!(
        network == genesis,
        "issuer registration belongs to a different chain"
    );
    Ok((genesis, ccb, brl))
}

#[derive(Serialize)]
pub struct DemoFixture {
    pub scenario: Scenario,
    pub accounts: [String; 3],
    pub agreements: [Vec<u8>; 3],
    pub accept_before: u32,
    pub refund_height: u32,
}

impl DemoFixture {
    /// Register each role's synthetic agreement and give the driver only the API coordinates.
    pub async fn register(self) -> Result<Scenario> {
        let scenario = self.scenario;
        let http = HttpClient::default();
        for (party, agreement) in [&scenario.fidc, &scenario.scd, &scenario.borrower]
            .into_iter()
            .zip(self.agreements)
        {
            ensure!(
                party.post(&http, "/loans", &agreement).await? == scenario.loan,
                "participant registered a different loan"
            );
        }
        Ok(scenario)
    }
}

pub async fn demo_fixture(
    rpc: &str,
    enrollments: &Path,
    borrower_amount: u64,
    accept_in: u32,
    refund_in: u32,
    pending: Option<&Path>,
) -> Result<DemoFixture> {
    const PRINCIPAL: u64 = 1_000_000_000;
    let scd_enrollment = enrollments.join(Role::Scd.name());
    let (genesis, brl): Chain = receive(&scd_enrollment.join(CHAIN), HANDOFF_TIMEOUT).await?;
    let (_, _, issuer): Funding = receive(&scd_enrollment.join(CLAIM), HANDOFF_TIMEOUT).await?;
    let issuer = issuer.context("SCD enrollment omitted the CCB issuer")?;
    let (fidc, _) = enrolled_wallet(enrollments, genesis, Role::Fidc, AccountType::Private).await?;
    let (scd, _) = enrolled_wallet(enrollments, genesis, Role::Scd, AccountType::Private).await?;
    let (borrower, _) =
        enrolled_wallet(enrollments, genesis, Role::Borrower, AccountType::Private).await?;
    let (tip, _) = read_client(rpc, genesis)
        .await?
        .get_block_header_by_number(None, false)
        .await?;
    let height = tip.block_num().as_u32();
    let offer = Offer {
        genesis,
        scd,
        borrower,
        nonce: rand::random(),
        bond: ccb_asset(issuer, b"LIFT isolated settlement demo CCB", rand::random()),
        principal: FungibleAsset::new(brl, PRINCIPAL)?,
        installment: PRINCIPAL,
        maturity_unix: tip.timestamp() + 30 * 86_400,
        accept_before: height
            .checked_add(accept_in)
            .context("acceptance height exceeds the chain range")?,
        refund_height: height
            .checked_add(refund_in)
            .context("refund height exceeds the chain range")?,
    };
    // A registration can fail after one party has saved its terms. Replay the same CCB.
    let offer = if let Some(path) = pending {
        match fs::read(path) {
            Ok(bytes) => {
                let (saved, amount): (Offer, u64) = decode_message(&bytes)?;
                ensure!(
                    saved.genesis == genesis
                        && saved.scd == scd
                        && saved.borrower == borrower
                        && saved.bond.faucet_id() == issuer
                        && saved.principal == offer.principal
                        && amount == borrower_amount,
                    "the pending demo agreement belongs to a different setup"
                );
                saved
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                save(path, &(offer, borrower_amount).to_bytes())?;
                offer
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        offer
    };
    offer.validate_terms()?;
    let borrower_offer = Offer {
        principal: FungibleAsset::new(brl, borrower_amount)?,
        ..offer
    };
    let participant = |role: Role| -> Result<Participant> {
        let name = role.name();
        let token = if demo_api() {
            None
        } else {
            let token = fs::read_to_string(enrollments.join(name).join(API_TOKEN_FILE))
                .with_context(|| format!("reading the {name} API token"))?;
            ensure!(!token.trim().is_empty(), "missing {name} API token");
            Some(token.trim().to_owned())
        };
        Ok(Participant {
            url: role_api_url(role)?,
            token,
        })
    };
    let scenario = Scenario {
        genesis: genesis.to_hex(),
        loan: offer.bond.to_id_word().to_hex(),
        fidc: participant(Role::Fidc)?,
        scd: participant(Role::Scd)?,
        borrower: participant(Role::Borrower)?,
    };
    Ok(DemoFixture {
        scenario,
        accounts: [fidc, scd, borrower].map(AccountId::to_hex),
        agreements: [
            (genesis, offer.loan_terms()).to_bytes(),
            (fidc, offer).to_bytes(),
            borrower_offer.to_bytes(),
        ],
        accept_before: offer.accept_before,
        refund_height: offer.refund_height,
    })
}

async fn enrolled_wallet(
    enrollments: &Path,
    genesis: Word,
    role: Role,
    kind: AccountType,
) -> Result<(AccountId, Contact)> {
    let role = role.name();
    let (network, id, keys): Registration =
        receive(&enrollments.join(role).join(REGISTRATION), HANDOFF_TIMEOUT).await?;
    ensure!(
        network == genesis,
        "wallet registration for {role} belongs to a different chain"
    );
    ensure!(
        id.account_type() == kind,
        "unexpected wallet type for {role}"
    );
    Ok((id, keys))
}

async fn wait_for_funding(
    rpc: &dyn NodeRpcClient,
    fees: &Note,
    extra_note: Option<&Note>,
) -> Result<()> {
    let mut nullifiers = BTreeSet::from([fees.nullifier()]);
    if let Some(note) = extra_note {
        nullifiers.insert(note.nullifier());
    }
    let fees = rpc.get_note_by_id(fees.id()).await?;
    let from = fees.inclusion_proof().location().block_num();
    timeout(HANDOFF_TIMEOUT, async {
        let mut poll = interval(Duration::from_secs(2));
        loop {
            poll.tick().await;
            let heights = rpc
                .get_nullifier_commit_heights(nullifiers.clone(), from)
                .await?;
            if heights.values().all(Option::is_some) {
                return Ok(());
            }
        }
    })
    .await?
}
