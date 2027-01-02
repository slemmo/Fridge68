//! The Macs that can be emulated, and how to tell their ROMs apart.

use crate::{MacAv, MacIi, MacIici, MacPdm, MacPlus, MacQuadra, MacSe, MacSe30, Machine};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Plus = 1,
    Se30 = 2,
    Iici = 3,
    Quadra800 = 4,
    Se = 5,
    SeFdhd = 6,
    Classic = 7,
    Iisi = 8,
    Quadra700 = 9,
    Quadra605 = 10,
    Quadra840av = 11,
    Ii = 12,
    PowerMac6100 = 13,
}

/// Checksum, model, description.
const ROMS: [(u32, Model, &str); 16] = [
    (0x4d1e_eee1, Model::Plus, "Mac Plus ROM version 1"),
    (0x4d1e_eae1, Model::Plus, "Mac Plus ROM version 2"),
    (0x4d1f_8172, Model::Plus, "Mac Plus ROM version 3"),
    (0xb2e3_62a8, Model::Se, "Mac SE ROM"),
    (0xb306_e171, Model::SeFdhd, "Mac SE FDHD ROM (also called SE SuperDrive)"),
    (0xa49f_9914, Model::Classic, "Mac Classic ROM"),
    (0x9779_d2c4, Model::Ii, "Mac II ROM"),
    (0x9785_1db6, Model::Ii, "Mac II ROM, first version"),
    (0x9722_1136, Model::Se30, "SE/30 ROM (also used in the IIx and IIcx)"),
    (0x368c_adfe, Model::Iici, "Mac IIci ROM"),
    (0x36b7_fb6c, Model::Iisi, "Mac IIsi ROM"),
    (0x420d_bff3, Model::Quadra700, "Quadra 700 ROM (also used in the Quadra 900 and PowerBook 140 and 170)"),
    (0xff74_39ee, Model::Quadra605, "Quadra 605 ROM (also used in the LC 475 and LC 575)"),
    (0xf1ac_ad13, Model::Quadra800, "Quadra 800 ROM (also used in the Centris 610 and 650)"),
    (0x5bf1_0fd1, Model::Quadra840av, "Quadra 840AV ROM (also used in the Centris 660AV)"),
    (0x9feb_69b3, Model::PowerMac6100, "Power Mac 6100 ROM (also used in the 7100 and 8100)"),
];

impl Model {
    pub const ALL: [Self; 13] = [
        Self::Plus,
        Self::Se,
        Self::SeFdhd,
        Self::Classic,
        Self::Ii,
        Self::Se30,
        Self::Iisi,
        Self::Iici,
        Self::Quadra605,
        Self::Quadra700,
        Self::Quadra800,
        Self::Quadra840av,
        Self::PowerMac6100,
    ];
    /// Which Mac a ROM is for, after checking its built-in checksum.
    pub fn of_rom(rom: &[u8]) -> Result<(Self, &'static str), String> {
        let stored = rom.first_chunk().map_or(0, |b| u32::from_be_bytes(*b));
        let Some(&(_, model, name)) = ROMS.iter().find(|r| r.0 == stored) else {
            return Err("This is not a ROM of a Mac that Fridge68 can emulate yet.".into());
        };
        // The second half of a Classic's ROM is a disk, and does not count. The
        // last megabyte of a Power Mac's is for the PowerPC.
        let end = match model {
            Model::Classic => 0x4_0000,
            Model::PowerMac6100 => 0x30_0000,
            _ => rom.len(),
        };
        let counted = &rom[4..rom.len().min(end)];
        let sum = counted.chunks_exact(2).fold(0u32, |s, w| s.wrapping_add(u16::from_be_bytes([w[0], w[1]]) as u32));
        if sum != stored || rom.len() != model.rom_size() {
            return Err(format!("{name}, but the file is damaged."));
        }
        Ok((model, name))
    }
    pub(crate) fn rom_size(self) -> usize {
        match self {
            Self::Plus => 0x2_0000,
            Self::Se | Self::SeFdhd | Self::Ii | Self::Se30 => 0x4_0000,
            Self::Classic | Self::Iisi | Self::Iici => 0x8_0000,
            Self::Quadra605 | Self::Quadra700 | Self::Quadra800 => 0x10_0000,
            Self::Quadra840av => 0x20_0000,
            Self::PowerMac6100 => 0x40_0000,
        }
    }
    /// Memory sizes that this Mac takes, in KB.
    pub fn ram_sizes(self) -> &'static [u32] {
        const M: u32 = 1024;
        match self {
            Self::Plus | Self::Se | Self::SeFdhd | Self::Classic => &[M, 2 * M, 2560, 4 * M],
            Self::Ii => &[M, 2 * M, 4 * M, 5 * M, 8 * M],
            Self::Se30 => {
                &[M, 2 * M, 4 * M, 5 * M, 8 * M, 16 * M, 17 * M, 20 * M, 32 * M, 64 * M, 68 * M, 80 * M, 128 * M]
            }
            Self::Iisi => &[M, 2 * M, 3 * M, 5 * M, 9 * M, 17 * M, 65 * M],
            Self::Iici => &[
                M,
                2 * M,
                4 * M,
                5 * M,
                8 * M,
                16 * M,
                17 * M,
                20 * M,
                32 * M,
                64 * M,
                65 * M,
                68 * M,
                80 * M,
                128 * M,
            ],
            Self::Quadra605 => &[4 * M, 8 * M, 12 * M, 20 * M, 36 * M],
            Self::Quadra700 => &[4 * M, 8 * M, 20 * M],
            Self::Quadra800 => &[8 * M, 12 * M, 16 * M, 24 * M, 32 * M, 40 * M, 72 * M, 136 * M],
            Self::Quadra840av => &[8 * M, 16 * M, 32 * M, 64 * M, 128 * M],
            Self::PowerMac6100 => &[8 * M, 16 * M, 24 * M, 40 * M, 72 * M, 136 * M],
        }
    }
    pub fn build(self, rom: Vec<u8>, ram_size: usize) -> Result<Box<dyn Machine>, String> {
        Ok(match self {
            Self::Plus => Box::new(MacPlus::new(rom, ram_size)?),
            Self::Se | Self::SeFdhd | Self::Classic => Box::new(MacSe::new(self, rom, ram_size)?),
            Self::Ii => Box::new(MacIi::new(rom, ram_size)?),
            Self::Se30 => Box::new(MacSe30::new(rom, ram_size)?),
            Self::Iisi | Self::Iici => Box::new(MacIici::new(self, rom, ram_size)?),
            Self::Quadra605 | Self::Quadra700 | Self::Quadra800 => Box::new(MacQuadra::new(self, rom, ram_size)?),
            Self::Quadra840av => Box::new(MacAv::new(rom, ram_size)?),
            Self::PowerMac6100 => Box::new(MacPdm::new(rom, ram_size)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory() {
        for m in Model::ALL {
            for kb in (512..=137 << 10).step_by(512) {
                let ok = m.build(vec![0; m.rom_size()], kb << 10).is_ok();
                assert_eq!(ok, m.ram_sizes().contains(&(kb as u32)), "{m:?} with {kb} KB");
            }
        }
    }
    #[test]
    fn roms() {
        assert!(Model::of_rom(&[]).unwrap_err().contains("not a ROM"));
        assert!(Model::of_rom(&[0; 0x20000]).unwrap_err().contains("not a ROM"));
        let mut r = vec![0; 0x20000];
        r[..4].copy_from_slice(&[0x4d, 0x1f, 0x81, 0x72]);
        assert!(Model::of_rom(&r).unwrap_err().contains("damaged"));
    }
}
