//! A fund: it finances a loan by filling the issue note, holds the bond, and fills the
//! repayment note. A fund that holds a bond can also sell it to another fund, which then
//! collects the repayment.
//!
//! A fund does not know the borrower. The originator tells it of a loan only once the borrower
//! accepted, and what it tells ([`BondTerms`]) holds no account of the borrower: the fund pays
//! the principal to a note RECIPIENT, and recognizes the repayment note by what it holds and
//! asks for. What the fund keeps and shows holds no account of the borrower either. The chain
//! does: the repayment note's metadata names its sender to everyone, and the fund reads it
//! from there when it fills the note.

use anyhow::{Context, Result, bail, ensure};
use drex_credit::{faucets::bond_status, sale::BondSale, terms::BondTerms};
use miden_protocol::{
    Word,
    account::{Account, AccountId},
    asset::{Asset, AssetAmount},
    block::BlockNumber,
    note::Note,
    transaction::RawOutputNote,
};
use miden_standards::note::NetworkNoteExt;
use serde::{Deserialize, Serialize};

use super::{
    super::{Net, consume_request, non_fee_outputs, sealed_by, send_request},
    codec::{wire, wire_opt},
    messages::{Envelope, Message, Role},
    originator::bond_terms_view,
    views::{LoanView, PartyView, SaleView},
    wallet::{Done, Wallet, submit},
};

#[derive(Deserialize, Serialize)]
struct Sale {
    #[serde(with = "wire")]
    sale: BondSale,
    /// The seller sent the sale note, or the buyer saw it on-chain.
    on_chain: bool,
    /// The sale note as the chain recorded it, once the buyer found it. It holds the bond, so
    /// the bond faucet's policy sealed it with the originator's attachment, which is part of
    /// its ID.
    #[serde(with = "wire_opt", default)]
    note: Option<Note>,
    /// The buyer filled the sale note, as far as this fund has seen.
    filled: bool,
    /// The first block the fund has not searched: the seller for the payment, the buyer for
    /// the sale note.
    cursor: u32,
}

#[derive(Deserialize, Serialize)]
struct Loan {
    #[serde(with = "wire")]
    terms: BondTerms,
    /// The block from which the repayment can be on-chain.
    since: u32,
    /// The first block the fund has not searched for the repayment note.
    cursor: u32,
    issue_seen: bool,
    funded: bool,
    /// Whether the fund's own copy of its account holds the bond.
    holds: bool,
    /// The block of the repayment note, once the fund found it. The fund keeps no copy of the
    /// note: its metadata names the borrower's account. It reads the note from this block
    /// again when it fills it.
    repayment_block: Option<u32>,
    redeemed_block: Option<u32>,
    burned: bool,
    selling: Option<Sale>,
    buying: Option<Sale>,
}

pub(super) struct Fund {
    pub wallet: Wallet,
    loans: Vec<Loan>,
}

impl Fund {
    pub fn new(wallet: Wallet) -> Self {
        Self {
            wallet,
            loans: Vec::new(),
        }
    }

    /// The fund's role, for the labels of its transactions.
    fn name(&self) -> &'static str {
        self.wallet.role.name()
    }

    /// The fund as a person reads it.
    fn label(&self) -> &'static str {
        self.wallet.role.label()
    }

    fn loan(&mut self, id: Word) -> Result<&mut Loan> {
        self.loans
            .iter_mut()
            .find(|loan| loan.terms.bond_commitment == id)
            .context("the fund has no such loan")
    }

    /// What the fund has to keep across a restart, apart from its wallet's notes.
    pub fn save(&self) -> Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.loans)?)
    }

    pub fn restore(&mut self, saved: serde_json::Value) -> Result<()> {
        self.loans = serde_json::from_value(saved)?;
        Ok(())
    }

    /// `tip` is the chain tip at the time of the message, from which the fund watches.
    pub fn receive(&mut self, from: Role, message: Message, tip: u32) -> Result<()> {
        let me = self.wallet.id();
        let new = |terms, since| Loan {
            terms,
            since,
            cursor: since,
            issue_seen: false,
            funded: false,
            holds: false,
            repayment_block: None,
            redeemed_block: None,
            burned: false,
            selling: None,
            buying: None,
        };
        match (from, message) {
            (Role::Originator, Message::Funding { terms }) => {
                ensure!(terms.creditor_id == me, "the loan names another fund");
                if self.loan(terms.bond_commitment).is_err() {
                    self.loans.push(new(terms, tip));
                }
                Ok(())
            }
            (Role::Creditor | Role::Investor, Message::SaleOffer { terms, sale, since }) => {
                ensure!(
                    sale.buyer_id == me && sale.bond == terms.bond(),
                    "the offer is for another buyer or another bond"
                );
                let id = terms.bond_commitment;
                if self.loan(id).is_err() {
                    self.loans.push(new(terms, since.as_u32()));
                }
                // the sale note can be on-chain before the offer arrives
                self.loan(id)?.buying = Some(Sale {
                    sale,
                    on_chain: false,
                    note: None,
                    filled: false,
                    cursor: since.as_u32(),
                });
                Ok(())
            }
            (_, Message::Payment { note }) => {
                self.wallet.accept(note);
                Ok(())
            }
            (_, message) => bail!("a fund does not expect a {} message", message.kind()),
        }
    }

    /// Fill the issue note: the fund receives the bond and pays the principal into the private
    /// loan note, for the RECIPIENT the originator and the borrower agreed on.
    pub async fn fund_loan(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let terms = self.loan(id)?.terms;
        let issue_note = terms.issue_note()?;
        // The chain holds no details of the private note. The fund asks for the ID it derived
        // and provides its own copy of the note.
        let published = net
            .rpc()
            .get_note_by_id(issue_note.id())
            .await
            .context("the issue note is not on-chain")?;
        ensure!(
            published.metadata().is_private() && published.metadata() == issue_note.metadata(),
            "the faucet must create exactly the private issue note"
        );
        // Filling the note creates the loan note for the RECIPIENT in the issue note's
        // storage. The loan note holds the stablecoin, whose policy encrypts what the RECIPIENT
        // hashes to the issuer, so the transaction provides the recipient. The fund built it
        // from the serial number and the commitment the originator told it: the note's target
        // is behind that commitment, which the fund cannot open. Taking the bond runs the bond
        // faucet's policy, so both faucets are foreign accounts of the transaction.
        let input = net.input(&mut self.wallet.actor, &issue_note).await?;
        let request = consume_request(
            vec![input],
            std::slice::from_ref(&issue_note),
            self.wallet.id(),
            &[],
            vec![terms.loan_note_from(self.wallet.id())?],
        )?;
        let label = format!("{}-fills-issue-note", self.name());
        // the stablecoin's policy decides whether the payment leaves the account
        let filled = match submit(net, &mut self.wallet.actor, &label, request).await? {
            Ok(filled) => filled,
            Err(rejected) => return Ok(rejected),
        };
        net.verify_private_update(&self.wallet.actor, filled.block)
            .await?;
        let [loan_header] = non_fee_outputs(&filled.result)[..] else {
            bail!("filling the issue note must create exactly the loan note");
        };
        ensure!(
            loan_header.metadata().is_private()
                && loan_header.header().details_commitment() == terms.loan_details_commitment()?,
            "the loan note must be the private note for the agreed RECIPIENT"
        );
        let loan_note = loan_header.id();
        let loan = self.loan(id)?;
        loan.funded = true;
        loan.holds = true;
        Ok(Done::Confirmed(format!(
            "{} filled the issue note in block {}. It holds the bond, and private loan note \
             {loan_note} holds the principal for the RECIPIENT the originator named.",
            self.label(),
            filled.block
        )))
    }

    /// Fill the repayment note the fund found on-chain: it receives principal plus interest
    /// and sends the bond to the faucet in a public BURN note, which the network consumes.
    pub async fn accept_repayment(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let me = self.wallet.id();
        let (terms, repayment_block, redeemed) = {
            let loan = self.loan(id)?;
            (loan.terms, loan.repayment_block, loan.redeemed_block)
        };
        let burn_note = terms.burn_note_by(me)?;
        let redeemed = match redeemed {
            Some(block) => BlockNumber::from(block),
            None => {
                let block = repayment_block
                    .context("the fund has not found the repayment note on-chain")?;
                // The fund derived the note's contents. Its sender is in the note's metadata
                // on-chain, which the fund needs to consume it and does not keep.
                let (repayment, _) = net
                    .find_contents(
                        "fund-reads-repayment-note",
                        &terms.repayment_note_from(me)?,
                        block,
                        block,
                    )
                    .await?
                    .context("the repayment note is not in the block the fund found it in")?;
                // Creating the BURN network note asks the faucet for its fee, so the faucet
                // is a foreign account of this transaction.
                let input = net.input(&mut self.wallet.actor, &repayment).await?;
                let request = consume_request(
                    vec![input],
                    std::slice::from_ref(&repayment),
                    me,
                    &[terms.nft_faucet_id],
                    vec![burn_note.clone()],
                )?;
                let label = format!("{}-fills-repayment-note", self.name());
                // a blocked account is not let receive the repayment
                let redeemed = match submit(net, &mut self.wallet.actor, &label, request).await? {
                    Ok(redeemed) => redeemed,
                    Err(rejected) => return Ok(rejected),
                };
                net.verify_private_update(&self.wallet.actor, redeemed.block)
                    .await?;
                let [RawOutputNote::Full(created)] = non_fee_outputs(&redeemed.result)[..] else {
                    bail!("filling the repayment note must create exactly the full BURN note");
                };
                ensure!(
                    created == &burn_note && burn_note.is_network_note(),
                    "the BURN note differs from the terms"
                );
                let loan = self.loan(id)?;
                loan.redeemed_block = Some(redeemed.block.as_u32());
                loan.holds = false;
                redeemed.block
            }
        };
        let (_, burned_at) = net
            .network_transaction(
                "faucet-burns-bond",
                &burn_note,
                terms.nft_faucet_id,
                redeemed,
            )
            .await?;
        self.loan(id)?.burned = true;
        Ok(Done::Confirmed(format!(
            "{} filled the repayment note in block {redeemed} and holds principal plus \
             interest. The network faucet burned the bond in block {burned_at}.",
            self.label()
        )))
    }

    /// Offer the bond to another fund for `price`, in a private SWAP note, and hand the buyer
    /// what this fund knows of the loan and the details of the sale. Neither names the
    /// borrower.
    pub async fn offer_sale(
        &mut self,
        net: &mut Net,
        id: Word,
        buyer: (Role, AccountId),
        price: u64,
    ) -> Result<(Done, Vec<Envelope>)> {
        let me = self.wallet.id();
        let (terms, since) = {
            let loan = self.loan(id)?;
            ensure!(loan.selling.is_none(), "the bond is already offered");
            (loan.terms, loan.since)
        };
        let sale = BondSale {
            seller_id: me,
            buyer_id: buyer.1,
            bond: terms.bond(),
            stablecoin_faucet_id: terms.stablecoin_faucet_id,
            price: AssetAmount::new(price)?,
            salt: rand::random(),
        };
        let note = sale.sale_note()?;
        let request = send_request(std::slice::from_ref(&note), me, &[])?;
        let label = format!("{}-sends-sale-note", self.name());
        let sent = net.submit(&label, &mut self.wallet.actor, request).await?;
        net.verify_private_update(&self.wallet.actor, sent.block)
            .await?;
        // The note holds the bond, so the bond faucet's policy attached its details, encrypted
        // to the originator. The attachment is part of the note's ID.
        let note = sealed_by(&note, &sent.result)?;
        let loan = self.loan(id)?;
        loan.holds = false;
        loan.selling = Some(Sale {
            sale,
            on_chain: true,
            note: Some(note.clone()),
            filled: false,
            cursor: sent.block.as_u32(),
        });
        Ok((
            Done::Confirmed(format!(
                "{} offered the bond to {} for {price} stablecoins in private sale note {} in \
                 block {}, and sent it the amounts of the loan.",
                self.label(),
                buyer.0.label(),
                note.id(),
                sent.block
            )),
            vec![Envelope {
                from: self.wallet.role,
                to: buyer.0,
                message: Message::SaleOffer {
                    terms,
                    sale,
                    since: since.into(),
                },
            }],
        ))
    }

    /// Fill the sale note: the fund receives the bond and pays the price to the seller in a
    /// private P2ID note.
    pub async fn buy(&mut self, net: &mut Net, id: Word) -> Result<Done> {
        let buying = self
            .loan(id)?
            .buying
            .as_ref()
            .context("nobody offered this bond to the fund")?;
        let sale = buying.sale;
        // The fund derived the note from the offer and found it on-chain with the originator's
        // attachment (see `observe`), which reproduced the on-chain ID.
        let sale_note = buying
            .note
            .clone()
            .context("the fund has not found the sale note on-chain")?;
        let input = net.input(&mut self.wallet.actor, &sale_note).await?;
        let request = consume_request(
            vec![input],
            std::slice::from_ref(&sale_note),
            self.wallet.id(),
            &[],
            vec![sale.expected_payment_note()?],
        )?;
        let label = format!("{}-fills-sale-note", self.name());
        // the stablecoin's policy decides whether the payment leaves the account
        let filled = match submit(net, &mut self.wallet.actor, &label, request).await? {
            Ok(filled) => filled,
            Err(rejected) => return Ok(rejected),
        };
        net.verify_private_update(&self.wallet.actor, filled.block)
            .await?;
        let bond = Asset::from(sale.bond);
        ensure!(
            self.wallet.actor.account().await?.vault().get(bond.id()) == Some(bond),
            "the buyer must hold the bond after filling the sale note"
        );
        let loan = self.loan(id)?;
        loan.holds = true;
        if let Some(buying) = &mut loan.buying {
            buying.filled = true;
        }
        Ok(Done::Confirmed(format!(
            "{} filled the sale note in block {}. It holds the bond and paid {} stablecoins to \
             the seller in a private note.",
            self.label(),
            filled.block,
            sale.price.as_u64()
        )))
    }

    /// Look at the chain for what the fund waits for: issue notes and sale notes by the IDs
    /// it derived, and repayment and payment notes, which it recognizes by their contents.
    pub async fn observe(&mut self, net: &Net, tip: u32) -> Result<()> {
        let me = self.wallet.id();
        let account = self.wallet.actor.account().await?;
        for loan in &mut self.loans {
            let terms = loan.terms;
            loan.holds = account
                .vault()
                .get(Asset::from(terms.bond()).id())
                .is_some();
            // holding the bond shows that the fund filled the issue note, also after a restart
            loan.funded |= loan.holds && terms.creditor_id == me;
            if terms.creditor_id == me && !loan.funded && !loan.issue_seen {
                let id = terms.issue_note()?.id();
                loan.issue_seen = net.rpc().get_note_by_id(id).await.is_ok();
            }
            if let Some(buying) = &mut loan.buying
                && buying.note.is_none()
                && buying.cursor <= tip
            {
                let expected = buying.sale.sale_note()?;
                let found = net
                    .find("buyer-finds-sale-note", &expected, buying.cursor, tip)
                    .await?;
                buying.cursor = tip + 1;
                buying.note = found.map(|(note, _)| note);
                buying.on_chain = buying.note.is_some();
            }
            if let Some(selling) = &mut loan.selling
                && !selling.filled
                && selling.cursor <= tip
            {
                let expected = selling.sale.expected_payment_note()?;
                let found = net
                    .find("seller-finds-payment-note", &expected, selling.cursor, tip)
                    .await?;
                selling.cursor = tip + 1;
                if let Some((note, _)) = found {
                    selling.filled = true;
                    self.wallet.inbox.push(note);
                }
            }
            if loan.repayment_block.is_none() && loan.cursor <= tip {
                // whoever sends it: the fund knows what the note holds and asks for
                let template = terms.repayment_note_from(me)?;
                let found = net
                    .find_contents("fund-finds-repayment-note", &template, loan.cursor, tip)
                    .await?;
                loan.repayment_block = found.map(|(_, block)| block.as_u32());
                loan.cursor = tip + 1;
            }
            if loan.redeemed_block.is_some() && !loan.burned {
                let faucet = net.public_account(terms.nft_faucet_id).await?;
                loan.burned = bond_status(&faucet, terms.bond_commitment)? == "burned";
            }
        }
        Ok(())
    }

    pub async fn view(&self, faucet: Option<&Account>) -> Result<PartyView> {
        let me = self.wallet.id();
        let loans = self
            .loans
            .iter()
            .map(|loan| {
                let sale = loan.selling.as_ref().or(loan.buying.as_ref());
                let sold = loan.selling.as_ref().is_some_and(|sale| sale.filled);
                let status = if loan.burned {
                    "Repaid with interest. The bond is burned."
                } else if loan.redeemed_block.is_some() {
                    "Repaid. The BURN note is waiting for the network faucet."
                } else if sold {
                    "Sold the bond. The buyer collects the repayment."
                } else if loan.selling.is_some() {
                    "The bond is in the sale note, waiting for the buyer."
                } else if loan.holds && loan.repayment_block.is_some() {
                    "Holds the bond. The repayment note is on-chain."
                } else if loan.holds {
                    "Holds the bond. Watching the chain for the repayment note."
                } else if loan.buying.as_ref().is_some_and(|sale| sale.on_chain) {
                    "Offered this bond. The sale note is on-chain."
                } else if loan.buying.is_some() {
                    "Offered this bond. Watching the chain for the sale note."
                } else if loan.issue_seen {
                    "The issue note is on-chain. Filling it pays the principal."
                } else {
                    "Asked to finance this loan. Watching the chain for the issue note."
                };
                let stage = if loan.burned {
                    "repaid"
                } else if sold {
                    "sold"
                } else {
                    "open"
                };
                // the same order as the status
                let status_code = if loan.burned {
                    "burned"
                } else if loan.redeemed_block.is_some() {
                    "repaid"
                } else if sold {
                    "sold"
                } else if loan.selling.is_some() {
                    "sale-offered"
                } else if loan.holds && loan.repayment_block.is_some() {
                    "repayment-available"
                } else if loan.holds {
                    "funded"
                } else if loan.buying.as_ref().is_some_and(|sale| sale.on_chain) {
                    "sale-available"
                } else if loan.buying.is_some() {
                    "sale-proposed"
                } else if loan.issue_seen {
                    "issued"
                } else {
                    "proposed"
                };
                Ok(LoanView {
                    stage,
                    named_creditor: loan.terms.creditor_id == me,
                    issue_note_seen: loan.issue_seen,
                    funded: loan.funded,
                    holds_bond: loan.holds,
                    repayment_seen: loan.repayment_block.is_some(),
                    redeemed: loan.redeemed_block.is_some(),
                    burned: loan.burned,
                    sale: sale.map(|sale| SaleView {
                        price: sale.sale.price.as_u64(),
                        seller: sale.sale.seller_id.to_hex(),
                        buyer: sale.sale.buyer_id.to_hex(),
                        selling: sale.sale.seller_id == me,
                        on_chain: sale.on_chain,
                        filled: sale.filled,
                    }),
                    status: status.into(),
                    status_code,
                    ..bond_terms_view(&loan.terms)?
                })
            })
            .collect::<Result<_>>()?;
        self.wallet.view(faucet, loans).await
    }
}
