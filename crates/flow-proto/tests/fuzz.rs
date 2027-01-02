//! Feeds random and damaged data to everything that reads from the network. Nothing
//! may panic, use memory without a limit, or return a frame that was not sent.
//!
//! The same data is used every time. `FLOW_FUZZ_ROUNDS` sets how much of it, and
//! `FLOW_FUZZ_SEED` gives other data.

use std::{env, time::Duration};

use flow_proto::{
    assemble::{Assembler, MAX_PENDING},
    clipboard::{Clip, Copied, MAX_COPY},
    control::{
        Capability, Cover, HostTimes, MAX_CAPABILITIES, MAX_POINTER, MAX_TEXT, MAX_TIMES, Message,
        Mode, Numbers, Pointer, Special, System, VERSION,
    },
    input::{self, At, Button, Input, Motion},
    link::{self, Frame, MAX_TO_NETWORK, MAX_TO_SCREEN, Start, State, ToNetwork, ToScreen},
    sound::{self, MAX_PIECES},
    video::{FrameInfo, MAX_FRAME, MAX_PACKETS, MAX_PIECE, Packet, Packetizer, Profile},
};

/// Xorshift, which is random enough here and needs no library.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    /// Changes, cuts or extends the data. Values at the limits are the likely ones.
    fn damage(&mut self, data: &mut Vec<u8>, fields: usize) {
        for _ in 0..=self.below(3) {
            let at = self.below(fields.min(data.len()).max(1));
            match self.below(5) {
                0 => data.truncate(at),
                1 => data.extend(vec![0; self.below(2000)]),
                2 => data
                    .iter_mut()
                    .skip(at)
                    .take(1)
                    .for_each(|b| *b ^= 1 << (at % 8)),
                3 => data.iter_mut().skip(at).take(2).for_each(|b| *b = 0xff),
                _ => data.iter_mut().skip(at).take(4).for_each(|b| *b = 0),
            }
        }
    }
}

fn cover(number: u64) -> Option<Cover> {
    let covers = [Cover::Prompt, Cover::Locked, Cover::Administrator];
    covers.get(number as usize % 4).copied()
}

fn special(lock: bool) -> Special {
    if lock {
        Special::Lock
    } else {
        Special::CtrlAltDel
    }
}

fn setting(name: &str, default: u64) -> u64 {
    env::var(name).map_or(default, |value| value.parse().expect(name))
}

fn start() -> (Random, u64) {
    (
        Random(setting("FLOW_FUZZ_SEED", 1).max(1)),
        setting("FLOW_FUZZ_ROUNDS", 20_000),
    )
}

#[test]
fn control_messages() {
    let (mut random, rounds) = start();
    for _ in 0..rounds {
        let capabilities = (0..random.below(9)).map(|n| Capability(n as u16)).collect();
        let mode = Mode {
            width: random.next() as u16,
            height: random.next() as u16,
            refresh_hz: random.next() as u16,
        };
        let number = random.next() as u32;
        let mut data = match random.below(20) {
            19 => Message::Limit { bits: number }.to_bytes().unwrap(),
            18 => Message::System(System {
                kind: number as u16,
                name: "ø".repeat(random.below(99)),
            })
            .to_bytes()
            .unwrap(),
            17 => Message::Proof([number as u8; 32]).to_bytes().unwrap(),
            16 => Message::Pair {
                name: "ø".repeat(random.below(99)),
                share: [number as u8; 32],
            }
            .to_bytes()
            .unwrap(),
            15 => Message::Special(special(number.is_multiple_of(2)))
                .to_bytes()
                .unwrap(),
            14 => Message::Resize { mode }.to_bytes().unwrap(),
            13 => Message::Covered(cover(number.into())).to_bytes().unwrap(),
            12 => Message::Held(number.is_multiple_of(2)).to_bytes().unwrap(),
            11 => {
                let (width, height) = (1 + random.below(127), 1 + random.below(127));
                let pointer = Pointer {
                    width: width as u16,
                    height: height as u16,
                    hot: (random.below(width) as u16, random.below(height) as u16),
                    pixels: random.bytes(width * height * 4),
                };
                Message::Pointer(Some(pointer)).to_bytes().unwrap()
            }
            10 => Message::Rate {
                stream: 1,
                every: number as u16,
            }
            .to_bytes()
            .unwrap(),
            8 => Message::About {
                name: "ø".repeat(random.below(99)),
            }
            .to_bytes()
            .unwrap(),
            9 => {
                let frames = (0..random.below(9)).map(|n| HostTimes {
                    number: n as u32,
                    capture: number,
                    encode: number,
                });
                let frames = frames.collect();
                Message::Numbers(Numbers {
                    stream: 1,
                    limit: number,
                    sent: 9,
                    lost: 9,
                    frames,
                })
                .to_bytes()
                .unwrap()
            }
            4 => Message::Start { mode }.to_bytes().unwrap(),
            5 => Message::Started {
                stream: 1,
                codec: Capability::HEVC,
                mode,
            }
            .to_bytes()
            .unwrap(),
            6 => Message::Newest { stream: 1, number }.to_bytes().unwrap(),
            7 => Message::Recover { stream: 1, number }.to_bytes().unwrap(),
            3 => Message::Pong {
                sent: 1,
                received: 2,
                replied: 3,
            }
            .to_bytes()
            .unwrap(),
            0 => Message::Hello {
                version: VERSION,
                capabilities,
            }
            .to_bytes()
            .unwrap(),
            1 => Message::Refused {
                reason: "ø".repeat(random.below(99)),
            }
            .to_bytes()
            .unwrap(),
            _ => {
                let len = random.below(64);
                random.bytes(len)
            }
        };
        random.damage(&mut data, usize::MAX);
        if let Ok(Some((message, len))) = Message::parse(&data) {
            assert!(len <= data.len());
            match &message {
                Message::Hello { capabilities, .. } => {
                    assert!(capabilities.len() <= MAX_CAPABILITIES);
                }
                Message::Refused { reason: text }
                | Message::About { name: text }
                | Message::System(System { name: text, .. })
                | Message::Pair { name: text, .. } => {
                    assert!(text.len() <= MAX_TEXT);
                }
                Message::Numbers(numbers) => assert!(numbers.frames.len() <= MAX_TIMES),
                Message::Pointer(Some(pointer)) => {
                    assert!(pointer.width.max(pointer.height) <= MAX_POINTER);
                    assert!(pointer.hot.0 < pointer.width && pointer.hot.1 < pointer.height);
                }
                Message::Pointer(None)
                | Message::Held(_)
                | Message::Covered(_)
                | Message::Special(_)
                | Message::Proof(_)
                | Message::Ping { .. }
                | Message::Pong { .. }
                | Message::Start { .. }
                | Message::Resize { .. }
                | Message::Limit { .. }
                | Message::Started { .. }
                | Message::Newest { .. }
                | Message::Recover { .. }
                | Message::Rate { .. } => {}
                Message::Unknown(_) => continue,
            }
            let written = message.to_bytes().unwrap();
            assert_eq!(Message::parse(&written), Ok(Some((message, written.len()))));
        }
    }
}

#[test]
fn input_messages() {
    let (mut random, rounds) = start();
    let (mut parsed, mut moved) = (0_u64, 0_u64);
    for _ in 0..rounds {
        let number = random.next() as u32;
        let (x, y) = (random.next() as i32, random.next() as i32);
        let at = match random.below(2) {
            0 => At::Place {
                x: x as u16,
                y: y as u16,
            },
            _ => At::Moved { x, y },
        };
        let motion = Motion { number, at };
        let down = random.below(2) == 0;
        let mut data = match random.below(5) {
            0 => Input::Key {
                code: number as u16,
                down,
            }
            .to_bytes()
            .unwrap(),
            1 => Input::Button {
                button: Button::Forward,
                down,
                motion,
            }
            .to_bytes()
            .unwrap(),
            2 => Input::Wheel {
                x: x as i16,
                y: y as i16,
                motion,
            }
            .to_bytes()
            .unwrap(),
            3 => Input::ReleaseAll.to_bytes().unwrap(),
            _ => {
                let len = random.below(64);
                random.bytes(len)
            }
        };
        random.damage(&mut data, usize::MAX);
        if let Ok(Some((input, len))) = Input::parse(&data) {
            assert!(len <= data.len() && len <= 6 + input::MAX_BODY);
            if !matches!(input, Input::Unknown(_)) {
                parsed += 1;
                let written = input.to_bytes().unwrap();
                assert_eq!(Input::parse(&written), Ok(Some((input, written.len()))));
            }
        }
        let mut datagram = motion.to_datagram();
        random.damage(&mut datagram, usize::MAX);
        if let Ok(motion) = Motion::from_datagram(&datagram) {
            moved += 1;
            assert_eq!(Motion::from_datagram(&motion.to_datagram()), Ok(motion));
        }
    }
    assert!(
        parsed > rounds / 10 && moved > rounds / 10,
        "{parsed} parsed, {moved} moved"
    );
}

/// Something short or too long, and sometimes as long as it can be.
fn copied(random: &mut Random) -> Copied {
    let count = match random.below(500) {
        0 => MAX_COPY / 2,
        1 => MAX_COPY / 2 + 1,
        _ => 1 + random.below(99),
    };
    Copied::new("ø".repeat(count)).unwrap()
}

#[test]
fn copied_texts() {
    let (mut random, rounds) = start();
    let mut parsed = 0_u64;
    for _ in 0..rounds {
        let clip = match random.below(3) {
            0 => Clip::Wanted(random.below(2) == 0),
            _ => Clip::Copied(copied(&mut random)),
        };
        let mut data = clip.to_bytes().unwrap();
        assert_eq!(Clip::parse(&data), Ok(Some((clip, data.len()))));
        // It comes in pieces.
        let part = random.below(data.len());
        assert_eq!(Clip::parse(&data[..part]), Ok(None));
        random.damage(&mut data, 60);
        if let Ok(Some((clip, len))) = Clip::parse(&data) {
            assert!(len <= data.len() && len <= 6 + MAX_COPY);
            if let Clip::Copied(Copied::Text(text)) = &clip {
                assert!((1..=MAX_COPY).contains(&text.as_str().len()));
                assert!(!text.as_str().contains('\0'));
            }
            if !matches!(clip, Clip::Unknown(_)) {
                parsed += 1;
                let written = clip.to_bytes().unwrap();
                assert_eq!(Clip::parse(&written), Ok(Some((clip, written.len()))));
            }
        }
    }
    assert!(parsed > rounds / 10, "{parsed} parsed");
}

/// Reads one message like the other part of the host does.
fn read<T>(
    data: &[u8],
    max: usize,
    parse: impl Fn(u8, &[u8]) -> Result<T, flow_proto::Error>,
) -> Option<T> {
    let (head, rest) = data.split_first_chunk()?;
    let (kind, len) = link::header(*head, max).ok()?;
    assert!(len <= max);
    parse(kind, rest.get(..len)?).ok()
}

#[test]
fn messages_between_the_parts_of_the_host() {
    let (mut random, rounds) = start();
    let (mut to_screen, mut to_network) = (0_u64, 0_u64);
    let from_network = |data: &[u8]| read(data, MAX_TO_SCREEN, ToScreen::parse);
    let from_screen =
        |data: &[u8]| read(data, MAX_TO_NETWORK, |k, b| ToNetwork::parse(k, b.to_vec()));
    for _ in 0..rounds {
        let number = random.next();
        let odd = random.below(2) == 0;
        let text = "ø".repeat(random.below(99));
        let motion = Motion {
            number: number as u32,
            at: At::Moved { x: -1, y: 1 },
        };
        let message = match random.below(11) {
            9 => match copied(&mut random) {
                Copied::Text(text) => ToScreen::Paste(text),
                Copied::TooLong => ToScreen::Ready,
            },
            8 => ToScreen::Special(special(odd)),
            0 => ToScreen::Ready,
            1 => ToScreen::Failed(text.clone()),
            2 => ToScreen::Start(Start {
                mode: Mode {
                    width: number as u16,
                    height: 1,
                    refresh_hz: 2,
                },
                bits: number as u32,
                input: odd,
                sound: !odd,
                clipboard: odd,
                name: text.clone(),
            }),
            3 => ToScreen::State(State {
                taken: number as u32,
                bits: 1,
                every: number as u16,
                key: odd,
                busy: !odd,
            }),
            4 => ToScreen::Input(Input::Button {
                button: Button::Left,
                down: odd,
                motion,
            }),
            5 => ToScreen::Motion(motion),
            7 => ToScreen::Resize(Mode {
                width: number as u16,
                height: 1,
                refresh_hz: 2,
            }),
            6 => ToScreen::Heard(Duration::from_micros(number)),
            _ => ToScreen::Gone(text.clone()),
        };
        let mut data = message.to_bytes().unwrap();
        assert_eq!(from_network(&data), Some(message));
        random.damage(&mut data, 60);
        if let Some(message) = from_network(&data) {
            to_screen += 1;
            assert_eq!(from_network(&message.to_bytes().unwrap()), Some(message));
        }

        let len = 1 + random.below(300);
        let message = match random.below(8) {
            7 => ToNetwork::Copied(copied(&mut random)),
            5 => ToNetwork::Showing(Mode {
                width: number as u16,
                height: 1,
                refresh_hz: 2,
            }),
            6 => ToNetwork::Covered(cover(number)),
            0 => {
                let time = Duration::from_micros(number);
                let frame = Frame {
                    shown: time,
                    capture: odd.then_some(time),
                    skipped: number,
                    key: odd,
                    ..Default::default()
                };
                ToNetwork::Frame(frame, random.bytes(len))
            }
            1 => ToNetwork::Sound(random.bytes(len)),
            2 => ToNetwork::Look(odd.then(|| Pointer {
                width: 3,
                height: 5,
                hot: (2, 4),
                pixels: random.bytes(60),
            })),
            3 => ToNetwork::Held(odd),
            _ => ToNetwork::End(text),
        };
        let mut data = message.to_bytes().unwrap();
        assert_eq!(from_screen(&data), Some(message));
        random.damage(&mut data, 100);
        if let Some(message) = from_screen(&data) {
            to_network += 1;
            assert_eq!(from_screen(&message.to_bytes().unwrap()), Some(message));
        }
    }
    assert!(
        to_screen > rounds / 10 && to_network > rounds / 10,
        "{to_screen} and {to_network} parsed"
    );
}

#[test]
fn damaged_video_packets() {
    let (mut random, rounds) = start();
    let mut packetizer = Packetizer::default();
    let mut assembler = Assembler::new(1, Duration::from_millis(4));
    let (mut parsed, mut returned) = (0_u64, 0_u64);
    for round in 0..rounds {
        let info = FrameInfo {
            stream: 1,
            number: round as u32,
            keyframe: random.below(9) == 0,
            profile: Profile::Game,
            captured: round,
        };
        let len = 1 + random.below(4000);
        let sent = packetizer
            .split(&info, &random.bytes(len), 1100, random.below(120))
            .unwrap();
        for mut data in sent {
            if random.below(3) == 0 {
                random.damage(&mut data, 30);
            }
            let Ok(packet) = Packet::parse(&data) else {
                continue;
            };
            parsed += 1;
            assert!(packet.piece.len() <= MAX_PIECE && packet.layout.frame_len <= MAX_FRAME);
            assert!(packet.layout.data <= MAX_PACKETS && packet.layout.extra <= MAX_PACKETS);
            assembler.add(&packet, Duration::from_millis(round));
            assert!(assembler.buffered() <= MAX_PENDING * (MAX_FRAME + MAX_PIECE));
        }
        while let Some(frame) = assembler.next_frame(Duration::from_millis(round)) {
            assert!(!frame.data.is_empty() && frame.data.len() <= MAX_FRAME);
            returned += 1;
        }
    }
    assert!(
        parsed > rounds / 2 && returned > 0,
        "{parsed} parsed, {returned} returned"
    );
}

#[test]
fn damaged_sound_packets() {
    let (mut random, rounds) = start();
    let mut parsed = 0_u64;
    for _ in 0..rounds {
        let pieces: Vec<_> = (0..1 + random.below(MAX_PIECES))
            .map(|_| {
                let len = 1 + random.below(300);
                random.bytes(len)
            })
            .collect();
        let packet = sound::Packet {
            number: random.next() as u32,
            captured: random.next(),
            last: random.below(2) == 0,
            pieces: pieces.iter().map(Vec::as_slice).collect(),
        };
        let mut data = packet.to_datagram().unwrap();
        assert_eq!(sound::Packet::parse(&data), Ok(packet));
        random.damage(&mut data, 30);
        if let Ok(packet) = sound::Packet::parse(&data) {
            parsed += 1;
            assert!((1..=MAX_PIECES).contains(&packet.pieces.len()));
            let written = packet.to_datagram().unwrap();
            assert_eq!(sound::Packet::parse(&written), Ok(packet));
        }
    }
    assert!(parsed > rounds / 10, "{parsed} parsed");
}

/// Losing, doubling and mixing packets is normal, and must never change a frame.
#[test]
fn a_bad_network_never_changes_a_frame() {
    let (mut random, rounds) = start();
    let mut packetizer = Packetizer::default();
    let mut assembler = Assembler::new(1, Duration::from_millis(8));
    let mut sent = Vec::new();
    let mut on_the_way: Vec<(u64, Vec<u8>)> = Vec::new();
    let (mut last, mut returned, mut lost) = (None, 0, 0);
    let rounds = rounds / 10;
    for round in 0..rounds {
        // Close to the point where the numbers wrap around.
        let number = (round as u32).wrapping_sub(500);
        let info = FrameInfo {
            stream: 1,
            number,
            keyframe: random.below(60) == 0,
            profile: Profile::Game,
            captured: round,
        };
        let len = 1 + random.below(60_000);
        let frame = random.bytes(len);
        for packet in packetizer.split(&info, &frame, 1100, 10).unwrap() {
            // 2% lost, 1% doubled, and some up to three frames late.
            let late = if random.below(50) == 0 {
                random.below(25) as u64
            } else {
                0
            };
            match random.below(100) {
                0 | 1 => {}
                2 => on_the_way.extend([(round * 8, packet.clone()), (round * 8 + late, packet)]),
                _ => on_the_way.push((round * 8 + late, packet)),
            }
        }
        sent.push((info, frame));
        let now = round * 8 + 7;
        for (_, packet) in on_the_way.extract_if(.., |(at, _)| *at <= now) {
            assembler.add(&Packet::parse(&packet).unwrap(), Duration::from_millis(now));
        }
        while let Some(frame) = assembler.next_frame(Duration::from_millis(now)) {
            let index = frame.info.captured as usize;
            assert!(last.is_none_or(|last| index == last + 1 + frame.lost_before as usize));
            assert!(
                (frame.info, &frame.data) == (sent[index].0, &sent[index].1),
                "{index}"
            );
            sent[index].1 = Vec::new();
            (last, returned, lost) = (Some(index), returned + 1, lost + frame.lost_before);
        }
    }
    assert!(assembler.ignored().wrong == 0);
    println!("{returned} of {rounds} frames returned, {lost} lost");
    assert!(
        returned > rounds * 9 / 10,
        "{returned} of {rounds} frames, {lost} lost"
    );
}
