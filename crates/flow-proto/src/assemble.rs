//! Puts frames back together from packets that can be lost, late, doubled or out of
//! order.

use std::{collections::VecDeque, time::Duration};

use reed_solomon_simd::ReedSolomonDecoder;

use crate::video::{FrameInfo, Layout, Packet};

/// Frames that can be in progress at once.
pub const MAX_PENDING: usize = 8;

/// A whole frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub info: FrameInfo,
    pub data: Vec<u8>,
    /// Frames missing between the previous one and this one. If this is not zero and
    /// this is not a keyframe, the decoder may lack what it needs.
    pub lost_before: u32,
    /// Some of its packets did not come in time, and extra ones replaced them.
    pub repaired: bool,
}

/// Packets that were not used, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ignored {
    /// Of a frame that was already returned, given up or completed, or doubled.
    pub late: u64,
    /// Of another stream, or not matching the other packets of its frame.
    pub wrong: u64,
}

struct Pending {
    info: FrameInfo,
    layout: Layout,
    pieces: Vec<Option<Box<[u8]>>>,
    received: usize,
    /// When its first packet came.
    since: Duration,
    repaired: bool,
    /// The frame and when it was complete.
    whole: Option<(Vec<u8>, Duration)>,
}

/// Collects the packets of one stream and returns its frames in order.
///
/// A frame that is complete waits a short time for an incomplete one before it, since
/// it usually cannot be decoded without that one. A keyframe never waits. The caller
/// supplies the time, on any clock that does not run backwards.
pub struct Assembler {
    stream: u16,
    patience: Duration,
    /// Oldest first.
    pending: VecDeque<Pending>,
    last: Option<u32>,
    ignored: Ignored,
    decoder: Option<ReedSolomonDecoder>,
}

/// How far `a` is after `b`, for numbers that wrap around.
fn distance(a: u32, b: u32) -> i32 {
    a.wrapping_sub(b).cast_signed()
}

impl Assembler {
    /// `patience` is how long a complete frame waits for the ones before it.
    pub fn new(stream: u16, patience: Duration) -> Self {
        Self {
            stream,
            patience,
            pending: VecDeque::with_capacity(MAX_PENDING),
            last: None,
            ignored: Ignored::default(),
            decoder: None,
        }
    }

    pub fn ignored(&self) -> Ignored {
        self.ignored
    }

    /// Memory held by unfinished and waiting frames, without small bookkeeping.
    pub fn buffered(&self) -> usize {
        let one = |p: &Pending| {
            let pieces: usize = p.pieces.iter().flatten().map(|piece| piece.len()).sum();
            pieces + p.whole.as_ref().map_or(0, |(data, _)| data.len())
        };
        self.pending.iter().map(one).sum()
    }

    pub fn add(&mut self, packet: &Packet<'_>, now: Duration) {
        let Some(at) = self.find(&packet.info) else {
            return;
        };
        if at == self.pending.len() || self.pending[at].info.number != packet.info.number {
            self.pending.insert(at, Pending::new(packet, now));
        }
        let frame = &mut self.pending[at];
        if frame.info != packet.info || frame.layout != packet.layout {
            self.ignored.wrong += 1;
            return;
        }
        if frame.whole.is_some() || frame.pieces[packet.index].is_some() {
            self.ignored.late += 1;
            return;
        }
        frame.pieces[packet.index] = Some(packet.piece.into());
        frame.received += 1;
        if frame.received == frame.layout.data {
            let originals = &frame.pieces[..frame.layout.data];
            frame.repaired = originals.iter().any(Option::is_none);
            match frame.join(&mut self.decoder) {
                Some(data) => frame.whole = Some((data, now)),
                // The checks above rule this out. Without its pieces, the frame ends
                // up as lost.
                None => self.ignored.wrong += 1,
            }
            frame.pieces = Vec::new();
            if frame.whole.is_none() {
                self.pending.remove(at);
            }
        }
    }

    /// Where the frame is or belongs, after making room for it.
    fn find(&mut self, info: &FrameInfo) -> Option<usize> {
        if info.stream != self.stream {
            self.ignored.wrong += 1;
            return None;
        }
        if self
            .last
            .is_some_and(|last| distance(info.number, last) <= 0)
        {
            self.ignored.late += 1;
            return None;
        }
        let at = self
            .pending
            .iter()
            .take_while(|p| distance(info.number, p.info.number) > 0);
        let at = at.count();
        let known = self
            .pending
            .get(at)
            .is_some_and(|p| p.info.number == info.number);
        if known || self.pending.len() < MAX_PENDING {
            return Some(at);
        }
        // The oldest frame makes room, and that can be the new one.
        if at == 0 {
            self.ignored.late += 1;
            return None;
        }
        self.pending.pop_front();
        Some(at - 1)
    }

    /// The next frame to decode, if there is one yet.
    pub fn next_frame(&mut self, now: Duration) -> Option<Frame> {
        let at = self.ready(now)?;
        let frame = self.pending.drain(..=at).next_back()?;
        let number = frame.info.number;
        let lost_before = self.last.map_or(0, |last| number.wrapping_sub(last) - 1);
        self.last = Some(number);
        Some(Frame {
            info: frame.info,
            data: frame.whole?.0,
            lost_before,
            repaired: frame.repaired,
        })
    }

    fn ready(&self, now: Duration) -> Option<usize> {
        let first = self.pending.iter().position(|p| p.whole.is_some())?;
        let next = match self.last {
            Some(last) => self.pending[first].info.number == last.wrapping_add(1),
            None => first == 0,
        };
        if next {
            return Some(first);
        }
        let keyframe = |p: &Pending| p.whole.is_some() && p.info.keyframe;
        self.pending.iter().rposition(keyframe).or_else(|| {
            let (_, since) = self.pending[first].whole.as_ref()?;
            (now.saturating_sub(*since) >= self.patience).then_some(first)
        })
    }

    /// When the first packet came of the frame that has been incomplete the longest.
    ///
    /// If the picture stops changing, no newer frame shows that this one is lost. The
    /// caller has to ask for a new one when this is too long ago.
    pub fn incomplete_since(&self) -> Option<Duration> {
        self.pending
            .iter()
            .filter(|p| p.whole.is_none())
            .map(|p| p.since)
            .min()
    }

    /// When to call `next_frame` again even if no packet arrives.
    pub fn deadline(&self) -> Option<Duration> {
        let (_, since) = self.pending.iter().find_map(|p| p.whole.as_ref())?;
        Some(*since + self.patience)
    }
}

impl Pending {
    fn new(packet: &Packet<'_>, since: Duration) -> Self {
        let Packet { info, layout, .. } = *packet;
        let pieces = vec![None; layout.data + layout.extra];
        Self {
            info,
            layout,
            pieces,
            received: 0,
            since,
            repaired: false,
            whole: None,
        }
    }

    /// Called with exactly as many pieces as there are data packets.
    fn join(&self, decoder: &mut Option<ReedSolomonDecoder>) -> Option<Vec<u8>> {
        let Layout {
            frame_len,
            piece_len,
            data,
            extra,
        } = self.layout;
        let (originals, extras) = self.pieces.split_at(data);
        let mut frame = Vec::with_capacity(data * piece_len);
        if originals.iter().all(Option::is_some) {
            originals
                .iter()
                .flatten()
                .for_each(|piece| frame.extend_from_slice(piece));
        } else {
            let decoder = match decoder {
                Some(decoder) => {
                    decoder.reset(data, extra, piece_len).ok()?;
                    decoder
                }
                none => none.insert(ReedSolomonDecoder::new(data, extra, piece_len).ok()?),
            };
            for (index, piece) in originals.iter().enumerate() {
                if let Some(piece) = piece {
                    decoder.add_original_shard(index, piece).ok()?;
                }
            }
            for (index, piece) in extras.iter().enumerate() {
                if let Some(piece) = piece {
                    decoder.add_recovery_shard(index, piece).ok()?;
                }
            }
            let restored = decoder.decode().ok()?;
            for (index, piece) in originals.iter().enumerate() {
                match piece {
                    Some(piece) => frame.extend_from_slice(piece),
                    None => frame.extend_from_slice(restored.restored_original(index)?),
                }
            }
        }
        frame.truncate(frame_len);
        Some(frame)
    }
}
