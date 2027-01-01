//! What is plugged into the sound input of a Mac.

use fridge_cpu::state;
use std::collections::VecDeque;

/// Samples per second that the host delivers.
pub const RATE: u32 = 48_000;
/// The most that waits: longer is a delay that one can hear.
const LIMIT: usize = RATE as usize / 8;
/// What has to be there before a recording goes on after a gap.
const START: usize = RATE as usize / 40;

#[derive(Default)]
pub struct SoundIn {
    /// A microphone is plugged in.
    pub connected: bool,
    samples: VecDeque<i16>,
    flowing: bool,
    /// The two samples around the current moment, and how far it is from the
    /// first to the second, in parts of the Mac's sample rate.
    around: [i16; 2],
    part: u32,
}

impl SoundIn {
    pub fn push(&mut self, new: &[i16]) {
        self.samples.extend(new);
        if self.samples.len() > LIMIT {
            let late = self.samples.len() - START;
            self.samples.drain(..late);
        }
    }
    pub fn unplug(&mut self) {
        *self = Self::default();
    }
    /// The next sample for a Mac that takes `rate` of them in a second.
    pub fn next(&mut self, rate: u32) -> i16 {
        let [a, b] = self.around.map(i32::from);
        let v = a + ((b - a) as i64 * self.part as i64 / rate as i64) as i32;
        self.part += RATE;
        while self.part >= rate {
            self.part -= rate;
            self.flowing = if self.flowing { !self.samples.is_empty() } else { self.samples.len() >= START };
            // Silence comes softly, or the gap would click.
            let new = if self.flowing { self.samples.pop_front().unwrap_or(0) } else { self.around[1] / 8 * 7 };
            self.around = [self.around[1], new];
        }
        v as i16
    }
}

state!(SoundIn { connected, samples, flowing, around, part });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_pitch() {
        for rate in [24_000, 32_000, 48_000] {
            let mut s = SoundIn::default();
            // 100 Hz, a tenth of a second
            let wave = |t: f64| (t * 100.0 * std::f64::consts::TAU).sin() * 10_000.0;
            s.push(&(0..4800).map(|i| wave(i as f64 / 48_000.0) as i16).collect::<Vec<_>>());
            let out: Vec<_> = (0..rate / 10).map(|_| s.next(rate)).collect();
            // At most two samples late.
            let error = |i: usize, late: f64| (out[i] as f64 - wave((i as f64 - late) / rate as f64)).abs();
            let worst = (0..=20)
                .map(|late| (100..rate as usize / 10).map(|i| error(i, late as f64 / 10.0)).fold(0.0, f64::max))
                .fold(f64::MAX, f64::min);
            assert!(worst < 80.0, "{rate}: {worst}");
            // Then nothing more comes.
            assert!((0..rate / 10).map(|_| s.next(rate)).last().unwrap().abs() < 8);
        }
    }
    #[test]
    fn drops_what_is_too_late() {
        let mut s = SoundIn::default();
        for _ in 0..100 {
            s.push(&[1; 1000]);
        }
        assert!(s.samples.len() <= LIMIT);
    }
}
