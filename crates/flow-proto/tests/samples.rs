//! Bytes that were saved once and must be understood by every later version. If one of
//! these tests fails, the change breaks older hosts and clients. Do not update the
//! samples to make it pass: raise the major version instead.

use std::time::Duration;

use flow_proto::{
    assemble::Assembler,
    control::{
        Capability, Cover, HostTimes, Message, Mode, Numbers, Pointer, Special, System, Version,
    },
    input::{At, Button, Input, Motion},
    sound,
    video::{FrameInfo, Packet, Packetizer, Profile},
};

fn bytes(hex: &str) -> Vec<u8> {
    let hex = hex.trim().as_bytes();
    hex.chunks(2)
        .map(|h| u8::from_str_radix(str::from_utf8(h).unwrap(), 16).unwrap())
        .collect()
}

fn video() -> Vec<Vec<u8>> {
    [
        include_str!("samples/video-0.hex"),
        include_str!("samples/video-1.hex"),
        include_str!("samples/video-2.hex"),
        include_str!("samples/video-3-extra.hex"),
        include_str!("samples/video-4-extra.hex"),
    ]
    .map(bytes)
    .into()
}

const INFO: FrameInfo = FrameInfo {
    stream: 7,
    number: 0x0102_0304,
    keyframe: true,
    profile: Profile::Cad,
    captured: 0x11_2233_4455,
};
const FRAME: [u8; 9] = [1, 2, 3, 4, 5, 6, 7, 8, 9];

#[test]
fn video_packets_are_written_like_the_samples() {
    assert_eq!(
        Packetizer::default().split(&INFO, &FRAME, 4, 60).unwrap(),
        video()
    );
}

#[test]
fn any_three_of_the_five_samples_give_the_frame() {
    let samples = video();
    for left_out in [
        [0, 1],
        [0, 2],
        [0, 3],
        [0, 4],
        [1, 2],
        [1, 3],
        [1, 4],
        [2, 3],
        [2, 4],
        [3, 4],
    ] {
        let mut assembler = Assembler::new(7, Duration::ZERO);
        for (index, sample) in samples.iter().enumerate() {
            if !left_out.contains(&index) {
                assembler.add(&Packet::parse(sample).unwrap(), Duration::ZERO);
            }
        }
        let frame = assembler.next_frame(Duration::ZERO).unwrap();
        // The first three are the frame itself.
        assert_eq!(frame.repaired, left_out != [3, 4], "without {left_out:?}");
        assert_eq!(
            (frame.info, &frame.data[..]),
            (INFO, &FRAME[..]),
            "without {left_out:?}"
        );
    }
}

#[test]
fn control_messages() {
    let hello = bytes(include_str!("samples/hello.hex"));
    let message = Message::Hello {
        version: Version { major: 0, minor: 1 },
        capabilities: vec![Capability::HEVC, Capability::HEVC_444, Capability(999)],
    };
    assert_eq!(
        Message::parse(&hello),
        Ok(Some((message.clone(), hello.len())))
    );
    assert_eq!(message.to_bytes().unwrap(), hello);

    let refused = bytes(include_str!("samples/refused.hex"));
    let message = Message::Refused {
        reason: "not today".into(),
    };
    assert_eq!(
        Message::parse(&refused),
        Ok(Some((message.clone(), refused.len())))
    );
    assert_eq!(message.to_bytes().unwrap(), refused);
}

#[test]
fn clock_messages() {
    let ping = (
        Message::Ping {
            sent: 0x0102_0304_0506_0708,
        },
        include_str!("samples/ping.hex"),
    );
    let pong = Message::Pong {
        sent: 1,
        received: 2,
        replied: 0xffff_ffff_ffff_ffff,
    };
    for (message, sample) in [ping, (pong, include_str!("samples/pong.hex"))] {
        let sample = bytes(sample);
        assert_eq!(message.to_bytes().unwrap(), sample);
        assert_eq!(Message::parse(&sample), Ok(Some((message, sample.len()))));
    }
}

#[test]
fn stream_messages() {
    let mode = |width, height, refresh_hz| Mode {
        width,
        height,
        refresh_hz,
    };
    let start = Message::Start {
        mode: mode(1920, 1080, 120),
    };
    let started = Message::Started {
        stream: 1,
        codec: Capability::HEVC,
        mode: mode(5120, 1440, 240),
    };
    let newest = Message::Newest {
        stream: 1,
        number: 0x0102_0304,
    };
    let recover = Message::Recover {
        stream: 1,
        number: u32::MAX,
    };
    let rate = Message::Rate {
        stream: 1,
        every: 2,
    };
    let resize = Message::Resize {
        mode: mode(1280, 720, 60),
    };
    for (message, sample) in [
        (start, include_str!("samples/start.hex")),
        (started, include_str!("samples/started.hex")),
        (newest, include_str!("samples/newest.hex")),
        (recover, include_str!("samples/recover.hex")),
        (rate, include_str!("samples/rate.hex")),
        (resize, include_str!("samples/resize.hex")),
        (
            Message::Limit { bits: 20_000_000 },
            include_str!("samples/limit.hex"),
        ),
        (
            Message::Special(Special::CtrlAltDel),
            include_str!("samples/special.hex"),
        ),
        (
            Message::Pair {
                name: "z13".into(),
                share: std::array::from_fn(|n| n as u8),
            },
            include_str!("samples/pair.hex"),
        ),
        (Message::Proof([7; 32]), include_str!("samples/proof.hex")),
    ] {
        let sample = bytes(sample);
        assert_eq!(message.to_bytes().unwrap(), sample);
        assert_eq!(Message::parse(&sample), Ok(Some((message, sample.len()))));
    }
}

#[test]
fn messages_for_people() {
    let about = Message::About {
        name: "griffon".into(),
    };
    let system = Message::System(System {
        kind: System::WINDOWS,
        name: "Windows 11".into(),
    });
    let times = |number, capture, encode| HostTimes {
        number,
        capture,
        encode,
    };
    let numbers = Message::Numbers(Numbers {
        stream: 1,
        limit: 12_500_000,
        sent: 0x0102_0304_0506,
        lost: 7,
        frames: vec![times(5, 600, 2400), times(u32::MAX, 0, u32::MAX)],
    });
    for (message, sample) in [
        (about, include_str!("samples/about.hex")),
        (system, include_str!("samples/system.hex")),
        (numbers, include_str!("samples/numbers.hex")),
    ] {
        let sample = bytes(sample);
        assert_eq!(message.to_bytes().unwrap(), sample);
        assert_eq!(Message::parse(&sample), Ok(Some((message, sample.len()))));
    }
}

#[test]
fn fields_added_by_a_newer_minor_version_are_not_read() {
    let newer = bytes(include_str!("samples/hello-newer.hex"));
    let message = Message::Hello {
        version: Version { major: 0, minor: 9 },
        capabilities: vec![Capability::HEVC],
    };
    assert_eq!(Message::parse(&newer), Ok(Some((message, newer.len()))));
}

#[test]
fn pointer_messages() {
    let pointer = Message::Pointer(Some(Pointer {
        width: 2,
        height: 1,
        hot: (1, 0),
        pixels: vec![1, 2, 3, 4, 5, 6, 7, 255],
    }));
    for (message, sample) in [
        (pointer, include_str!("samples/pointer.hex")),
        (
            Message::Pointer(None),
            include_str!("samples/pointer-unknown.hex"),
        ),
        (Message::Held(true), include_str!("samples/held.hex")),
        (
            Message::Covered(Some(Cover::Locked)),
            include_str!("samples/covered.hex"),
        ),
    ] {
        let sample = bytes(sample);
        assert_eq!(message.to_bytes().unwrap(), sample);
        assert_eq!(Message::parse(&sample), Ok(Some((message, sample.len()))));
    }
}

#[test]
fn input_messages() {
    let place = Motion {
        number: 0x0102_0304,
        at: At::Place { x: 5, y: 65535 },
    };
    let moved = Motion {
        number: u32::MAX,
        at: At::Moved { x: -256, y: 512 },
    };
    let key = Input::Key {
        code: 30,
        down: true,
    };
    let button = Input::Button {
        button: Button::Right,
        down: false,
        motion: place,
    };
    let wheel = Input::Wheel {
        x: 0,
        y: -120,
        motion: moved,
    };
    for (input, sample) in [
        (key, include_str!("samples/key.hex")),
        (button, include_str!("samples/button.hex")),
        (wheel, include_str!("samples/wheel.hex")),
        (Input::ReleaseAll, include_str!("samples/release-all.hex")),
    ] {
        let sample = bytes(sample);
        assert_eq!(input.to_bytes().unwrap(), sample);
        assert_eq!(Input::parse(&sample), Ok(Some((input, sample.len()))));
    }
    for (motion, sample) in [
        (place, include_str!("samples/motion-place.hex")),
        (moved, include_str!("samples/motion-moved.hex")),
    ] {
        let sample = bytes(sample);
        assert_eq!(motion.to_datagram(), sample);
        assert_eq!(Motion::from_datagram(&sample), Ok(motion));
    }
}

#[test]
fn sound_packets_stay_the_same() {
    let sample = bytes(include_str!("samples/sound.hex"));
    let packet = sound::Packet {
        number: 0x0102_0304,
        captured: 0x11_2233_4455,
        last: true,
        pieces: vec![&[1, 2, 3], &[4, 5]],
    };
    assert_eq!(packet.to_datagram().unwrap(), sample);
    assert_eq!(sound::Packet::parse(&sample), Ok(packet));
}
