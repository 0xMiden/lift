//! The two faucets of the flow: the network faucet that issues the bond NFT and the stablecoin
//! faucet with the composed send policy.

use anyhow::{Context, Result};
use miden_protocol::account::component::AccountComponentMetadata;
use miden_protocol::account::{Account, AccountComponent, AccountId, StorageMapKey};
use miden_protocol::asset::{AssetAmount, FungibleAsset, TokenSymbol};
use miden_protocol::block::account_tree::AccountIdKey;
use miden_protocol::note::NoteScriptRoot;
use miden_standards::account::access::AccessControl;
use miden_standards::account::auth::{AuthNetworkAccount, NetworkAccount};
use miden_standards::account::faucets::{
    AssetStatus, FungibleFaucet, NonFungibleFaucet, TokenName, create_network_non_fungible_faucet,
};
use miden_standards::account::fees::{BasicConstantFeePolicy, FeePolicyManager};
use miden_standards::account::policies::{
    BasicBlocklist, BlocklistManager, BlocklistStorage, BurnPolicy, MintPolicy, ReceivePolicy,
    SendPolicy, SupplyRestrictionManager, SupplyRestrictionPolicy, SupplyRestrictionStorage,
    TokenPolicyManager,
};
use miden_standards::code_builder::CodeBuilder;
use miden_standards::note::config::{BlocklistConfigNote, SupplyRestrictionConfigNote};
use miden_standards::note::{BurnNote, EncryptedAssetsIssuerKey, MintNote};

/// The name of the component holding [`stablecoin_send_policy`].
const SEND_POLICY_COMPONENT: &str = "drex::credit::stablecoin_send_policy";

/// The name of the component holding [`bond_send_policy`].
const BOND_SEND_POLICY_COMPONENT: &str = "drex::credit::bond_send_policy";

/// The message with which the send and receive policies reject a blocked account.
pub const ERR_ACCOUNT_IS_BLOCKED: &str = "account is blocked";

/// The message with which the send policy rejects a note that would spend frozen or
/// confiscated amounts.
pub const ERR_TRANSFER_EXCEEDS_UNRESTRICTED_BALANCE: &str =
    "transfer exceeds the balance of the account that is neither frozen nor confiscated";

/// A fee policy manager that prices every note the account accepts at zero, in the chain's
/// native fee asset.
///
/// The network auth prices the notes it consumes, as does the wallet creating a network note
/// for the account, so every accepted script needs an entry.
fn zero_fee_policy(
    accepted: impl IntoIterator<Item = NoteScriptRoot>,
    fee_faucet_id: AccountId,
) -> FeePolicyManager {
    let fee_policy = AuthNetworkAccount::default_allowed_note_scripts()
        .into_iter()
        .chain(accepted)
        .fold(BasicConstantFeePolicy::new(), |fee_policy, script_root| {
            fee_policy.with_fee(script_root, AssetAmount::ZERO)
        });
    FeePolicyManager::builder()
        .active_fee_policy(fee_policy.into())
        .fee_faucet_id(fee_faucet_id)
        .build()
}

/// The SCD's public transaction account signs issuance and burns. Its bond transfers
/// carry attachments decryptable by the SCD's tracking key.
pub fn create_scd_faucet(
    seed: [u8; 32],
    approver: miden_standards::account::auth::Approver,
    tracking_key: EncryptedAssetsIssuerKey,
) -> Result<Account> {
    use miden_protocol::account::AccountType;
    use miden_standards::{
        account::{auth::AuthSingleSig, faucets::create_singlesig_user_non_fungible_faucet},
        note::MintOnPaymentNote,
    };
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
        .build();
    Ok(create_singlesig_user_non_fungible_faucet(
        seed,
        faucet,
        AuthSingleSig::new(approver),
        policies,
        AccountType::Public,
    )?)
}

/// The message with which the allowlist rejects an account that is not on it.
pub const ERR_ACCOUNT_IS_NOT_ALLOWED: &str = "account is not in the allowlist";

/// [`create_scd_faucet`] with the protocol's allowlist as the bond's receive policy: only an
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

/// A new public non-fungible network faucet controlled by `owner`, which is the only account
/// allowed to mint. Anyone can burn.
///
/// The faucet applies [`bond_send_policy`] with `originator_key`, so the originator can follow
/// the bond while it changes hands in private notes (protocol PR 4284). The faucet's own notes
/// carry no attachment, which is why only the owner may mint: the originator derives the issue
/// note from the terms.
pub fn create_nft_faucet(
    init_seed: [u8; 32],
    owner: AccountId,
    originator_key: EncryptedAssetsIssuerKey,
    fee_faucet_id: AccountId,
) -> Result<Account> {
    let faucet = NonFungibleFaucet::builder()
        .name(TokenName::new("BOND")?)
        .symbol(TokenSymbol::new("BOND")?)
        .build()?;

    let token_policy_manager = TokenPolicyManager::builder()
        .active_mint_policy(MintPolicy::owner_only())
        .active_burn_policy(BurnPolicy::allow_all())
        .active_send_policy(bond_send_policy(originator_key)?)
        .build();

    Ok(create_network_non_fungible_faucet(
        init_seed,
        faucet,
        AccessControl::Ownable2Step { owner },
        token_policy_manager,
        zero_fee_policy(
            [MintNote::script_root(), BurnNote::script_root()],
            fee_faucet_id,
        ),
    )?)
}

/// The send policy of the bond faucet, which attaches the details of every private note holding
/// a bond that an account other than the faucet creates, encrypted to `originator_key`.
///
/// This is a stand-in for protocol PR 4283, which is still open: it makes the standard
/// encrypted assets policy return no attachment for the notes the faucet creates itself, so
/// that a network faucet can mint into a private note. The revision this repository pins does
/// not have it, so the policy here does that check and then runs the pinned policy (see
/// `asm/bond_send_policy.masm`). With PR 4283 in the pin, this becomes
/// `SendPolicy::with_encrypted_assets(originator_key)`.
pub fn bond_send_policy(originator_key: EncryptedAssetsIssuerKey) -> Result<SendPolicy> {
    let code = CodeBuilder::default().compile_component_code(
        BOND_SEND_POLICY_COMPONENT,
        include_str!("../asm/bond_send_policy.masm"),
    )?;
    let component = AccountComponent::new(
        code,
        vec![],
        AccountComponentMetadata::new(BOND_SEND_POLICY_COMPONENT),
    )?;
    let root = component
        .get_procedure_root_by_path(
            format!("{BOND_SEND_POLICY_COMPONENT}::check_send_policy").as_str(),
        )
        .context("the send policy procedure should exist")?;

    // the key's component holds the storage the encrypted assets policy reads
    Ok(SendPolicy::custom(
        root,
        [component, originator_key.into()],
    )?)
}

/// Whether the faucet's storage records the bond with this commitment as burned.
pub fn is_burned(nft_faucet: &Account, bond_commitment: miden_protocol::Word) -> Result<bool> {
    Ok(
        NonFungibleFaucet::get_asset_status(nft_faucet.storage(), bond_commitment)?
            == AssetStatus::Burned,
    )
}

/// The note scripts the stablecoin faucet accepts on top of the network account defaults: the
/// issuer's MINT notes, BURN notes, and the notes with which the issuer blocks accounts and
/// restricts their amounts.
pub fn stablecoin_note_scripts() -> [NoteScriptRoot; 4] {
    [
        MintNote::script_root(),
        BurnNote::script_root(),
        BlocklistConfigNote::script_root(),
        SupplyRestrictionConfigNote::script_root(),
    ]
}

/// A new public stablecoin faucet controlled by `issuer_id`.
///
/// Only the issuer can mint, block accounts and restrict their amounts. The faucet applies
/// [`stablecoin_send_policy`] with `issuer_key`, and rejects assets received by blocked
/// accounts. Token, policies and manager components are those of the protocol's credit
/// issuance test.
///
/// The test's faucet signs its own transactions with a key. This one is a network account
/// instead. The issuer acts through notes it sends to the faucet (MINT, blocklist and supply
/// restriction notes), which are bound to the faucet by a network account target. A wallet
/// creating such a note asks the target for the note's fee through its fee manager, which only
/// the network account auth component installs, and the network executes the notes, so nobody
/// holds a faucet key. The network supplies no encryption seed, so the faucet can mint into
/// public notes only. Holders still create private notes.
pub fn create_stablecoin_faucet(
    init_seed: [u8; 32],
    issuer_id: AccountId,
    issuer_key: EncryptedAssetsIssuerKey,
    fee_faucet_id: AccountId,
) -> Result<Account> {
    let token_policy_manager = TokenPolicyManager::builder()
        .active_mint_policy(MintPolicy::owner_only())
        .active_burn_policy(BurnPolicy::allow_all())
        .active_send_policy(stablecoin_send_policy(issuer_key)?)
        .active_receive_policy(ReceivePolicy::empty_basic_blocklist())
        .build();
    let stablecoin = FungibleFaucet::builder()
        .name(TokenName::new("STABLE")?)
        .symbol(TokenSymbol::new("STBL")?)
        .decimals(6)
        .max_supply(FungibleAsset::MAX_AMOUNT)
        .build()?;

    let accepted = stablecoin_note_scripts();
    Ok(NetworkAccount::builder(
        init_seed,
        accepted.into_iter().collect(),
        zero_fee_policy(accepted, fee_faucet_id),
    )?
    .with_component(stablecoin)
    .with_components(AccessControl::Ownable2Step { owner: issuer_id })
    .with_components(token_policy_manager)
    .with_component(BlocklistManager)
    .with_component(SupplyRestrictionManager)
    .build()?)
}

/// The send policy of the stablecoin, which rejects notes created by blocked accounts and
/// notes that spend frozen or confiscated amounts, and attaches the details of private notes,
/// encrypted to `issuer_key`.
///
/// The policy composes the checks of the basic blocklist and supply restriction policies with
/// the encrypted assets policy. The encrypted assets policy runs last, so the attachment list
/// it returns is the output of the composed policy.
pub fn stablecoin_send_policy(issuer_key: EncryptedAssetsIssuerKey) -> Result<SendPolicy> {
    let code = CodeBuilder::default().compile_component_code(
        SEND_POLICY_COMPONENT,
        include_str!("../asm/stablecoin_send_policy.masm"),
    )?;
    let component = AccountComponent::new(
        code,
        vec![],
        AccountComponentMetadata::new(SEND_POLICY_COMPONENT),
    )?;
    let root = component
        .get_procedure_root_by_path(format!("{SEND_POLICY_COMPONENT}::check_send_policy").as_str())
        .context("the send policy procedure should exist")?;

    // the other components hold the storage of the composed policies
    Ok(SendPolicy::custom(
        root,
        [
            component,
            BasicBlocklist::default().into(),
            SupplyRestrictionPolicy::new(SupplyRestrictionStorage::new()).into(),
            issuer_key.into(),
        ],
    )?)
}

/// The token supply in the stablecoin faucet's storage.
pub fn token_supply(stablecoin_faucet: &Account) -> Result<AssetAmount> {
    Ok(FungibleFaucet::try_from(stablecoin_faucet.storage())?.token_supply())
}

/// The amounts of `holder_id` that are frozen and confiscated on the stablecoin faucet.
pub fn restricted_amounts(
    stablecoin_faucet: &Account,
    holder_id: AccountId,
) -> Result<(AssetAmount, AssetAmount)> {
    let key = StorageMapKey::new(AccountIdKey::from(holder_id).as_word());
    // the restricted amounts are stored as [frozen, confiscated, 0, 0]
    let restricted = stablecoin_faucet
        .storage()
        .get_map_item(SupplyRestrictionStorage::restricted_amounts_slot(), key)?;
    Ok((
        AssetAmount::try_from(restricted[0])?,
        AssetAmount::try_from(restricted[1])?,
    ))
}

/// Whether `holder_id` is on the stablecoin faucet's blocklist.
pub fn is_blocked(stablecoin_faucet: &Account, holder_id: AccountId) -> Result<bool> {
    let key = StorageMapKey::new(AccountIdKey::from(holder_id).as_word());
    // a blocked account's entry is [1, 0, 0, 0], and an unset entry is the zero word
    let entry = stablecoin_faucet
        .storage()
        .get_map_item(BlocklistStorage::blocked_accounts_slot(), key)?;
    Ok(entry != miden_protocol::Word::empty())
}

/// How the faucet's public storage records the bond with this commitment: `not issued`,
/// `issued` or `burned`.
pub fn bond_status(
    nft_faucet: &Account,
    bond_commitment: miden_protocol::Word,
) -> Result<&'static str> {
    Ok(
        match NonFungibleFaucet::get_asset_status(nft_faucet.storage(), bond_commitment)? {
            AssetStatus::NotIssued => "not issued",
            AssetStatus::Issued => "issued",
            AssetStatus::Burned => "burned",
        },
    )
}
