use super::*;
use drex_participant::dashboard as desk;
use miden_protocol::asset::FungibleAsset;

pub(super) async fn overview(
    State(borrower): State<Arc<Mutex<Borrower>>>,
) -> Result<desk::Overview, ApiError> {
    run_operation(borrower, async |b| {
        let wallet = &mut b.wallet;
        wallet.client.sync_state().await?;
        let height = wallet.client.get_sync_height().await?.as_u32();
        let balance = wallet
            .client
            .get_account_vault(wallet.account)
            .await?
            .get_balance(FungibleAsset::new(b.brl, 0)?.id())?
            .as_u64();
        let mut loans = Vec::new();
        for offer in agreements::list::<Offer>(&b.state)? {
            let (step, receipt) = b.loan_status(&offer, height).await?;
            let mut row = desk::offer(&offer, step);
            row["originator"] = offer.scd.to_hex().into();
            if let Some(receipt) = receipt {
                row["receipt"] = receipt.into();
            }
            loans.push(row);
        }
        Ok(desk::overview(
            "debtor",
            b.wallet.account,
            height,
            Some(balance),
            loans,
        ))
    })
    .await
}

impl Borrower {
    async fn loan_status(
        &self,
        offer: &Offer,
        height: u32,
    ) -> Result<(&'static str, Option<String>)> {
        if let Some(note) = self.payment_note(offer)? {
            let receipt = desk::claim_receipt(&self.wallet, &note, "borrower-claim").await?;
            let step = if receipt.is_some() { "done" } else { "claim" };
            return Ok((step, receipt));
        }
        let step = if self.loan_dir(offer).join("consent.bin").try_exists()? {
            if height < offer.refund_height {
                "consent-saved"
            } else {
                "await-claim"
            }
        } else if height >= offer.accept_before {
            "expired"
        } else {
            match self.incoming_offer(offer)? {
                (Some(_), _) => "accept",
                (None, true) => "terms-differ",
                (None, false) => "await-offer",
            }
        };
        Ok((step, None))
    }
}
