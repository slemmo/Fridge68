//! Block storage behind the emulated hard disks.

use fridge_cpu::state::{Loaded, Reader};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

pub trait Disk: Send {
    /// Number of 512-byte blocks.
    fn blocks(&self) -> u32;
    fn read(&mut self, block: u32, out: &mut [u8]) -> std::io::Result<()>;
    fn write(&mut self, block: u32, data: &[u8]) -> std::io::Result<()>;
    fn read_only(&self) -> bool {
        false
    }
    /// Called about once a second, and with `last` when the machine stops, to
    /// save what is not saved yet. Returns messages for the user.
    fn sync(&mut self, _last: bool) -> Vec<String> {
        vec![]
    }
    /// The Mac has let go of the disk and wants to see its current contents.
    fn reload(&mut self) {}
    /// For saved states: what is not in a file of its own.
    fn save(&self, _out: &mut Vec<u8>) {}
    fn load(&mut self, _from: &mut Reader) -> Loaded {
        Ok(())
    }
}

pub struct FileDisk {
    file: File,
    blocks: u32,
    read_only: bool,
}
impl FileDisk {
    pub fn open(path: &std::path::Path, read_only: bool) -> std::io::Result<Self> {
        let file = File::options().read(true).write(!read_only).open(path)?;
        let blocks = (file.metadata()?.len() / 512) as u32;
        Ok(Self { file, blocks, read_only })
    }
}
impl Disk for FileDisk {
    fn blocks(&self) -> u32 {
        self.blocks
    }
    fn read(&mut self, block: u32, out: &mut [u8]) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(block as u64 * 512))?;
        self.file.read_exact(out)
    }
    fn write(&mut self, block: u32, data: &[u8]) -> std::io::Result<()> {
        self.file.seek(SeekFrom::Start(block as u64 * 512))?;
        self.file.write_all(data)
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
}

/// A disk in memory; changes are lost.
pub struct MemDisk(pub Vec<u8>);
impl Disk for MemDisk {
    fn blocks(&self) -> u32 {
        (self.0.len() / 512) as u32
    }
    fn read(&mut self, block: u32, out: &mut [u8]) -> std::io::Result<()> {
        let at = block as usize * 512;
        out.copy_from_slice(&self.0[at..at + out.len()]);
        Ok(())
    }
    fn write(&mut self, block: u32, data: &[u8]) -> std::io::Result<()> {
        let at = block as usize * 512;
        self.0[at..at + data.len()].copy_from_slice(data);
        Ok(())
    }
}
