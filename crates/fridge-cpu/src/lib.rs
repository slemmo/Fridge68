//! 68k CPU cores for Fridge68.
//!
//! The CPU never owns a clock. Every bus access and every internal delay is
//! reported to the [`Bus`] in the order the real chip performs it, and the bus
//! advances machine time. That keeps device timing exact without the CPU
//! knowing about any device.

pub mod dsp3210;
pub mod float80;
pub mod m68000;
pub mod m68030;
pub mod ppc;
pub mod state;
mod transcendental;

pub use m68000::M68000;
pub use m68030::{Bus32, M68020, M68030, M68040};

/// Function code lines (FC2..FC0) driven during a bus cycle.
pub mod fc {
    pub const USER_DATA: u8 = 1;
    pub const USER_PROGRAM: u8 = 2;
    pub const SUPER_DATA: u8 = 5;
    pub const SUPER_PROGRAM: u8 = 6;
}

/// The access was terminated with BERR instead of DTACK.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusError;

pub type BusResult<T> = Result<T, BusError>;

/// Everything outside the CPU chip.
///
/// An access takes 4 clocks plus whatever wait states the implementation adds;
/// the implementation must advance its own clock accordingly. Addresses are
/// already limited to 24 bits, and word addresses are always even.
pub trait Bus {
    fn read16(&mut self, addr: u32, fc: u8) -> BusResult<u16>;
    fn read8(&mut self, addr: u32, fc: u8) -> BusResult<u8>;
    fn write16(&mut self, addr: u32, fc: u8, data: u16) -> BusResult<()>;
    fn write8(&mut self, addr: u32, fc: u8, data: u8) -> BusResult<()>;

    /// The indivisible TAS cycle: read, 2 internal clocks, write (10 clocks).
    fn tas(&mut self, addr: u32, fc: u8) -> BusResult<u8> {
        let v = self.read8(addr, fc)?;
        self.idle(2);
        self.write8(addr, fc, v | 0x80)?;
        Ok(v)
    }

    /// The CPU keeps the bus idle for `clocks`.
    fn idle(&mut self, clocks: u32);

    /// A word access to an odd address: the CPU runs the cycle without
    /// asserting AS, so nothing sees it, but the time passes.
    fn misaligned(&mut self, addr: u32, fc: u8, write: bool, data: u16) {
        let _ = (addr, fc, write, data);
        self.idle(4);
    }

    /// Interrupt priority level currently on the IPL lines (0..=7).
    fn ipl(&mut self) -> u8;

    /// Interrupt acknowledge cycle; returns the vector number. Must take 4
    /// clocks plus wait states. The default is an autovector.
    fn interrupt_ack(&mut self, level: u8) -> u8 {
        self.idle(4);
        24 + level
    }

    /// The RESET instruction asserted the RESET line.
    fn reset_devices(&mut self) {}
}
