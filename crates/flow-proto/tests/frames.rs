use std::time::Duration;

use flow_proto::{
    Error,
    assemble::{Assembler, Frame, MAX_PENDING},
    control::{Message, Version},
    video::{DEFAULT_PIECE, FrameInfo, HEADER_LEN, MAX_FRAME, Packet, Packetizer, Profile},
};

const PATIENCE: Duration = Duration::from_millis(4);

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn content(len: usize, seed: u32) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(31).wrapping_add(seed).to_le_bytes()[1])
        .collect()
}

fn packets(number: u32, keyframe: bool, len: usize, extra: usize) -> Vec<Vec<u8>> {
    let info = FrameInfo {
        stream: 1,
        number,
        keyframe,
        profile: Profile::Game,
        captured: 5,
    };
    Packetizer::default()
        .split(&info, &content(len, number), DEFAULT_PIECE, extra)
        .unwrap()
}

fn add(assembler: &mut Assembler, packets: &[Vec<u8>], now: Duration) {
    packets
        .iter()
        .for_each(|p| assembler.add(&Packet::parse(p).unwrap(), now));
}

fn check(frame: Option<Frame>, number: u32, len: usize, lost_before: u32) {
    let frame = frame.expect("a frame");
    assert_eq!(
        (frame.info.number, frame.lost_before),
        (number, lost_before)
    );
    assert!(
        frame.data == content(len, number),
        "frame {number} has other content"
    );
}

#[test]
fn every_size_survives_the_loss_it_was_made_for() {
    for len in [1, 2, 3, 1099, 1100, 1101, 2201, 110_001, 700_001, MAX_FRAME] {
        let mut sent = packets(0, true, len, 20);
        let data = usize::from(u16::from_be_bytes([sent[0][20], sent[0][21]]));
        let extra = sent.len() - data;
        assert_eq!(extra, usize::div_ceil(data * 20, 100));
        assert!(sent.iter().all(|p| p.len() <= HEADER_LEN + DEFAULT_PIECE));
        // As many as allowed are lost at the front, and the rest arrives backwards.
        sent.drain(..extra);
        sent.reverse();
        let mut assembler = Assembler::new(1, PATIENCE);
        add(&mut assembler, &sent[1..], ms(0));
        assert_eq!(
            assembler.next_frame(ms(0)),
            None,
            "one packet is still missing"
        );
        add(&mut assembler, &sent[..1], ms(0));
        check(assembler.next_frame(ms(0)), 0, len, 0);
        assert_eq!(assembler.buffered(), 0);
    }
}

#[test]
fn a_frame_waits_for_an_incomplete_one_but_not_long() {
    let mut assembler = Assembler::new(1, PATIENCE);
    add(&mut assembler, &packets(0, true, 5000, 0), ms(0));
    check(assembler.next_frame(ms(0)), 0, 5000, 0);
    let late = packets(1, false, 5000, 0);
    add(&mut assembler, &late[1..], ms(8));
    add(&mut assembler, &packets(2, false, 5000, 0), ms(16));
    assert_eq!(assembler.next_frame(ms(19)), None);
    assert_eq!(assembler.deadline(), Some(ms(20)));

    // The missing packet still makes it.
    add(&mut assembler, &late[..1], ms(19));
    check(assembler.next_frame(ms(19)), 1, 5000, 0);
    check(assembler.next_frame(ms(19)), 2, 5000, 0);

    // This time it does not, and is too late afterwards.
    let late = packets(3, false, 5000, 0);
    add(&mut assembler, &late[1..], ms(24));
    add(&mut assembler, &packets(4, false, 5000, 0), ms(32));
    assert_eq!(assembler.next_frame(ms(35)), None);
    check(assembler.next_frame(ms(36)), 4, 5000, 1);
    add(&mut assembler, &late[..1], ms(37));
    assert_eq!(assembler.next_frame(ms(100)), None);
    assert_eq!((assembler.ignored().late, assembler.deadline()), (1, None));
}

#[test]
fn a_keyframe_does_not_wait() {
    let mut assembler = Assembler::new(1, PATIENCE);
    add(&mut assembler, &packets(0, true, 100, 0), ms(0));
    check(assembler.next_frame(ms(0)), 0, 100, 0);
    add(&mut assembler, &packets(1, false, 5000, 0)[1..], ms(1));
    add(&mut assembler, &packets(2, false, 100, 0), ms(1));
    add(&mut assembler, &packets(3, true, 100, 0), ms(1));
    check(assembler.next_frame(ms(1)), 3, 100, 2);
}

#[test]
fn a_damaged_last_frame_is_noticed() {
    let mut assembler = Assembler::new(1, PATIENCE);
    add(&mut assembler, &packets(0, true, 5000, 0), ms(0));
    check(assembler.next_frame(ms(0)), 0, 5000, 0);
    assert_eq!(assembler.incomplete_since(), None);
    let last = packets(1, false, 5000, 0);
    add(&mut assembler, &last[1..2], ms(8));
    add(&mut assembler, &last[2..], ms(9));
    assert_eq!(assembler.next_frame(ms(10_000)), None);
    assert_eq!(assembler.incomplete_since(), Some(ms(8)));

    // The keyframe that was asked for replaces it.
    add(&mut assembler, &packets(2, true, 5000, 0), ms(10_000));
    check(assembler.next_frame(ms(10_000)), 2, 5000, 1);
    assert_eq!(assembler.incomplete_since(), None);
}

#[test]
fn a_flood_of_unfinished_frames_pushes_out_the_oldest() {
    let mut assembler = Assembler::new(1, PATIENCE);
    add(&mut assembler, &packets(0, true, 100, 0), ms(0));
    check(assembler.next_frame(ms(0)), 0, 100, 0);
    for number in 1..=100 {
        add(&mut assembler, &packets(number, false, 5000, 0)[1..], ms(1));
        assert!(assembler.buffered() <= MAX_PENDING * 5000);
    }
    add(&mut assembler, &packets(100, false, 5000, 0)[..1], ms(1));
    check(assembler.next_frame(ms(5)), 100, 5000, 99);
}

#[test]
fn frame_numbers_wrap_around() {
    let mut assembler = Assembler::new(1, PATIENCE);
    for number in [u32::MAX - 1, u32::MAX, 0, 1] {
        add(&mut assembler, &packets(number, false, 3000, 0), ms(0));
        check(assembler.next_frame(ms(0)), number, 3000, 0);
    }
    add(&mut assembler, &packets(u32::MAX, false, 3000, 0), ms(0));
    assert_eq!(assembler.next_frame(ms(100)), None);
}

#[test]
fn packets_that_do_not_belong_are_ignored() {
    let mut assembler = Assembler::new(1, PATIENCE);
    let good = packets(0, true, 5000, 0);
    add(&mut assembler, &good[1..], ms(0));
    let mut other_stream = good[0].clone();
    other_stream[3] = 2;
    let mut other_length = good[0].clone();
    other_length[19] -= 1;
    add(
        &mut assembler,
        &[other_stream, other_length, good[1].clone()],
        ms(0),
    );
    assert_eq!(
        (assembler.ignored().wrong, assembler.ignored().late),
        (2, 1)
    );
    add(&mut assembler, &good[..1], ms(0));
    check(assembler.next_frame(ms(0)), 0, 5000, 0);
}

#[test]
fn control_messages_are_skipped_or_refused() {
    let mut stream = vec![0x7f, 0xff, 0, 0, 0, 3, 1, 2, 3];
    let refused = Message::Refused {
        reason: "no".into(),
    };
    stream.extend(refused.to_bytes().unwrap());
    let (first, len) = Message::parse(&stream).unwrap().unwrap();
    assert_eq!(first, Message::Unknown(0x7fff));
    let rest = &stream[len..];
    assert_eq!(Message::parse(rest), Ok(Some((refused, rest.len()))));
    for end in 0..rest.len() {
        assert_eq!(
            Message::parse(&rest[..end]),
            Ok(None),
            "cut after {end} bytes"
        );
    }
    assert_eq!(
        Message::parse(&[0, 1, 0, 1, 0, 1]),
        Err(Error::TooLarge("message"))
    );
    assert_eq!(Message::parse(&[0, 1, 0, 0, 0, 1, 0]), Err(Error::TooShort));

    let one = Version { major: 1, minor: 0 };
    assert!(one.works_with(Version { major: 1, minor: 7 }));
    assert!(!one.works_with(Version { major: 2, minor: 0 }));
}
