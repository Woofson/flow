//! SPAKE2, as in AWS-LC and BoringSSL: two sides that know the same short code agree on a
//! key. Whoever listens learns nothing about the code, and whoever takes part can try one
//! code each time.
//!
//! It does not say whether the other side had the same code. The keys differ then, and the
//! caller has to compare them without sending them.

use std::ptr::NonNull;

use aws_lc_sys::{
    SPAKE2_CTX, SPAKE2_CTX_free, SPAKE2_CTX_new, SPAKE2_generate_msg, SPAKE2_process_msg,
    spake2_role_t_spake2_role_alice as ALICE, spake2_role_t_spake2_role_bob as BOB,
};

/// What each side sends to the other one.
pub const SHARE: usize = 32;
pub const KEY: usize = 64;

/// The two sides have to be different ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Client,
    Host,
}

/// One exchange, which can be used once.
pub struct Exchange(NonNull<SPAKE2_CTX>);

impl Exchange {
    /// Returns what the other side has to get. `me` and `other` name the two sides, and the
    /// keys only become the same if both sides agree about that too. `None` if there is no
    /// memory left.
    pub fn begin(role: Role, me: &[u8], other: &[u8], code: &[u8]) -> Option<(Self, [u8; SHARE])> {
        let role = match role {
            Role::Client => ALICE,
            Role::Host => BOB,
        };
        // SAFETY: both pointers are valid for the length beside them, and the library copies
        // what they lead to.
        let new =
            unsafe { SPAKE2_CTX_new(role, me.as_ptr(), me.len(), other.as_ptr(), other.len()) };
        let exchange = Self(NonNull::new(new)?);
        let (mut share, mut len) = ([0; SHARE], 0);
        // SAFETY: the context is valid until it is dropped. The library writes at most
        // `share.len()` bytes, and reads `code.len()` bytes of the code.
        let done = unsafe {
            SPAKE2_generate_msg(
                exchange.0.as_ptr(),
                share.as_mut_ptr(),
                &mut len,
                share.len(),
                code.as_ptr(),
                code.len(),
            )
        };
        (done == 1 && len == SHARE).then_some((exchange, share))
    }

    /// Takes what the other side has sent. `None` if that cannot come from this exchange.
    pub fn finish(self, share: &[u8; SHARE]) -> Option<[u8; KEY]> {
        let (mut key, mut len) = ([0; KEY], 0);
        // SAFETY: the context is valid until it is dropped, and has made its own share. The
        // library writes at most `key.len()` bytes, and reads `share.len()` bytes.
        let done = unsafe {
            SPAKE2_process_msg(
                self.0.as_ptr(),
                key.as_mut_ptr(),
                &mut len,
                key.len(),
                share.as_ptr(),
                share.len(),
            )
        };
        (done == 1 && len == KEY).then_some(key)
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        // SAFETY: it comes from `SPAKE2_CTX_new`, and nothing uses it after this.
        unsafe { SPAKE2_CTX_free(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Names<'a> = (&'a [u8], &'a [u8]);

    fn keys(codes: [&[u8]; 2], client: Names, host: Names) -> [[u8; KEY]; 2] {
        let (a, from_a) = Exchange::begin(Role::Client, client.0, client.1, codes[0]).unwrap();
        let (b, from_b) = Exchange::begin(Role::Host, host.0, host.1, codes[1]).unwrap();
        [a.finish(&from_b).unwrap(), b.finish(&from_a).unwrap()]
    }

    #[test]
    fn only_the_same_code_and_names_give_the_same_key() {
        let same = |codes, client, host| {
            let [a, b] = keys(codes, client, host);
            a == b
        };
        let (code, c, h, m): (&[u8], &[u8], &[u8], &[u8]) = (b"482913", b"c", b"h", b"m");
        assert!(same([code; 2], (c, h), (h, c)));
        assert!(same([b""; 2], (b"", b""), (b"", b"")));
        assert!(!same([code, b"482914"], (c, h), (h, c)));
        // Somebody between them, who has a key of their own.
        assert!(!same([code; 2], (c, m), (h, c)));
        assert!(!same([code; 2], (c, h), (h, m)));
        assert_ne!(
            keys([code; 2], (c, h), (h, c)),
            keys([code; 2], (c, h), (h, c))
        );
    }

    #[test]
    fn two_sides_with_the_same_role_do_not_agree() {
        let begin = || Exchange::begin(Role::Client, b"x", b"x", b"482913").unwrap();
        let ((a, from_a), (b, from_b)) = (begin(), begin());
        assert_ne!(a.finish(&from_b), b.finish(&from_a));
        // Nor somebody who sends back what comes.
        let (a, from_a) = begin();
        let (b, from_b) = begin();
        assert_ne!(a.finish(&from_a), b.finish(&from_b));
    }

    #[test]
    fn any_bytes_are_safe() {
        let mut state = 1_u32;
        let mut refused = 0;
        for _ in 0..500 {
            let share = std::array::from_fn(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            });
            let (own, _) = Exchange::begin(Role::Host, b"h", b"c", b"482913").unwrap();
            refused += u32::from(own.finish(&share).is_none());
        }
        // About half of all numbers are not points on the curve.
        assert!((150..350).contains(&refused), "{refused}");
    }
}
