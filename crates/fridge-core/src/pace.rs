//! Accelerated mode: the processor and memory do more in the same time.
//!
//! Everything else keeps its normal speed, so sound, video and the clock stay
//! right. Drivers count on the speed of the processor while they handle a chip,
//! so the original speed returns for a moment after each access to one.
use fridge_cpu::state;

/// `step` for the original speed.
pub const EXACT: u32 = 1 << 16;

pub struct Pace {
    /// Time that one processor clock takes, in 1/65536 clocks.
    step: u32,
    part: u32,
    exact_until: u64,
    /// Processor clocks that took no time.
    pub saved: u64,
}

impl Default for Pace {
    fn default() -> Self {
        Self { step: EXACT, part: 0, exact_until: 0, saved: 0 }
    }
}

impl Pace {
    pub fn set(&mut self, step: u32) {
        self.step = step.clamp(1, EXACT);
    }
    #[inline(always)]
    pub fn fast(&self, now: u64) -> bool {
        self.step != EXACT && now >= self.exact_until
    }
    /// The time that processor clocks take.
    #[inline(always)]
    pub fn time(&mut self, now: u64, clocks: u64) -> u64 {
        if !self.fast(now) {
            return clocks;
        }
        let t = self.part as u64 + clocks * self.step as u64;
        self.part = t as u32 & (EXACT - 1);
        self.saved += clocks - (t >> 16);
        t >> 16
    }
    /// For how many clocks the processor can run before `until`, without a change of speed.
    pub fn free(&self, now: u64, until: u64) -> u64 {
        if self.fast(now) {
            return (until.saturating_sub(now).min(1 << 40) * EXACT as u64 / self.step as u64).max(1);
        }
        let until = if self.step == EXACT { until } else { until.min(self.exact_until) };
        until.saturating_sub(now).max(1)
    }
    /// Keep the original speed until then.
    #[inline]
    pub fn hold(&mut self, until: u64) {
        self.exact_until = self.exact_until.max(until);
    }
}

/// How long after an access the original speed lasts, in microseconds.
pub const AFTER_CHIP: u64 = 50;
/// The ROM and system measure the processor against a VIA timer for 1 ms.
pub const AFTER_TIMER: u64 = 1500;
/// Drive motors and heads need this between commands.
pub const AFTER_FLOPPY: u64 = 50_000;

pub const fn after_via(reg: u8, write: bool) -> u64 {
    if write && reg >= 4 && reg <= 9 {
        AFTER_TIMER
    } else {
        AFTER_CHIP
    }
}

state!(Pace { step, part, exact_until, saved });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time() {
        let mut p = Pace::default();
        assert_eq!(p.time(0, 7), 7);
        p.set(EXACT / 10);
        assert!((9_990..=10_000).contains(&(0..50_000).map(|t| p.time(t, 2)).sum::<u64>()));
        p.hold(100);
        assert_eq!((p.time(99, 7), p.fast(100)), (7, true));
    }
}
