//! One role's backend: its wallet, its knowledge and its HTTP API, in a process of its own.
//!
//! The process holds only this role's keys. It learns from the other roles through signed and
//! encrypted messages ([`super::transport`]) and from the chain. A single worker owns the
//! role's SDK client: it executes the role's steps one at a time, applies incoming messages,
//! and between them syncs the client and lets the role look at the chain. Other roles run in
//! their own processes and act at the same time.
//!
//! The role checkpoints loan actions and outgoing handoffs in `role-state.json`. After a
//! restart it reconciles an interrupted loan action with the wallet journal and the chain
//! before completing the handoff. Each role's `observe` also follows confirmed spends.

use std::{
    collections::BTreeSet,
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path as UrlPath, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use drex_atomic_ccb::{cash::issuer_key_from_bytes, messages::MAX_ENVELOPE_SIZE};
use drex_participant::{ApiError, bootstrap::create_wallet, files::save, require_token};
use miden_objects::account_file::AccountFile;
use miden_protocol::{
    Word,
    account::{AccountId, AccountType},
    asset::{AssetAmount, FungibleAsset},
    note::NoteType,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
        oneshot,
    },
    time::{sleep, timeout},
};

use super::{super::record, advanced};
use super::{
    super::{Event, Net, Stablecoin, p2id},
    Action, AutoIssuance, HOLDERS, History, Outcome, Params, Request, Running, SYNC_INTERVAL,
    StateQuery, StateSnapshot,
    authority::Authority,
    borrower::Borrower,
    fund::{Fund, PoolOperation, PoolStep, Side},
    messages::{Envelope, Message, Role},
    now,
    originator::Originator,
    role_json,
    transport::Messenger,
    views::{Phase, Snapshot, SyncView},
    wallet::{Done, Wallet},
};

pub(super) const WALLET: &str = "wallet";
pub(super) const ISSUER_KEY: &str = "issuer.key";
pub(super) const NFT_FAUCET: &str = "nft-faucet.id";
/// The originator's key, which opens private notes holding a bond. Only its backend holds it.
pub(super) const BOND_KEY: &str = "bond.key";
const STATE_FILE: &str = "role-state.json";
/// How long a sender waits for this role to apply a message before it sends it again.
const APPLY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
struct SavedRole {
    party: Value,
    notes: Value,
    processed: BTreeSet<String>,
    #[serde(default)]
    pending: Option<Request>,
    #[serde(default)]
    outgoing: Vec<super::messages::Handoff>,
}

impl SavedRole {
    fn load(state: &Path) -> Result<Option<Self>> {
        let path = state.join(STATE_FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("reading the saved credit role state"),
        };
        let saved: Self =
            serde_json::from_slice(&bytes).context("reading the saved credit role state")?;
        ensure!(
            !saved.notes.is_array(),
            "The saved credit wallet requires a reset before upgrading. See State and restarts in README.md."
        );
        Ok(Some(saved))
    }
}

pub(super) enum Party {
    Originator(Originator),
    Fund(Fund),
    Borrower(Borrower),
    Authority(Authority),
    /// The holder or the recovery account: a wallet and nothing else.
    Holder(Wallet),
}

/// One role: its wallet and chain access, what it knows, and its messages.
pub(super) struct Backend {
    pub role: Role,
    pub net: Net,
    pub party: Party,
    pub messenger: Arc<Messenger>,
    state: PathBuf,
    /// An account outside the demo that an account holder can pay. It never needs to exist.
    outside: AccountId,
    /// The envelopes already applied, so that a message sent again changes nothing.
    processed: BTreeSet<String>,
    /// The role's decision and handoffs still need an atomic checkpoint.
    pending_save: bool,
    pending: Option<Request>,
    outgoing: Vec<super::messages::Handoff>,
    last: Snapshot,
}

impl Backend {
    /// Open the enrolled role in `state`, as its bootstrap left it or as it last saved itself.
    pub async fn open(state: &Path, role: Role, rpc: &str) -> Result<Self> {
        let saved = SavedRole::load(state)?;
        let messenger = Arc::new(Messenger::load(state, role)?);
        let directory = &messenger.directory;
        let file = AccountFile::read(state.join(format!("{WALLET}.mac")))
            .context("reading the role's wallet")?;
        ensure!(
            file.account().id() == directory.account(role)?,
            "the wallet is not the enrolled account"
        );
        let (net, actor) = Net::open(rpc, state, &file).await?;
        ensure!(
            net.ledger.genesis == directory.genesis,
            "the node belongs to a different chain"
        );
        let token = directory.stablecoin;
        let party = match role {
            Role::Originator => {
                let faucet = fs::read_to_string(state.join(NFT_FAUCET))
                    .context("the originator has no bond faucet")?;
                let bond_key = issuer_key_from_bytes(
                    &fs::read(state.join(BOND_KEY)).context("reading the originator's key")?,
                )?;
                let mut originator = Originator::new(
                    actor,
                    AccountId::from_hex(faucet.trim())?,
                    token,
                    bond_key,
                    directory.first_block,
                );
                let mut accounts = Vec::new();
                for known in Role::ALL {
                    accounts.push((known, directory.account(known)?));
                }
                originator.know(accounts);
                originator.know_pool(directory.pool);
                Party::Originator(originator)
            }
            Role::Creditor | Role::Investor => {
                let mut fund = Fund::new(
                    Wallet::new(role, actor, token),
                    directory.account(Role::Originator)?,
                );
                fund.pool = directory.pool;
                Party::Fund(fund)
            }
            Role::Borrower => Party::Borrower(Borrower::new(Wallet::new(role, actor, token))),
            Role::Holder | Role::Recovery => Party::Holder(Wallet::new(role, actor, token)),
            Role::Authority => {
                let secret_key = issuer_key_from_bytes(
                    &fs::read(state.join(ISSUER_KEY)).context("reading the issuer's key")?,
                )?;
                let stablecoin = Stablecoin {
                    issuer: actor,
                    faucet_id: token,
                    secret_key,
                };
                let mut authority = Authority::new(stablecoin, directory.first_block);
                authority.pool = directory.pool;
                for holder in HOLDERS {
                    authority
                        .customers
                        .push((holder, directory.account(holder)?));
                }
                Party::Authority(authority)
            }
        };
        let mut backend = Self {
            role,
            net,
            party,
            messenger,
            state: state.to_owned(),
            outside: create_wallet(rand::random(), AccountType::Private, None)?
                .account()
                .id(),
            processed: BTreeSet::new(),
            pending_save: false,
            pending: None,
            outgoing: vec![],
            last: Snapshot::default(),
        };
        if let Some(saved) = saved {
            backend.restore(saved)?;
        }
        backend.flush_outgoing()?;
        Ok(backend)
    }

    fn wallet(&mut self) -> Option<&mut Wallet> {
        match &mut self.party {
            Party::Fund(fund) => Some(&mut fund.wallet),
            Party::Borrower(borrower) => Some(&mut borrower.wallet),
            Party::Holder(wallet) => Some(wallet),
            Party::Originator(_) | Party::Authority(_) => None,
        }
    }

    /// Write what the role knows to its own volume.
    pub fn save(&mut self) -> Result<()> {
        let party = match &self.party {
            Party::Originator(originator) => originator.save()?,
            Party::Fund(fund) => fund.save()?,
            Party::Borrower(borrower) => borrower.save()?,
            Party::Authority(authority) => authority.save()?,
            Party::Holder(_) => Value::Null,
        };
        let notes = match self.wallet() {
            Some(wallet) => wallet.save()?,
            None => Value::Null,
        };
        let saved = json!({"party": party, "notes": notes, "processed": self.processed, "pending":self.pending,"outgoing":self.outgoing});
        save(&self.state.join(STATE_FILE), &serde_json::to_vec(&saved)?)?;
        self.pending_save = false;
        Ok(())
    }

    fn restore(
        &mut self,
        SavedRole {
            party,
            notes,
            processed,
            pending,
            outgoing,
        }: SavedRole,
    ) -> Result<()> {
        match &mut self.party {
            Party::Originator(originator) => originator.restore(party)?,
            Party::Fund(fund) => fund.restore(party)?,
            Party::Borrower(borrower) => borrower.restore(party)?,
            Party::Authority(authority) => authority.restore(party)?,
            Party::Holder(_) => {}
        }
        if let Some(wallet) = self.wallet() {
            wallet.restore(notes)?;
        }
        self.processed = processed;
        self.pending = pending;
        self.outgoing = outgoing;
        Ok(())
    }

    /// Seal the role's outgoing messages into its outbox, from where they are delivered.
    pub fn send(&self, outbox: &[Envelope]) -> Result<()> {
        let (_, result) = self.send_counted(outbox);
        result
    }

    /// Return how many messages were queued, even if a later enqueue failed.
    fn send_counted(&self, outbox: &[Envelope]) -> (usize, Result<()>) {
        Self::enqueue_messages(outbox, |envelope| self.messenger.enqueue(envelope))
    }

    fn enqueue_messages(
        outbox: &[Envelope],
        mut enqueue: impl FnMut(&Envelope) -> Result<()>,
    ) -> (usize, Result<()>) {
        let mut queued = 0;
        let result = outbox.iter().try_for_each(|envelope| {
            enqueue(envelope)?;
            queued += 1;
            Ok(())
        });
        (queued, result)
    }

    fn stage_handoffs(&mut self, messages: &[Envelope]) {
        self.outgoing
            .extend(messages.iter().map(super::messages::Handoff::capture));
        self.pending_save = true;
    }

    fn flush_outgoing(&mut self) -> Result<usize> {
        // A reply may authorize disclosure. Persist the role's decision and the handoff
        // together before a peer can receive it.
        if self.pending_save {
            self.save()?;
        }
        let count = self.outgoing.len();
        if count == 0 {
            return Ok(0);
        }
        for handoff in &self.outgoing {
            self.messenger.enqueue(&handoff.envelope()?)?;
        }
        self.outgoing.clear();
        self.pending_save = true;
        self.save()?;
        Ok(count)
    }

    fn journaled_collection(
        request: &Request,
        dir: &Path,
        account: AccountId,
        steps: impl Iterator<Item = PoolStep>,
    ) -> Option<PoolOperation> {
        steps.map(PoolOperation::Collect).find(|operation| {
            request.journal_exists_for(dir, account, &operation.label(request.action))
        })
    }

    async fn resolve_pool_operation(&mut self, request: &Request) -> Result<Option<PoolOperation>> {
        let Party::Fund(fund) = &mut self.party else {
            return Ok(None);
        };
        let loan = || request.loan.context("the action needs a loan");
        Ok(match request.action {
            Action::PledgeBond | Action::RedeemBond | Action::BuyFromPool => {
                let side = Side::for_send(request.action);
                let round =
                    fund.pool_send_round(loan()?, side, (request.amount, request.deadline))?;
                Some(PoolOperation::Send { round })
            }
            Action::CollectFromPool => {
                let loan = loan()?;
                // In an older checkpoint a journal can identify the submitted step even
                // when another step would come first at today's tip.
                if self.pending.is_some()
                    && let Some(operation) = Self::journaled_collection(
                        request,
                        &self.net.dir,
                        fund.wallet.id(),
                        fund.pool_steps(loan, None)?,
                    )
                {
                    return Ok(Some(operation));
                }
                let tip = self.net.tip().await?.as_u32();
                fund.pool_steps(loan, Some(tip))?
                    .next()
                    .map(PoolOperation::Collect)
            }
            _ => None,
        })
    }

    fn clear_failed_action(
        pending: &mut Option<Request>,
        dir: &Path,
        account: AccountId,
        definitive: bool,
    ) -> bool {
        if definitive
            || !pending
                .as_ref()
                .is_some_and(|request| request.journal_exists(dir, account))
        {
            *pending = None;
            return true;
        }
        false
    }

    async fn execute(&mut self, request: &Request) -> Result<(Done, usize)> {
        self.flush_outgoing()?;
        let mut request = request.clone();
        if let Some(pending) = &self.pending {
            request.pool_operation = request.pool_operation.or(pending.pool_operation);
            ensure!(
                pending == &request,
                "An interrupted action must reconcile first."
            );
        }
        if request.pool_operation.is_none() {
            request.pool_operation = self.resolve_pool_operation(&request).await?;
        }
        if request.action.on_loan() {
            self.pending = Some(request.clone());
            self.save()?;
        }
        let (done, envelopes) = match self.run(&request).await {
            Ok(result) => result,
            Err(error) => {
                let account = self.messenger.directory.account(request.actor)?;
                let definitive = matches!(
                    error.downcast_ref::<miden_client::errors::ClientError>(),
                    Some(miden_client::errors::ClientError::TransactionExecutorError(
                        _
                    ))
                );
                if Self::clear_failed_action(&mut self.pending, &self.net.dir, account, definitive)
                {
                    self.save()?;
                }
                if definitive {
                    return Ok((
                        super::wallet::rejection(&self.net, request.action.name(), account, &error),
                        0,
                    ));
                }
                return Err(error);
            }
        };
        self.pending = None;
        self.stage_handoffs(&envelopes);
        Ok((done, self.flush_outgoing()?))
    }
    /// Take one step of this role.
    async fn run(&mut self, request: &Request) -> Result<(Done, Vec<Envelope>)> {
        let Request { action, amount, .. } = *request;
        ensure!(request.actor == self.role, "another role takes this step");
        let directory = &self.messenger.directory;
        let loan = || request.loan.context("the action needs a loan");
        let target = || {
            let role = request.target.context("the action needs a target")?;
            anyhow::Ok((role, directory.account(role)?))
        };
        // an account the issuer acts on: an enrolled role's, or the lending pool
        let subject = || {
            if request.pool {
                let pool = directory.pool.context("this demo has no lending pool")?;
                return anyhow::Ok((super::views::POOL_LABEL, pool));
            }
            let (role, account) = target()?;
            Ok((role.label(), account))
        };
        let net = &mut self.net;
        if matches!(
            action,
            Action::Pay | Action::Claim | Action::AutoClaim | Action::ManualClaim
        ) {
            let (to, account) = match request.target {
                Some(role) => (Some(role), directory.account(role)?),
                None => (None, self.outside),
            };
            let wallet = match &mut self.party {
                Party::Fund(fund) => &mut fund.wallet,
                Party::Borrower(borrower) => &mut borrower.wallet,
                Party::Holder(wallet) => wallet,
                _ => bail!("the {} holds no stablecoins", self.role.name()),
            };
            return Ok(match action {
                Action::Pay => wallet.pay(net, to, account, amount).await?,
                Action::Claim => (wallet.claim(net).await?, vec![]),
                _ => (wallet.set_auto_claim(action == Action::AutoClaim), vec![]),
            });
        }
        Ok(match (&mut self.party, action) {
            (Party::Originator(originator), Action::ProposeLoan) => {
                originator.propose(directory.account(Role::Borrower)?, amount, request.percent)?
            }
            (Party::Originator(o), Action::OfferLoan) => o.offer(loan()?, target()?)?,
            (Party::Borrower(b), Action::CancelRequest) => (b.cancel(net, loan()?).await?, vec![]),
            (Party::Fund(f), Action::ReclaimEscrow) => (f.reclaim(net, loan()?).await?, vec![]),
            (Party::Fund(f), Action::ClaimBond) => {
                (f.claim_bond(net, loan()?, request).await?, vec![])
            }
            (
                Party::Originator(o),
                Action::FreezeBond | Action::UnfreezeBond | Action::SeizeBond,
            ) => o.control(net, request).await?,
            (Party::Originator(originator), Action::IssueBond) => {
                (originator.issue(net, loan()?).await?, vec![])
            }
            (Party::Borrower(borrower), Action::AcceptTerms) => {
                borrower.accept(net, loan()?).await?
            }
            (Party::Borrower(borrower), Action::TakeLoan) => {
                (borrower.take_loan(net, loan()?).await?, vec![])
            }
            (Party::Borrower(borrower), Action::Repay) => {
                borrower.repay(net, loan()?, request).await?
            }
            (Party::Borrower(borrower), Action::ReclaimRepayment) => {
                (borrower.reclaim(net, loan()?, request).await?, vec![])
            }
            (Party::Fund(fund), Action::FundLoan) => fund.fund_loan(net, loan()?).await?,
            (Party::Fund(fund), Action::AcceptRepayment) => {
                (fund.accept_repayment(net, loan()?, request).await?, vec![])
            }
            (Party::Fund(fund), Action::OfferSale) => {
                fund.offer_sale(net, loan()?, target()?, request).await?
            }
            (Party::Fund(fund), Action::BuyBond) => {
                (fund.buy(net, loan()?, request).await?, vec![])
            }
            (Party::Fund(fund), Action::PledgeBond | Action::RedeemBond | Action::BuyFromPool) => {
                let Some(PoolOperation::Send { round }) = request.pool_operation else {
                    bail!("missing lending pool submission");
                };
                let side = Side::for_send(action);
                let terms = (round, amount, request.deadline);
                fund.send_to_pool(net, loan()?, side, terms, request)
                    .await?
            }
            (Party::Fund(fund), Action::CollectFromPool) => {
                let Some(PoolOperation::Collect(step)) = request.pool_operation else {
                    bail!("Nothing from the lending pool is waiting for this fund.");
                };
                (fund.collect_from_pool(net, loan()?, step).await?, vec![])
            }
            (Party::Authority(authority), Action::Mint) => {
                authority.mint(net, target()?, amount).await?
            }
            (Party::Authority(authority), Action::Block | Action::Unblock) => {
                let blocked = action == Action::Block;
                (
                    authority.set_blocked(net, subject()?, blocked).await?,
                    vec![],
                )
            }
            (Party::Authority(authority), Action::Freeze | Action::Unfreeze) => {
                let done = authority
                    .set_frozen(net, subject()?, amount, action == Action::Freeze)
                    .await?;
                (done, vec![])
            }
            (Party::Authority(authority), Action::Confiscate) => {
                (authority.confiscate(net, subject()?, amount).await?, vec![])
            }
            (Party::Authority(authority), Action::Remint) => {
                authority.remint(net, target()?, amount).await?
            }
            (Party::Authority(authority), Action::Decrypt) => (authority.decrypt(), vec![]),
            (Party::Authority(authority), Action::StopDecrypting) => {
                (authority.stop_decrypting(), vec![])
            }
            _ => bail!(
                "the {} cannot take the step {}",
                self.role.name(),
                action.name()
            ),
        })
    }

    fn check_message(&self, from: Role, message: &Message) -> Result<()> {
        let directory = &self.messenger.directory;
        match message {
            Message::Terms { terms } => ensure!(
                terms.faucet == directory.account(Role::Originator)?
                    && terms.borrower == directory.account(Role::Borrower)?
                    && terms.cash == directory.stablecoin,
                "the terms name accounts that are not enrolled"
            ),
            Message::Funding { terms } => ensure!(
                terms.storage.faucet_id() == directory.account(Role::Originator)?
                    && terms.creditor_id == directory.account(self.role)?
                    && terms.cash == directory.stablecoin,
                "the loan names accounts that are not enrolled"
            ),
            Message::SaleOffer { terms, sale, .. } => ensure!(
                sale.seller_id == directory.account(from)?
                    && sale.stablecoin_faucet_id == directory.stablecoin
                    && terms.cash == directory.stablecoin,
                "the offer is not from the enrolled seller"
            ),
            Message::PledgeNotice { terms, .. } | Message::Replacement { terms, .. } => ensure!(
                terms.storage.faucet_id() == directory.account(Role::Originator)?
                    && terms.cash == directory.stablecoin,
                "the bond is not of the enrolled accounts"
            ),
            Message::Escrow { .. }
            | Message::Repayment { .. }
            | Message::ReserveCollection { .. }
            | Message::CollectionReserved { .. }
            | Message::Cancelled { .. }
            | Message::Acceptance { .. }
            | Message::Payment { .. } => {}
        }
        Ok(())
    }

    /// Apply an authenticated message and return what this role sends in answer.
    fn apply(
        &mut self,
        from: Role,
        message: Message,
        tip: u32,
        faucet: Option<&miden_protocol::account::Account>,
    ) -> Result<Vec<Envelope>> {
        match &mut self.party {
            Party::Originator(originator) => return originator.receive(from, message),
            Party::Fund(fund) => return fund.receive(from, message, tip, faucet),
            Party::Borrower(borrower) => borrower.receive(from, message, tip)?,
            Party::Holder(wallet) => match message {
                Message::Payment { note } => wallet.accept(note),
                other => bail!(
                    "an account holder does not expect a {} message",
                    other.kind()
                ),
            },
            Party::Authority(_) => bail!("the issuer expects no message"),
        }
        Ok(vec![])
    }

    fn transferring_bond(pending: Option<&Request>, loan: Word) -> bool {
        pending.is_some_and(|request| {
            matches!(request.action, Action::OfferSale | Action::PledgeBond)
                && request.loan == Some(loan)
        })
    }

    /// A repayment is checked against the saved CCB of its loan. While a step on that
    /// loan is still reconciling, the saved CCB can be one seizure behind the chain, so
    /// the sender tries again instead of receiving a final refusal.
    fn reconciling_loan(pending: Option<&Request>, message: &Message) -> bool {
        matches!(message, Message::Repayment { loan, .. }
            if pending.is_some_and(|request| request.loan == Some(*loan)))
    }

    async fn receive_message(
        &mut self,
        id: Word,
        from: Role,
        message: Message,
    ) -> Result<(), MessageError> {
        let id = id.to_hex();
        if !self.processed.contains(&id) {
            self.check_message(from, &message)
                .map_err(MessageError::Rejected)?;
            if let Message::ReserveCollection { loan, .. } = &message
                && Self::transferring_bond(self.pending.as_ref(), *loan)
            {
                return Err(MessageError::Retry(anyhow::anyhow!(
                    "reconciling bond transfer"
                )));
            }
            if Self::reconciling_loan(self.pending.as_ref(), &message) {
                return Err(MessageError::Retry(anyhow::anyhow!(
                    "reconciling previous transaction"
                )));
            }
            let tip = self.net.tip().await.map_err(MessageError::Retry)?.as_u32();
            let faucet = if message.needs_faucet() {
                if self.pending.is_some() {
                    return Err(MessageError::Retry(anyhow::anyhow!(
                        "reconciling previous transaction"
                    )));
                }
                let id = self
                    .messenger
                    .directory
                    .account(Role::Originator)
                    .map_err(MessageError::Rejected)?;
                Some(
                    self.net
                        .public_account(id)
                        .await
                        .map_err(MessageError::Retry)?,
                )
            } else {
                None
            };
            let outbox = if let (
                Party::Originator(originator),
                Message::CollectionReserved { loan, bond },
            ) = (&self.party, &message)
                && !originator
                    .collection_ready(&self.net, from, *loan, *bond)
                    .await
                    .map_err(MessageError::Retry)?
            {
                vec![]
            } else {
                self.apply(from, message, tip, faucet.as_ref())
                    .map_err(MessageError::Rejected)?
            };
            self.processed.insert(id);
            self.stage_handoffs(&outbox);
        }
        self.flush_outgoing().map_err(MessageError::Retry)?;
        Ok(())
    }

    /// The step this role can take from its latest observation of the chain.
    fn auto_step(&self, issuance: &mut AutoIssuance) -> Option<Request> {
        match &self.party {
            Party::Fund(fund) => {
                super::auto_step(&fund.wallet, fund.bond_to_claim()).or_else(|| {
                    fund.wallet
                        .claims_now()
                        .then(|| fund.pool_step())
                        .flatten()
                        .map(|loan| Request {
                            loan: Some(loan),
                            ..Request::new(Action::CollectFromPool, self.role)
                        })
                })
            }
            Party::Borrower(borrower) => {
                super::auto_step(&borrower.wallet, borrower.loan_to_take())
            }
            Party::Holder(wallet) => super::auto_step(wallet, None),
            Party::Originator(_) => issuance.next(&self.last),
            Party::Authority(_) => None,
        }
    }

    /// Bring the role up to date: sync its SDK client, let it look at the chain, and read its
    /// view. If that fails the role keeps its last view and shows the error.
    pub async fn refresh(&mut self) -> Snapshot {
        let role = self.role;
        let mut snapshot = std::mem::take(&mut self.last);
        snapshot.phase = Phase::Ready;
        let read: Result<SyncView> = async {
            self.flush_outgoing().context("delivering saved handoffs")?;
            // The service resumes the saved step with its own transaction receipt.
            ensure!(
                self.pending.is_none(),
                "reconciling interrupted loan action"
            );
            let tip = self.net.tip().await?.as_u32();
            let net = &self.net;
            let wallet = async |wallet: &mut Wallet| -> Result<()> {
                wallet.actor.client.sync_state().await?;
                wallet.prune(net).await
            };
            let sync = match &mut self.party {
                Party::Originator(originator) => {
                    originator.actor.client.sync_state().await?;
                    let sync = originator.observe(net, tip).await?;
                    let out = originator.settle(&mut self.net).await?;
                    let view = originator.view()?;
                    snapshot.nft_faucet = originator.nft_faucet.to_hex();
                    snapshot.authority.faucet = self.messenger.directory.stablecoin.to_hex();
                    snapshot.parties.insert(role, view);
                    if !out.is_empty() {
                        originator.enqueued(&out)?;
                        self.stage_handoffs(&out);
                        self.flush_outgoing()?;
                    }
                    sync
                }
                Party::Fund(fund) => {
                    wallet(&mut fund.wallet).await?;
                    fund.observe(net, tip).await?;
                    let faucet = net.public_account(fund.wallet.stablecoin).await.ok();
                    // The processed request survives restarts and duplicate deliveries. Save
                    // the reservation with its reply even when rendering the view fails.
                    let out = fund.reserve_collections(|loan, bond| {
                        self.processed
                            .contains(&Messenger::collection_request_id(loan, bond))
                    });
                    let view = fund.view(faucet.as_ref()).await;
                    if !out.is_empty() {
                        self.stage_handoffs(&out);
                        self.flush_outgoing()?;
                    }
                    snapshot.parties.insert(role, view?);
                    SyncView::at_block(tip)
                }
                Party::Borrower(borrower) => {
                    wallet(&mut borrower.wallet).await?;
                    borrower.observe(net, tip).await?;
                    let faucet = net.public_account(borrower.wallet.stablecoin).await.ok();
                    let view = borrower.view(faucet.as_ref()).await?;
                    snapshot.parties.insert(role, view);
                    SyncView::at_block(tip)
                }
                Party::Holder(holder) => {
                    wallet(holder).await?;
                    let faucet = net.public_account(holder.stablecoin).await.ok();
                    let view = holder.view(faucet.as_ref(), vec![]).await?;
                    snapshot.parties.insert(role, view);
                    SyncView::at_block(tip)
                }
                // The issuer reads the new blocks and decrypts nothing until it is asked to.
                Party::Authority(authority) => {
                    authority.stablecoin.issuer.client.sync_state().await?;
                    let sync = authority.observe(net, tip).await?;
                    let faucet = authority.stablecoin.faucet(net).await?;
                    snapshot.authority = authority.view(net, tip, &faucet).await?;
                    sync
                }
            };
            Ok(sync)
        }
        .await;
        snapshot.refresh_role(role, read);
        self.last = snapshot.clone();
        snapshot
    }
}

// THE SERVICE
// ================================================================================================

enum MessageError {
    Rejected(anyhow::Error),
    Retry(anyhow::Error),
}

impl MessageError {
    fn status(self, from: Role) -> StatusCode {
        let (status, error) = match self {
            Self::Rejected(error) => (StatusCode::BAD_REQUEST, error),
            Self::Retry(error) => (StatusCode::SERVICE_UNAVAILABLE, error),
        };
        eprintln!("message from the {}: {error:#}", from.name());
        status
    }
}

enum Command {
    Act(Request),
    /// An authenticated message, with the channel on which the worker says it applied it.
    Message {
        id: Word,
        from: Role,
        message: Box<Message>,
        applied: oneshot::Sender<StatusCode>,
    },
}

#[derive(Default)]
struct Inner {
    snapshot: Snapshot,
    running: Option<Running>,
    results: Vec<Outcome>,
    events: Arc<Mutex<Vec<Event>>>,
    /// The transaction records of this role's chain access.
    records: record::Log,
    /// How many steps this process has started.
    steps: u64,
}

struct Service {
    role: Role,
    inner: Mutex<Inner>,
    commands: UnboundedSender<Command>,
    messenger: Arc<Messenger>,
}

impl Service {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn work(self: Arc<Self>, mut backend: Backend, mut commands: UnboundedReceiver<Command>) {
        let mut issuance = AutoIssuance::default();
        // Incoming messages must not keep restarting the timer for a pending
        // loan. In particular a fund may still be acknowledging the old CCB.
        let mut sync = tokio::time::interval(SYNC_INTERVAL);
        sync.reset();
        loop {
            let command = tokio::select! {
                biased;
                _ = sync.tick() => {
                    let request = if let Some(pending) = &backend.pending {
                        Some(pending.clone())
                    } else {
                        let snapshot = backend.refresh().await;
                        if let Err(error) = backend.save() {
                            eprintln!("saving the role's state: {error:#}");
                        }
                        self.lock().snapshot = snapshot;
                        backend
                            .auto_step(&mut issuance)
                            .map(Request::automatic)
                            .filter(|request| self.begin_step(request))
                    };
                    if let Some(request) = request {
                        let confirmed = self.perform(&mut backend, &request).await;
                        if request.automatic && backend.pending.is_none() {
                            issuance.finished(&request, confirmed);
                            if let Some(wallet) = backend.wallet() {
                                wallet.claimed_by_itself(confirmed);
                            }
                        }
                    }
                    sync.reset();
                    continue;
                }
                command = commands.recv() => match command {
                    Some(command) => command,
                    None => return,
                },
            };
            match command {
                Command::Message {
                    id,
                    from,
                    message,
                    applied,
                } => {
                    let status = match backend.receive_message(id, from, *message).await {
                        Ok(()) => StatusCode::NO_CONTENT,
                        Err(error) => error.status(from),
                    };
                    let _ = applied.send(status);
                    let snapshot = backend.refresh().await;
                    self.lock().snapshot = snapshot;
                }
                Command::Act(request) => {
                    self.perform(&mut backend, &request).await;
                    sync.reset();
                }
            }
        }
    }

    /// Reserve a step for an automatic action or a restored request.
    fn begin_step(&self, request: &Request) -> bool {
        let mut inner = self.lock();
        if inner.running.is_some() {
            return false;
        }
        inner.steps += 1;
        inner.running = Some(Running::for_request(request, inner.steps));
        true
    }

    /// Take one step and record how it ended. Returns whether it was confirmed.
    async fn perform(&self, backend: &mut Backend, request: &Request) -> bool {
        backend.net.scope = request.action.name().to_owned();
        backend.net.records.step = self.lock().running.as_ref().map_or(0, |step| step.id);
        let (messages, done) = match backend.execute(request).await {
            Ok((done, count)) => (count, Ok(done)),
            Err(error) => (0, Err(error)),
        };
        let saved = backend.save();
        backend.net.records.step = 0;
        backend.net.scope = "sync".into();
        if let Err(error) = &done
            && backend.pending.is_some()
        {
            self.lock().snapshot.refresh_role(
                self.role,
                Err(anyhow::anyhow!(
                    "Reconciling interrupted loan action: {error:#}"
                )),
            );
            return false;
        }
        let snapshot = backend.refresh().await;
        let (outcome, mut message) = match done {
            Ok(Done::Confirmed(message)) => ("confirmed", message),
            Ok(Done::Rejected(message)) => ("rejected", message),
            Err(error) => ("failed", format!("{error:#}")),
        };
        if let Err(error) = saved {
            message.push_str(&format!(" The role's state was not saved: {error:#}"));
        }
        if outcome == "failed" {
            eprintln!("{} failed: {message}", request.action.name());
        }
        let mut inner = self.lock();
        inner.snapshot = snapshot;
        if let Some(running) = inner.running.take() {
            let (id, action, facts) = (running.id, running.action, running.facts);
            let info =
                advanced::StepInfo::finish(id, action, outcome, facts, &inner.records, messages);
            inner.results.push(Outcome {
                action: running.action,
                role: running.role,
                label: running.label,
                outcome,
                message,
                started_at: running.started_at,
                finished_at: now(),
                info,
            });
        }
        outcome == "confirmed"
    }
}

/// Serve one enrolled role until the process stops.
pub async fn serve(role: &str, rpc: &str, state: &Path, listen: SocketAddr) -> Result<()> {
    let role = Role::parse(role).with_context(|| format!("there is no role `{role}`"))?;
    let listener = TcpListener::bind(listen).await?;
    let (commands, received) = unbounded_channel();
    let state = state.to_owned();
    let rpc = rpc.to_owned();

    // The SDK's futures are not Send, so one thread opens the role and keeps working on it.
    let (opened, ready) = oneshot::channel();
    let worker_state = state.clone();
    super::spawn_wallet_worker(move || async move {
        let mut backend = match Backend::open(&worker_state, role, &rpc).await {
            Ok(backend) => backend,
            Err(error) => {
                let _ = opened.send(Err(error));
                return;
            }
        };
        let events = backend.net.events.clone();
        let records = backend.net.records.log();
        let snapshot = backend.refresh().await;
        let service = Arc::new(Service {
            role,
            inner: Mutex::new(Inner {
                snapshot,
                events,
                records,
                ..Inner::default()
            }),
            commands,
            messenger: backend.messenger.clone(),
        });
        if let Some(request) = &backend.pending {
            service.begin_step(request);
        }
        if opened.send(Ok(service.clone())).is_ok() {
            service.work(backend, received).await;
        }
    })?;
    let service = ready.await.context("the role's worker stopped")??;

    // deliver the role's own messages until each recipient acknowledges
    let messenger = service.messenger.clone();
    tokio::spawn(async move {
        loop {
            if let Err(error) = messenger.deliver_pending().await {
                eprintln!("delivering messages: {error:#}");
            }
            sleep(Duration::from_secs(2)).await;
        }
    });

    // The role's own desk presents the token. Peers present a signed envelope instead.
    let desk = Router::new()
        .route("/state", get(view))
        .route("/actions/{name}", post(act))
        .with_state(service.clone());
    let peers = Router::new()
        .route("/messages", post(receive))
        .layer(DefaultBodyLimit::max(MAX_ENVELOPE_SIZE))
        .with_state(service);
    let app = require_token(desk, &state)?.merge(peers);
    println!("the {} is ready", role.name());
    axum::serve(listener, app).await?;
    Ok(())
}

async fn view(
    State(service): State<Arc<Service>>,
    Query(query): Query<StateQuery>,
) -> Result<Json<Value>, ApiError> {
    let captured = service.capture_state(query.selection()?)?;
    Ok(Json(captured.response()))
}

impl Service {
    fn capture_state(&self, history: History) -> Result<RoleState> {
        let show_history = history.for_split(self.role)?;
        let undelivered = self.messenger.pending();
        Ok(RoleState::capture(
            &self.lock(),
            self.role,
            undelivered,
            show_history,
        ))
    }
}

struct RoleState {
    role: Role,
    undelivered: usize,
    state: StateSnapshot,
    transactions: Option<Vec<record::TxRecord>>,
}

impl RoleState {
    fn capture(inner: &Inner, role: Role, undelivered: usize, show_history: bool) -> Self {
        Self {
            role,
            undelivered,
            state: StateSnapshot::capture(
                &inner.snapshot,
                &inner.running,
                &inner.results,
                &inner.events,
            ),
            transactions: (show_history
                && (role == Role::Authority || inner.snapshot.party(role).is_some()))
            .then(|| advanced::newest(&inner.records)),
        }
    }

    fn response(self) -> Value {
        let StateSnapshot {
            snapshot,
            running,
            results,
            log,
        } = self.state;
        let role = self.role;
        let mut state = role_json(&snapshot, role, running.is_some());
        let sync = snapshot.sync.get(&role);
        if let Some(records) = self.transactions {
            let account = state["account"].as_str().unwrap_or_default();
            let shown = advanced::shown_to(role, account, records);
            advanced::attach(&mut state, shown);
        }
        json!({
            "service": "credit-role",
            "role": role,
            "phase": snapshot.phase,
            "error": Value::Null,
            "block": sync.map_or(0, |sync| sync.block),
            "running": running,
            "lastResult": results.last(),
            "results": results,
            "roles": {role.name(): state},
            "roleSync": {role.name(): sync},
            // this role's own messages that a recipient has not acknowledged yet
            "undelivered": self.undelivered,
            "log": log,
        })
    }
}

async fn act(
    State(service): State<Arc<Service>>,
    UrlPath(name): UrlPath<String>,
    Query(mut params): Query<Params>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let role = service.role;
    let action = Action::ALL
        .into_iter()
        .find(|action| action.name() == name && action.actors().contains(&role))
        .with_context(|| format!("The {} has no action `{name}`.", role.name()))?;
    // a backend acts only as its own role
    match &params.actor {
        Some(actor) if actor != role.name() => {
            return Err(anyhow::anyhow!("This is the {}'s backend.", role.name()).into());
        }
        _ => params.actor = Some(role.name().to_owned()),
    }
    let mut inner = service.lock();
    if let Some(running) = &inner.running {
        return Err(anyhow::anyhow!(
            "Another step of this role is running: {}. One step runs at a time per role.",
            running.label
        )
        .into());
    }
    let request = action
        .request(&inner.snapshot, &params)
        .map_err(anyhow::Error::msg)?
        .for_submission();
    let started = json!({
        "started": action.name(),
        "actor": role.name(),
        "target": match request.pool {
            true => Some(super::views::POOL),
            false => request.target.map(Role::name),
        },
        "loan": request.loan.map(|loan| loan.to_hex()),
        "amount": request.amount,
    });
    let running = Running::for_request(&request, inner.steps + 1);
    service
        .commands
        .send(Command::Act(request))
        .ok()
        .context("the worker stopped")?;
    inner.steps += 1;
    inner.running = Some(running);
    Ok((StatusCode::ACCEPTED, Json(started)))
}

/// Accept a peer's envelope: open and authenticate it, then wait until the worker applied it.
async fn receive(State(service): State<Arc<Service>>, envelope: Bytes) -> StatusCode {
    let (id, from, message) = match service.messenger.open(&envelope) {
        Ok(opened) => opened,
        Err(error) => {
            eprintln!("rejected an envelope: {error:#}");
            return StatusCode::BAD_REQUEST;
        }
    };
    if let Err(error) = service.messenger.archive_received(id, &message) {
        return MessageError::Retry(error).status(from);
    }
    let (applied, done) = oneshot::channel();
    let command = Command::Message {
        id,
        from,
        message: Box::new(message),
        applied,
    };
    if service.commands.send(command).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    match timeout(APPLY_TIMEOUT, done).await {
        Ok(Ok(status)) => status,
        // The worker is in a step. The sender keeps the message and sends it again.
        Ok(Err(_)) | Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// Show that the peers authenticate their messages and that a fund and the borrower have no
/// direct channel, from this role's own backend with its own keys and contacts.
///
/// A role that may not tell a fund of a loan seals such a message for the first fund, once
/// under its own role and once claiming to be the originator. The fund must reject both.
///
/// A fund must hold no contact of the borrower and the borrower none of a fund, and each must
/// refuse to seal a payment for the other. A role that holds both contacts, such as the account
/// holder, seals a payment as the fund for the borrower and as the borrower for the fund. Each
/// must reject it: no payment passes between the two, whoever signed it.
pub async fn check_forgery(role: &str, state: &Path) -> Result<()> {
    let role = Role::parse(role).with_context(|| format!("there is no role `{role}`"))?;
    let messenger = Messenger::load(state, role)?;
    let directory = &messenger.directory;
    let own = directory.account(role)?;
    let rejected = async |claimed: Role, to: Role, message: &Message| -> Result<()> {
        let envelope = messenger.seal_as(claimed, to, message)?;
        let status = messenger.post(to, envelope).await?;
        ensure!(
            status == StatusCode::BAD_REQUEST,
            "the {} answered {status} to a {} message that the {} sealed as the {}",
            to.name(),
            message.kind(),
            role.name(),
            claimed.name()
        );
        println!(
            "the {} rejected a {} message that the {} sealed as the {}",
            to.name(),
            message.kind(),
            role.name(),
            claimed.name()
        );
        Ok(())
    };

    if role.knows(Role::Creditor) && role != Role::Creditor {
        // the accounts only have to be enrolled ones: the fund rejects the envelope unopened
        let terms = drex_credit::issuance::Proposal {
            id: rand::random(),
            faucet: directory.account(Role::Originator)?,
            cash: directory.stablecoin,
            borrower: own,
            principal: AssetAmount::new(1)?,
            interest_percent: 0,
            salt: rand::random(),
            private_seed: rand::random(),
        };
        let funding = Message::Funding {
            terms: terms.offer(
                directory.account(Role::Creditor)?,
                &terms.mint_request(Word::from([1u32, 3, 2, 5]))?,
            )?,
        };
        ensure!(
            !Message::allowed(funding.kind(), role, Role::Creditor),
            "the {} may tell a fund of a loan, so this check proves nothing",
            role.name()
        );
        rejected(role, Role::Creditor, &funding).await?;
        rejected(Role::Originator, Role::Creditor, &funding).await?;
    }

    // a note that is never sent: the recipient rejects the envelope by its sender and kind
    let payment = |sender: AccountId, target: AccountId| -> Result<Message> {
        let asset = FungibleAsset::new(directory.stablecoin, 1)?;
        Ok(Message::Payment {
            note: p2id(sender, target, asset, NoteType::Private)?,
        })
    };
    let strangers: Vec<Role> = Role::ALL
        .into_iter()
        .filter(|other| !role.knows(*other))
        .collect();
    for other in &strangers {
        ensure!(
            directory.peer(*other).is_err(),
            "the {} holds a contact of the {}",
            role.name(),
            other.name()
        );
        // without the contact there is no account to pay: the role's own stands in
        let refused = messenger.enqueue(&Envelope {
            from: role,
            to: *other,
            message: payment(own, own)?,
        });
        ensure!(
            refused.is_err() && messenger.pending() == 0,
            "the {} sealed a payment for the {}",
            role.name(),
            other.name()
        );
        println!(
            "the {} holds no contact of the {} and refuses to seal a payment for it",
            role.name(),
            other.name()
        );
    }
    if strangers.is_empty() && !matches!(role, Role::Creditor | Role::Borrower) {
        let (fund, borrower) = (
            directory.account(Role::Creditor)?,
            directory.account(Role::Borrower)?,
        );
        rejected(Role::Creditor, Role::Borrower, &payment(fund, borrower)?).await?;
        rejected(Role::Borrower, Role::Creditor, &payment(borrower, fund)?).await?;
    }
    Ok(())
}

/// Call this role's own API from inside its container, with its own token, and print the
/// answer. For the operator's scripts: no other container holds the token.
pub async fn call(state: &Path, method: &str, path: &str) -> Result<()> {
    let token = fs::read_to_string(state.join(drex_participant::API_TOKEN_FILE))?;
    let request = axum::http::Request::builder()
        .method(method)
        .uri(format!("http://127.0.0.1:57331{path}"))
        .header("authorization", format!("Bearer {}", token.trim()))
        .body(Bytes::new())?;
    // A role's state holds its transaction records and every step so far, which is more than
    // the client reads from a peer by default.
    const MAX_ANSWER: usize = 8 * 1024 * 1024;
    let (status, body) = drex_participant::http::HttpClient::default()
        .send_limited(request, Duration::from_secs(20), MAX_ANSWER)
        .await?;
    println!("{}", String::from_utf8_lossy(&body));
    ensure!(status.is_success(), "the API answered {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::transport::tests::enrolled;
    use super::*;

    fn role_response(inner: &Inner, role: Role, undelivered: usize) -> Value {
        RoleState::capture(inner, role, undelivered, true).response()
    }

    #[tokio::test]
    async fn split_state_selects_only_its_own_history() -> Result<()> {
        use super::super::super::record::tests::sample;
        use axum::response::IntoResponse;

        let work = tempfile::tempdir()?;
        let role = Role::Creditor;
        let messenger = Arc::new(enrolled(work.path())?.remove(role as usize));
        let mut inner = Inner::default();
        inner.snapshot.phase = Phase::Ready;
        inner.snapshot.parties.entry(role).or_default().account = "0xfund".into();
        let mut first = sample(3, "own", "0xfund");
        first.inputs[0].sender = Some("0xborrower".into());
        inner.records.push(first);
        inner.records.push(sample(3, "network", "0xfaucet"));
        inner.results.push(Outcome {
            action: "pay",
            role: role.name(),
            label: "Pay",
            outcome: "confirmed",
            message: "Paid".into(),
            started_at: 1,
            finished_at: 2,
            info: advanced::StepInfo::finish(3, "pay", "confirmed", json!({}), &inner.records, 0),
        });
        let (commands, _) = unbounded_channel();
        let service = Arc::new(Service {
            role,
            inner: Mutex::new(inner),
            commands,
            messenger,
        });
        let captured = service.capture_state(History::Role(role))?;
        let own = {
            let guard = service.inner.try_lock().unwrap();
            let response = captured.response();
            drop(guard);
            response
        };
        let read = |url: &str| {
            let uri = url.parse().unwrap();
            view(State(service.clone()), Query::try_from_uri(&uri).unwrap())
        };
        let bare = match read("/state").await {
            Ok(Json(state)) => state,
            Err(error) => bail!("bare state failed: {}", error.into_response().status()),
        };
        assert_eq!(bare, own);
        let cards = own["roles"]["creditor"]["transactions"].as_array().unwrap();
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0]["kind"], "network");
        assert_eq!(cards[1]["kind"], "own");
        assert_eq!(cards[1]["inputs"][0]["sender"], Value::Null);
        assert_eq!(cards[1]["outputs"][0]["sender"], "0xfund");
        assert_eq!(own["results"][0]["shape"]["transactions"], 2);

        let skipped = service.capture_state(History::None)?;
        assert!(skipped.transactions.is_none());
        let mut expected = own.clone();
        expected["roles"]["creditor"]
            .as_object_mut()
            .unwrap()
            .remove("transactions");
        assert_eq!(skipped.response(), expected);
        for (url, expected) in [
            ("/state?history=creditor", own),
            ("/state?history=none", expected),
        ] {
            match read(url).await {
                Ok(Json(state)) => assert_eq!(state, expected),
                Err(error) => bail!("{url} failed: {}", error.into_response().status()),
            }
        }
        for selection in ["borrower", "network", "holder-recovery", "fund"] {
            let response = read(&format!("/state?history={selection}"))
                .await
                .into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{selection}");
        }
        Ok(())
    }

    #[test]
    fn sync_status_is_available_on_the_split_desk_before_its_first_wallet() {
        let role = Role::Creditor;
        let mut inner = Inner::default();
        inner.snapshot.phase = Phase::Ready;
        inner
            .snapshot
            .refresh_role(role, Err(anyhow::anyhow!("Wallet unavailable")));
        let first = role_response(&inner, role, 0);
        assert_eq!(first["roles"]["creditor"], Value::Null);
        assert_eq!(
            first["roleSync"],
            json!({"creditor": {"block": 0, "observed": false, "error": "Wallet unavailable"}})
        );
        assert_eq!(first["block"], 0);

        inner.snapshot.parties.entry(role).or_default().balance = Some(7);
        inner
            .snapshot
            .refresh_role(role, Ok(SyncView::at_block(19)));
        let recovered = role_response(&inner, role, 0);
        assert_eq!(recovered["block"], 19);
        assert_eq!(recovered["roles"]["creditor"]["balance"], 7);
        assert_eq!(
            recovered["roleSync"]["creditor"],
            json!({"block": 19, "observed": true, "error": null})
        );
    }

    #[test]
    fn sync_split_scanners_keep_progress_separate_from_failures() -> Result<()> {
        use super::super::codec::{from_hex, to_hex};
        use drex_credit::tracker::Tracker;
        use miden_protocol::testing::account_id::ACCOUNT_ID_FEE_FAUCET;

        let faucet = AccountId::try_from(ACCOUNT_ID_FEE_FAUCET)?;
        for role in [Role::Originator, Role::Authority] {
            let mut inner = Inner::default();
            inner.snapshot.phase = Phase::Ready;
            let publish = |inner: &mut Inner, read: Result<SyncView>, expected: Value| {
                if role == Role::Originator && read.is_ok() {
                    inner.snapshot.parties.entry(role).or_default();
                }
                inner.snapshot.refresh_role(role, read);
                let state = role_response(inner, role, 0);
                assert_eq!(state["roleSync"][role.name()], expected);
                if role == Role::Originator && expected["target"].is_null() {
                    assert_eq!(state["roles"][role.name()], Value::Null);
                } else {
                    assert_eq!(state["roles"][role.name()]["sync"], expected);
                }
                assert_eq!(state["block"], expected["block"]);
            };
            let fail = || Err(anyhow::anyhow!("scan failed"));
            publish(
                &mut inner,
                fail(),
                json!({"block": 0, "observed": false, "error": "scan failed"}),
            );
            publish(
                &mut inner,
                Ok(SyncView::scanned(0, 1, 0)),
                json!({"block": 0, "observed": true, "target": 0, "error": null}),
            );
            publish(
                &mut inner,
                Ok(SyncView::scanned(1, 1001, 3030)),
                json!({"block": 1000, "observed": true, "target": 3030, "error": null}),
            );
            publish(
                &mut inner,
                fail(),
                json!({"block": 1000, "observed": true, "target": 3030, "error": "scan failed"}),
            );

            // A restored cursor can already cover the target without reading another block.
            let restored: Tracker = from_hex(&to_hex(&Tracker::new(faucet, 3031)))?;
            let next = if role == Role::Authority {
                Authority::scan_cursor(1001, Some(&restored))
            } else {
                restored.next_block()
            };
            publish(
                &mut inner,
                Ok(SyncView::scanned(1, next, 3030)),
                json!({"block": 3030, "observed": true, "target": 3030, "error": null}),
            );
            publish(
                &mut inner,
                fail(),
                json!({"block": 3030, "observed": true, "target": 3030, "error": "scan failed"}),
            );

            // Opening decryption starts the active cursor over, even with a complete count.
            if role == Role::Authority {
                let ledger = Tracker::new(faucet, 1);
                let next = Authority::scan_cursor(3031, Some(&ledger));
                publish(
                    &mut inner,
                    Ok(SyncView::scanned(1, next, 3030)),
                    json!({"block": 0, "observed": false, "target": 3030, "error": null}),
                );
            }
        }
        Ok(())
    }

    #[test]
    fn split_step_counts_only_the_successfully_queued_prefix() {
        let outbox: Vec<_> = (0..3u32)
            .map(|index| Envelope {
                from: Role::Borrower,
                to: Role::Originator,
                message: Message::Acceptance {
                    loan: Word::from([index, 0, 0, 0]),
                    note: super::super::messages::test_proposal()
                        .mint_request(Word::from([1u32, 3, 2, 5]))
                        .unwrap(),
                },
            })
            .collect();

        for successful in [0, 1, outbox.len()] {
            let mut attempts = 0;
            let (queued, result) = Backend::enqueue_messages(&outbox, |_| {
                attempts += 1;
                ensure!(attempts <= successful, "outbox write failed");
                Ok(())
            });
            let failed = successful < outbox.len();
            assert_eq!(attempts, successful + usize::from(failed));
            assert_eq!(result.is_err(), failed);
            assert_eq!(queued, successful);

            let outcome = if failed { "failed" } else { "confirmed" };
            let info = advanced::StepInfo::finish(
                1,
                "accept-terms",
                outcome,
                json!({}),
                &record::Log::default(),
                queued,
            );
            assert_eq!(info.shape.messages, successful);
        }
    }

    #[tokio::test]
    async fn a_legacy_empty_wallet_inbox_reports_the_upgrade_requirement() -> Result<()> {
        let work = tempfile::tempdir()?;
        fs::write(
            work.path().join(STATE_FILE),
            br#"{"party":null,"notes":[],"processed":[]}"#,
        )?;

        let Err(error) = Backend::open(work.path(), Role::Holder, "http://127.0.0.1:1").await
        else {
            bail!("the legacy wallet was opened");
        };
        assert!(format!("{error:#}").contains("reset"), "{error:#}");
        Ok(())
    }

    fn restart_with_pending(dir: &Path, request: &Request) -> Result<Request> {
        let saved = json!({"party": null, "notes": null, "processed": [], "pending": request});
        fs::write(dir.join(STATE_FILE), serde_json::to_vec(&saved)?)?;
        SavedRole::load(dir)?
            .and_then(|saved| saved.pending)
            .context("missing pending request after restart")
    }

    fn write_journal(dir: &Path, account: AccountId, loan: Word, label: &str) -> Result<()> {
        let path = dir.join(format!(
            "{}-{}-{label}.transaction",
            account.to_hex(),
            loan.to_hex()
        ));
        Ok(fs::write(path, [])?)
    }

    #[test]
    fn restored_controls_keep_their_decision_and_private_delivery_out_of_the_receipt() -> Result<()>
    {
        let work = tempfile::tempdir()?;
        let dir = work.path();
        let terms = super::super::messages::test_proposal();
        let order = Request {
            loan: Some(terms.id),
            round: 4,
            target: Some(Role::Investor),
            ..Request::new(Action::SeizeBond, Role::Originator)
        }
        .for_submission();
        write_journal(dir, terms.faucet, terms.id, "seize-bond-2")?;
        let restored = restart_with_pending(dir, &order)?;
        assert_eq!(restored, order);
        assert!(restored.seizure_seed.is_some());
        assert!(!restored.journal_exists(dir, terms.faucet));
        write_journal(dir, terms.faucet, terms.id, "seize-bond-4")?;
        assert!(restored.journal_exists(dir, terms.faucet));
        let step = Running::for_request(&restored, 7);
        assert_eq!(step.action, "seize-bond");
        assert_eq!(step.role, "originator");
        assert!(!step.automatic);
        assert_eq!(
            step.facts,
            json!({
                "actor": "originator", "target": "investor", "loan": terms.id.to_hex()
            })
        );

        let issue = Request {
            loan: Some(terms.id),
            ..Request::new(Action::IssueBond, Role::Originator).automatic()
        };
        let restored = restart_with_pending(dir, &issue)?;
        let step = Running::for_request(&restored, 8);
        assert_eq!(step.label, "Issue (automatic)");
        assert_eq!(step.facts["automatic"], true);
        assert_eq!(step.facts["loan"], terms.id.to_hex());
        Ok(())
    }

    #[test]
    fn an_interrupted_pledge_uses_only_its_own_rounds_journal() -> Result<()> {
        let work = tempfile::tempdir()?;
        let dir = work.path();
        let account = super::super::messages::test_proposal().borrower;
        let loan = Word::from([1u32, 2, 3, 4]);
        let request = Request {
            loan: Some(loan),
            amount: 800,
            deadline: 130,
            pool_operation: Some(PoolOperation::Send { round: 2 }),
            ..Request::new(Action::PledgeBond, Role::Creditor)
        };
        write_journal(dir, account, loan, "pledge-bond-1")?;
        let mut pending = Some(restart_with_pending(dir, &request)?);
        assert!(Backend::clear_failed_action(
            &mut pending,
            dir,
            account,
            false
        ));
        assert!(pending.is_none());

        write_journal(dir, account, loan, "pledge-bond-2")?;
        pending = Some(request.clone());
        assert!(!Backend::clear_failed_action(
            &mut pending,
            dir,
            account,
            false
        ));
        let restored = restart_with_pending(dir, &pending.context("submitted pledge")?)?;
        assert_eq!(restored, request);
        assert!(restored.journal_exists(dir, account));
        let mut pending = Some(restored);
        assert!(Backend::clear_failed_action(
            &mut pending,
            dir,
            account,
            true
        ));
        assert!(pending.is_none());
        Ok(())
    }

    #[test]
    fn a_legacy_collection_recovers_its_numbered_journal_after_the_tip_advances() -> Result<()> {
        use super::super::fund::tests::pool_collection_steps;

        let work = tempfile::tempdir()?;
        let dir = work.path();
        let account = super::super::messages::test_proposal().borrower;
        let loan = Word::from([1u32, 2, 3, 4]);
        let request = Request {
            loan: Some(loan),
            ..Request::new(Action::CollectFromPool, Role::Creditor)
        };
        let mut legacy = restart_with_pending(dir, &request)?;
        assert_eq!(legacy.pool_operation, None);
        let before = PoolOperation::Collect(pool_collection_steps(Some(124))[0]);
        let after = PoolOperation::Collect(pool_collection_steps(Some(125))[0]);
        assert_eq!(before.label(request.action), "claim-pool-loan-1");
        assert_eq!(after.label(request.action), "reclaim-pool-payment-2");

        let journaled = |request| {
            Backend::journaled_collection(
                request,
                dir,
                account,
                pool_collection_steps(None).into_iter(),
            )
        };
        write_journal(dir, account, loan, "claim-pool-loan-2")?;
        assert_eq!(journaled(&legacy), None);
        write_journal(dir, account, loan, "claim-pool-loan-1")?;
        legacy.pool_operation = journaled(&legacy);
        assert_eq!(legacy.pool_operation, Some(before));

        let restored = restart_with_pending(dir, &legacy)?;
        let mut pending = Some(restored);
        assert!(!Backend::clear_failed_action(
            &mut pending,
            dir,
            account,
            false
        ));
        assert_eq!(
            pending.context("submitted collection")?.pool_operation,
            Some(before)
        );
        Ok(())
    }

    #[tokio::test]
    async fn an_authenticated_acceptance_can_retry_an_inbox_write_failure() -> Result<()> {
        let work = tempfile::tempdir()?;
        let mut roles = enrolled(work.path())?;
        let envelope = roles[Role::Borrower as usize].seal_as(
            Role::Borrower,
            Role::Originator,
            &Message::Acceptance {
                loan: Word::empty(),
                note: super::super::messages::test_proposal()
                    .mint_request(Word::from([1u32, 3, 2, 5]))
                    .unwrap(),
            },
        )?;
        let inbox = work.path().join("originator/inbox/acceptance");
        // The receiver cannot create the message directory while a file occupies its path.
        fs::write(&inbox, b"")?;
        let (commands, mut received) = unbounded_channel();
        let service = Arc::new(Service {
            role: Role::Originator,
            inner: Mutex::default(),
            commands,
            messenger: Arc::new(roles.remove(Role::Originator as usize)),
        });

        let status = receive(State(service.clone()), Bytes::copy_from_slice(&envelope)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(received.try_recv().is_err());

        fs::remove_file(inbox)?;
        let retry = receive(State(service), Bytes::from(envelope));
        let worker = async {
            let Some(Command::Message { applied, .. }) = received.recv().await else {
                bail!("the retried acceptance did not reach the worker");
            };
            let _ = applied.send(StatusCode::NO_CONTENT);
            Ok(())
        };
        let (status, applied) = tokio::join!(retry, worker);
        applied?;
        assert_eq!(status, StatusCode::NO_CONTENT);
        Ok(())
    }

    #[test]
    fn a_collection_request_waits_only_for_a_pending_transfer_of_that_bond() {
        let id = Word::from([1u32, 2, 3, 4]);
        for action in [Action::OfferSale, Action::PledgeBond] {
            let request = Request {
                loan: Some(id),
                ..Request::new(action, Role::Creditor)
            };
            assert!(Backend::transferring_bond(Some(&request), id));
            assert!(!Backend::transferring_bond(Some(&request), Word::empty()));
        }
        assert!(!Backend::transferring_bond(None, id));
    }

    #[test]
    fn a_repayment_waits_while_a_step_on_its_loan_reconciles() -> Result<()> {
        let terms = super::super::messages::test_proposal();
        let mint = terms.mint_request(Word::from([1u32, 3, 2, 5]))?;
        let bond = terms.mint_storage(&mint)?.asset();
        let repayment = Message::Repayment {
            loan: terms.id,
            note: terms.repayment_for(bond, 40u32.into())?,
            burn_serial: terms.burn_serial(),
        };
        // An interrupted seizure leaves the saved CCB one generation behind the chain.
        let seizing = |loan| Request {
            loan: Some(loan),
            ..Request::new(Action::SeizeBond, Role::Originator)
        };
        assert!(Backend::reconciling_loan(
            Some(&seizing(terms.id)),
            &repayment
        ));
        assert!(!Backend::reconciling_loan(
            Some(&seizing(Word::empty())),
            &repayment
        ));
        assert!(!Backend::reconciling_loan(None, &repayment));
        let other = Message::Cancelled { loan: terms.id };
        assert!(!Backend::reconciling_loan(Some(&seizing(terms.id)), &other));
        Ok(())
    }
}
