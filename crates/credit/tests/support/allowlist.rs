use anyhow::Result;
use miden_protocol::account::{Account, AccountId, StorageMapKey};
use miden_protocol::asset::TokenSymbol;
use miden_protocol::block::account_tree::AccountIdKey;
use miden_standards::account::faucets::{NonFungibleFaucet, TokenName};
use miden_standards::account::policies::{
    BurnPolicy, MintPolicy, ReceivePolicy, SendPolicy, TokenPolicyManager,
};
use miden_standards::code_builder::CodeBuilder;
use miden_standards::note::EncryptedAssetsIssuerKey;

/// [`drex_credit::faucets::create_scd_faucet`] with the protocol's allowlist as the bond's receive policy: only an
/// account the SCD has listed can add a bond to its vault. The faucet itself is exempt, so a
/// listed or delisted holder can always return a bond in a BURN note.
///
/// The send policy stays the encrypted assets policy, so the list decides who may hold a bond
/// and not who may part with one. The SCD changes the list in a transaction it signs (see
/// [`allowlist_script`]): the faucet's authority is its own signature.
///
/// The components are those of the protocol's `create_singlesig_user_non_fungible_faucet`, which
/// has no way to add the allowlist's manager, plus that manager.
pub fn create_allowlisted_scd_faucet(
    seed: [u8; 32],
    approver: miden_standards::account::auth::Approver,
    tracking_key: EncryptedAssetsIssuerKey,
    allowed: impl IntoIterator<Item = AccountId>,
) -> Result<Account> {
    use miden_protocol::account::{AccountBuilder, AccountType};
    use miden_standards::account::access::{Authority, Pausable, PausableManager};
    use miden_standards::account::auth::AuthSingleSig;
    use miden_standards::account::policies::{AllowlistManager, AllowlistStorage};
    use miden_standards::account::wallets::BasicWallet;
    use miden_standards::note::MintOnPaymentNote;

    let faucet = NonFungibleFaucet::builder()
        .name(TokenName::new("BOND")?)
        .symbol(TokenSymbol::new("BOND")?)
        .build()?;
    let policies = TokenPolicyManager::builder()
        .active_mint_policy(MintPolicy::note_script_only(
            MintOnPaymentNote::script_root(),
        ))
        .active_burn_policy(BurnPolicy::allow_all())
        .active_send_policy(SendPolicy::with_encrypted_assets(tracking_key))
        .active_receive_policy(ReceivePolicy::with_basic_allowlist(
            AllowlistStorage::with_allowed_accounts(allowed),
        ))
        .build();
    Ok(AccountBuilder::new(seed)
        .account_type(AccountType::Public)
        .with_component(AuthSingleSig::new(approver))
        .with_component(faucet)
        .with_component(BasicWallet)
        .with_component(Authority::AuthControlled)
        .with_components(policies)
        .with_component(Pausable::unpaused())
        .with_component(PausableManager)
        .with_component(AllowlistManager)
        .build()?)
}

/// The transaction script with which the faucet of [`create_allowlisted_scd_faucet`] puts
/// `account` on its allowlist, or takes it off. Only a transaction the SCD signs runs it.
pub fn allowlist_script(
    account: AccountId,
    allowed: bool,
) -> Result<miden_protocol::transaction::TransactionScript> {
    let procedure = if allowed {
        "allow_account"
    } else {
        "disallow_account"
    };
    let code = format!(
        "use miden::standards::faucets::policies::transfer::allowlist::manager

        @transaction_script
        pub proc main
            padw padw padw push.0.0
            push.{prefix} push.{suffix}
            # => [account_id_suffix, account_id_prefix, pad(14)]

            call.manager::{procedure}
            # => [pad(16)]

            dropw dropw dropw dropw
        end",
        prefix = account.prefix().as_felt(),
        suffix = account.suffix(),
    );
    Ok(CodeBuilder::default().compile_tx_script(code.as_str())?)
}

/// Whether `account` is on the allowlist of the faucet of [`create_allowlisted_scd_faucet`].
pub fn is_allowed(faucet: &Account, account: AccountId) -> Result<bool> {
    use miden_standards::account::policies::AllowlistStorage;
    let key = StorageMapKey::new(AccountIdKey::from(account).as_word());
    let entry = faucet
        .storage()
        .get_map_item(AllowlistStorage::allowed_accounts_slot(), key)?;
    Ok(entry != miden_protocol::Word::empty())
}
