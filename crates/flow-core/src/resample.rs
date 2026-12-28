//! Plays sound a tiny bit faster or slower, without steps that could be heard.

use std::f64::consts::PI;

/// One sample for the left and one for the right ear.
pub type Stereo = [f32; 2];

/// Samples that each new one is made from.
const TAPS: usize = 16;
/// Places between two samples that the table knows.
const PHASES: usize = 256;

pub struct Resampler {
    /// The first `TAPS` of them are what the next sample is made from.
    samples: Vec<Stereo>,
    first: usize,
    /// How far the next sample is behind the middle of those, from 0 to 1.
    part: f64,
    speed: f64,
    table: Vec<[f32; TAPS]>,
}

impl Default for Resampler {
    fn default() -> Self {
        Self {
            samples: vec![[0.0; 2]; TAPS - 1],
            first: 0,
            part: 0.0,
            speed: 1.0,
            table: (0..=PHASES).map(phase).collect(),
        }
    }
}

/// How much each of the samples counts: a sinc that fades out towards both ends.
fn phase(number: usize) -> [f32; TAPS] {
    let part = number as f64 / PHASES as f64;
    let half = (TAPS / 2) as f64;
    let mut taps = [0.0; TAPS];
    for (n, tap) in taps.iter_mut().enumerate() {
        let x = n as f64 - (half - 1.0) - part;
        let sinc = if x == 0.0 {
            1.0
        } else {
            (PI * x).sin() / (PI * x)
        };
        let fade = if x.abs() < half {
            0.42 + 0.5 * (PI * x / half).cos() + 0.08 * (2.0 * PI * x / half).cos()
        } else {
            0.0
        };
        *tap = sinc * fade;
    }
    // The same loudness everywhere between two samples.
    let sum: f64 = taps.iter().sum();
    taps.map(|tap| (tap / sum) as f32)
}

impl Resampler {
    /// 1 is the normal speed.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
    }

    pub fn add(&mut self, samples: &[Stereo]) {
        self.samples.drain(..self.first);
        self.first = 0;
        self.samples.extend_from_slice(samples);
    }

    /// How many samples can be taken, about.
    pub fn ready(&self) -> usize {
        (self.samples.len() - self.first).saturating_sub(TAPS - 1)
    }

    /// Fills as much of `out` as it can, and returns how much that was.
    pub fn take(&mut self, out: &mut [Stereo]) -> usize {
        for (done, sample) in out.iter_mut().enumerate() {
            let Some(from) = self.samples.get(self.first..self.first + TAPS) else {
                return done;
            };
            let place = self.part * PHASES as f64;
            let (row, between) = (place as usize, place.fract() as f32);
            let (one, two) = (&self.table[row], &self.table[row + 1]);
            *sample = [0.0; 2];
            for ((from, one), two) in from.iter().zip(one).zip(two) {
                let weight = one + (two - one) * between;
                sample[0] += from[0] * weight;
                sample[1] += from[1] * weight;
            }
            self.part += self.speed;
            // The speed is close to 1, so this never goes past the end.
            let whole = (self.part as usize).min(self.samples.len() - self.first);
            self.first += whole;
            self.part -= whole as f64;
        }
        out.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f64, at: f64) -> f32 {
        (2.0 * PI * hz * at / 48_000.0).sin() as f32 * 0.5
    }

    /// The largest error of a tone that is played at this speed.
    fn error(hz: f64, speed: f64) -> f32 {
        let mut resampler = Resampler::default();
        resampler.set_speed(speed);
        let input: Vec<_> = (0..48_000).map(|n| [tone(hz, n as f64); 2]).collect();
        let mut out = Vec::new();
        for piece in input.chunks(240) {
            resampler.add(piece);
            let mut part = [[0.0; 2]; 300];
            let count = resampler.take(&mut part);
            out.extend_from_slice(&part[..count]);
        }
        assert!((out.len() as f64 * speed - 48_000.0).abs() < 20.0);
        // The first output is made around the input `TAPS / 2` before the first one.
        let delay = (TAPS / 2) as f64;
        let wrong = out.iter().enumerate().skip(100).map(|(n, sample)| {
            assert_eq!(sample[0], sample[1]);
            (sample[0] - tone(hz, n as f64 * speed - delay)).abs()
        });
        wrong.fold(0.0, f32::max)
    }

    #[test]
    fn normal_speed_changes_nothing() {
        assert!(error(1000.0, 1.0) < 1e-5);
        assert!(error(15_000.0, 1.0) < 1e-5);
    }

    #[test]
    fn other_speeds_keep_the_sound_clean() {
        for speed in [0.997, 0.99995, 1.0001, 1.003] {
            for hz in [100.0, 1000.0, 8000.0, 12_000.0] {
                let error = error(hz, speed);
                assert!(error < 0.003, "{hz} Hz at {speed}: {error}");
            }
        }
    }
}
