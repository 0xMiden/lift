use super::*;
use drex_participant::dashboard as desk;
use miden_client::rpc::NodeRpcClient;

pub(super) async fn overview(
    State(scd): State<Arc<Mutex<Scd>>>,
) -> Result<desk::Overview, ApiError> {
    run_operation(scd, async |s| {
        let (tip, _) = s.rpc.get_block_header_by_number(None, false).await?;
        let height = tip.block_num().as_u32();
        let mut loans = Vec::new();
        for (fund, offer) in agreements::list::<(AccountId, Offer)>(&s.state)? {
            let (step, receipt) = s.loan_status(fund, &offer, height).await?;
            let mut row = desk::offer(&offer, step);
            row["debtor"] = offer.borrower.to_hex().into();
            row["fund"] = fund.to_hex().into();
            if let Some(receipt) = receipt {
                row["receipt"] = receipt.into();
            }
            loans.push(row);
        }
        Ok(desk::overview("scd", s.account, height, None, loans))
    })
    .await
}

impl Scd {
    async fn loan_status(
        &self,
        fund: AccountId,
        offer: &Offer,
        height: u32,
    ) -> Result<(&'static str, Option<String>)> {
        let loan = self.reserve_dir(offer.commitment());
        if loan.join("reserve-check.txt").try_exists()?
            && let Some(settlement) = self.confirmed_loan(offer, fund).await?
        {
            let complete = self
                .messenger
                .delivery_acknowledged(MessageKind::BorrowerClaim, &settlement.payment)?
                && self
                    .messenger
                    .delivery_acknowledged(MessageKind::FidcClaim, &settlement.ccb)?;
            let step = if complete { "done" } else { "deliver-claims" };
            let receipt = format!("settlement {} block {}", settlement.id, settlement.height);
            return Ok((step, Some(receipt)));
        }

        let step = if height >= offer.refund_height {
            "expired"
        } else if self.acceptances.get(offer)?.is_some() {
            "settle"
        } else if height >= offer.accept_before {
            "expired"
        } else if loan.join("scd-offer.bin").try_exists()? {
            "offer-prepared"
        } else {
            let verifier = ReserveVerifier {
                genesis: self.genesis,
                contracts: &self.contracts,
                fund,
                terms: offer.loan_terms(),
            };
            if self.find_reserve(&verifier, None)?.is_some() {
                "verify"
            } else {
                "await-reserve"
            }
        };
        Ok((step, None))
    }
}
