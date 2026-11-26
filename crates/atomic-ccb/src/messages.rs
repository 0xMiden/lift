//! Authenticated, recipient-encrypted messages for off-chain CCB handoffs.

use std::str::FromStr;

use anyhow::{Result, ensure};
use miden_protocol::{
    Hasher, Word,
    crypto::{
        dsa::eddsa_25519_sha512::{KeyExchangeKey, PublicKey, Signature, SigningKey},
        ies::{SealedMessage, SealingKey, UnsealingKey},
    },
    utils::serde::Serializable,
};

use crate::offer::decode_message;

const DOMAIN: &[u8] = b"LIFT_ISSUANCE_MESSAGE_V1";
pub const MAX_PAYLOAD_SIZE: usize = 16 * 1024 * 1024;
pub const MAX_ENVELOPE_SIZE: usize = MAX_PAYLOAD_SIZE + 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Fidc,
    Scd,
    Borrower,
}

impl Role {
    pub const ALL: [Self; 3] = [Self::Fidc, Self::Scd, Self::Borrower];

    pub fn name(self) -> &'static str {
        match self {
            Self::Fidc => "fidc",
            Self::Scd => "scd",
            Self::Borrower => "borrower",
        }
    }
}

impl FromStr for Role {
    type Err = &'static str;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|role| role.name() == name)
            .ok_or("unknown participant")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MessageKind {
    Reserve = 0,
    Offer = 1,
    Acceptance = 2,
    BorrowerClaim = 3,
    FidcClaim = 4,
    ConsentRequest = 5,
    ConsentReceipt = 6,
}

impl MessageKind {
    pub const ALL: [Self; 7] = [
        Self::Reserve,
        Self::Offer,
        Self::Acceptance,
        Self::BorrowerClaim,
        Self::FidcClaim,
        Self::ConsentRequest,
        Self::ConsentReceipt,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Reserve => "reserve",
            Self::Offer => "offer",
            Self::Acceptance => "acceptance",
            Self::BorrowerClaim => "borrower-claim",
            Self::FidcClaim => "fidc-claim",
            Self::ConsentRequest => "consent-request",
            Self::ConsentReceipt => "consent-receipt",
        }
    }

    pub fn route(self) -> (Role, Role) {
        use Role::{Borrower, Fidc, Scd};
        match self {
            Self::Reserve => (Fidc, Scd),
            Self::Offer | Self::BorrowerClaim | Self::ConsentReceipt => (Scd, Borrower),
            Self::Acceptance | Self::ConsentRequest => (Borrower, Scd),
            Self::FidcClaim => (Scd, Fidc),
        }
    }
}

impl FromStr for MessageKind {
    type Err = &'static str;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.name() == name)
            .ok_or("unknown issuance message kind")
    }
}

/// Public signing and encryption keys in that order.
pub type Contact = (PublicKey, PublicKey);

pub struct Identity {
    signing: SigningKey,
    decryption: KeyExchangeKey,
}

pub struct ReceivedMessage {
    pub kind: MessageKind,
    pub payload: Vec<u8>,
}

impl Identity {
    pub fn generate() -> Self {
        Self {
            signing: SigningKey::new(),
            decryption: KeyExchangeKey::new(),
        }
    }

    pub fn contact(&self) -> Contact {
        (self.signing.public_key(), self.decryption.public_key())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.signing.to_bytes();
        self.decryption.write_into(&mut bytes);
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let (signing, decryption) = decode_message(bytes)?;
        Ok(Self {
            signing,
            decryption,
        })
    }

    pub fn seal(
        &self,
        genesis: Word,
        kind: MessageKind,
        recipient: &Contact,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.seal_as(DOMAIN, genesis, kind as u8, recipient, payload)
    }

    pub fn open<'a>(
        &self,
        genesis: Word,
        role: Role,
        contact: impl FnOnce(Role) -> Option<&'a Contact>,
        bytes: &[u8],
    ) -> Result<ReceivedMessage> {
        let mut kind = None;
        let (_, payload) = self.open_as(DOMAIN, genesis, bytes, |tag| {
            let found = *MessageKind::ALL
                .get(usize::from(tag))
                .ok_or_else(|| anyhow::anyhow!("unknown issuance message kind"))?;
            let (sender, recipient) = found.route();
            ensure!(recipient == role, "unexpected issuance message recipient");
            kind = Some(found);
            Ok(contact(sender))
        })?;
        let kind = kind.ok_or_else(|| anyhow::anyhow!("unknown issuance message kind"))?;
        Ok(ReceivedMessage { kind, payload })
    }

    /// Sign `payload` under a one-byte `tag` and encrypt it to `recipient`. `domain` separates
    /// the message families that share this envelope, and with `genesis` binds a message to
    /// one chain. The signature also covers the recipient's key.
    pub fn seal_as(
        &self,
        domain: &[u8],
        genesis: Word,
        tag: u8,
        recipient: &Contact,
        payload: Vec<u8>,
    ) -> Result<Vec<u8>> {
        ensure!(
            payload.len() <= MAX_PAYLOAD_SIZE,
            "issuance message exceeds the size limit"
        );
        let context = context(domain, genesis);
        let signature = self
            .signing
            .sign(commitment(&context, tag, &recipient.1, &payload));
        let plaintext = (tag, signature, payload).to_bytes();
        let encryption = SealingKey::X25519XChaCha20Poly1305(recipient.1.clone());
        Ok(encryption
            .seal_bytes_with_associated_data(&mut rand::rng(), &plaintext, &context)?
            .to_bytes())
    }

    /// Decrypt an envelope and return its tag and payload, if the contact that `sender` names
    /// for the tag signed it. `sender` rejects a tag this recipient does not accept.
    pub fn open_as<'a>(
        &self,
        domain: &[u8],
        genesis: Word,
        bytes: &[u8],
        sender: impl FnOnce(u8) -> Result<Option<&'a Contact>>,
    ) -> Result<(u8, Vec<u8>)> {
        ensure!(
            bytes.len() <= MAX_ENVELOPE_SIZE,
            "issuance envelope exceeds the size limit"
        );
        let envelope: SealedMessage = decode_message(bytes)?;
        let context = context(domain, genesis);
        let decryption = UnsealingKey::X25519XChaCha20Poly1305(self.decryption.clone());
        let plaintext = decryption.unseal_bytes_with_associated_data(envelope, &context)?;
        let (tag, signature, payload): (u8, Signature, Vec<u8>) = decode_message(&plaintext)?;
        let contact = sender(tag)?;
        ensure!(
            payload.len() <= MAX_PAYLOAD_SIZE,
            "issuance message exceeds the size limit"
        );
        let signed = commitment(&context, tag, &self.decryption.public_key(), &payload);
        ensure!(
            contact.is_some_and(|(key, _)| key.verify(signed, &signature)),
            "issuance message sender authentication failed"
        );
        Ok((tag, payload))
    }
}

fn context(domain: &[u8], genesis: Word) -> Vec<u8> {
    let mut context = domain.to_vec();
    genesis.write_into(&mut context);
    context
}

fn commitment(context: &[u8], tag: u8, recipient: &PublicKey, payload: &[u8]) -> Word {
    let mut bytes = context.to_vec();
    bytes.push(tag);
    recipient.write_into(&mut bytes);
    bytes.extend_from_slice(payload);
    Hasher::hash(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encryption_to_the_scd_does_not_authorize_a_borrower_to_send_a_fidc_reserve() -> Result<()> {
        let [fidc, scd, borrower] = Role::ALL.map(|_| Identity::generate());
        let peers = [fidc.contact(), scd.contact(), borrower.contact()];
        let contact = |role: Role| peers.get(role as usize);
        let scd_contact = &peers[Role::Scd as usize];
        let reserve = Vec::from(b"private reserve payload\0".as_slice());
        let genesis = Word::empty();
        let message = fidc.seal(genesis, MessageKind::Reserve, scd_contact, reserve.clone())?;
        assert_eq!(
            scd.open(genesis, Role::Scd, contact, &message)?.payload,
            reserve
        );

        let impersonation = borrower.seal(genesis, MessageKind::Reserve, scd_contact, reserve)?;
        let error = scd
            .open(genesis, Role::Scd, contact, &impersonation)
            .err()
            .expect("an encrypted reserve from the borrower must be rejected");
        assert_eq!(
            error.to_string(),
            "issuance message sender authentication failed"
        );
        Ok(())
    }
}
