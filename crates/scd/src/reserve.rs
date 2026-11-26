//! Read-only verification of a private FIDC reserve.
use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::{
    cash::check_cash_note,
    contracts::CcbContracts,
    loan::{FundOpening, LoanTerms},
};
use miden_client::rpc::{Endpoint, GrpcClient, NodeRpcClient};
use miden_protocol::{Word, account::AccountId, block::BlockNumber, note::Note};

/// A separate network client with no wallet or signing key.
pub async fn read_client(url: &str, genesis: Word) -> Result<impl NodeRpcClient> {
    let endpoint = Endpoint::try_from(url).map_err(anyhow::Error::msg)?;
    let rpc = GrpcClient::new(&endpoint, 90_000);
    rpc.set_genesis_commitment(genesis).await?;
    Ok(rpc)
}

/// Terms and network selected by the originator independently of the private handoff.
#[derive(Clone, Copy)]
pub struct ReserveVerifier<'a> {
    pub genesis: Word,
    pub contracts: &'a CcbContracts,
    pub fund: AccountId,
    pub terms: LoanTerms,
}

impl ReserveVerifier<'_> {
    pub fn check_terms(&self, reserve: &Note) -> Result<()> {
        let Self {
            contracts,
            fund,
            terms,
            ..
        } = *self;
        ensure!(
            reserve.metadata().is_private() && reserve.metadata().sender() == fund,
            "expected a private note created by the agreed FIDC"
        );
        let opening = FundOpening::from_serial(reserve.serial_num())?;
        let expected = terms.reserve_recipient(contracts, fund, &opening)?;
        ensure!(
            reserve.recipient().digest() == expected.digest(),
            "reserve script or loan terms differ"
        );
        ensure!(
            reserve.assets().as_slice() == [terms.principal.into()],
            "deposited asset or principal differs"
        );
        // The handoff is the reserve as the FIDC's transaction sealed it. Its ID covers the BRL
        // issuer's attachment, and the settlement signature binds that ID.
        check_cash_note(reserve, terms.principal.faucet_id())
    }

    /// Verify the publication, contents and availability at a fixed confirmed height.
    pub async fn verify(&self, rpc: &dyn NodeRpcClient, reserve: &Note) -> Result<BlockNumber> {
        let height = self.unspent(rpc, reserve).await?;
        ensure!(
            height.as_u32() < self.terms.refund_height,
            "reserve has expired"
        );
        Ok(height)
    }

    /// Report availability of this reserve independently of its settlement or refund window.
    pub async fn unspent(&self, rpc: &dyn NodeRpcClient, reserve: &Note) -> Result<BlockNumber> {
        let (chain, _) = rpc
            .get_block_header_by_number(Some(BlockNumber::GENESIS), false)
            .await?;
        ensure!(
            chain.commitment() == self.genesis,
            "unexpected reserve network"
        );
        self.check_terms(reserve)?;
        let published = rpc
            .get_note_by_id(reserve.id())
            .await
            .context("reserve has no confirmed inclusion")?;
        ensure!(
            published.id() == reserve.id() && published.metadata() == reserve.metadata(),
            "published reserve differs from handoff"
        );
        let proof = published.inclusion_proof();
        let location = proof.location();
        let (included, _) = rpc
            .get_block_header_by_number(Some(location.block_num()), false)
            .await?;
        proof
            .note_path()
            .verify(
                location.block_note_tree_index().into(),
                reserve.id().as_word(),
                &included.note_root(),
            )
            .context("reserve inclusion proof does not match the confirmed block")?;

        let (tip, _) = rpc.get_block_header_by_number(None, false).await?;
        let height = tip.block_num();
        ensure!(
            location.block_num() <= height,
            "reserve is ahead of the confirmed chain"
        );
        let nullifier = reserve.nullifier();
        let spent = rpc
            .sync_nullifiers(&[nullifier.prefix()], location.block_num(), height)
            .await?;
        ensure!(
            spent.iter().all(|update| update.nullifier != nullifier),
            "reserve is already spent"
        );
        Ok(height)
    }
}
