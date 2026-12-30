//! The keys by which computers know each other.
//!
//! Every host and client has one ML-DSA-65 key pair, which resists quantum computers.
//! There are no certificates: like with SSH, a computer is trusted because its key is on
//! a list. The keys are long, so people and lists use a fingerprint.

use std::{fmt, str::FromStr, sync::Arc};

use aws_lc_rs::{
    digest::{SHA256, digest},
    signature::{ML_DSA_65_SIGNING, PqdsaKeyPair},
};
use rustls::{
    crypto::aws_lc_rs::sign::any_supported_type,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    sign::CertifiedKey,
};

/// What comes before the bytes of an ML-DSA-65 key in its standard form.
const PREFIX: [u8; 22] = [
    0x30, 0x82, 0x07, 0xb2, 0x30, 0x0b, 6, 9, 0x60, 0x86, 0x48, 1, 0x65, 3, 4, 3, 0x12, 3, 0x82,
    0x07, 0xa1, 0,
];
const KEY_LEN: usize = 1952;

/// Names a computer: the SHA-256 of its public key in standard form. It is not secret,
/// and is written as 64 hexadecimal digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    /// `None` if this is any other kind of key.
    pub(crate) fn from_der(der: &[u8]) -> Option<Self> {
        if der.strip_prefix(&PREFIX)?.len() != KEY_LEN {
            return None;
        }
        digest(&SHA256, der).as_ref().try_into().ok().map(Self)
    }
}

impl AsRef<[u8]> for Fingerprint {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({self})")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidKey;

impl fmt::Display for InvalidKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "this is not a Remote key or fingerprint")
    }
}

impl std::error::Error for InvalidKey {}

impl FromStr for Fingerprint {
    type Err = InvalidKey;

    fn from_str(text: &str) -> Result<Self, InvalidKey> {
        let text = text.trim().as_bytes();
        if text.len() != 64 {
            return Err(InvalidKey);
        }
        let digit = |c: u8| char::from(c).to_digit(16).ok_or(InvalidKey);
        let mut key = [0; 32];
        for (byte, pair) in key.iter_mut().zip(text.as_chunks::<2>().0) {
            *byte = (digit(pair[0])? * 16 + digit(pair[1])?) as u8;
        }
        Ok(Self(key))
    }
}

/// This computer's key pair.
#[derive(Clone)]
pub struct Identity {
    pub(crate) key: Arc<CertifiedKey>,
    fingerprint: Fingerprint,
}

impl Identity {
    /// Makes a new key pair and returns it with its secret bytes. Whoever has those
    /// can pose as this computer, so only its user may be able to read them.
    pub fn generate() -> Result<(Self, Vec<u8>), InvalidKey> {
        let pair = PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).map_err(|_| InvalidKey)?;
        let secret = pair.to_pkcs8v1().map_err(|_| InvalidKey)?.as_ref().to_vec();
        Ok((Self::from_secret(&secret)?, secret))
    }

    pub fn from_secret(secret: &[u8]) -> Result<Self, InvalidKey> {
        let key = any_supported_type(&PrivatePkcs8KeyDer::from(secret).into());
        let key = key.map_err(|_| InvalidKey)?;
        let der = key.public_key().ok_or(InvalidKey)?.to_vec();
        let fingerprint = Fingerprint::from_der(&der).ok_or(InvalidKey)?;
        let key = CertifiedKey::new(vec![CertificateDer::from(der)], key);
        Ok(Self {
            key: Arc::new(key),
            fingerprint,
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }
}

/// Never shows the secret part.
impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.fingerprint)
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::{rand::SystemRandom, signature::Ed25519KeyPair};

    use super::*;

    #[test]
    fn keys_survive_being_saved_and_written_down() {
        let (identity, secret) = Identity::generate().unwrap();
        assert_eq!(
            Identity::from_secret(&secret).unwrap().fingerprint(),
            identity.fingerprint()
        );
        let text = identity.fingerprint().to_string();
        assert_eq!(
            format!(" {}\n", text.to_uppercase()).parse(),
            Ok(identity.fingerprint())
        );
        assert_ne!(
            Identity::generate().unwrap().0.fingerprint(),
            identity.fingerprint()
        );
    }

    #[test]
    fn keys_that_do_not_resist_quantum_computers_are_refused() {
        let old = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        assert!(any_supported_type(&PrivatePkcs8KeyDer::from(old.as_ref()).into()).is_ok());
        assert_eq!(Identity::from_secret(old.as_ref()).err(), Some(InvalidKey));
    }

    #[test]
    fn other_text_is_refused() {
        for text in ["", "abc", &"g".repeat(64), &"a".repeat(63), &"ø".repeat(32)] {
            assert_eq!(text.parse::<Fingerprint>(), Err(InvalidKey), "{text}");
        }
        assert!(Identity::from_secret(b"not a key").is_err());
    }
}
