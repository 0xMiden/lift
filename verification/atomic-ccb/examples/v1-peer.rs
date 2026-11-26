//! Wire compatibility probe built against each revision by check-compatibility.sh.
#[allow(dead_code)]
#[path = "../tests/support/mod.rs"]
mod support;

use std::{env, fs, path::Path};

use anyhow::{Context, Result, bail, ensure};
use drex_atomic_ccb::{
    loan::{FundOpening, open_reserve, private_brl_note},
    messages::{Identity, MessageKind, Role},
    offer::{BorrowerAcceptance, Offer, SignedOffer, decode_message},
};
use miden_protocol::{Word, account::auth::PublicKey, note::Note, utils::serde::Serializable};

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let action = args.next().context("expected write or read")?;
    let directory = args.next().context("expected a fixture directory")?;
    let dir = Path::new(&directory);
    match action.as_str() {
        "write" => write(dir),
        "read" => read(dir),
        _ => bail!("expected write or read"),
    }
}

fn write(dir: &Path) -> Result<()> {
    let market = tokio::runtime::Builder::new_current_thread()
        .build()?
        .block_on(support::Market::new())?;
    let fund = market.fund.account.id();
    let loan = market.offer(fund)?;
    let offer = loan.offer;
    let signed = offer.sign(&market.scd.key, (&market.scd.account).into(), 1)?;
    let scd_key = market.scd.key.public_key();
    let signature = signed.accept(&offer, scd_key.to_commitment(), 1, &market.debtor.key)?;
    let acceptance = BorrowerAcceptance {
        signature,
        witness: (&market.debtor.account).into(),
    };
    let deposit = private_brl_note(fund, loan.reserve.digest(), offer.principal)?;
    let reserve = open_reserve(deposit, &loan.reserve)?;
    let payment = loan.terms.payment_receipt(offer.borrower, &loan.payout)?;
    let ccb = loan.terms.bond_receipt(&loan.fund_opening)?;

    let identities = Role::ALL.map(|_| Identity::generate());
    for role in Role::ALL {
        fs::write(dir.join(role.name()), identities[role as usize].to_bytes())?;
    }
    fs::write(
        dir.join("agreement"),
        (offer, scd_key, market.debtor.key.public_key()).to_bytes(),
    )?;
    for (kind, payload) in [
        (MessageKind::Reserve, reserve.to_bytes()),
        (MessageKind::Offer, signed.to_bytes()),
        (MessageKind::Acceptance, acceptance.to_bytes()),
        (
            MessageKind::BorrowerClaim,
            (offer.commitment(), payment).to_bytes(),
        ),
        (MessageKind::FidcClaim, ccb.to_bytes()),
    ] {
        let (sender, recipient) = kind.route();
        let envelope = identities[sender as usize].seal(
            offer.genesis,
            kind,
            &identities[recipient as usize].contact(),
            payload,
        )?;
        fs::write(dir.join(kind.name()), envelope)?;
    }
    Ok(())
}

fn read(dir: &Path) -> Result<()> {
    let (offer, scd_key, borrower_key): (Offer, PublicKey, PublicKey) =
        decode_message(&fs::read(dir.join("agreement"))?)?;
    let identities = Role::ALL
        .into_iter()
        .map(|role| Identity::from_bytes(&fs::read(dir.join(role.name()))?))
        .collect::<Result<Vec<_>>>()?;
    let contacts: Vec<_> = identities.iter().map(Identity::contact).collect();
    let open = |kind: MessageKind| -> Result<Vec<u8>> {
        let (_, recipient) = kind.route();
        let message = identities[recipient as usize].open(
            offer.genesis,
            recipient,
            |role| contacts.get(role as usize),
            &fs::read(dir.join(kind.name()))?,
        )?;
        ensure!(message.kind == kind, "unexpected V1 message kind");
        Ok(message.payload)
    };
    let reserve: Note = decode_message(&open(MessageKind::Reserve)?)?;
    let signed: SignedOffer = decode_message(&open(MessageKind::Offer)?)?;
    signed.verify(&offer, scd_key.to_commitment(), 1)?;
    let acceptance: BorrowerAcceptance = decode_message(&open(MessageKind::Acceptance)?)?;
    ensure!(
        acceptance.witness.id() == offer.borrower,
        "unexpected borrower"
    );
    offer.verify_acceptance(&borrower_key, acceptance.signature)?;
    let (commitment, payment): (Word, Note) = decode_message(&open(MessageKind::BorrowerClaim)?)?;
    let terms = offer.loan_terms();
    ensure!(
        commitment == offer.commitment()
            && payment == terms.payment_receipt(offer.borrower, payment.recipient())?,
        "unexpected BRL claim"
    );
    let ccb: Note = decode_message(&open(MessageKind::FidcClaim)?)?;
    ensure!(
        ccb == terms.bond_receipt(&FundOpening::from_serial(reserve.serial_num())?)?,
        "unexpected CCB claim"
    );
    Ok(())
}
