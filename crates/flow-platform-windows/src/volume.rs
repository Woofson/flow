//! What the volume and mute keys mean while the speakers of the host are silent.
//!
//! Windows hands over the sound before it changes the volume, so we do that ourselves. The
//! speakers are muted all the time, and the keys still work: Windows changes the volume,
//! and "louder" and "mute" also switch the speakers on. That is undone at once.

use std::{
    fs::{File, TryLockError},
    io,
    path::Path,
    time::Duration,
};

/// "Louder" first changes the volume and then switches the speakers on, about 3 ms later.
const TOGETHER: Duration = Duration::from_millis(100);
/// Volumes this close are the same one.
const SAME: f32 = 0.002;
/// At full volume, "louder" would look like "mute", because the volume does not change. So
/// the volume is held a bit below, and that counts as full.
pub const FULL: f32 = 0.99;
/// The most devices that are remembered, and the longest name of one.
const MOST: usize = 16;
const LONGEST: usize = 512;
/// The longest useful file with them.
#[cfg(windows)]
pub const MAX_FILE: u64 = 16 * 1024;

/// Held while a host keeps speakers silent. Two hosts of one user can do that at the same
/// time, and only the last one may put them back. Windows lets go of it if a host crashes.
pub struct InUse(#[allow(dead_code)] File);

impl InUse {
    /// Waits while somebody is putting the speakers back.
    pub fn start(path: &Path) -> io::Result<Self> {
        let file = open(path)?;
        file.lock_shared()?;
        Ok(Self(file))
    }
}

/// Nobody keeps speakers silent, and nobody can start to until this is dropped.
pub struct Unused(#[allow(dead_code)] File);

impl Unused {
    /// `None` if somebody does.
    pub fn now(path: &Path) -> io::Result<Option<Self>> {
        let file = open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

fn open(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    options.open(path)
}

/// Follows the volume of the speakers.
pub struct Volume {
    level: f32,
    changed: Option<Duration>,
    muted: bool,
}

impl Volume {
    /// Whatever the speakers were, the client hears something at first.
    pub fn new(level: f32) -> Self {
        Self {
            level,
            changed: None,
            muted: false,
        }
    }

    /// What the speakers say now. `on` if something has switched them on.
    pub fn look(&mut self, level: f32, on: bool, now: Duration) {
        if (level - self.level).abs() > SAME {
            self.level = level;
            self.changed = Some(now);
        }
        if on {
            let louder = |changed| now.saturating_sub(changed) < TOGETHER;
            self.muted = !self.changed.is_some_and(louder) && !self.muted;
        }
    }

    /// The volume to set, if it has to be held below the full one.
    pub fn hold(&mut self) -> Option<f32> {
        (self.level > FULL + SAME).then(|| {
            self.level = FULL;
            FULL
        })
    }

    /// What to multiply the sound with, if Windows says that the volume is `decibels`.
    pub fn gain(&self, decibels: f32) -> f32 {
        if self.muted {
            0.0
        } else {
            gain(self.level, decibels)
        }
    }
}

pub fn gain(level: f32, decibels: f32) -> f32 {
    if level <= SAME {
        0.0
    } else if level >= FULL - SAME {
        1.0
    } else {
        10f32.powf(decibels / 20.0).clamp(0.0, 1.0)
    }
}

/// Changes the loudness without a step that could be heard.
pub fn fade(samples: &mut [f32], from: f32, to: f32) {
    let (parts, _) = samples.as_chunks_mut::<2>();
    let count = parts.len() as f32;
    for (n, part) in (1u16..).zip(parts) {
        let gain = from + (to - from) * (f32::from(n) / count).min(1.0);
        *part = part.map(|sample| sample * gain);
    }
}

/// How speakers were before we muted them.
#[derive(Clone, Debug, PartialEq)]
pub struct Before {
    pub level: f32,
    pub muted: bool,
    pub device: String,
}

pub fn write(all: &[Before]) -> String {
    let line = |b: &Before| format!("{} {} {}\n", b.level, u8::from(b.muted), b.device);
    all.iter().map(line).collect()
}

/// Lines that make no sense are left out.
pub fn read(text: &str) -> Vec<Before> {
    let line = |line: &str| {
        let mut parts = line.splitn(3, ' ');
        let level = parts.next()?.parse().ok()?;
        let muted = match parts.next()? {
            "0" => false,
            "1" => true,
            _ => return None,
        };
        let device = parts.next()?;
        let good = (0.0..=1.0).contains(&level) && (1..=LONGEST).contains(&device.len());
        good.then(|| Before {
            level,
            muted,
            device: device.into(),
        })
    };
    text.lines().filter_map(line).take(MOST).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn only_the_last_host_puts_the_speakers_back() {
        let name = format!("flow-speakers-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let is_unused = || Unused::now(&path).unwrap().is_some();
        assert!(is_unused());
        let first = InUse::start(&path).unwrap();
        let second = InUse::start(&path).unwrap();
        assert!(!is_unused());
        drop(first);
        assert!(!is_unused());
        drop(second);
        assert!(is_unused());

        // Nobody starts in the middle of that.
        let unused = Unused::now(&path).unwrap();
        std::thread::scope(|threads| {
            let starting = threads.spawn(|| InUse::start(&path).unwrap());
            std::thread::sleep(ms(50));
            assert!(!starting.is_finished());
            drop(unused);
            let _started = starting.join().unwrap();
            assert!(!is_unused());
        });
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_mute_key_switches_the_sound_off_and_on() {
        let mut volume = Volume::new(0.5);
        assert_eq!(volume.gain(0.0), 1.0);
        volume.look(0.5, true, ms(1000));
        assert_eq!(volume.gain(0.0), 0.0);
        volume.look(0.5, false, ms(1010));
        assert_eq!(volume.gain(0.0), 0.0);
        volume.look(0.5, true, ms(2000));
        assert_eq!(volume.gain(0.0), 1.0);
    }

    #[test]
    fn louder_never_mutes() {
        // Windows may be asked before, between and after its two changes.
        let mut volume = Volume::new(0.5);
        volume.look(0.52, false, ms(1000));
        volume.look(0.52, true, ms(1010));
        assert_eq!(volume.gain(0.0), 1.0);
        volume.look(0.54, true, ms(2000));
        assert_eq!(volume.gain(0.0), 1.0);
        // It also ends a mute, and quieter does not.
        volume.look(0.54, true, ms(3000));
        volume.look(0.52, false, ms(4000));
        assert_eq!(volume.gain(0.0), 0.0);
        volume.look(0.54, true, ms(5000));
        assert_eq!(volume.gain(0.0), 1.0);
    }

    #[test]
    fn louder_at_full_volume_is_not_the_mute_key() {
        let mut volume = Volume::new(1.0);
        for time in [1000, 2000, 3000] {
            assert_eq!(volume.hold(), Some(FULL));
            assert_eq!(volume.hold(), None);
            assert_eq!(volume.gain(-0.4), 1.0);
            volume.look(1.0, true, ms(time));
            assert_eq!(volume.gain(0.0), 1.0);
        }
    }

    #[test]
    fn the_gain_follows_the_decibels() {
        assert!((gain(0.67, -6.0) - 0.501).abs() < 0.001);
        assert_eq!(gain(0.0, -65.25), 0.0);
        assert_eq!(gain(0.5, 30.0), 1.0);
    }

    #[test]
    fn fading_has_no_step() {
        let mut samples = vec![1.0; 960];
        fade(&mut samples, 1.0, 0.0);
        assert_eq!(samples[959], 0.0);
        assert!(samples.windows(3).all(|w| (w[0] - w[2]).abs() < 0.003));
        fade(&mut [], 0.0, 1.0);
    }

    #[test]
    fn what_is_written_can_be_read() {
        let all = [
            Before {
                level: 0.66876,
                muted: false,
                device: "{0.0.0.00000000}.{a b}".into(),
            },
            Before {
                level: 1.0,
                muted: true,
                device: "x".into(),
            },
        ];
        assert_eq!(read(&write(&all)), all);
        for bad in [
            "", "\n", "1", "1 1", "1 1 ", "2 1 x", "NaN 1 x", "-1 0 x", "1 2 x",
        ] {
            assert_eq!(read(bad), [], "{bad:?}");
        }
        assert_eq!(read(&format!("1 1 {}", "x".repeat(LONGEST + 1))), []);
        assert_eq!(read(&"1 1 x\n".repeat(100)).len(), MOST);
    }
}
