//! Video packets. An encoded frame is cut into equal pieces, and extra pieces made
//! with Reed-Solomon can stand in for any that get lost.
//!
//! | Bytes | Field |
//! | --- | --- |
//! | 1 | Datagram kind, 1 for video |
//! | 1 | Flags: bit 0 keyframe, bits 1 and 2 profile, the rest reserved |
//! | 2 | Stream |
//! | 4 | Frame number, wraps around |
//! | 8 | Capture time in microseconds on the host's clock |
//! | 4 | Length of the frame in bytes |
//! | 2 | Number of data packets |
//! | 2 | Number of extra packets |
//! | 2 | Index of this packet, extra packets after data packets |
//! | rest | The piece itself, the same size in every packet of the frame |

use reed_solomon_simd::{ReedSolomonDecoder, ReedSolomonEncoder};

use crate::{Error, read::Reader};

/// The first byte of a video datagram.
pub const KIND: u8 = 1;
pub const HEADER_LEN: usize = 26;
/// Small enough to fit, with all headers, inside a WireGuard tunnel.
pub const DEFAULT_PIECE: usize = 1100;
/// More than an Ethernet packet can carry.
pub const MAX_PIECE: usize = 1500;
pub const MAX_FRAME: usize = 8 * 1024 * 1024;
/// Limits the data packets and the extra packets of a frame, each on its own.
pub const MAX_PACKETS: usize = 8192;

const KEYFRAME: u8 = 1;
const PROFILE_SHIFT: u8 = 1;
const PROFILE_MASK: u8 = 0b11;

/// What the stream is tuned for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Game,
    Cad,
    Web,
}

/// What is known about a frame besides its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub stream: u16,
    pub number: u32,
    /// Can be decoded without any earlier frame.
    pub keyframe: bool,
    pub profile: Profile,
    /// Microseconds on the host's clock.
    pub captured: u64,
}

/// How a frame was cut up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub frame_len: usize,
    pub piece_len: usize,
    pub data: usize,
    pub extra: usize,
}

impl Layout {
    /// `extra_percent` is the number of extra packets per 100 data packets, rounded up.
    pub fn new(frame_len: usize, max_piece: usize, extra_percent: usize) -> Result<Self, Error> {
        if frame_len == 0 {
            return Err(Error::Invalid("frame length"));
        }
        if frame_len > MAX_FRAME {
            return Err(Error::TooLarge("frame length"));
        }
        if !(2..=MAX_PIECE).contains(&max_piece) || !max_piece.is_multiple_of(2) {
            return Err(Error::Invalid("piece length"));
        }
        // Equal pieces waste less than full ones and a mostly empty last one. The
        // error correction needs an even size.
        let count = frame_len.div_ceil(max_piece);
        let piece_len = frame_len.div_ceil(count).next_multiple_of(2);
        let data = frame_len.div_ceil(piece_len);
        let extra = data.saturating_mul(extra_percent).div_ceil(100);
        Self {
            frame_len,
            piece_len,
            data,
            extra,
        }
        .checked()
    }

    fn checked(self) -> Result<Self, Error> {
        if self.frame_len == 0 {
            return Err(Error::Invalid("frame length"));
        }
        if self.frame_len > MAX_FRAME {
            return Err(Error::TooLarge("frame length"));
        }
        if self.piece_len > MAX_PIECE {
            return Err(Error::TooLarge("piece length"));
        }
        if self.piece_len == 0 || !self.piece_len.is_multiple_of(2) {
            return Err(Error::Invalid("piece length"));
        }
        if self.data > MAX_PACKETS || self.extra > MAX_PACKETS {
            return Err(Error::TooLarge("number of packets"));
        }
        if self.data != self.frame_len.div_ceil(self.piece_len) {
            return Err(Error::Invalid("number of packets"));
        }
        if self.extra > 0 && !ReedSolomonDecoder::supports(self.data, self.extra) {
            return Err(Error::Invalid("number of extra packets"));
        }
        Ok(self)
    }
}

/// One parsed video datagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    pub info: FrameInfo,
    pub layout: Layout,
    pub index: usize,
    pub piece: &'a [u8],
}

impl<'a> Packet<'a> {
    pub fn parse(datagram: &'a [u8]) -> Result<Self, Error> {
        let mut reader = Reader(datagram);
        if reader.u8()? != KIND {
            return Err(Error::Invalid("datagram kind"));
        }
        let flags = reader.u8()?;
        let profile = match flags >> PROFILE_SHIFT & PROFILE_MASK {
            0 => Profile::Game,
            1 => Profile::Cad,
            2 => Profile::Web,
            _ => return Err(Error::Invalid("profile")),
        };
        let info = FrameInfo {
            stream: reader.u16()?,
            number: reader.u32()?,
            keyframe: flags & KEYFRAME != 0,
            profile,
            captured: reader.u64()?,
        };
        let frame_len = reader.u32()? as usize;
        let data = reader.u16()?.into();
        let extra = reader.u16()?.into();
        let index = reader.u16()?.into();
        let piece = reader.0;
        let layout = Layout {
            frame_len,
            piece_len: piece.len(),
            data,
            extra,
        }
        .checked()?;
        if index >= data + extra {
            return Err(Error::Invalid("packet index"));
        }
        Ok(Self {
            info,
            layout,
            index,
            piece,
        })
    }
}

/// Cuts frames into packets.
#[derive(Default)]
pub struct Packetizer {
    /// Kept because setting it up again for every frame would allocate.
    encoder: Option<ReedSolomonEncoder>,
}

impl Packetizer {
    /// Returns the datagrams of one frame, data packets first.
    pub fn split(
        &mut self,
        info: &FrameInfo,
        frame: &[u8],
        max_piece: usize,
        extra_percent: usize,
    ) -> Result<Vec<Vec<u8>>, Error> {
        let layout = Layout::new(frame.len(), max_piece, extra_percent)?;
        let mut packets = Vec::with_capacity(layout.data + layout.extra);
        for piece in frame.chunks(layout.piece_len) {
            let mut packet = header(info, &layout, packets.len());
            packet.extend_from_slice(piece);
            // Only the last piece can be shorter.
            packet.resize(HEADER_LEN + layout.piece_len, 0);
            packets.push(packet);
        }
        if layout.extra > 0 {
            self.add_extra(info, &layout, &mut packets)
                .map_err(|_| Error::Invalid("frame"))?;
        }
        Ok(packets)
    }

    fn add_extra(
        &mut self,
        info: &FrameInfo,
        layout: &Layout,
        packets: &mut Vec<Vec<u8>>,
    ) -> Result<(), reed_solomon_simd::Error> {
        let (data, extra, len) = (layout.data, layout.extra, layout.piece_len);
        let encoder = match &mut self.encoder {
            Some(encoder) => {
                encoder.reset(data, extra, len)?;
                encoder
            }
            none => none.insert(ReedSolomonEncoder::new(data, extra, len)?),
        };
        for packet in packets.iter() {
            encoder.add_original_shard(&packet[HEADER_LEN..])?;
        }
        for piece in encoder.encode()?.recovery_iter() {
            let mut packet = header(info, layout, packets.len());
            packet.extend_from_slice(piece);
            packets.push(packet);
        }
        Ok(())
    }
}

/// The limits in `Layout` make sure that every number fits its field.
fn header(info: &FrameInfo, layout: &Layout, index: usize) -> Vec<u8> {
    let profile = match info.profile {
        Profile::Game => 0,
        Profile::Cad => 1,
        Profile::Web => 2,
    };
    let mut packet = Vec::with_capacity(HEADER_LEN + layout.piece_len);
    packet.push(KIND);
    packet.push(u8::from(info.keyframe) | (profile << PROFILE_SHIFT));
    packet.extend(info.stream.to_be_bytes());
    packet.extend(info.number.to_be_bytes());
    packet.extend(info.captured.to_be_bytes());
    packet.extend((layout.frame_len as u32).to_be_bytes());
    for count in [layout.data, layout.extra, index] {
        packet.extend((count as u16).to_be_bytes());
    }
    packet
}
