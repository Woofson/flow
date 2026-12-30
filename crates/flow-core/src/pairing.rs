//! How a host and a client that do not know each other find out that the same person sits at
//! both: the host shows a short code, and that person types it on the client.
//!
//! The code is never sent. Both sides prove that they know it with an exchange that includes
//! the keys of both, so that a computer between them, which has other keys, fails.

use std::{fmt, net::SocketAddr, str::FromStr, time::Duration};

use aws_lc_rs::{
    constant_time::verify_slices_are_equal,
    hmac::{self, HMAC_SHA256},
    rand,
};
use flow_pake::Exchange;
pub use flow_pake::Role;
use flow_proto::control::Message;
use tokio::time::timeout;

use crate::{
    connection::{Error, connect_to_pair},
    identity::{Fingerprint, Identity},
};

/// A code works for this long.
pub const LIFE: Duration = Duration::from_secs(120);
/// After so many wrong ones, nobody can use the code any more.
pub const TRIES: u32 = 3;
/// All that is left to do when the code has been typed.
pub const EXCHANGE_LIMIT: Duration = Duration::from_secs(5);
/// Longer names are cut.
const MAX_NAME: usize = 64;

/// Six digits.
#[derive(Clone, PartialEq, Eq)]
pub struct Code([u8; 6]);

impl Code {
    pub fn new() -> Self {
        // Numbers at the end would make some codes more likely.
        const FAIR: u32 = u32::MAX - u32::MAX % 1_000_000;
        let number = loop {
            let number = u32::from_be_bytes(random());
            if number < FAIR {
                break number % 1_000_000;
            }
        };
        let digit = |n: usize| b'0' + (number / 10_u32.pow(5 - n as u32) % 10) as u8;
        Self(std::array::from_fn(digit))
    }
}

impl Default for Code {
    fn default() -> Self {
        Self::new()
    }
}

/// In two halves, which are easier to read.
impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, digit) in self.0.iter().enumerate() {
            let gap = if n == 3 { " " } else { "" };
            write!(f, "{gap}{}", char::from(*digit))?;
        }
        Ok(())
    }
}

/// Never shows it, so that it does not get into a log.
impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Code")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotACode;

impl fmt::Display for NotACode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a code has 6 digits")
    }
}

impl std::error::Error for NotACode {}

impl FromStr for Code {
    type Err = NotACode;

    fn from_str(text: &str) -> Result<Self, NotACode> {
        let typed = text
            .bytes()
            .filter(|b| !matches!(b, b' ' | b'-' | b'\r' | b'\n'));
        let digits: Vec<_> = typed.collect();
        let digits: [u8; 6] = digits.try_into().map_err(|_| NotACode)?;
        let all = digits.iter().all(u8::is_ascii_digit);
        all.then_some(Self(digits)).ok_or(NotACode)
    }
}

/// Lets one part of a host show another one that it belongs to it. It is random, and written
/// as 64 hexadecimal digits.
#[derive(Clone)]
pub struct Token([u8; 32]);

impl Token {
    pub fn new() -> Self {
        Self(random())
    }

    /// Takes the same time for every other one.
    pub fn is(&self, other: &Self) -> bool {
        verify_slices_are_equal(&self.0, &other.0).is_ok()
    }
}

impl Default for Token {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl FromStr for Token {
    type Err = NotACode;

    fn from_str(text: &str) -> Result<Self, NotACode> {
        // It has the same form as the name of a key.
        let bytes: Fingerprint = text.parse().map_err(|_| NotACode)?;
        bytes.as_ref().try_into().map(Self).map_err(|_| NotACode)
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    // The library ends the program instead of giving bad numbers.
    rand::fill(&mut bytes).expect("the system has random numbers");
    bytes
}

/// One try of one side.
pub struct Try {
    exchange: Exchange,
    role: Role,
}

/// What each side has to show the other one.
pub struct Proofs {
    key: hmac::Key,
    role: Role,
}

impl Try {
    /// Returns its share of the exchange, which the other side needs.
    pub fn begin(role: Role, me: Fingerprint, other: Fingerprint, code: &Code) -> (Self, [u8; 32]) {
        let begun = Exchange::begin(role, me.as_ref(), other.as_ref(), &code.0);
        let (exchange, share) = begun.expect("there is memory for this");
        (Self { exchange, role }, share)
    }

    /// `None` if the other side sent nonsense.
    pub fn answer(self, share: &[u8; 32]) -> Option<Proofs> {
        let key = self.exchange.finish(share)?;
        Some(Proofs {
            key: hmac::Key::new(HMAC_SHA256, &key),
            role: self.role,
        })
    }
}

impl Proofs {
    fn text(role: Role) -> &'static [u8] {
        match role {
            Role::Client => b"flow pairing: the client knows the code",
            Role::Host => b"flow pairing: the host knows the code",
        }
    }

    /// Whoever gets this can find out whether one guess is right.
    pub fn own(&self) -> [u8; 32] {
        let tag = hmac::sign(&self.key, Self::text(self.role));
        tag.as_ref().try_into().expect("SHA-256 has 32 bytes")
    }

    /// Whether the other side knows the code, and has the key that we think it has.
    pub fn check(&self, proof: &[u8; 32]) -> bool {
        let other = match self.role {
            Role::Client => Role::Host,
            Role::Host => Role::Client,
        };
        hmac::verify(&self.key, Self::text(other), proof).is_ok()
    }
}

/// Makes a name of another computer fit into a line of a list.
pub fn tidy_name(name: &str) -> String {
    let visible = name.chars().filter(|c| !c.is_control());
    let mut tidy = String::new();
    for c in visible {
        if tidy.len() + c.len_utf8() > MAX_NAME {
            break;
        }
        tidy.push(c);
    }
    tidy.trim().to_owned()
}

/// The host that shows the code, and what people call it.
#[derive(Debug, PartialEq, Eq)]
pub struct Paired {
    pub host: Fingerprint,
    pub name: String,
}

/// Pairs with the host at `address`, which shows `code`. `name` is what people call this
/// client. Has to be called within a Tokio runtime.
pub async fn pair(
    address: SocketAddr,
    identity: &Identity,
    name: &str,
    code: &Code,
) -> Result<Paired, Error> {
    let exchange = async {
        let mut host = connect_to_pair(address, identity).await?;
        let (ours, share) = Try::begin(Role::Client, identity.fingerprint(), host.key, code);
        let name = tidy_name(name);
        host.sender.send(&Message::Pair { name, share }).await?;
        let (name, share) = match host.receiver.next().await? {
            Message::Pair { name, share } => (tidy_name(&name), share),
            Message::Refused { reason } => return Err(Error::Refused(reason)),
            _ => return Err(Error::Protocol("something else than pairing")),
        };
        let proofs = ours.answer(&share).ok_or(Error::Protocol("pairing"))?;
        host.sender.send(&Message::Proof(proofs.own())).await?;
        let result = match host.receiver.next().await? {
            Message::Proof(proof) if proofs.check(&proof) => Ok(Paired {
                host: host.key,
                name,
            }),
            Message::Refused { reason } => Err(Error::Refused(reason)),
            _ => Err(Error::Protocol("the host does not know the code")),
        };
        host.datagrams.close();
        result
    };
    timeout(EXCHANGE_LIMIT, exchange)
        .await
        .unwrap_or(Err(Error::TimedOut))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Fingerprint {
        Identity::generate().unwrap().0.fingerprint()
    }

    #[test]
    fn codes_are_written_and_read() {
        let codes: Vec<_> = (0..200).map(|_| Code::new()).collect();
        assert!(codes.iter().any(|c| c != &codes[0]));
        for code in codes {
            assert_eq!(code.to_string().len(), 7);
            assert_eq!(code.to_string().parse(), Ok(code));
        }
        assert_eq!("004-213\r\n".parse(), Ok(Code(*b"004213")));
        for wrong in ["", "12345", "1234567", "12345a", "١٢٣٤٥٦", "+12345"] {
            assert_eq!(wrong.parse::<Code>(), Err(NotACode), "{wrong}");
        }
        assert_eq!(format!("{:?}", Code::new()), "Code");
    }

    #[test]
    fn tokens_are_written_and_read() {
        let token = Token::new();
        assert!(token.is(&token.to_string().parse().unwrap()));
        assert!(!token.is(&Token::new()));
        assert!("123".parse::<Token>().is_err());
    }

    #[test]
    fn names_fit_into_a_list() {
        assert_eq!(tidy_name(" my\n\tlaptop\u{7f} "), "mylaptop");
        assert_eq!(tidy_name(&"ø".repeat(99)), "ø".repeat(32));
    }

    /// Whether the host and the client are convinced.
    fn meet(codes: [&str; 2], client: [Fingerprint; 2], host: [Fingerprint; 2]) -> [bool; 2] {
        let code = |n: usize| codes[n].parse().unwrap();
        let (a, from_a) = Try::begin(Role::Client, client[0], client[1], &code(0));
        let (b, from_b) = Try::begin(Role::Host, host[0], host[1], &code(1));
        let (a, b) = (a.answer(&from_b).unwrap(), b.answer(&from_a).unwrap());
        assert_ne!(a.own(), b.own());
        // What a side has sent does not convince itself.
        assert!(!a.check(&a.own()) && !b.check(&b.own()));
        [b.check(&a.own()), a.check(&b.own())]
    }

    #[test]
    fn only_the_right_code_between_the_right_keys_convinces() {
        let (c, h, between) = (key(), key(), key());
        let right = "482913";
        assert_eq!(meet([right; 2], [c, h], [h, c]), [true; 2]);
        assert_eq!(meet([right, "482914"], [c, h], [h, c]), [false; 2]);
        // A computer between them has other keys, and passes everything on.
        assert_eq!(meet([right; 2], [c, between], [h, between]), [false; 2]);
        assert_eq!(meet([right; 2], [c, between], [h, c]), [false; 2]);
        assert_eq!(meet([right; 2], [c, h], [h, between]), [false; 2]);
    }
}
