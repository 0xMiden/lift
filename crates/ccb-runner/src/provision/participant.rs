//! Connect participant initialization to the Compose demo's enrollment and funding files.

use std::{fs, path::Path};

use anyhow::{Result, bail, ensure};
use drex_atomic_ccb::messages::Role;
use drex_participant::{
    API_TOKEN_FILE,
    bootstrap::{issuer_dir, prepare_participant},
    load_or_create_identity,
    peers::enroll_contacts,
    wallet::claim_notes,
};
use miden_protocol::{note::Note, utils::serde::Serializable};

use crate::{
    files::{lock_directory, save_enrollment},
    handoff::{
        CHAIN, CLAIM, CONTACTS, Chain, Funding, HANDOFF_TIMEOUT, ISSUER_FUNDING,
        ISSUER_REGISTRATION, IssuerRegistration, REGISTRATION, Registration, receive,
        receive_bytes,
    },
};

pub async fn bootstrap(role: Role) -> Result<()> {
    let state = Path::new(".");
    let enrollment = Path::new("/var/lib/lift/enrollment").join(role.name());
    let _lock = lock_directory(state)?;
    let (genesis, brl_faucet): Chain = receive(&enrollment.join(CHAIN), HANDOFF_TIMEOUT).await?;
    let (mut wallet, issuer) = prepare_participant(state, role, genesis, brl_faucet).await?;
    let identity = load_or_create_identity(state)?;
    let registration: Registration = (genesis, wallet.account, identity.contact());
    save_enrollment(&enrollment.join(REGISTRATION), &registration.to_bytes())?;

    let issuer = if let Some(issuer) = issuer {
        let registration: IssuerRegistration = (genesis, wallet.account, issuer.account);
        save_enrollment(
            &enrollment.join(ISSUER_REGISTRATION),
            &registration.to_bytes(),
        )?;
        let fee: Note = receive(
            &enrollment.join(ISSUER_FUNDING),
            HANDOFF_TIMEOUT.saturating_mul(3),
        )
        .await?;
        Some((issuer, fee))
    } else {
        None
    };
    let (fees, brl, funded_issuer): Funding =
        receive(&enrollment.join(CLAIM), HANDOFF_TIMEOUT.saturating_mul(3)).await?;
    let mut notes = vec![&fees];
    match (role, &brl, funded_issuer) {
        (Role::Fidc, Some(brl), None) => {
            ensure!(
                brl.metadata().sender() == brl_faucet,
                "FIDC funding must come from the BRL faucet"
            );
            notes.push(brl);
        }
        (Role::Scd, None, Some(id))
            if issuer
                .as_ref()
                .is_some_and(|(issuer, _)| issuer.account == id) => {}
        (Role::Borrower, None, None) => {}
        _ => bail!("funding belongs to a different role"),
    }
    let (id, block) =
        claim_notes(&mut wallet, &state.join("demo-funding.transaction"), &notes).await?;
    eprintln!("claim-demo-funding  {id}  block {block}");
    if let Some((mut issuer, fee)) = issuer {
        let journal = issuer_dir(state, issuer.account).join("demo-funding.transaction");
        let (id, block) = claim_notes(&mut issuer, &journal, &[&fee]).await?;
        eprintln!("deploy-ccb-faucet  {id}  block {block}");
    }
    let contacts = receive_bytes(&enrollment.join(CONTACTS), HANDOFF_TIMEOUT).await?;
    enroll_contacts(
        state,
        role,
        genesis,
        wallet.account,
        serde_json::from_slice(&contacts)?,
    )?;
    save_enrollment(
        &enrollment.join(API_TOKEN_FILE),
        &fs::read(state.join(API_TOKEN_FILE))?,
    )?;
    Ok(())
}
