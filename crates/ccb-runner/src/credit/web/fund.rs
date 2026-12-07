//! The fund verifies a blinded offer, reserves principal, claims its bond and collects or sells it.
use super::{
    super::Net,
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::bond_terms_view,
    views::{LoanView, PartyView, SaleView},
    wallet::{Done, Wallet},
};
use anyhow::{Context, Result, bail, ensure};
use drex_credit::{
    faucets::bond_status,
    issuance::{Offer, burn_note},
    sale::BondSale,
};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::{Asset, AssetAmount},
    note::{Note, NoteDetails, NoteId},
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Sale {
    #[serde(with = "wire")]
    terms: BondSale,
    #[serde(with = "wire_opt")]
    note: Option<Note>,
    cursor: u32,
    filled: bool,
}
#[derive(Deserialize, Serialize)]
struct Repayment {
    #[serde(with = "wire")]
    sender: AccountId,
    #[serde(with = "wire")]
    id: Word,
    #[serde(with = "wire")]
    details: NoteDetails,
    #[serde(with = "wire")]
    burn_serial: Word,
}
#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: Offer,
    #[serde(with = "wire")]
    serial: Word,
    #[serde(with = "wire_opt")]
    escrow: Option<Note>,
    first: u32,
    cancelled: bool,
    reclaimed: bool,
    claimable: bool,
    issued: bool,
    holds: bool,
    #[serde(default)]
    collection_reserved: bool,
    repayment: Option<Repayment>,
    redeemed: bool,
    burned: bool,
    sale: Option<Sale>,
}
impl Loan {
    fn reserved_for_collection(&self) -> bool {
        self.collection_reserved || self.repayment.is_some()
    }
}
pub(super) struct Fund {
    pub wallet: Wallet,
    faucet: AccountId,
    loans: Vec<Loan>,
}
impl Fund {
    pub fn new(wallet: Wallet, faucet: AccountId) -> Self {
        Self {
            wallet,
            faucet,
            loans: vec![],
        }
    }
    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|l| l.terms.id == id)
            .context("unknown fund offer")
    }
    fn remember(&mut self, terms: Offer, first: u32) -> Result<&mut Loan> {
        terms.validate(self.faucet, self.wallet.stablecoin)?;
        if !self.loans.iter().any(|l| l.terms.id == terms.id) {
            self.loans.push(Loan {
                terms,
                serial: rand::random(),
                first,
                escrow: None,
                cancelled: false,
                reclaimed: false,
                claimable: false,
                issued: false,
                holds: false,
                collection_reserved: false,
                repayment: None,
                redeemed: false,
                burned: false,
                sale: None,
            });
        }
        let l = self.loan(terms.id)?;
        ensure!(l.terms == terms, "conflicting terms for a known loan");
        Ok(l)
    }
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.loans)?)
    }
    pub fn restore(&mut self, saved: serde_json::Value) -> Result<()> {
        self.loans = serde_json::from_value(saved)?;
        for l in &self.loans {
            l.terms.validate(self.faucet, self.wallet.stablecoin)?;
        }
        Ok(())
    }
    pub fn receive(&mut self, from: Role, message: Message, tip: u32) -> Result<Vec<Envelope>> {
        let me = self.wallet.id();
        let role = self.wallet.role;
        match (from, message) {
            (Role::Originator, Message::Funding { terms }) => {
                ensure!(terms.creditor_id == me, "offer names another fund");
                self.remember(terms, tip)?;
            }
            (Role::Originator, Message::Cancelled { loan }) => {
                self.loan(loan)?.cancelled = true;
            }
            (Role::Originator, Message::ReserveCollection { loan }) => {
                let l = self.loan(loan)?;
                if !l.sale.as_ref().is_some_and(|s| s.terms.seller_id == me) {
                    l.collection_reserved = true;
                    return Ok(vec![Envelope {
                        from: role,
                        to: Role::Originator,
                        message: Message::CollectionReserved { loan },
                    }]);
                }
            }
            (
                Role::Originator,
                Message::Repayment {
                    loan,
                    note,
                    burn_serial,
                },
            ) => {
                let l = self.loan(loan)?;
                l.terms.validate_repayment(&note, burn_serial)?;
                if let Some(p) = &l.repayment {
                    ensure!(p.id == note.id().as_word(), "conflicting repayment");
                }
                l.repayment = Some(Repayment {
                    sender: note.metadata().sender(),
                    id: note.id().as_word(),
                    details: note.details().clone(),
                    burn_serial,
                });
            }
            (Role::Creditor | Role::Investor, Message::SaleOffer { terms, sale, since }) => {
                ensure!(
                    sale.buyer_id == me
                        && sale.bond == terms.bond()
                        && sale.stablecoin_faucet_id == terms.cash,
                    "invalid sale offer"
                );
                let l = self.remember(terms, since.as_u32())?;
                if let Some(known) = &l.sale {
                    ensure!(
                        known.terms.sale_note()?.id() == sale.sale_note()?.id(),
                        "conflicting sale"
                    );
                } else {
                    l.sale = Some(Sale {
                        terms: sale,
                        note: None,
                        cursor: since.as_u32(),
                        filled: false,
                    });
                }
            }
            (_, Message::Payment { note }) => self.wallet.accept(note),
            (_, other) => bail!("unexpected {} from {}", other.kind(), from.name()),
        }
        Ok(vec![])
    }
    pub async fn fund_loan(&mut self, net: &mut Net, id: Word) -> Result<(Done, Vec<Envelope>)> {
        let l = self.loan(id)?;
        ensure!(
            !l.cancelled && !l.reclaimed,
            "loan has been cancelled or reclaimed"
        );
        let expected = l.terms.escrow(l.serial)?;
        let note = net
            .post_loan_note("fund-loan", id, &mut self.wallet.actor, &expected)
            .await?;
        ensure!(
            note.has_attachments(),
            "escrow missing the stablecoin attachment"
        );
        self.loan(id)?.escrow = Some(note.clone());
        Ok((
            Done::Confirmed("Principal reserved in escrow.".into()),
            vec![Envelope {
                from: self.wallet.role,
                to: Role::Originator,
                message: Message::Escrow { loan: id, note },
            }],
        ))
    }
    pub async fn reclaim(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let note = self
            .loan(id)?
            .escrow
            .clone()
            .context("escrow has not confirmed")?;
        net.take_credit_note("reclaim-escrow", id, &mut self.wallet.actor, &note, &[])
            .await?;
        self.loan(id)?.reclaimed = true;
        Ok(Done::Confirmed("Escrow reclaimed.".into()))
    }
    pub fn bond_to_claim(&self) -> Option<Word> {
        self.loans.iter().find(|l| l.claimable).map(|l| l.terms.id)
    }
    pub async fn claim_bond(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let l = self.loan(id)?;
        let note = l.terms.bond_note(l.serial);
        net.take_credit_note("claim-bond", id, &mut self.wallet.actor, &note, &[])
            .await?;
        let l = self.loan(id)?;
        l.claimable = false;
        l.holds = true;
        Ok(Done::Confirmed("Bond claimed.".into()))
    }
    pub async fn accept_repayment(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let me = self.wallet.id();
        let l = self.loan(id)?;
        let payment = l
            .repayment
            .as_ref()
            .context("SCD has not delivered a repayment")?;
        let note = net
            .private_note(NoteId::from_raw(payment.id), &payment.details)
            .await?;
        l.terms.validate_repayment(&note, payment.burn_serial)?;
        let burn = burn_note(me, l.terms.bond(), payment.burn_serial)?;
        net.take_credit_note(
            "accept-repayment",
            id,
            &mut self.wallet.actor,
            &note,
            &[burn],
        )
        .await?;
        self.loan(id)?.redeemed = true;
        Ok(Done::Confirmed(
            "Repayment collected. Bond returned for burning.".into(),
        ))
    }
    pub async fn offer_sale(
        &mut self,
        net: &mut Net,
        id: Word,
        buyer: (Role, AccountId),
        price: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        let me = self.wallet.id();
        let role = self.wallet.role;
        let l = self.loan(id)?;
        ensure!(
            !l.reserved_for_collection(),
            "The bond is reserved for repayment collection."
        );
        let terms = l.terms;
        let sale = BondSale {
            seller_id: me,
            buyer_id: buyer.1,
            bond: terms.bond(),
            stablecoin_faucet_id: terms.cash,
            price: AssetAmount::new(price)?,
            salt: miden_protocol::Hasher::hash_double_word(&[
                l.serial,
                Word::from([7u32, 0, 0, 0]),
            ]),
        };
        let note = net
            .post_loan_note("offer-sale", id, &mut self.wallet.actor, &sale.sale_note()?)
            .await?;
        let since = net
            .rpc()
            .get_note_by_id(note.id())
            .await?
            .inclusion_proof()
            .location()
            .block_num();
        let l = self.loan(id)?;
        l.holds = false;
        l.sale = Some(Sale {
            terms: sale,
            note: Some(note),
            cursor: since.as_u32(),
            filled: false,
        });
        Ok((
            Done::Confirmed("Bond offered for sale.".into()),
            vec![Envelope {
                from: role,
                to: buyer.0,
                message: Message::SaleOffer { terms, sale, since },
            }],
        ))
    }
    pub async fn buy(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let sale = self.loan(id)?.sale.as_ref().context("no sale offer")?;
        let note = sale.note.clone().context("sale note has not confirmed")?;
        let payment = sale.terms.expected_payment_note()?;
        net.take_credit_note("buy-bond", id, &mut self.wallet.actor, &note, &[payment])
            .await?;
        let l = self.loan(id)?;
        l.holds = true;
        l.sale.as_mut().context("missing sale")?.filled = true;
        Ok(Done::Confirmed("Bond purchased.".into()))
    }
    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<()> {
        let me = self.wallet.id();
        let wallet = self.wallet.actor.account().await?;
        let faucet = net.public_account(self.faucet).await?;
        for l in &mut self.loans {
            let asset = Asset::from(l.terms.bond());
            l.holds = wallet.vault().get(asset.id()) == Some(asset);
            let status = bond_status(&faucet, l.terms.bond().to_value_word())?;
            l.issued = status != "not issued";
            l.burned = status == "burned";
            if let Some(escrow) = &l.escrow {
                if !l.issued && !l.reclaimed {
                    l.reclaimed = net.credit_spender(escrow, l.first.into()).await? == Some(me);
                }
                if l.issued && !l.redeemed && !l.burned {
                    let note = l.terms.bond_note(l.serial);
                    l.claimable = !net.rpc().get_notes_by_id(&[note.id()]).await?.is_empty()
                        && net
                            .spent_at(note.nullifier(), l.first.into())
                            .await?
                            .is_none();
                }
            }
            if let Some(sale) = &mut l.sale
                && !sale.filled
                && sale.cursor <= tip
            {
                if sale.terms.seller_id == me {
                    if let Some((note, _)) = net
                        .find(
                            "seller-finds-payment-note",
                            &sale.terms.expected_payment_note()?,
                            sale.cursor,
                            tip,
                        )
                        .await?
                    {
                        sale.filled = true;
                        self.wallet.accept(note);
                    }
                } else if sale.note.is_none() {
                    sale.note = net
                        .find(
                            "buyer-finds-sale-note",
                            &sale.terms.sale_note()?,
                            sale.cursor,
                            tip,
                        )
                        .await?
                        .map(|p| p.0);
                } else if l.holds {
                    sale.filled = true;
                }
                sale.cursor = tip + 1;
            }
            if let Some(p) = &l.repayment
                && !l.redeemed
            {
                let note = net.private_note(NoteId::from_raw(p.id), &p.details).await?;
                l.redeemed = net.credit_spender(&note, l.first.into()).await? == Some(me);
            }
        }
        Ok(())
    }
    pub async fn view(&self, faucet: Option<&Account>) -> Result<PartyView> {
        let me = self.wallet.id();
        let loans = self
            .loans
            .iter()
            .map(|l| {
                let sale = l.sale.as_ref().map(|s| SaleView {
                    selling: s.terms.seller_id == me,
                    seller: s.terms.seller_id.to_hex(),
                    buyer: s.terms.buyer_id.to_hex(),
                    price: s.terms.price.as_u64(),
                    on_chain: s.note.is_some(),
                    filled: s.filled,
                });
                let sold = sale.as_ref().is_some_and(|s| s.selling && s.filled);
                let (code, status) = if sold {
                    ("sold", "Bond sold.")
                } else if l.burned {
                    ("burned", "Bond burned.")
                } else if l.redeemed {
                    ("repaid", "Repayment collected.")
                } else if l.holds && l.repayment.is_some() {
                    ("repayment-available", "Repayment ready to collect.")
                } else if l.holds {
                    ("funded", "Bond held in this wallet.")
                } else if let Some(s) = &sale {
                    if s.selling {
                        ("sale-offered", "Bond offered for sale.")
                    } else if s.on_chain {
                        ("sale-available", "Sale note confirmed. Ready to buy.")
                    } else {
                        (
                            "sale-proposed",
                            "Sale offered. Waiting for its note to confirm.",
                        )
                    }
                } else if l.claimable {
                    ("issued", "Bond ready to claim.")
                } else if l.reclaimed {
                    ("reclaimed", "Escrow reclaimed.")
                } else if l.cancelled {
                    ("cancelled", "Borrower cancelled authorization.")
                } else if l.escrow.is_some() {
                    ("reserved", "Principal reserved for issuance.")
                } else {
                    ("offered", "Loan offered for funding.")
                };
                Ok(LoanView {
                    offered: true,
                    escrowed: l.escrow.is_some() && !l.reclaimed,
                    cancelled: l.cancelled,
                    reclaimed: l.reclaimed,
                    bond_claimable: l.claimable,
                    named_creditor: l.terms.creditor_id == me,
                    issue_note_seen: l.issued,
                    funded: l.escrow.is_some(),
                    holds_bond: l.holds,
                    collection_reserved: l.reserved_for_collection(),
                    repayment_seen: l.repayment.is_some(),
                    repayment_sender: l.repayment.as_ref().map(|p| p.sender.to_hex()),
                    redeemed: l.redeemed,
                    burned: l.burned,
                    sale,
                    status_code: code,
                    status: status.into(),
                    stage: if sold {
                        "sold"
                    } else if l.burned {
                        "repaid"
                    } else if l.reclaimed {
                        "closed"
                    } else {
                        "open"
                    },
                    ..bond_terms_view(&l.terms)?
                })
            })
            .collect::<Result<_>>()?;
        self.wallet.view(faucet, loans).await
    }
}
