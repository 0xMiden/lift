//! Messages between role backends: signed by the sender, encrypted to the recipient, sent over
//! HTTP to the recipient's `POST /messages`.
//!
//! The envelope is the one the LIFT participants use ([`drex_atomic_ccb::messages::Identity`]),
//! under its own domain. Its tag names the kind of message and the role that claims to send
//! it. A recipient opens an envelope only if that role may send that kind to it and the
//! signature verifies under the key enrolled for that role. The signature covers the chain,
//! the tag, the recipient's key and the payload.
//!
//! A role seals a message into its outbox before sending it, and resends it until the
//! recipient acknowledges it, so a peer that is down or busy only delays a message.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{body::Bytes, http::StatusCode};
use drex_atomic_ccb::messages::{Contact, Identity};
use drex_participant::{
    files::{private_dir, save},
    http::HttpClient,
};
use miden_protocol::{
    Hasher, Word,
    account::AccountId,
    crypto::dsa::eddsa_25519_sha512::PublicKey,
    utils::{hex_to_bytes, serde::Deserializable},
};
use serde::{Deserialize, Serialize};

use super::messages::{Envelope, Message, Role};

const DOMAIN: &[u8] = b"LIFT_CREDIT_MESSAGE_V1";
const IDENTITY: &str = "message-identity.bin";
pub(super) const PEER_FILE: &str = "peers.json";
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(15);

/// A role's public contact: its account, its message keys and where its backend listens.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ContactFile {
    pub(super) role: Role,
    pub(super) account: String,
    signing_key: String,
    encryption_key: String,
    url: String,
}

/// What an enrolled role knows about the others and about the chain they share. The
/// provisioner holds the whole directory. A role is handed its own: without the roles it has
/// nothing to do with directly (see [`Role::knows`]), so a fund's has no contact and no account
/// of the borrower, and the borrower's none of the funds.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DirectoryFile {
    pub(super) genesis: String,
    /// The stablecoin's faucet, a public account.
    pub(super) stablecoin: String,
    /// A block before the stablecoin faucet's deployment, from which its issuer reads.
    pub(super) first_block: u32,
    /// The lending pool, a public network account without a key. It is no role: it has no
    /// contact, and every role reads it from the chain. The single-process demo has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pool: Option<String>,
    pub(super) peers: Vec<ContactFile>,
}

pub(super) struct Peer {
    pub role: Role,
    pub account: AccountId,
    keys: Contact,
    url: String,
}

pub(super) struct Directory {
    pub genesis: Word,
    pub stablecoin: AccountId,
    pub first_block: u32,
    pub pool: Option<AccountId>,
    peers: Vec<Peer>,
}

impl ContactFile {
    pub(super) fn new(role: Role, account: AccountId, keys: &Contact, url: &str) -> Self {
        Self {
            role,
            account: account.to_hex(),
            signing_key: keys.0.to_string(),
            encryption_key: keys.1.to_string(),
            url: url.trim_end_matches('/').to_owned(),
        }
    }

    fn peer(&self) -> Result<Peer> {
        let key = |hex: &str| -> Result<PublicKey> {
            Ok(PublicKey::read_from_bytes(&hex_to_bytes::<32>(hex)?)?)
        };
        ensure!(
            self.url.starts_with("http://") && !self.url.contains(['?', '#', '@']),
            "the {}'s address is not a plain HTTP base URL",
            self.role.name()
        );
        Ok(Peer {
            role: self.role,
            account: AccountId::from_hex(&self.account)?,
            keys: (key(&self.signing_key)?, key(&self.encryption_key)?),
            url: self.url.clone(),
        })
    }
}

impl DirectoryFile {
    /// The directory as `viewer` gets it: without the roles it has nothing to do with.
    pub(super) fn for_role(&self, viewer: Role) -> Self {
        Self {
            peers: self
                .peers
                .iter()
                .filter(|peer| viewer.knows(peer.role))
                .cloned()
                .collect(),
            ..self.clone()
        }
    }

    /// Check that the directory names every role once, with distinct accounts and keys. The
    /// directory of `viewer` must name exactly the roles it may know: one that names more, such
    /// as a fund's with the borrower in it, is refused.
    pub(super) fn validate(&self, viewer: Option<Role>) -> Result<Directory> {
        let peers = self
            .peers
            .iter()
            .map(ContactFile::peer)
            .collect::<Result<Vec<_>>>()?;
        for role in Role::ALL {
            let named = peers.iter().filter(|peer| peer.role == role).count();
            match viewer {
                Some(viewer) if !viewer.knows(role) => ensure!(
                    named == 0,
                    "the {}'s directory must not name the {}",
                    viewer.name(),
                    role.name()
                ),
                _ => ensure!(
                    named == 1,
                    "the directory must name the {} exactly once",
                    role.name()
                ),
            }
        }
        for (index, peer) in peers.iter().enumerate() {
            ensure!(
                peers[..index].iter().all(|other| {
                    other.account != peer.account
                        && other.keys.0 != peer.keys.0
                        && other.keys.1 != peer.keys.1
                }),
                "enrolled roles must have distinct accounts and message keys"
            );
            // the issuer reads the balances of the two public accounts from the chain
            let public = matches!(peer.role, Role::Originator | Role::Holder | Role::Recovery);
            ensure!(
                peer.account.is_public() == public,
                "the {}'s account has the wrong visibility",
                peer.role.name()
            );
        }
        let stablecoin = AccountId::from_hex(&self.stablecoin)?;
        let pool = self
            .pool
            .as_deref()
            .map(AccountId::from_hex)
            .transpose()
            .context("the lending pool is not an account")?;
        if let Some(pool) = pool {
            // nobody holds a key for the pool, so it can only be a public account of its own
            ensure!(
                pool.is_public(),
                "the lending pool must be a public account"
            );
            ensure!(
                pool != stablecoin && peers.iter().all(|peer| peer.account != pool),
                "the lending pool must be an account of its own"
            );
        }
        Ok(Directory {
            genesis: Word::try_from(self.genesis.as_str())?,
            stablecoin,
            first_block: self.first_block,
            pool,
            peers,
        })
    }
}

impl Directory {
    /// The directory `role` was handed at enrolment.
    pub fn load(state: &Path, role: Role) -> Result<Self> {
        let bytes = fs::read(state.join(PEER_FILE)).context("reading the enrolled contacts")?;
        serde_json::from_slice::<DirectoryFile>(&bytes)?.validate(Some(role))
    }

    pub fn peer(&self, role: Role) -> Result<&Peer> {
        self.peers
            .iter()
            .find(|peer| peer.role == role)
            .with_context(|| format!("the {} is not enrolled", role.name()))
    }

    pub fn account(&self, role: Role) -> Result<AccountId> {
        Ok(self.peer(role)?.account)
    }
}

pub(super) fn load_or_create_identity(state: &Path) -> Result<Identity> {
    let path = state.join(IDENTITY);
    if path.try_exists()? {
        return Identity::from_bytes(&fs::read(&path)?);
    }
    let identity = Identity::generate();
    save(&path, &identity.to_bytes())?;
    Ok(identity)
}

pub(super) struct Messenger {
    pub role: Role,
    state: PathBuf,
    identity: Identity,
    pub directory: Directory,
    http: HttpClient,
}

impl Messenger {
    pub fn load(state: &Path, role: Role) -> Result<Self> {
        let identity = Identity::from_bytes(
            &fs::read(state.join(IDENTITY)).context("reading the message identity")?,
        )?;
        let directory = Directory::load(state, role)?;
        ensure!(
            directory.peer(role)?.keys == identity.contact(),
            "the local message identity differs from the enrolled keys"
        );
        private_dir(&state.join("outbox"))?;
        private_dir(&state.join("inbox"))?;
        Ok(Self {
            role,
            state: state.to_owned(),
            identity,
            directory,
            http: HttpClient::default(),
        })
    }

    /// Sign a message as `claimed` and encrypt it to `to`. A role's own messages claim its own
    /// role. The checks seal as another role to show that a recipient rejects it.
    pub fn seal_as(&self, claimed: Role, to: Role, message: &Message) -> Result<Vec<u8>> {
        self.identity.seal_as(
            DOMAIN,
            self.directory.genesis,
            message.tag(claimed),
            &self.directory.peer(to)?.keys,
            message.to_bytes(),
        )
    }

    /// Put a message into the outbox. [`Self::deliver_pending`] sends it.
    pub fn enqueue(&self, envelope: &Envelope) -> Result<()> {
        ensure!(
            envelope.from == self.role,
            "a role sends only its own messages"
        );
        // A recipient rejects a kind its sender may not send. The sender does not seal it in
        // the first place: the terms, which name the borrower, never leave for a fund.
        ensure!(
            Message::allowed(envelope.message.kind(), self.role, envelope.to),
            "the {} may not send a {} message to the {}",
            self.role.name(),
            envelope.message.kind(),
            envelope.to.name()
        );
        let bytes = self.seal_as(self.role, envelope.to, &envelope.message)?;
        let name = format!(
            "{}-{}.env",
            envelope.to.name(),
            Hasher::hash(&bytes).to_hex()
        );
        save(&self.state.join("outbox").join(name), &bytes)
    }

    fn outbox(&self) -> Result<Vec<(Role, PathBuf)>> {
        let mut pending = Vec::new();
        for entry in fs::read_dir(self.state.join("outbox"))? {
            let path = entry?.path();
            let recipient = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| name.ends_with(".env"))
                .and_then(|name| name.split_once('-'))
                .and_then(|(role, _)| Role::parse(role));
            if let Some(recipient) = recipient {
                pending.push((recipient, path));
            }
        }
        pending.sort();
        Ok(pending)
    }

    /// The messages not yet acknowledged by their recipients.
    pub fn pending(&self) -> usize {
        self.outbox().map_or(0, |pending| pending.len())
    }

    pub async fn post(&self, to: Role, envelope: Vec<u8>) -> Result<StatusCode> {
        let url = format!("{}/messages", self.directory.peer(to)?.url);
        let request = axum::http::Request::post(url).body(Bytes::from(envelope))?;
        let (status, _) = self.http.send(request, DELIVERY_TIMEOUT).await?;
        Ok(status)
    }

    /// Send every message in the outbox. An acknowledged one is kept as sent. One the
    /// recipient rejects is set aside and reported. Every other one stays for the next call.
    pub async fn deliver_pending(&self) -> Result<()> {
        for (recipient, path) in self.outbox()? {
            match self.post(recipient, fs::read(&path)?).await {
                Ok(StatusCode::NO_CONTENT) => fs::rename(&path, path.with_extension("sent"))?,
                Ok(StatusCode::BAD_REQUEST) => {
                    eprintln!(
                        "the {} rejected message {}",
                        recipient.name(),
                        path.display()
                    );
                    fs::rename(&path, path.with_extension("rejected"))?;
                }
                // the recipient is down or busy
                Ok(_) | Err(_) => {}
            }
        }
        Ok(())
    }

    /// Open an envelope addressed to this role. It must be of a kind its claimed sender may
    /// send to this role, and signed with the key enrolled for that sender.
    pub fn open(&self, envelope: &[u8]) -> Result<(Word, Role, Message)> {
        let mut route = None;
        let (_, payload) =
            self.identity
                .open_as(DOMAIN, self.directory.genesis, envelope, |tag| {
                    let (kind, sender) = Message::read_tag(tag)?;
                    ensure!(
                        Message::allowed(kind, sender, self.role),
                        "the {} may not send a {kind} message to the {}",
                        sender.name(),
                        self.role.name()
                    );
                    route = Some((kind, sender));
                    Ok(self.directory.peer(sender).ok().map(|peer| &peer.keys))
                })?;
        let (kind, sender) = route.context("the envelope has no route")?;
        let message = Message::from_bytes(kind, &payload)?;
        // Retries may have a new encryption nonce. Identify the authenticated logical
        // message within this recipient's chain-specific store.
        Ok((
            Self::received_id(message.tag(sender), &payload),
            sender,
            message,
        ))
    }

    fn received_id(tag: u8, payload: &[u8]) -> Word {
        let mut identity = vec![tag];
        identity.extend_from_slice(payload);
        Hasher::hash(&identity)
    }

    /// Keep the authenticated message, by kind, next to the role's state.
    pub fn archive_received(&self, id: Word, message: &Message) -> Result<()> {
        let dir = self.state.join("inbox").join(message.kind());
        private_dir(&dir)?;
        save(
            &dir.join(format!("{}.bin", id.to_hex())),
            &message.to_bytes(),
        )
    }

    /// Look up the original authenticated request in the fund's durable processed set,
    /// including requests acknowledged by an older backend while the bond was away.
    pub fn collection_request_id(loan: Word, bond: Word) -> String {
        let message = Message::ReserveCollection { loan, bond };
        Self::received_id(message.tag(Role::Originator), &message.to_bytes()).to_hex()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use drex_credit::issuance::Proposal;
    use drex_participant::bootstrap::create_wallet;
    use miden_protocol::account::AccountType;

    use super::*;

    /// Enrol every role in its own directory and return each one's messenger.
    pub(in crate::credit::web) fn enrolled(work: &Path) -> Result<Vec<Messenger>> {
        let mut contacts = Vec::new();
        for role in Role::ALL {
            let state = work.join(role.name());
            private_dir(&state)?;
            let kind = match role {
                Role::Originator | Role::Holder | Role::Recovery => AccountType::Public,
                _ => AccountType::Private,
            };
            let account = create_wallet(rand::random(), kind, None)?.account().id();
            let identity = load_or_create_identity(&state)?;
            let url = format!("http://credit-{}:57331", role.name());
            contacts.push(ContactFile::new(role, account, &identity.contact(), &url));
        }
        let directory = DirectoryFile {
            genesis: Word::empty().to_hex(),
            stablecoin: contacts[0].account.clone(),
            first_block: 0,
            pool: None,
            peers: contacts,
        };
        Role::ALL
            .into_iter()
            .map(|role| {
                let state = work.join(role.name());
                save(
                    &state.join(PEER_FILE),
                    &serde_json::to_vec(&directory.for_role(role))?,
                )?;
                Messenger::load(&state, role)
            })
            .collect()
    }

    fn terms(roles: &[Messenger]) -> Result<Proposal> {
        let mut terms = super::super::messages::test_proposal();
        terms.borrower = roles[0].directory.account(Role::Borrower)?;
        Ok(terms)
    }

    #[test]
    fn a_message_is_accepted_only_from_the_role_that_may_send_its_kind() -> Result<()> {
        let work = tempfile::tempdir()?;
        let roles = enrolled(work.path())?;
        let role = |role: Role| &roles[role as usize];
        let terms = terms(&roles)?;
        let message = Message::Funding {
            terms: terms.offer(
                roles[0].directory.account(Role::Creditor)?,
                &terms.mint_request(Word::from([1u32, 3, 2, 5]))?,
            )?,
        };

        // the originator tells the fund of the loan, and only the fund can open that
        let envelope =
            role(Role::Originator).seal_as(Role::Originator, Role::Creditor, &message)?;
        let (_, sender, opened) = role(Role::Creditor).open(&envelope)?;
        assert_eq!((sender, opened.kind()), (Role::Originator, "funding"));
        assert!(role(Role::Investor).open(&envelope).is_err());
        assert!(role(Role::Borrower).open(&envelope).is_err());

        // A saved receipt identifies the same collection request across delivery attempts.
        let bond = rand::random();
        let request = Message::ReserveCollection {
            loan: terms.id,
            bond,
        };
        assert_ne!(
            Messenger::collection_request_id(terms.id, bond),
            Messenger::collection_request_id(terms.id, rand::random())
        );
        for _ in 0..2 {
            let sealed =
                role(Role::Originator).seal_as(Role::Originator, Role::Creditor, &request)?;
            let (id, _, _) = role(Role::Creditor).open(&sealed)?;
            assert_eq!(
                id.to_hex(),
                Messenger::collection_request_id(terms.id, bond)
            );
        }

        // the account holder cannot do so, under its own role or claiming the originator's
        for claimed in [Role::Holder, Role::Originator] {
            let forged = role(Role::Holder).seal_as(claimed, Role::Creditor, &message)?;
            let error = role(Role::Creditor)
                .open(&forged)
                .err()
                .expect("a forged message");
            let expected = match claimed {
                Role::Holder => "the holder may not send a funding message to the creditor",
                _ => "issuance message sender authentication failed",
            };
            assert_eq!(error.to_string(), expected);
        }

        // The terms name the borrower. They reach the borrower, and a fund opens them from
        // nobody, not even from the originator.
        let full = Message::Terms { terms };
        let envelope = role(Role::Originator).seal_as(Role::Originator, Role::Borrower, &full)?;
        assert!(role(Role::Borrower).open(&envelope).is_ok());
        let to_fund = role(Role::Originator).seal_as(Role::Originator, Role::Creditor, &full)?;
        assert_eq!(
            role(Role::Creditor)
                .open(&to_fund)
                .err()
                .expect("terms")
                .to_string(),
            "the originator may not send a terms message to the creditor"
        );
        let envelope =
            role(Role::Originator).seal_as(Role::Originator, Role::Creditor, &message)?;

        // a changed envelope does not open
        let mut tampered = envelope.clone();
        *tampered.last_mut().expect("an envelope") ^= 1;
        assert!(role(Role::Creditor).open(&tampered).is_err());

        // only the borrower accepts, and only the originator hears it
        let acceptance = Message::Acceptance {
            loan: Word::empty(),
            note: super::super::messages::test_proposal()
                .mint_request(Word::from([1u32, 3, 2, 5]))?,
        };
        let sealed = role(Role::Borrower).seal_as(Role::Borrower, Role::Originator, &acceptance)?;
        assert!(role(Role::Originator).open(&sealed).is_ok());
        let forged = role(Role::Creditor).seal_as(Role::Creditor, Role::Originator, &acceptance)?;
        assert!(role(Role::Originator).open(&forged).is_err());

        // nobody sends the issuer anything
        for kind in [
            "terms",
            "acceptance",
            "sale-offer",
            "payment",
            "funding",
            "replacement",
        ] {
            for sender in Role::ALL {
                assert!(!Message::allowed(kind, sender, Role::Authority), "{kind}");
            }
        }
        assert!(Message::allowed("payment", Role::Authority, Role::Holder));
        assert!(Message::allowed("payment", Role::Authority, Role::Borrower));
        assert!(Message::allowed("payment", Role::Creditor, Role::Investor));
        assert!(Message::allowed("payment", Role::Borrower, Role::Holder));
        assert!(Message::allowed("payment", Role::Holder, Role::Creditor));
        assert!(!Message::allowed(
            "payment",
            Role::Originator,
            Role::Borrower
        ));
        assert!(Message::allowed(
            "sale-offer",
            Role::Creditor,
            Role::Investor
        ));
        assert!(!Message::allowed(
            "sale-offer",
            Role::Borrower,
            Role::Investor
        ));
        for from in Role::ALL {
            for to in Role::ALL {
                assert_eq!(
                    Message::allowed("replacement", from, to),
                    from == Role::Originator && matches!(to, Role::Creditor | Role::Investor)
                );
            }
        }
        Ok(())
    }

    /// The lending pool is an account every role reads from its directory. It is no role: it
    /// has no contact, and a directory without one is that of a demo without a pool.
    #[test]
    fn the_directory_names_the_lending_pool_as_a_public_account_of_its_own() -> Result<()> {
        let work = tempfile::tempdir()?;
        let roles = enrolled(work.path())?;
        assert!(roles.iter().all(|role| role.directory.pool.is_none()));
        let mut file = serde_json::from_slice::<DirectoryFile>(&fs::read(
            work.path().join(Role::Originator.name()).join(PEER_FILE),
        )?)?;
        // an older directory has no such field
        assert!(!serde_json::to_string(&file)?.contains("pool"));

        let wallet = |kind| anyhow::Ok(create_wallet(rand::random(), kind, None)?.account().id());
        let pool = wallet(AccountType::Public)?;
        file.pool = Some(pool.to_hex());
        // every role gets it, a fund and the borrower included
        for role in Role::ALL {
            let own = serde_json::to_vec(&file.for_role(role))?;
            let read = serde_json::from_slice::<DirectoryFile>(&own)?;
            assert_eq!(read.validate(Some(role))?.pool, Some(pool));
        }
        // Nobody holds a key for the pool, so a private account cannot be one. And it is no
        // role's account and not the stablecoin.
        let own = "the lending pool must be an account of its own";
        for (taken, reason) in [
            (
                wallet(AccountType::Private)?.to_hex(),
                "the lending pool must be a public account",
            ),
            (roles[0].directory.account(Role::Holder)?.to_hex(), own),
            (file.stablecoin.clone(), own),
            (
                "not an account".into(),
                "the lending pool is not an account",
            ),
        ] {
            file.pool = Some(taken);
            let error = file.validate(None).err().context("an invalid pool")?;
            assert_eq!(error.to_string(), reason);
        }
        Ok(())
    }

    /// A fund that pledges a bond tells the other fund, and nobody else, what a buyer of the
    /// bond needs. The notice survives the wire unchanged and names no borrower.
    #[test]
    fn a_pledge_notice_passes_between_the_two_funds_only() -> Result<()> {
        let work = tempfile::tempdir()?;
        let roles = enrolled(work.path())?;
        for (sender, recipient) in Role::ALL
            .into_iter()
            .flat_map(|a| Role::ALL.map(|b| (a, b)))
        {
            let funds = matches!(
                (sender, recipient),
                (Role::Creditor, Role::Investor) | (Role::Investor, Role::Creditor)
            );
            let allowed = Message::allowed("pledge-notice", sender, recipient);
            assert_eq!(allowed, funds, "{} to {}", sender.name(), recipient.name());
        }
        let terms = terms(&roles)?;
        let offer = terms.offer(
            roles[0].directory.account(Role::Creditor)?,
            &terms.mint_request(Word::from([1u32, 3, 2, 5]))?,
        )?;
        let notice = Message::PledgeNotice {
            terms: offer,
            since: 77u32.into(),
        };
        let creditor = &roles[Role::Creditor as usize];
        let sealed = creditor.seal_as(Role::Creditor, Role::Investor, &notice)?;
        let (_, sender, opened) = roles[Role::Investor as usize].open(&sealed)?;
        let Message::PledgeNotice { terms: read, since } = opened else {
            panic!("a pledge notice");
        };
        assert_eq!((sender, read, since.as_u32()), (Role::Creditor, offer, 77));
        assert_eq!(notice.subject(), offer.id.to_hex());
        // the offer holds a commitment to the borrower, and not the borrower's account
        let hex: String = (notice.to_bytes().iter())
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert!(!hex.contains(terms.borrower.to_hex().trim_start_matches("0x")));
        Ok(())
    }

    #[test]
    fn a_role_enqueues_only_its_own_messages() -> Result<()> {
        let work = tempfile::tempdir()?;
        let roles = enrolled(work.path())?;
        let terms = terms(&roles)?;
        let originator = &roles[Role::Originator as usize];
        let envelope = |from, to, message| Envelope { from, to, message };
        let offer = terms.offer(
            roles[0].directory.account(Role::Creditor)?,
            &terms.mint_request(Word::from([1u32, 3, 2, 5]))?,
        )?;
        let funding = || Message::Funding { terms: offer };
        assert!(
            originator
                .enqueue(&envelope(Role::Borrower, Role::Creditor, funding()))
                .is_err()
        );
        // the originator does not seal the terms for a fund
        assert!(
            originator
                .enqueue(&envelope(
                    Role::Originator,
                    Role::Creditor,
                    Message::Terms { terms }
                ))
                .is_err()
        );
        assert_eq!(originator.pending(), 0);
        originator.enqueue(&envelope(Role::Originator, Role::Creditor, funding()))?;
        assert_eq!(originator.pending(), 1);
        Ok(())
    }

    /// A fund and the borrower have no direct channel. Neither is handed the other's contact,
    /// so neither can address the other, and neither accepts a payment that claims to come from
    /// the other, whoever sealed it. A directory that names more than a role may know is
    /// refused.
    #[test]
    fn a_fund_and_the_borrower_have_no_direct_channel() -> Result<()> {
        let work = tempfile::tempdir()?;
        let roles = enrolled(work.path())?;
        let role = |role: Role| &roles[role as usize];
        let funds = [Role::Creditor, Role::Investor];
        for fund in funds {
            assert!(!fund.knows(Role::Borrower) && !Role::Borrower.knows(fund));
            assert!(role(fund).directory.peer(Role::Borrower).is_err());
            assert!(role(Role::Borrower).directory.peer(fund).is_err());
            for (from, to) in [(fund, Role::Borrower), (Role::Borrower, fund)] {
                assert!(!Message::allowed("payment", from, to));
                // the account holder holds both contacts and seals as the one for the other
                let forged = role(Role::Holder).seal_as(
                    from,
                    to,
                    &Message::Acceptance {
                        loan: Word::empty(),
                        note: super::super::messages::test_proposal()
                            .mint_request(Word::from([1u32, 3, 2, 5]))?,
                    },
                )?;
                assert!(role(to).open(&forged).is_err());
            }
        }
        let proposal = terms(&roles)?;
        let funding = Message::Funding {
            terms: proposal.offer(
                roles[0].directory.account(Role::Creditor)?,
                &proposal.mint_request(Word::from([1u32, 3, 2, 5]))?,
            )?,
        };
        // without the contact a role cannot seal anything for the other, whatever the kind
        assert!(
            role(Role::Creditor)
                .seal_as(Role::Creditor, Role::Borrower, &funding)
                .is_err()
        );
        assert!(
            role(Role::Borrower)
                .seal_as(Role::Borrower, Role::Investor, &funding)
                .is_err()
        );
        // everybody else is in both directories
        for other in [
            Role::Originator,
            Role::Authority,
            Role::Holder,
            Role::Recovery,
        ] {
            assert!(role(Role::Creditor).directory.peer(other).is_ok());
            assert!(role(Role::Borrower).directory.peer(other).is_ok());
            assert!(role(other).directory.peer(Role::Borrower).is_ok());
        }
        assert!(role(Role::Creditor).directory.peer(Role::Investor).is_ok());

        // a fund's backend does not start on a directory that names the borrower
        let full = serde_json::from_slice::<DirectoryFile>(&fs::read(
            work.path().join(Role::Originator.name()).join(PEER_FILE),
        )?)?;
        assert!(full.validate(None).is_ok());
        assert_eq!(
            full.validate(Some(Role::Creditor))
                .err()
                .expect("too many contacts")
                .to_string(),
            "the creditor's directory must not name the borrower"
        );
        assert!(
            full.for_role(Role::Creditor)
                .validate(Some(Role::Creditor))
                .is_ok()
        );
        Ok(())
    }
}
