//! The client's side of a video stream: turns packets into frames that can be decoded,
//! and decides when to ask the host for a new keyframe.

use std::time::Duration;

use flow_proto::{
    Error,
    assemble::{Assembler, Frame, Ignored},
    video::Packet,
};

/// How long a whole frame waits for the one before it.
const PATIENCE: Duration = Duration::from_millis(8);
/// Without any packet for this long, what is missing will not come any more.
const SILENCE: Duration = Duration::from_millis(30);
/// Until the host is asked again.
const ASK_AGAIN: Duration = Duration::from_millis(100);

/// All times are on one clock of the caller that does not run backwards.
pub struct Picture {
    assembler: Assembler,
    /// The newest frame that we heard of, from a packet or from the host.
    newest: Option<u32>,
    /// The last frame that was returned.
    shown: Option<u32>,
    /// A frame is missing, so that only a keyframe can be decoded.
    broken: bool,
    /// The last frame that came out of the assembler, usable or not.
    last: Option<u32>,
    /// A keyframe of which packets have come, but not all yet.
    coming: Option<u32>,
    /// When a packet or a message about this stream came.
    heard: Duration,
    asked: Option<Duration>,
    unusable: u64,
}

impl Picture {
    pub fn new(stream: u16) -> Self {
        Self {
            assembler: Assembler::new(stream, PATIENCE),
            newest: None,
            shown: None,
            broken: true,
            last: None,
            coming: None,
            heard: Duration::ZERO,
            asked: None,
            unusable: 0,
        }
    }

    pub fn packet(&mut self, datagram: &[u8], now: Duration) -> Result<(), Error> {
        let packet = Packet::parse(datagram)?;
        let ignored = self.assembler.ignored().wrong;
        self.assembler.add(&packet, now);
        if self.assembler.ignored().wrong == ignored {
            let number = packet.info.number;
            self.heard_of(number, now);
            if packet.info.keyframe && self.last.is_none_or(|last| is_after(number, last)) {
                self.coming = Some(number);
            }
        }
        Ok(())
    }

    /// The host said that this is its newest frame.
    pub fn newest(&mut self, number: u32, now: Duration) {
        self.heard_of(number, now);
    }

    fn heard_of(&mut self, number: u32, now: Duration) {
        self.heard = now;
        if self.newest.is_none_or(|newest| is_after(number, newest)) {
            self.newest = Some(number);
        }
    }

    /// The next frame that can be decoded. Call this after every packet, and when the
    /// time from `wake` has come.
    pub fn next_frame(&mut self, now: Duration) -> Option<Frame> {
        while let Some(frame) = self.assembler.next_frame(now) {
            let number = frame.info.number;
            self.last = Some(number);
            self.coming = self.coming.filter(|coming| is_after(*coming, number));
            if frame.info.keyframe {
                self.broken = false;
                self.asked = None;
            } else if frame.lost_before > 0 {
                self.broken = true;
            }
            if !self.broken {
                self.shown = Some(number);
                return Some(frame);
            }
            self.unusable += 1;
        }
        None
    }

    /// A frame that `next_frame` returned could not be used after all, so the ones
    /// after it cannot be decoded either. A keyframe is due, also if nothing moves.
    pub fn damaged(&mut self) {
        self.broken = true;
        self.shown = None;
        self.unusable += 1;
    }

    /// Whether the newest frame that is known of could not be passed on so far.
    pub fn is_behind(&self) -> bool {
        self.shown.is_none() || self.shown != self.newest
    }

    /// Whether to ask the host for a keyframe now. Returns the number to send in
    /// `Recover`. Call this when `next_frame` has returned `None`.
    pub fn recover(&mut self, now: Duration) -> Option<u32> {
        let newest = self.newest?;
        if now < self.next_question()? {
            return None;
        }
        self.asked = Some(now);
        Some(newest)
    }

    /// When a question is due, if anything is missing.
    fn next_question(&self) -> Option<Duration> {
        let newest = self.newest?;
        if self.shown == Some(newest) {
            return None;
        }
        // While packets still come, the missing ones may be among them, unless it is
        // already known that they are too late. A large keyframe can take longer than
        // `ASK_AGAIN` to arrive, and asking for another one would make that worse.
        let certain = self.broken && self.unusable > 0 && self.coming.is_none();
        let due = if certain {
            Duration::ZERO
        } else {
            self.heard + SILENCE
        };
        Some(match self.asked {
            Some(asked) => due.max(asked + ASK_AGAIN),
            None => due,
        })
    }

    /// When to call `next_frame` and `recover` again even if no packet comes.
    pub fn wake(&self) -> Option<Duration> {
        let times = [self.assembler.deadline(), self.next_question()];
        times.into_iter().flatten().min()
    }

    /// Frames that arrived but could not be decoded, because one before them is missing.
    pub fn unusable(&self) -> u64 {
        self.unusable
    }

    pub fn ignored(&self) -> Ignored {
        self.assembler.ignored()
    }
}

/// For numbers that wrap around.
pub(crate) fn is_after(a: u32, b: u32) -> bool {
    a.wrapping_sub(b).cast_signed() > 0
}

#[cfg(test)]
mod tests {
    use flow_proto::video::{FrameInfo, Packetizer, Profile};

    use super::*;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The two packets of a small frame.
    fn frame(number: u32, keyframe: bool) -> Vec<Vec<u8>> {
        let info = FrameInfo {
            stream: 1,
            number,
            keyframe,
            profile: Profile::Game,
            captured: 0,
        };
        Packetizer::default().split(&info, &[7; 8], 4, 0).unwrap()
    }

    fn add(picture: &mut Picture, number: u32, keyframe: bool, now: Duration) {
        for packet in frame(number, keyframe) {
            picture.packet(&packet, now).unwrap();
        }
    }

    fn numbers(picture: &mut Picture, now: Duration) -> Vec<u32> {
        std::iter::from_fn(|| picture.next_frame(now))
            .map(|f| f.info.number)
            .collect()
    }

    #[test]
    fn a_damaged_frame_needs_a_keyframe_even_if_nothing_moves() {
        let mut picture = Picture::new(1);
        for number in 0..2 {
            add(&mut picture, number, number == 0, ms(0));
        }
        assert_eq!(numbers(&mut picture, ms(1)), [0, 1]);
        assert_eq!(picture.recover(ms(900)), None);
        assert!(!picture.is_behind());
        picture.damaged();
        assert!(picture.is_behind());
        assert_eq!(picture.recover(ms(900)), Some(1));
        assert_eq!(picture.recover(ms(901)), None);
        add(&mut picture, 2, false, ms(902));
        assert!(numbers(&mut picture, ms(902)).is_empty());
        add(&mut picture, 3, true, ms(903));
        assert_eq!(numbers(&mut picture, ms(903)), [3]);
        assert_eq!((picture.recover(ms(2000)), picture.wake()), (None, None));
    }

    #[test]
    fn nothing_is_asked_while_all_is_well() {
        let mut picture = Picture::new(1);
        assert_eq!((picture.recover(ms(900)), picture.wake()), (None, None));
        for number in 0..5 {
            add(&mut picture, number, number == 0, ms(u64::from(number)));
            assert_eq!(numbers(&mut picture, ms(5)), [number]);
        }
        picture.newest(4, ms(40));
        assert_eq!((picture.recover(ms(900)), picture.wake()), (None, None));
    }

    #[test]
    fn a_lost_frame_makes_it_wait_for_a_keyframe() {
        let mut picture = Picture::new(1);
        add(&mut picture, 0, true, ms(0));
        assert_eq!(numbers(&mut picture, ms(0)), [0]);
        // Frame 1 is lost. Frame 2 waits for it a little, then shows that.
        add(&mut picture, 2, false, ms(10));
        assert_eq!(numbers(&mut picture, ms(10)), [0; 0]);
        assert_eq!(picture.recover(ms(10)), None);
        assert_eq!(picture.wake(), Some(ms(18)));
        assert_eq!(numbers(&mut picture, ms(18)), [0; 0]);
        assert_eq!(picture.recover(ms(18)), Some(2));
        // It keeps quiet for a while, although more useless frames come.
        add(&mut picture, 3, false, ms(20));
        assert_eq!(numbers(&mut picture, ms(20)), [0; 0]);
        assert_eq!(picture.recover(ms(20)), None);
        assert_eq!(picture.unusable(), 2);
        add(&mut picture, 4, true, ms(30));
        add(&mut picture, 5, false, ms(30));
        assert_eq!(numbers(&mut picture, ms(30)), [4, 5]);
        assert_eq!((picture.recover(ms(900)), picture.wake()), (None, None));
    }

    #[test]
    fn a_lost_last_frame_is_noticed() {
        let mut picture = Picture::new(1);
        add(&mut picture, 0, true, ms(0));
        assert_eq!(numbers(&mut picture, ms(0)), [0]);
        // Half of frame 1 comes, and nothing after that.
        picture.packet(&frame(1, false)[0], ms(10)).unwrap();
        assert_eq!(picture.recover(ms(39)), None);
        assert_eq!(picture.recover(ms(40)), Some(1));
        assert_eq!(picture.recover(ms(41)), None);
        assert_eq!(picture.recover(ms(140)), Some(1));
        add(&mut picture, 2, true, ms(150));
        assert_eq!(numbers(&mut picture, ms(150)), [2]);
        // All of frame 3 is lost, and only the host can tell.
        assert_eq!(picture.recover(ms(500)), None);
        picture.newest(3, ms(500));
        assert_eq!(picture.wake(), Some(ms(530)));
        assert_eq!(picture.recover(ms(530)), Some(3));
    }

    #[test]
    fn a_lost_first_frame_is_noticed() {
        let mut picture = Picture::new(1);
        picture.newest(0, ms(5));
        assert_eq!(picture.recover(ms(35)), Some(0));
        // Later frames are of no use without a keyframe.
        add(&mut picture, 1, false, ms(40));
        assert_eq!(numbers(&mut picture, ms(60)), [0; 0]);
        assert_eq!(picture.recover(ms(135)), Some(1));
    }

    #[test]
    fn a_large_frame_that_is_still_arriving_is_not_lost() {
        let info = FrameInfo {
            stream: 1,
            number: 0,
            keyframe: true,
            profile: Profile::Game,
            captured: 0,
        };
        let packets = Packetizer::default().split(&info, &[7; 80], 4, 0).unwrap();
        let mut picture = Picture::new(1);
        for (packet, now) in packets.iter().zip((0..).step_by(25)) {
            assert_eq!(picture.recover(ms(now)), None);
            picture.packet(packet, ms(now)).unwrap();
        }
        assert_eq!(numbers(&mut picture, ms(500)), [0]);
    }

    #[test]
    fn a_slow_keyframe_is_not_asked_for_twice() {
        let mut picture = Picture::new(1);
        add(&mut picture, 0, true, ms(0));
        assert_eq!(numbers(&mut picture, ms(0)), [0]);
        add(&mut picture, 2, false, ms(10));
        assert_eq!(numbers(&mut picture, ms(18)), [0; 0]);
        assert_eq!(picture.recover(ms(18)), Some(2));
        let info = FrameInfo {
            stream: 1,
            number: 3,
            keyframe: true,
            profile: Profile::Game,
            captured: 0,
        };
        let packets = Packetizer::default().split(&info, &[7; 80], 4, 0).unwrap();
        for (packet, now) in packets[1..].iter().zip((30..).step_by(20)) {
            picture.packet(packet, ms(now)).unwrap();
            assert_eq!(numbers(&mut picture, ms(now)), [0; 0]);
            assert_eq!(picture.recover(ms(now)), None);
        }
        // One of its packets is lost, which the next frame shows.
        add(&mut picture, 4, false, ms(420));
        assert_eq!(numbers(&mut picture, ms(428)), [0; 0]);
        assert_eq!(picture.recover(ms(428)), Some(4));
    }

    #[test]
    fn another_stream_changes_nothing() {
        let mut picture = Picture::new(2);
        add(&mut picture, 9, true, ms(0));
        assert!(picture.packet(&[1, 2, 3], ms(0)).is_err());
        assert_eq!((picture.recover(ms(900)), picture.wake()), (None, None));
    }
}
