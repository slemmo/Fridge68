//! Fridge68 hardware core. No UI and no host I/O beyond disk image files.

pub mod disk;
pub mod floppy;
pub mod folder;
pub mod gcr;
pub mod iwm;
pub mod keyboard;
pub mod plus;
pub mod rtc;
pub mod scc;
pub mod scsi;
pub mod via;

pub use plus::MacPlus;
