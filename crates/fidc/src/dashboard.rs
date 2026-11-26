use super::*;
use drex_participant::dashboard as desk;

pub(super) async fn overview(
    State(fidc): State<Arc<Mutex<Fidc>>>,
) -> Result<desk::Overview, ApiError> {
    run_operation(fidc, async |f| {
        f.wallet.client.sync_state().await?;
        let height = f.wallet.client.get_sync_height().await?.as_u32();
        let balance = f
            .wallet
            .client
            .get_account_vault(f.wallet.account)
            .await?
            .get_balance(f.contracts.brl_id())?
            .as_u64();
        let mut loans = Vec::new();
        for (_, terms) in agreements::list::<(Word, LoanTerms)>(&f.state)? {
            let (step, receipt) = f.loan_status(&terms, height).await?;
            let mut row = desk::terms(&terms, step);
            if let Some(receipt) = receipt {
                row["receipt"] = receipt.into();
            }
            loans.push(row);
        }
        Ok(desk::overview(
            "fidc",
            f.wallet.account,
            height,
            Some(balance),
            loans,
        ))
    })
    .await
}

impl Fidc {
    async fn loan_status(
        &self,
        terms: &LoanTerms,
        height: u32,
    ) -> Result<(&'static str, Option<String>)> {
        let refundable = height >= terms.refund_height;
        let unfunded = if refundable { "expired" } else { "reserve" };
        if !self
            .reserve_dir(terms.offer_commitment)
            .join("fidc-reserve.note")
            .try_exists()?
        {
            return Ok((unfunded, None));
        }

        let reserve = self.saved_reserve(terms)?;
        if let Some(note) = self.ccb_note(terms, &reserve)? {
            let receipt = desk::claim_receipt(&self.wallet, &note, "fidc-claim").await?;
            let step = if receipt.is_some() { "done" } else { "claim" };
            return Ok((step, receipt));
        }
        if let Some(receipt) = desk::claim_receipt(&self.wallet, &reserve, "refund").await? {
            return Ok(("refunded", Some(receipt)));
        }

        let rpc = self.wallet.rpc.as_ref();
        let Some(block) = funding::inclusion(rpc, reserve.id(), reserve.metadata()).await? else {
            return Ok((unfunded, None));
        };
        if !refundable {
            return Ok((
                "reserve-published",
                Some(format!("reserve {} block {block}", reserve.id())),
            ));
        }
        let nullifier = reserve.nullifier();
        let spends = rpc
            .get_nullifier_commit_heights(BTreeSet::from([nullifier]), block)
            .await?;
        let step = if spends.get(&nullifier) == Some(&None) {
            "refund"
        } else {
            "await-claim"
        };
        Ok((step, None))
    }
}
