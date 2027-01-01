//! Block storage behind the emulated hard disks.

use crate::folder;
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

/// Open a hard disk image. Some hold only a volume, as Basilisk II and Mini vMac use
/// them. A Mac needs a partition map and a driver as well, so those get ours in front.
pub fn open_hard_disk(path: &std::path::Path, read_only: bool) -> std::io::Result<Box<dyn Disk>> {
    let mut file = FileDisk::open(path, read_only)?;
    let mut head = [0; 1536];
    if file.blocks > 3 {
        file.read(0, &mut head)?;
    }
    if !bare_volume(&head) {
        return Ok(Box::new(file));
    }
    let mut front = vec![0; folder::PART as usize * 512];
    for (at, b) in folder::plain_partition_map(file.blocks) {
        front[at as usize * 512..][..512].copy_from_slice(&b);
    }
    Ok(Box::new(Volume { front, file }))
}
/// Is this the start of an HFS volume, and not of a whole disk?
pub(crate) fn bare_volume(head: &[u8]) -> bool {
    head.len() >= 1536 && head[..2] != *b"ER" && (head[1024..1026] == *b"BD" || head[1024..1026] == *b"H+")
}

/// A volume in a file, with blocks in front that are not in the file. Those cannot be
/// changed, so nothing can format or partition the disk.
struct Volume {
    front: Vec<u8>,
    file: FileDisk,
}
impl Disk for Volume {
    fn blocks(&self) -> u32 {
        folder::PART + self.file.blocks
    }
    fn read(&mut self, block: u32, out: &mut [u8]) -> std::io::Result<()> {
        for (i, out) in out.chunks_mut(512).enumerate() {
            let b = block + i as u32;
            match b.checked_sub(folder::PART) {
                Some(b) => self.file.read(b, out)?,
                None => out.copy_from_slice(&self.front[b as usize * 512..][..out.len()]),
            }
        }
        Ok(())
    }
    fn write(&mut self, block: u32, data: &[u8]) -> std::io::Result<()> {
        match block.checked_sub(folder::PART) {
            Some(b) => self.file.write(b, data),
            None => Err(std::io::ErrorKind::PermissionDenied.into()),
        }
    }
    fn read_only(&self) -> bool {
        self.file.read_only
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_without_a_driver() {
        let path = std::env::temp_dir().join(format!("fridge68-volume-{}", std::process::id()));
        let mut image = vec![7u8; 100 * 512];
        image[1024..1026].copy_from_slice(b"BD");
        std::fs::write(&path, &image).unwrap();
        let mut d = open_hard_disk(&path, false).unwrap();
        assert_eq!(d.blocks(), 196);
        let mut all = vec![0; 196 * 512];
        d.read(0, &mut all).unwrap();
        assert_eq!((&all[..2], &all[512..514]), (&b"ER"[..], &b"PM"[..]));
        assert!(all[96 * 512..] == image);
        assert!(d.write(1, &[0; 512]).is_err());
        d.write(97, &[9; 512]).unwrap();
        image[512..1024].fill(9);
        assert!(std::fs::read(&path).unwrap() == image);
        // A whole disk stays as it is.
        image[..2].copy_from_slice(b"ER");
        std::fs::write(&path, &image).unwrap();
        assert_eq!(open_hard_disk(&path, true).unwrap().blocks(), 100);
        std::fs::remove_file(&path).unwrap();
    }
}
