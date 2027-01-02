//! 400K, 800K, 720K and 1.44 MB disk images: raw sectors or DiskCopy 4.2.

use crate::disk::bare_volume;
use crate::gcr::{self, Track};
use crate::mfm;
use fridge_cpu::state;

#[derive(Clone, Debug, Default)]
pub struct Floppy {
    data: Vec<u8>,
    tags: Vec<u8>,
    sides: usize,
    format: u8,
    /// The DiskCopy header, if the file had one.
    header: Option<Vec<u8>>,
    pub write_protected: bool,
    pub modified: bool,
    tracks: Vec<Option<Track>>,
    /// Sectors per track of an MFM disk, 0 for Apple's own format.
    mfm: usize,
    mfm_tracks: Vec<Option<Vec<u16>>>,
    dirty: Vec<bool>,
}

fn be32(b: &[u8], at: usize) -> usize {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

impl Floppy {
    pub fn from_file(bytes: Vec<u8>) -> Result<Self, String> {
        let (data, tags, header) = match bytes.len() {
            409_600 | 819_200 | 737_280 | 1_474_560 => (bytes, vec![], None),
            n if n > 84 && bytes[82..84] == [1, 0] => {
                let (d, t) = (be32(&bytes, 64), be32(&bytes, 68));
                if n < 84 + d + t || !matches!(d, 409_600 | 819_200 | 737_280 | 1_474_560) {
                    return Err(format!("DiskCopy image of an unknown size ({} KB)", d / 1024));
                }
                (bytes[84..84 + d].to_vec(), bytes[84 + d..84 + d + t].to_vec(), Some(bytes[..84].to_vec()))
            }
            // A volume that was saved without the unused end of its disk. It is written
            // back as a whole one.
            n if n < 1_474_560 && bare_volume(&bytes) => {
                let mut data = bytes;
                let whole = if n < 819_200 { 819_200 } else { 1_474_560 };
                data.resize(whole, 0);
                // The spare volume header, one block before the end.
                data.copy_within(1024..1536, whole - 1024);
                (data, vec![], None)
            }
            n if bare_volume(&bytes) || bytes.starts_with(b"ER") => {
                return Err(format!(
                    "this is the image of a hard disk ({} MB), not of a floppy. Add it as a hard disk",
                    n >> 20
                ));
            }
            n => return Err(format!("not a 400K, 800K, 720K or 1.44 MB floppy image ({n} bytes)")),
        };
        let sectors = data.len() / 512;
        let sides = if sectors == 800 { 1 } else { 2 };
        let mfm = match sectors {
            1440 => 9,
            2880 => 18,
            _ => 0,
        };
        let mut tags = tags;
        tags.resize(sectors * gcr::TAG, 0);
        let format = match &header {
            Some(h) if sides == 2 => h[81],
            _ if sides == 2 => 0x22,
            _ => 0x02,
        };
        Ok(Self {
            data,
            tags,
            sides,
            format,
            header,
            write_protected: false,
            modified: false,
            tracks: vec![None; 160],
            mfm,
            mfm_tracks: vec![None; 160],
            dirty: vec![false; 160],
        })
    }
    pub fn blank(sides: usize) -> Self {
        Self::from_file(vec![0; 409_600 * sides]).unwrap()
    }
    /// The image in the format it came in, with everything written so far.
    pub fn to_file(&mut self) -> Vec<u8> {
        self.flush();
        let Some(h) = &self.header else { return self.data.clone() };
        let mut out = h.clone();
        let sum = |b: &[u8]| {
            b.chunks_exact(2).fold(0u32, |s, w| s.wrapping_add(u16::from_be_bytes([w[0], w[1]]) as u32).rotate_right(1))
        };
        out[72..76].copy_from_slice(&sum(&self.data).to_be_bytes());
        let with_tags = be32(h, 68) != 0;
        if with_tags {
            // The first sector's tags are left out of the checksum.
            out[76..80].copy_from_slice(&sum(&self.tags[12..]).to_be_bytes());
        }
        out.extend(&self.data);
        if with_tags {
            out.extend(&self.tags);
        }
        out
    }

    /// The bits under a head, or None for the unused side of a 400K disk.
    pub fn track(&mut self, track: usize, side: usize) -> Option<&mut Track> {
        if side >= self.sides || track >= 80 || self.mfm != 0 {
            return None;
        }
        let i = track * 2 + side;
        if self.tracks[i].is_none() {
            let base = self.block(track, side, 0);
            let (data, tags) = (&self.data, &self.tags);
            self.tracks[i] = Some(gcr::encode_track(track, side, self.format, |s| {
                let b = base + s;
                (&tags[b * 12..][..12], &data[b * 512..][..512])
            }));
        }
        self.tracks[i].as_mut()
    }
    /// Sectors per track of an MFM disk, 0 for a GCR one.
    pub fn mfm_sectors(&self) -> usize {
        self.mfm
    }
    pub fn mfm_track(&mut self, track: usize, side: usize) -> Option<&mut Vec<u16>> {
        if self.mfm == 0 || track >= 80 {
            return None;
        }
        let i = track * 2 + side;
        let (n, data) = (self.mfm, &self.data);
        Some(
            self.mfm_tracks[i]
                .get_or_insert_with(|| mfm::encode_track(track, side, n, |s| &data[(i * n + s) * 512..][..512])),
        )
    }
    fn block(&self, track: usize, side: usize, sector: usize) -> usize {
        let before: usize = (0..track).map(gcr::sectors_on).sum();
        before * self.sides + side * gcr::sectors_on(track) + sector
    }
    /// Where a sector is in the image, counted from 0 on its track.
    fn place(&self, track: usize, side: usize, sector: usize) -> Option<usize> {
        let on_track = if self.mfm != 0 { self.mfm } else { gcr::sectors_on(track.min(79)) };
        (track < 80 && side < self.sides && sector < on_track).then(|| match self.mfm {
            0 => self.block(track, side, sector),
            n => (track * 2 + side) * n + sector,
        })
    }
    /// The data of a sector, for a controller that works with whole ones.
    pub fn sector(&mut self, track: usize, side: usize, sector: usize) -> Option<&[u8]> {
        self.flush();
        let b = self.place(track, side, sector)?;
        Some(&self.data[b * 512..][..512])
    }
    /// The data of a GCR sector with its tags, as it comes from the disk: see `gcr::body_code`.
    pub fn sector_code(&mut self, track: usize, side: usize, sector: usize) -> Option<Vec<u8>> {
        self.flush();
        let b = self.place(track, side, sector)?;
        Some(gcr::body_code(sector, &self.tags[b * 12..][..12], &self.data[b * 512..][..512]))
    }
    /// Write one without tags. Nothing happens if the track has no such sector.
    pub fn put_sector(&mut self, track: usize, side: usize, sector: usize, data: &[u8; 512]) {
        self.put_tagged(track, side, sector, &[0; 12], data);
    }
    pub fn put_tagged(&mut self, track: usize, side: usize, sector: usize, tag: &[u8], data: &[u8]) {
        self.flush();
        let Some(b) = self.place(track, side, sector) else { return };
        self.data[b * 512..][..512].copy_from_slice(data);
        self.tags[b * 12..][..12].copy_from_slice(tag);
        self.tracks[track * 2 + side] = None;
        self.mfm_tracks[track * 2 + side] = None;
        self.modified = true;
    }
    pub fn sides(&self) -> usize {
        self.sides
    }
    /// The format byte in the address of each GCR sector.
    pub fn format(&self) -> u8 {
        self.format
    }
    pub fn touched(&mut self, track: usize, side: usize) {
        self.dirty[track * 2 + side] = true;
        self.modified = true;
    }
    /// Bring the sector data up to date with the written tracks.
    pub fn flush(&mut self) {
        for i in 0..160 {
            if !std::mem::take(&mut self.dirty[i]) {
                continue;
            }
            let (track, side) = (i / 2, i % 2);
            if let Some(cells) = &self.mfm_tracks[i] {
                for (t, h, n, data) in mfm::decode_track(cells) {
                    if (t as usize, h as usize) == (track, side) && (1..=self.mfm).contains(&(n as usize)) {
                        self.data[(i * self.mfm + n as usize - 1) * 512..][..512].copy_from_slice(&data);
                    }
                }
                continue;
            }
            for s in self.tracks[i].as_ref().map(Track::decode).unwrap_or_default() {
                if s.track == track && s.side == side && s.number < gcr::sectors_on(track) {
                    let b = self.block(track, side, s.number);
                    self.tags[b * 12..][..12].copy_from_slice(&s.body[..12]);
                    self.data[b * 512..][..512].copy_from_slice(&s.body[12..]);
                }
            }
        }
    }
}

state!(Floppy { data, tags, sides, format, header, write_protected, modified, tracks, mfm, mfm_tracks, dirty });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_cover_the_disk_once() {
        for sides in [1, 2] {
            let f = Floppy::blank(sides);
            let mut seen = vec![false; 800 * sides];
            for t in 0..80 {
                for side in 0..sides {
                    for s in 0..gcr::sectors_on(t) {
                        assert!(!std::mem::replace(&mut seen[f.block(t, side, s)], true));
                    }
                }
            }
            assert!(seen.iter().all(|&x| x));
        }
    }

    #[test]
    fn short_volume() {
        // As long as the image of Speedometer 4.02 that is around.
        let mut file: Vec<u8> = (0..792_576).map(|i| (i * 13 >> 4) as u8).collect();
        assert!(Floppy::from_file(file.clone()).is_err());
        file[1024..1026].copy_from_slice(b"BD");
        let out = Floppy::from_file(file.clone()).unwrap().to_file();
        assert_eq!(out.len(), 819_200);
        assert!(out[..file.len()] == file && out[818_176..818_688] == file[1024..1536]);
    }

    #[test]
    fn disk_copy_round_trip() {
        let mut file = vec![0u8; 84];
        file[64..68].copy_from_slice(&819_200u32.to_be_bytes());
        file[68..72].copy_from_slice(&19_200u32.to_be_bytes());
        file[80..84].copy_from_slice(&[1, 0x22, 1, 0]);
        file.extend((0..819_200 + 19_200).map(|i| (i * 13 >> 4) as u8));
        let mut f = Floppy::from_file(file.clone()).unwrap();
        for t in 0..80 {
            for s in 0..2 {
                f.track(t, s);
                f.touched(t, s);
            }
        }
        let out = f.to_file();
        assert!(out[84..] == file[84..]);
    }
}
