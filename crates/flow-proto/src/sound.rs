//! Sound packets. Each one carries the newest piece of sound and repeats the ones before
//! it, so that a lost packet is made good by the next one.
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 1 | Datagram kind, 3 for sound |
//! | 1 | Flags: bit 0 nothing plays after this, the rest reserved |
//! | 1 | Number of pieces |
//! | 4 | Number of the newest piece, wraps around |
//! | 8 | When its sound began, in microseconds on the host's clock |
//! | rest | The pieces, the newest one first: length (2 bytes) and Opus data |
//!
//! Every piece is 5 ms of stereo sound with 48,000 samples per second. The numbers go on
//! without a gap when nothing plays for a while.

use crate::{Error, read::Reader};

/// The first byte of a sound datagram.
pub const KIND: u8 = 3;
/// The most pieces in one packet.
pub const MAX_PIECES: usize = 4;
/// Opus never makes a longer one.
pub const MAX_PIECE: usize = 1275;

const LAST: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    /// Of the first piece. Each following one is one lower.
    pub number: u32,
    pub captured: u64,
    /// Nothing plays after this, so what is missing then is not lost.
    pub last: bool,
    pub pieces: Vec<&'a [u8]>,
}

fn check(pieces: usize) -> Result<(), Error> {
    match pieces {
        0 => Err(Error::Invalid("number of pieces")),
        1..=MAX_PIECES => Ok(()),
        _ => Err(Error::TooLarge("number of pieces")),
    }
}

fn check_piece(len: usize) -> Result<(), Error> {
    match len {
        0 => Err(Error::Invalid("piece length")),
        1..=MAX_PIECE => Ok(()),
        _ => Err(Error::TooLarge("piece length")),
    }
}

impl<'a> Packet<'a> {
    pub fn to_datagram(&self) -> Result<Vec<u8>, Error> {
        check(self.pieces.len())?;
        let mut datagram = vec![KIND, u8::from(self.last) * LAST, self.pieces.len() as u8];
        datagram.extend(self.number.to_be_bytes());
        datagram.extend(self.captured.to_be_bytes());
        for piece in &self.pieces {
            check_piece(piece.len())?;
            datagram.extend((piece.len() as u16).to_be_bytes());
            datagram.extend(*piece);
        }
        Ok(datagram)
    }

    pub fn parse(datagram: &'a [u8]) -> Result<Self, Error> {
        let mut reader = Reader(datagram);
        if reader.u8()? != KIND {
            return Err(Error::Invalid("datagram kind"));
        }
        let last = reader.u8()? & LAST != 0;
        let count = reader.u8()?.into();
        check(count)?;
        let (number, captured) = (reader.u32()?, reader.u64()?);
        let pieces = (0..count).map(|_| {
            let len = reader.u16()?.into();
            check_piece(len)?;
            reader.bytes(len)
        });
        Ok(Self {
            number,
            captured,
            last,
            pieces: pieces.collect::<Result<_, _>>()?,
        })
    }
}
