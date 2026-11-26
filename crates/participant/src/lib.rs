//! Shared wallet operations, private files, and HTTP messaging for LIFT participants.

pub mod agreements;
pub mod bootstrap;
pub mod config;
pub mod dashboard;
pub mod deployment;
pub mod files;
mod funding;
pub mod http;
mod inbox;
pub mod peers;
pub mod tracking;
pub mod wallet;

use std::{
    fs,
    io::ErrorKind,
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use drex_atomic_ccb::{
    messages::{Contact, Identity, MAX_ENVELOPE_SIZE, MessageKind, ReceivedMessage, Role},
    offer::decode_message,
};
use miden_protocol::{
    Hasher, Word,
    account::{AccountId, auth::Signature},
    utils::serde::{Deserializable, Serializable},
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, runtime::Handle, sync::Mutex, task::spawn_blocking};

use crate::config::{listen_addr, role_api_url};
use crate::files::{private_dir, save};
use crate::http::HttpClient;

const MESSAGE_TIMEOUT: Duration = Duration::from_secs(15);
const IDENTITY: &str = "message-identity.bin";
pub const PEER_KEYS_FILE: &str = "message-peers.bin";
pub const API_TOKEN_FILE: &str = "api.token";
pub const PRIOR_CONSENT_PATH: &str = "/messages/prior-consent";

// Decode the fixed contacts individually. The SDK's array reader uses their larger in-memory size.
pub type PeerDirectory = (Word, Contact, Contact, Contact);

fn load_identity(state: &Path) -> Result<Identity> {
    Identity::from_bytes(&fs::read(state.join(IDENTITY)).context("reading message identity")?)
}

pub fn load_or_create_identity(state: &Path) -> Result<Identity> {
    let path = state.join(IDENTITY);
    match fs::read(&path) {
        Ok(bytes) => Identity::from_bytes(&bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let identity = Identity::generate();
            save(&path, &identity.to_bytes())?;
            Ok(identity)
        }
        Err(error) => Err(error.into()),
    }
}

enum MessagingPeers {
    Enrolled(peers::Peers),
    Legacy([Contact; Role::ALL.len()]),
}

pub struct Messenger {
    genesis: Word,
    role: Role,
    state: PathBuf,
    identity: Identity,
    peers: MessagingPeers,
    http: HttpClient,
    inbox: RwLock<inbox::Inbox>,
}

impl Messenger {
    pub fn load(state: &Path, genesis: Word, role: Role, account: AccountId) -> Result<Self> {
        let identity = load_identity(state)?;
        let peers = if let Some(peers) = peers::load(state, role, genesis, account)? {
            MessagingPeers::Enrolled(peers)
        } else {
            let (network, fidc, scd, borrower): PeerDirectory = decode_message(
                &fs::read(state.join(PEER_KEYS_FILE)).context("reading message peer keys")?,
            )?;
            let contacts = [fidc, scd, borrower];
            ensure!(
                network == genesis,
                "message peers belong to a different chain"
            );
            ensure!(
                contacts[role as usize] == identity.contact(),
                "local message identity differs from the registered keys"
            );
            MessagingPeers::Legacy(contacts)
        };
        Ok(Self {
            genesis,
            role,
            state: state.to_owned(),
            identity,
            peers,
            http: HttpClient::default(),
            inbox: RwLock::new(inbox::Inbox::load(state, role)?),
        })
    }

    pub fn check_peer_account(&self, role: Role, account: AccountId) -> Result<()> {
        if let Some(peer) = self.enrolled_peer(role) {
            ensure!(
                account == peer.account,
                "account differs from the enrolled {}",
                role.name()
            );
        }
        Ok(())
    }

    pub fn check_ccb_issuer(&self, issuer: AccountId) -> Result<()> {
        if let Some(scd) = self.enrolled_peer(Role::Scd) {
            ensure!(
                Some(issuer) == scd.issuer,
                "issuer differs from the enrolled SCD's issuer"
            );
        }
        Ok(())
    }

    fn enrolled_peer(&self, role: Role) -> Option<&peers::Peer> {
        match &self.peers {
            MessagingPeers::Enrolled(peers) => peers[role as usize].as_ref(),
            MessagingPeers::Legacy(_) => None,
        }
    }

    fn contact(&self, role: Role) -> Option<&Contact> {
        match &self.peers {
            MessagingPeers::Enrolled(peers) => peers[role as usize].as_ref().map(|peer| &peer.keys),
            MessagingPeers::Legacy(contacts) => Some(&contacts[role as usize]),
        }
    }

    pub async fn send(&self, kind: MessageKind, payload: Vec<u8>) -> Result<Word> {
        self.deliver(kind, payload, false).await
    }

    /// Retry the same envelope until this recipient acknowledges it.
    pub async fn deliver_once(&self, kind: MessageKind, payload: Vec<u8>) -> Result<Word> {
        self.deliver(kind, payload, true).await
    }

    /// Recover the original signature from the SCD without signing a new consent.
    pub async fn prior_consent(&self, commitment: Word) -> Result<(u32, Signature)> {
        let envelope = self.seal(MessageKind::ConsentRequest, commitment.to_bytes())?;
        let (status, body) = self
            .post_peer(Role::Scd, PRIOR_CONSENT_PATH, envelope)
            .await?;
        ensure!(status == StatusCode::OK, "SCD has no prior consent receipt");
        let message = self.open(&body)?;
        ensure!(
            message.kind == MessageKind::ConsentReceipt,
            "expected the prior consent receipt"
        );
        let (offer, height, signature): (Word, u32, Signature) = decode_message(&message.payload)?;
        ensure!(
            offer == commitment,
            "consent receipt names a different offer"
        );
        Ok((height, signature))
    }

    pub fn seal(&self, kind: MessageKind, payload: Vec<u8>) -> Result<Vec<u8>> {
        self.identity
            .seal(self.genesis, kind, self.message_recipient(kind)?, payload)
    }

    fn message_recipient(&self, kind: MessageKind) -> Result<&Contact> {
        let (sender, recipient) = kind.route();
        ensure!(
            sender == self.role,
            "this participant cannot send that kind of message"
        );
        self.contact(recipient).context("recipient is not enrolled")
    }

    fn outbound_path(&self, kind: MessageKind, recipient: &Contact, payload: &[u8]) -> PathBuf {
        let digest = Hasher::hash(&(self.genesis, recipient, Hasher::hash(payload)).to_bytes());
        self.state
            .join("loan/outbox")
            .join(kind.name())
            .join(format!("{digest}.bin"))
    }

    pub fn delivery_acknowledged(&self, kind: MessageKind, payload: &[u8]) -> Result<bool> {
        let recipient = self.message_recipient(kind)?;
        Ok(self
            .outbound_path(kind, recipient, payload)
            .with_extension("ack")
            .try_exists()?)
    }

    async fn deliver(&self, kind: MessageKind, payload: Vec<u8>, once: bool) -> Result<Word> {
        let recipient = kind.route().1;
        let contact = self.message_recipient(kind)?;
        let path = self.outbound_path(kind, contact, &payload);
        private_dir(path.parent().context("missing outbox directory")?)?;
        let ack = path.with_extension("ack");
        let envelope = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let bytes = self.identity.seal(self.genesis, kind, contact, payload)?;
                save(&path, &bytes)?;
                bytes
            }
            Err(error) => return Err(error.into()),
        };
        let id = Hasher::hash(&envelope);
        if once && ack.try_exists()? {
            return Ok(id);
        }
        let (status, _) = self.post_peer(recipient, "/messages", envelope).await?;
        ensure!(
            status == StatusCode::NO_CONTENT,
            "recipient rejected the issuance message"
        );
        if once {
            save(&ack, &id.to_bytes())?;
        }
        Ok(id)
    }

    async fn post_peer(
        &self,
        recipient: Role,
        endpoint: &str,
        envelope: Vec<u8>,
    ) -> Result<(StatusCode, Bytes)> {
        let url = match self.enrolled_peer(recipient) {
            Some(peer) => format!("{}{endpoint}", peer.url),
            None => format!("{}{endpoint}", role_api_url(recipient)?),
        };
        let request = axum::http::Request::post(url).body(Bytes::from(envelope))?;
        self.http
            .send(request, MESSAGE_TIMEOUT)
            .await
            .context("delivering a participant message")
    }

    /// V1 has no loan header. Resolve messages using their authenticated contents, including
    /// deliveries saved by older services. Atomic inbox writes make concurrent delivery safe.
    pub fn find_message<T: Deserializable + Serializable, R>(
        &self,
        kind: MessageKind,
        key: Word,
        mut select: impl FnMut(T) -> Option<R>,
    ) -> Result<Option<R>> {
        self.scan_messages(kind, key, |payload| {
            select(payload).map_or(ControlFlow::Continue(()), ControlFlow::Break)
        })
    }

    /// A repeated consent or offer can carry a newer snapshot of the same signing account.
    /// Select by its account nonce so delivery order cannot revive a stale witness.
    pub fn latest_witness<T: Deserializable + Serializable, R>(
        &self,
        kind: MessageKind,
        key: Word,
        mut select: impl FnMut(T) -> Option<(u64, R)>,
    ) -> Result<Option<R>> {
        let mut newest = None;
        self.scan_messages(kind, key, |payload| {
            if let Some((nonce, value)) = select(payload)
                && newest
                    .as_ref()
                    .is_none_or(|(previous, _)| nonce > *previous)
            {
                newest = Some((nonce, value));
            }
            ControlFlow::<()>::Continue(())
        })?;
        Ok(newest.map(|(_, value)| value))
    }

    fn scan_messages<T: Deserializable + Serializable, R>(
        &self,
        kind: MessageKind,
        key: Word,
        mut visit: impl FnMut(T) -> ControlFlow<R>,
    ) -> Result<Option<R>> {
        let ids = self
            .inbox
            .read()
            .map_err(|_| anyhow::anyhow!("inbox lock poisoned"))?
            .messages(kind, key)
            .to_vec();
        for id in ids {
            let bytes = inbox::read(&self.state, kind, id)?;
            if let Ok(payload) = decode_message(&bytes)
                && let ControlFlow::Break(found) = visit(payload)
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    pub fn open(&self, envelope: &[u8]) -> Result<ReceivedMessage> {
        self.identity
            .open(self.genesis, self.role, |role| self.contact(role), envelope)
    }

    pub fn receive(&self, envelope: &[u8]) -> Result<ReceivedMessage> {
        let message = self.open(envelope)?;
        ensure!(
            !matches!(
                message.kind,
                MessageKind::ConsentRequest | MessageKind::ConsentReceipt
            ),
            "unexpected consent lookup in the issuance inbox"
        );
        let id = Hasher::hash(envelope);
        self.inbox
            .write()
            .map_err(|_| anyhow::anyhow!("inbox lock poisoned"))?
            .record(&self.state, message.kind, id, &message.payload)?;
        Ok(message)
    }

    pub fn inbox(self: Arc<Self>) -> Router {
        Router::new()
            .route("/messages", post(receive))
            .with_state(self)
    }
}

async fn receive(State(messenger): State<Arc<Messenger>>, bytes: Bytes) -> StatusCode {
    match messenger.receive(&bytes) {
        Ok(_) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::BAD_REQUEST,
    }
}

/// Serve wallet operations and the authenticated message inbox on the same HTTP listener.
pub async fn serve(messenger: Arc<Messenger>, operations: Router, inbox: Router) -> Result<()> {
    if matches!(&messenger.peers, MessagingPeers::Legacy(_)) {
        for kind in MessageKind::ALL {
            let (sender, recipient) = kind.route();
            if sender == messenger.role {
                role_api_url(recipient)?;
            }
        }
    }
    let operations = require_token(operations, &messenger.state)?;
    let app = operations
        .merge(inbox)
        .layer(DefaultBodyLimit::max(MAX_ENVELOPE_SIZE));
    let listener = TcpListener::bind(listen_addr()?).await?;
    fs::write(messenger.state.join("ready"), [])?;
    axum::serve(listener, app).await?;
    Ok(())
}

/// Require the bearer token in the state directory on every route, except in the local web
/// demo where `LIFT_DEMO_API=1` opens the API.
pub fn require_token(routes: Router, state: &Path) -> Result<Router> {
    if config::demo_api() {
        return Ok(routes);
    }
    let token = fs::read_to_string(state.join(API_TOKEN_FILE)).context("reading the API token")?;
    let token = token.trim();
    ensure!(!token.is_empty(), "missing API token");
    let auth = HeaderValue::from_str(&format!("Bearer {token}"))?;
    Ok(routes.route_layer(middleware::from_fn_with_state(auth, authorize)))
}

async fn authorize(State(token): State<HeaderValue>, request: Request, next: Next) -> Response {
    if request
        .headers()
        .get(AUTHORIZATION)
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
    {
        return next.run(request).await;
    }
    StatusCode::UNAUTHORIZED.into_response()
}

/// Serialize wallet mutations and keep the SDK's non-Send sync future on one thread.
pub async fn run_operation<T, R, F>(state: Arc<Mutex<T>>, operation: F) -> Result<R, ApiError>
where
    T: Send + 'static,
    R: Send + 'static,
    F: AsyncFnOnce(&mut T) -> Result<R> + Send + 'static,
{
    let mut state = state.lock_owned().await;
    spawn_blocking(move || Handle::current().block_on(operation(&mut state)))
        .await?
        .map_err(ApiError::from)
}

pub struct ApiError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, self.0.to_string()).into_response()
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use tower::ServiceExt;

    use super::*;

    async fn post_envelope(app: Router, envelope: Vec<u8>) -> Result<StatusCode> {
        let request = Request::post("/messages").body(Body::from(envelope))?;
        Ok(app.oneshot(request).await?.status())
    }

    #[tokio::test]
    async fn only_the_intended_inbox_accepts_the_original_envelope() -> Result<()> {
        let work = tempfile::tempdir()?;
        let [fidc, scd, borrower] = Role::ALL.map(|_| Identity::generate());
        let genesis = Word::empty();
        let peers = (genesis, fidc.contact(), scd.contact(), borrower.contact());
        for (role, identity) in [(Role::Scd, scd), (Role::Borrower, borrower)] {
            let state = work.path().join(role.name());
            private_dir(&state)?;
            save(&state.join(IDENTITY), &identity.to_bytes())?;
            save(&state.join(PEER_KEYS_FILE), &peers.to_bytes())?;
        }
        let account =
            bootstrap::create_wallet([0; 32], miden_protocol::account::AccountType::Private, None)?
                .account()
                .id();
        let load = |role: Role| {
            Messenger::load(&work.path().join(role.name()), genesis, role, account).map(Arc::new)
        };
        let scd = load(Role::Scd)?;
        let borrower = load(Role::Borrower)?;
        let kind = MessageKind::Reserve;
        let payload = b"private reserve\0".to_vec();
        let envelope = fidc.seal(genesis, kind, &peers.2, payload.to_bytes())?;
        let mut tampered = envelope.clone();
        *tampered.last_mut().unwrap() ^= 1;

        assert_eq!(
            post_envelope(borrower.clone().inbox(), envelope.clone()).await?,
            StatusCode::BAD_REQUEST
        );
        assert!(!inbox::directory(&borrower.state, kind).exists());
        assert_eq!(
            post_envelope(scd.clone().inbox(), tampered).await?,
            StatusCode::BAD_REQUEST
        );
        assert!(!inbox::directory(&scd.state, kind).exists());
        let id = Hasher::hash(&envelope);
        assert_eq!(
            post_envelope(scd.clone().inbox(), envelope).await?,
            StatusCode::NO_CONTENT
        );
        assert_eq!(inbox::read(&scd.state, kind, id)?, payload.to_bytes());
        Ok(())
    }
}
