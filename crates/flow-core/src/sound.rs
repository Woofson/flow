//! Sound from the host to the client: Opus in small pieces, and a player that keeps the
//! delay short although the network and the clocks of both computers are uneven.

use std::{
    collections::VecDeque,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use flow_proto::sound::{MAX_PIECE, Packet};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use crate::{
    picture::is_after,
    resample::Resampler,
    stats::{Summary, Times},
};

/// Samples per second, for each ear.
pub const RATE: u32 = 48_000;
/// Samples for each ear in one piece, which is 5 ms.
pub const PIECE: usize = 240;
const PIECE_TIME: Duration = Duration::from_millis(5);
const BITS_PER_SECOND: i32 = 128_000;
/// After so many pieces of complete silence, nothing is sent any more.
const SILENT: u32 = 40;
/// So many of them say that they are the last ones, in case one gets lost.
const FAREWELL: u32 = 4;

pub type Error = opus::Error;

/// Makes packets from the sound of this computer.
pub struct SoundSender {
    encoder: Encoder,
    send: Box<dyn FnMut(Vec<u8>) + Send>,
    /// Less than one piece, left ear and right ear in turns.
    waiting: Vec<f32>,
    number: u32,
    before: Vec<u8>,
    silent: u32,
}

impl SoundSender {
    /// `send` gets every packet, and must not wait.
    pub fn new(send: impl FnMut(Vec<u8>) + Send + 'static) -> Result<Self, Error> {
        let mut encoder = Encoder::new(RATE, Channels::Stereo, Application::LowDelay)?;
        encoder.set_bitrate(Bitrate::Bits(BITS_PER_SECOND))?;
        Ok(Self {
            encoder,
            send: Box::new(send),
            waiting: Vec::with_capacity(PIECE * 2),
            number: 0,
            before: Vec::new(),
            silent: SILENT,
        })
    }

    /// Takes samples for the left and right ear in turns. The last one was heard at `end`.
    pub fn add(&mut self, samples: &[f32], end: Duration) -> Result<(), Error> {
        let time = |count: usize| Duration::from_secs(1) * (count / 2) as u32 / RATE;
        let mut rest = samples;
        while !rest.is_empty() {
            let room = PIECE * 2 - self.waiting.len();
            let (now, later) = rest.split_at(room.min(rest.len()));
            self.waiting.extend(now);
            rest = later;
            if self.waiting.len() == PIECE * 2 {
                self.piece(end.saturating_sub(time(rest.len()) + PIECE_TIME))?;
            }
        }
        Ok(())
    }

    /// Nothing plays any more. What is left is sent.
    pub fn pause(&mut self, now: Duration) -> Result<(), Error> {
        let heard = |waiting: &[f32]| waiting.iter().any(|sample| *sample != 0.0);
        while self.silent < SILENT || heard(&self.waiting) {
            self.waiting.resize(PIECE * 2, 0.0);
            self.silent = self.silent.max(SILENT - FAREWELL);
            self.piece(now)?;
        }
        self.waiting.clear();
        Ok(())
    }

    fn piece(&mut self, began: Duration) -> Result<(), Error> {
        let silent = self.waiting.iter().all(|sample| *sample == 0.0);
        self.silent = if silent {
            self.silent.saturating_add(1)
        } else {
            0
        };
        if self.silent > SILENT {
            self.waiting.clear();
            return Ok(());
        }
        let piece = self.encoder.encode_vec_float(&self.waiting, MAX_PIECE);
        self.waiting.clear();
        let piece = piece?;
        let mut pieces = vec![&piece[..]];
        if !self.before.is_empty() {
            pieces.push(&self.before);
        }
        let packet = Packet {
            number: self.number,
            captured: began.as_micros() as u64,
            last: self.silent > SILENT - FAREWELL,
            pieces,
        };
        // Opus keeps to the limits of a packet.
        if let Ok(datagram) = packet.to_datagram() {
            (self.send)(datagram);
        }
        self.number = self.number.wrapping_add(1);
        self.before = piece;
        Ok(())
    }
}

/// How much sound is kept ready at the least. More after every gap.
const LEAST: Duration = Duration::from_millis(5);
const MOST: Duration = Duration::from_millis(60);
const MORE: Duration = Duration::from_millis(5);
/// Less again after this long without a gap.
const CALM: Duration = Duration::from_secs(20);
const LESS: Duration = Duration::from_millis(1);
/// This much more than needed is thrown away at once, and less is played a bit faster.
const FAR_TOO_MUCH: Duration = Duration::from_millis(60);
/// How long each look at the supply takes.
const LOOK: Duration = Duration::from_secs(1);
/// The supply gets right within about this time, and never by more than this part.
const CORRECTION: f64 = 8.0;
const MOST_CORRECTION: f64 = 0.003;
/// Pieces that Opus makes up when some are late, before it becomes silent.
const MADE_UP: u32 = 4;
/// The most pieces that wait, so that memory has a limit whatever comes.
const MAX_WAITING: usize = 100;
/// A larger hole is skipped instead of filled.
const MAX_HOLE: u32 = 20;
/// The volume changes by this much with each sample, so from 1 to 0 in 5 ms.
const FADE: f32 = 1.0 / PIECE as f32;

/// Plays what arrives. One thread adds packets, and the sound system takes samples.
pub struct Player {
    state: Mutex<State>,
    muted: AtomicBool,
}

struct Piece {
    number: u32,
    data: Vec<u8>,
    /// When its sound began, on our clock. Not known for repeated ones.
    began: Option<Duration>,
    last: bool,
}

struct State {
    decoder: Decoder,
    /// In order.
    waiting: VecDeque<Piece>,
    /// The number of the next piece. `None` until the first one plays.
    next: Option<u32>,
    playing: bool,
    /// The piece that was played last said that nothing comes after it.
    ended: bool,
    made_up: u32,
    decoded: Vec<f32>,
    resampler: Resampler,
    /// The supply that we want to have at its lowest.
    wanted: Duration,
    lowest: Option<Duration>,
    /// Samples since the last look and since the last gap.
    looked: u64,
    calm: u64,
    report: Report,
    /// How loud the last sample was, from 0 to 1.
    volume: f32,
}

/// What happened since the last report.
#[derive(Default)]
pub struct Report {
    /// From being played on the host until it is heard here, as far as is known.
    pub delay: Times,
    /// Pieces of 5 ms.
    pub played: u64,
    /// Lost in the network, although each one is sent twice.
    pub lost: u64,
    /// How often nothing was there in time.
    pub gaps: u64,
    /// Thrown away to catch up.
    pub skipped: u64,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let delay = self.delay.summary();
        let delay = delay.map_or("-".into(), |s: Summary| s.to_string());
        write!(
            f,
            "{:.1} s of sound, {} pieces lost, {} gaps, {} skipped; delay: {delay}",
            self.played as f64 * PIECE_TIME.as_secs_f64(),
            self.lost,
            self.gaps,
            self.skipped
        )
    }
}

impl Player {
    pub fn new() -> Result<Self, Error> {
        let state = State {
            decoder: Decoder::new(RATE, Channels::Stereo)?,
            waiting: VecDeque::new(),
            next: None,
            playing: false,
            ended: false,
            made_up: 0,
            decoded: vec![0.0; PIECE * 2],
            resampler: Resampler::default(),
            wanted: LEAST,
            lowest: None,
            looked: 0,
            calm: 0,
            report: Report::default(),
            volume: 1.0,
        };
        Ok(Self {
            state: Mutex::new(state),
            muted: AtomicBool::new(false),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds what came from the network. `began` is the packet's time on our clock.
    pub fn add(&self, packet: &Packet<'_>, began: Option<Duration>) {
        let mut state = self.state();
        for (back, data) in (0..).zip(&packet.pieces) {
            state.insert(Piece {
                number: packet.number.wrapping_sub(back),
                data: data.to_vec(),
                began: began.map(|began| began.saturating_sub(PIECE_TIME * back)),
                last: packet.last && back == 0,
            });
        }
    }

    /// Fills `out` with samples for the left and right ear in turns. The first one is
    /// heard at `heard`.
    pub fn fill(&self, out: &mut [f32], heard: Duration) {
        let mut state = self.state();
        state.fill(out, heard);
        let wanted = if self.is_muted() { 0.0 } else { 1.0 };
        state.go_to(wanted, out);
    }

    /// Silent or not. Everything else goes on, so that the sound is right at once when it
    /// comes back.
    pub fn mute(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    /// What happened since the last call.
    pub fn report(&self) -> Report {
        std::mem::take(&mut self.state().report)
    }
}

impl State {
    /// Makes `out` as loud as wanted. Slowly enough that there is no click.
    fn go_to(&mut self, wanted: f32, out: &mut [f32]) {
        if self.volume == wanted && wanted == 1.0 {
            return;
        }
        let (samples, _) = out.as_chunks_mut::<2>();
        for both in samples {
            let step = (wanted - self.volume).clamp(-FADE, FADE);
            self.volume += step;
            *both = both.map(|sample| sample * self.volume);
        }
    }

    fn insert(&mut self, piece: Piece) {
        let number = piece.number;
        if self
            .next
            .is_some_and(|next| number != next && !is_after(number, next))
        {
            return;
        }
        let place = self
            .waiting
            .iter()
            .rposition(|other| !is_after(other.number, number));
        if place.is_some_and(|place| self.waiting[place].number == number) {
            return;
        }
        self.waiting
            .insert(place.map_or(0, |place| place + 1), piece);
        if self.waiting.len() > MAX_WAITING {
            self.waiting.pop_front();
        }
    }

    /// What is there to be played.
    fn supply(&self) -> Duration {
        let ready = Duration::from_secs(1) * self.resampler.ready() as u32 / RATE;
        PIECE_TIME * self.waiting.len() as u32 + ready
    }

    fn fill(&mut self, out: &mut [f32], heard: Duration) {
        let (samples, _) = out.as_chunks_mut::<2>();
        let mut done = 0;
        while done < samples.len() {
            if self.resampler.ready() == 0 {
                let at = heard + Duration::from_secs(1) * done as u32 / RATE;
                let latest = samples.len() - done;
                if !self.refill(at, latest) {
                    break;
                }
            }
            done += self.resampler.take(&mut samples[done..]);
        }
        samples[done..].fill([0.0; 2]);
        if self.playing {
            let supply = self.supply();
            self.lowest = Some(self.lowest.map_or(supply, |lowest| lowest.min(supply)));
            self.looked += samples.len() as u64;
            self.calm += samples.len() as u64;
            self.look();
        }
    }

    /// Decodes the next piece. `false` if there is only silence for now. `needed` samples
    /// have to be there at once.
    fn refill(&mut self, heard: Duration, needed: usize) -> bool {
        if !self.playing {
            // The sound system takes many samples at once, and the rest is for later.
            let first = PIECE_TIME * needed.div_ceil(PIECE) as u32 + self.wanted;
            let ended = self.waiting.back().is_some_and(|piece| piece.last);
            if self.waiting.is_empty() || (self.supply() < first && !ended) {
                return false;
            }
            self.playing = true;
            self.made_up = 0;
            self.next = self.waiting.front().map(|piece| piece.number);
            self.forget_supply();
        }
        let (Some(next), first) = (self.next, self.waiting.front()) else {
            return false;
        };
        let hole = first.map(|first| first.number.wrapping_sub(next));
        let piece = match hole {
            None if self.ended || self.made_up >= MADE_UP => {
                self.playing = false;
                return false;
            }
            // It is late. If it still comes, it is played, and the delay is longer then.
            None => {
                if self.made_up == 0 {
                    self.report.gaps += 1;
                    self.wanted = (self.wanted + MORE).min(MOST);
                    self.calm = 0;
                    self.forget_supply();
                }
                self.made_up += 1;
                None
            }
            Some(1..=MAX_HOLE) => {
                self.report.lost += 1;
                self.next = Some(next.wrapping_add(1));
                None
            }
            Some(_) => {
                self.made_up = 0;
                self.waiting.pop_front()
            }
        };
        if let Some(piece) = &piece {
            self.next = Some(piece.number.wrapping_add(1));
            self.ended = piece.last;
            self.report.played += 1;
            if let Some(began) = piece.began {
                self.report.delay.add(heard.saturating_sub(began));
            }
        }
        // Nothing to decode means that Opus makes something up.
        let data = piece.as_ref().map_or(&[][..], |piece| &piece.data);
        let count = self.decoder.decode_float(data, &mut self.decoded, false);
        let count = count.unwrap_or_else(|_| {
            self.decoded.fill(0.0);
            PIECE
        });
        let (samples, _) = self.decoded[..count * 2].as_chunks::<2>();
        self.resampler.add(samples);
        true
    }

    fn forget_supply(&mut self) {
        (self.lowest, self.looked) = (None, 0);
        self.resampler.set_speed(1.0);
    }

    /// Plays a tiny bit faster or slower, so that the supply becomes what it should be.
    /// The clocks of both computers never run equally fast either.
    fn look(&mut self) {
        let long = |time: Duration| (time.as_secs_f64() * f64::from(RATE)) as u64;
        if self.calm >= long(CALM) {
            self.calm = 0;
            self.wanted = self.wanted.saturating_sub(LESS).max(LEAST);
        }
        if self.looked < long(LOOK) {
            return;
        }
        self.looked = 0;
        let Some(lowest) = self.lowest.take() else {
            return;
        };
        let mut extra = lowest.as_secs_f64() - self.wanted.as_secs_f64();
        if extra > FAR_TOO_MUCH.as_secs_f64() {
            let count = (extra / PIECE_TIME.as_secs_f64()) as usize;
            let count = count.min(self.waiting.len());
            self.waiting.drain(..count);
            self.report.skipped += count as u64;
            self.next = self.waiting.front().map(|piece| piece.number).or(self.next);
            extra = 0.0;
        }
        let part = (extra / CORRECTION).clamp(-MOST_CORRECTION, MOST_CORRECTION);
        self.resampler.set_speed(1.0 + part);
    }
}
