//! Restore the shared desks from their wallet stores and last atomic application checkpoint.
use super::{
    Authority, Borrower, Desk, Fund, HOLDERS, Net, Originator, Request, Role, Snapshot, Stablecoin,
    Wallet,
    messages::{Delivered, Handoff},
    transport::{ContactFile, DirectoryFile, Messenger, PEER_FILE, load_or_create_identity},
};
use crate::files::{private_dir, save};
use anyhow::{Context, Result, ensure};
use drex_atomic_ccb::cash::issuer_key_from_bytes;
use miden_objects::account_file::AccountFile;
use miden_protocol::account::AccountId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path};

#[derive(Serialize, Deserialize)]
struct Accounts {
    genesis: String,
    cash: String,
    first: u32,
    outside: String,
}
#[derive(Serialize, Deserialize)]
struct State {
    originator: Value,
    creditor: Value,
    investor: Value,
    borrower: Value,
    authority: Value,
    wallets: BTreeMap<Role, Value>,
    pending: Option<Request>,
    outgoing: Vec<Handoff>,
    #[serde(default)]
    delivered: Vec<Delivered>,
}

impl Desk {
    pub(super) fn prepare_transport(&mut self, first: u32) -> Result<()> {
        let mut peers = Vec::new();
        for role in Role::ALL {
            let dir = self.net.dir.join("messages").join(role.name());
            private_dir(&dir)?;
            let identity = load_or_create_identity(&dir)?;
            peers.push(ContactFile::new(
                role,
                self.account(role),
                &identity.contact(),
                "http://127.0.0.1",
            ));
        }
        let directory = DirectoryFile {
            genesis: self.net.ledger.genesis.to_hex(),
            stablecoin: self.authority.stablecoin.faucet_id.to_hex(),
            first_block: first,
            // the single-process demo has no lending pool
            pool: None,
            peers,
        };
        for role in Role::ALL {
            let dir = self.net.dir.join("messages").join(role.name());
            save(
                &dir.join(PEER_FILE),
                &serde_json::to_vec(&directory.for_role(role))?,
            )?;
            self.messengers.insert(role, Messenger::load(&dir, role)?);
        }
        Ok(())
    }
    pub(super) fn save_accounts(&self, first: u32) -> Result<()> {
        let root = &self.net.dir;
        save(
            &root.join("issuer.key"),
            &self.authority.stablecoin.secret_key.to_bytes()[..],
        )?;
        let accounts = Accounts {
            genesis: self.net.ledger.genesis.to_hex(),
            cash: self.authority.stablecoin.faucet_id.to_hex(),
            first,
            outside: self.outside.to_hex(),
        };
        save(
            &root.join("credit-accounts.json"),
            &serde_json::to_vec(&accounts)?,
        )
    }
    pub(super) fn checkpoint(&self) -> Result<()> {
        let mut wallets = BTreeMap::new();
        for w in [
            &self.creditor.wallet,
            &self.investor.wallet,
            &self.borrower.wallet,
            &self.holder,
            &self.recovery,
        ] {
            wallets.insert(w.role, w.save()?);
        }
        let state = State {
            originator: self.originator.save()?,
            creditor: self.creditor.save()?,
            investor: self.investor.save()?,
            borrower: self.borrower.save()?,
            authority: self.authority.save()?,
            wallets,
            pending: self.pending.clone(),
            outgoing: self.outgoing.clone(),
            delivered: self.delivered.clone(),
        };
        save(
            &self.net.dir.join("desks.json"),
            &serde_json::to_vec(&state)?,
        )
    }
    pub(super) async fn reopen(net: Net) -> Result<Self> {
        let dir = &net.dir;
        let accounts: Accounts =
            serde_json::from_slice(&fs::read(dir.join("credit-accounts.json"))?)?;
        ensure!(
            accounts.genesis == net.ledger.genesis.to_hex(),
            "shared desk belongs to another chain"
        );
        let cash = AccountId::from_hex(&accounts.cash)?;
        let outside = AccountId::from_hex(&accounts.outside)?;
        let first = accounts.first;
        let state: State = serde_json::from_slice(&fs::read(dir.join("desks.json"))?)?;
        let actor = async |name: &str| {
            let file = AccountFile::read(dir.join(format!("{name}.mac")))?;
            net.ledger.actor(&dir.join("wallets"), &file).await
        };
        let issuer = actor("issuer").await?;
        let mut authority = Authority::new(
            Stablecoin {
                issuer,
                faucet_id: cash,
                secret_key: issuer_key_from_bytes(&fs::read(dir.join("issuer.key"))?)?,
            },
            first,
        );
        authority.restore(state.authority)?;
        let scd = actor("originator").await?;
        let faucet = scd.id;
        let mut originator = Originator::new(
            scd,
            faucet,
            cash,
            issuer_key_from_bytes(&fs::read(dir.join("bond.key"))?)?,
            first,
        );
        originator.restore(state.originator)?;
        let wallet = async |role: Role| {
            let mut wallet = Wallet::new(role, actor(role.name()).await?, cash);
            wallet.restore(
                state
                    .wallets
                    .get(&role)
                    .context("missing saved wallet")?
                    .clone(),
            )?;
            anyhow::Ok(wallet)
        };
        let mut creditor = Fund::new(wallet(Role::Creditor).await?, faucet);
        creditor.restore(state.creditor)?;
        let mut investor = Fund::new(wallet(Role::Investor).await?, faucet);
        investor.restore(state.investor)?;
        let mut borrower = Borrower::new(wallet(Role::Borrower).await?);
        borrower.restore(state.borrower)?;
        let holder = wallet(Role::Holder).await?;
        let recovery = wallet(Role::Recovery).await?;
        let mut desk = Self {
            net,
            authority,
            originator,
            creditor,
            investor,
            borrower,
            holder,
            recovery,
            outside,
            delivered: state.delivered,
            last: Snapshot::default(),
            messengers: BTreeMap::new(),
            pending: state.pending,
            outgoing: state.outgoing,
        };
        desk.authority.customers = HOLDERS.into_iter().map(|r| (r, desk.account(r))).collect();
        desk.originator.know(
            Role::ALL
                .into_iter()
                .map(|r| (r, desk.account(r)))
                .collect(),
        );
        desk.net
            .records
            .log()
            .register_roles(Role::ALL.map(|r| (r.name(), desk.account(r).to_hex())));
        desk.prepare_transport(first)?;
        desk.flush_outgoing().await?;
        Ok(desk)
    }
    pub(super) async fn flush_outgoing(&mut self) -> Result<()> {
        if self.outgoing.is_empty() {
            return Ok(());
        }
        // A crash during dispatch must replay the same handoffs before another action can run.
        self.checkpoint()?;
        let out = self
            .outgoing
            .iter()
            .map(Handoff::envelope)
            .collect::<Result<Vec<_>>>()?;
        self.deliver(out).await?;
        self.outgoing.clear();
        self.checkpoint()
    }
}
pub(super) fn active_dir(root: &Path) -> Result<Option<std::path::PathBuf>> {
    let name = match fs::read_to_string(root.join("active-credit-run")) {
        Ok(name) => name,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        name.starts_with("run-") && Path::new(&name).components().count() == 1,
        "invalid shared desk directory"
    );
    Ok(Some(root.join(name)))
}
