//! Fridge68 hardware core. No UI and no host I/O beyond disk image files.

pub mod adb;
pub mod asc;
pub mod cuda;
pub mod dafb;
pub mod disk;
pub mod easc;
pub mod egret;
pub mod floppy;
pub mod gcr;
pub mod iici;
pub mod io;
pub mod iwm;
pub mod keyboard;
pub mod machine;
pub mod manager;
pub mod mfm;
pub mod model;
pub mod pace;
pub mod plus;
pub mod quadra;
pub mod rtc;
pub mod scc;
pub mod scsi;
pub mod scsi96;
pub mod se;
pub mod se30;
pub mod swim;
pub mod via;

pub use iici::MacIici;
pub use machine::Machine;
pub use model::Model;
pub use plus::MacPlus;
pub use quadra::MacQuadra;
pub use se::MacSe;
pub use se30::MacSe30;
