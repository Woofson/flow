//! The keys by which computers know each other.
//!
//! Every host and client has one Ed25519 key pair. There are no certificates: like
//! with SSH, a computer is trusted because its public key is on a list.

use std::{fmt, str::FromStr, sync::Arc};

use aws_lc_rs::{rand::SystemRandom, signature::Ed25519KeyPair};
use rustls::{
    crypto::aws_lc_rs::sign::any_eddsa_type,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    sign::CertifiedKey,
};

/// What comes before the 32 bytes of an Ed25519 key in its standard form (RFC 8410).
const PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0];

/// Names a computer. It is not secret, and is written as 64 hexadecimal digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey([u8; 32]);

impl PublicKey {
    pub(crate) fn from_der(der: &[u8]) -> Option<Self> {
        der.strip_prefix(&PREFIX)?.try_into().ok().map(Self)
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({self})")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidKey;

impl fmt::Display for InvalidKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "this is not a Remote Flow key")
    }
}

impl std::error::Error for InvalidKey {}

impl FromStr for PublicKey {
    type Err = InvalidKey;

    fn from_str(text: &str) -> Result<Self, InvalidKey> {
        let text = text.trim().as_bytes();
        if text.len() != 64 {
            return Err(InvalidKey);
        }
        let digit = |c: u8| char::from(c).to_digit(16).ok_or(InvalidKey);
        let mut key = [0; 32];
        for (byte, pair) in key.iter_mut().zip(text.chunks_exact(2)) {
            *byte = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
        }
        Ok(Self(key))
    }
}

/// This computer's key pair.
#[derive(Clone)]
pub struct Identity {
    pub(crate) key: Arc<CertifiedKey>,
    public: PublicKey,
}

impl Identity {
    /// Makes a new key pair and returns it with its secret bytes. Whoever has those
    /// can pose as this computer, so only its user may be able to read them.
    pub fn generate() -> Result<(Self, Vec<u8>), InvalidKey> {
        let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new());
        let secret = secret.map_err(|_| InvalidKey)?.as_ref().to_vec();
        Ok((Self::from_secret(&secret)?, secret))
    }

    pub fn from_secret(secret: &[u8]) -> Result<Self, InvalidKey> {
        let key = any_eddsa_type(&PrivatePkcs8KeyDer::from(secret)).map_err(|_| InvalidKey)?;
        let der = key.public_key().ok_or(InvalidKey)?.to_vec();
        let public = PublicKey::from_der(&der).ok_or(InvalidKey)?;
        let key = CertifiedKey::new(vec![CertificateDer::from(der)], key);
        Ok(Self {
            key: Arc::new(key),
            public,
        })
    }

    pub fn public(&self) -> PublicKey {
        self.public
    }
}

/// Never shows the secret part.
impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.public)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_survive_being_saved_and_written_down() {
        let (identity, secret) = Identity::generate().unwrap();
        assert_eq!(
            Identity::from_secret(&secret).unwrap().public(),
            identity.public()
        );
        let text = identity.public().to_string();
        assert_eq!(
            format!(" {}\n", text.to_uppercase()).parse(),
            Ok(identity.public())
        );
        assert_ne!(Identity::generate().unwrap().0.public(), identity.public());
    }

    #[test]
    fn other_text_is_refused() {
        for text in ["", "abc", &"g".repeat(64), &"a".repeat(63), &"ø".repeat(32)] {
            assert_eq!(text.parse::<PublicKey>(), Err(InvalidKey), "{text}");
        }
        assert!(Identity::from_secret(b"not a key").is_err());
    }
}
