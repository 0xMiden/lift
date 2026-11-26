//! Compile the loan programs and build the SCD's issuing faucet.

use anyhow::{Context, Result, ensure};
use miden_protocol::account::component::AccountComponentMetadata;
use miden_protocol::account::{
    Account, AccountComponent, AccountId, AccountProcedureRoot, AccountType,
};
use miden_protocol::asset::{AssetId, FungibleAsset, TokenSymbol};
use miden_protocol::note::NoteScript;
use miden_standards::account::access::{AccessControl, Ownable2Step, Pausable, PausableManager};
use miden_standards::account::auth::{Approver, AuthSingleSig};
use miden_standards::account::faucets::{NonFungibleFaucet, TokenName};
use miden_standards::account::policies::{BurnPolicy, MintPolicy, TokenPolicyManager};
use miden_standards::account::wallets::BasicWallet;
use miden_standards::code_builder::CodeBuilder;

/// The debtor and SCD wallets share an approval procedure. The funding note
/// checks both approvals, and the faucet's mint policy requires that note.
pub struct CcbContracts {
    pub(crate) brl_id: AssetId,
    approval: AccountComponent,
    funding_script: NoteScript,
    mint_policy: MintPolicy,
}

impl CcbContracts {
    pub fn compile(brl_faucet: AccountId) -> Result<Self> {
        let (approval, approval_root) = component(
            "drex::approval",
            include_str!("../asm/approval.masm"),
            "approve_loan",
        )?;
        let brl_id = FungibleAsset::new(brl_faucet, 0)?.id();
        let funding = include_str!("../asm/funding.masm")
            .replace("__APPROVAL_ROOT__", &approval_root.mast_root().to_string())
            .replace("__CASH_ID__", &brl_id.to_word().to_string());
        let funding_script = CodeBuilder::default().compile_note_script(funding)?;

        let policy = include_str!("../asm/mint_policy.masm")
            .replace("__FUNDING_ROOT__", &funding_script.root().to_string());
        let (policy, root) = component("drex::mint_policy", &policy, "check_policy")?;
        Ok(Self {
            brl_id,
            approval,
            funding_script,
            mint_policy: MintPolicy::custom(root, [policy])?,
        })
    }

    pub fn brl_id(&self) -> AssetId {
        self.brl_id
    }

    pub fn approval_component(&self) -> &AccountComponent {
        &self.approval
    }

    pub fn funding_script(&self) -> &NoteScript {
        &self.funding_script
    }

    /// The fund can check that this policy is active before depositing BRL.
    pub fn mint_policy_root(&self) -> AccountProcedureRoot {
        self.mint_policy.root()
    }

    pub fn verify_issuer(&self, issuer: &Account, scd: AccountId) -> Result<()> {
        ensure!(issuer.id().is_private(), "the CCB faucet must be private");
        ensure!(
            Ownable2Step::try_from_storage(issuer.storage())?.owner() == Some(scd),
            "this SCD must own the issuing faucet"
        );
        let policy = issuer
            .storage()
            .get_item(TokenPolicyManager::active_mint_policy_slot())?;
        ensure!(
            policy == *self.mint_policy_root().mast_root(),
            "the issuing faucet must require the agreed settlement script"
        );
        Ok(())
    }

    /// Build the SCD's private CCB faucet with its own transaction signer.
    pub fn create_faucet(
        &self,
        seed: [u8; 32],
        scd: AccountId,
        approver: Approver,
    ) -> Result<Account> {
        let collection = NonFungibleFaucet::builder()
            .name(TokenName::new("CCB")?)
            .symbol(TokenSymbol::new("CCB")?)
            .build()?;
        let policies = TokenPolicyManager::builder()
            .active_mint_policy(self.mint_policy.clone())
            .active_burn_policy(BurnPolicy::allow_all())
            .build();
        Ok(Account::builder(seed)
            .account_type(AccountType::Private)
            .with_component(BasicWallet)
            .with_component(AuthSingleSig::new(approver))
            .with_component(collection)
            .with_components(AccessControl::Ownable2Step { owner: scd })
            .with_components(policies)
            .with_component(Pausable::unpaused())
            .with_component(PausableManager)
            .build()?)
    }
}

fn component(
    name: &str,
    source: &str,
    entry: &str,
) -> Result<(AccountComponent, AccountProcedureRoot)> {
    let code = CodeBuilder::default().compile_component_code(name, source)?;
    let root = code
        .get_procedure_root_by_path(format!("{name}::{entry}").as_str())
        .with_context(|| format!("missing account procedure {name}::{entry}"))?;
    Ok((
        AccountComponent::new(code, vec![], AccountComponentMetadata::new(name))?,
        root,
    ))
}
