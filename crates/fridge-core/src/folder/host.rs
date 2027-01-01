//! Mac files on the host: resource forks, Finder information and dates.
//!
//! macOS keeps the first two itself. Elsewhere, for tests, they live in an
//! AppleDouble file ("._name") next to the file.

use fridge_cpu::state::{Loaded, Reader, State};
use std::fs::{File, FileTimes, Metadata};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Seconds from 1904 to 1970.
const EPOCH: i64 = 2_082_844_800;

/// Tells whether a file has changed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stamp {
    modified: Option<SystemTime>,
    data: u64,
    rsrc: u64,
}
impl Stamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        let m = path.symlink_metadata()?;
        Ok(Self { modified: m.modified().ok(), data: m.len(), rsrc: rsrc_len(path) })
    }
}

impl State for Stamp {
    fn save(&self, out: &mut Vec<u8>) {
        let time = self.modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        (time.map(|t| (t.as_secs(), t.subsec_nanos())), self.data, self.rsrc).save(out);
    }
    fn load(&mut self, from: &mut Reader) -> Loaded {
        let mut all = (None::<(u64, u32)>, 0, 0);
        all.load(from)?;
        let time = all.0.map(|(s, n)| UNIX_EPOCH + Duration::from_secs(s) + Duration::from_nanos(n as u64));
        *self = Self { modified: time, data: all.1, rsrc: all.2 };
        Ok(())
    }
}

/// A fork, open at the position where it starts.
pub struct Fork {
    file: File,
    base: u64,
}
impl Fork {
    pub fn open(path: &Path, rsrc: bool) -> io::Result<Self> {
        if rsrc {
            return platform::open_rsrc(path, false).map(|(file, base)| Self { file, base });
        }
        Ok(Self { file: File::open(path)?, base: 0 })
    }
    /// Read, with zeros after the end.
    pub fn read(&mut self, at: u64, mut out: &mut [u8]) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(self.base + at))?;
        while !out.is_empty() {
            match self.file.read(out) {
                Ok(0) => {
                    out.fill(0);
                    break;
                }
                Ok(n) => out = &mut out[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Change parts of a fork and set its length.
pub struct Writer<'a> {
    path: &'a Path,
    rsrc: bool,
    file: File,
    base: u64,
    len: u64,
}
impl<'a> Writer<'a> {
    pub fn new(path: &'a Path, rsrc: bool, len: u64) -> io::Result<Self> {
        let (file, base) =
            if rsrc { platform::open_rsrc(path, true)? } else { (File::options().write(true).open(path)?, 0) };
        file.set_len(base + len)?;
        Ok(Self { path, rsrc, file, base, len })
    }
    /// Bytes past the end are left out.
    pub fn write(&mut self, at: u64, data: &[u8]) -> io::Result<()> {
        let n = self.len.saturating_sub(at).min(data.len() as u64) as usize;
        self.file.seek(SeekFrom::Start(self.base + at))?;
        self.file.write_all(&data[..n])
    }
    pub fn finish(self) -> io::Result<()> {
        if self.rsrc {
            platform::finish_rsrc(self.path, self.len)?;
        }
        Ok(())
    }
}

pub fn rsrc_len(path: &Path) -> u64 {
    platform::rsrc_len(path)
}
/// All zeros if the file has none.
pub fn finder_info(path: &Path) -> [u8; 32] {
    platform::finder_info(path)
}
pub fn set_finder_info(path: &Path, info: &[u8; 32]) -> io::Result<()> {
    if *info == finder_info(path) {
        return Ok(());
    }
    platform::set_finder_info(path, info)
}

/// Date created and modified, in Mac time.
pub fn dates(m: &Metadata, offset: i64) -> (u32, u32) {
    let mac = |t: SystemTime| {
        let unix = match t.duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        };
        (unix + EPOCH + offset).clamp(0, u32::MAX as i64) as u32
    };
    let modified = m.modified().map_or(0, mac);
    (m.created().map_or(modified, mac).min(modified), modified)
}
pub fn set_dates(path: &Path, created: u32, modified: u32, offset: i64) -> io::Result<()> {
    let unix = |t: u32| {
        let s = t as i64 - EPOCH - offset;
        let d = Duration::from_secs(s.unsigned_abs());
        if s < 0 {
            UNIX_EPOCH - d
        } else {
            UNIX_EPOCH + d
        }
    };
    let times = platform::with_created(FileTimes::new().set_modified(unix(modified)), unix(created));
    File::options().write(true).open(path)?.set_times(times)
}

/// Rename without replacing anything.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    // Changing only the case of a name finds the file itself on most Macs.
    if let (Ok(there), Ok(here)) = (to.symlink_metadata(), from.symlink_metadata()) {
        use std::os::unix::fs::MetadataExt;
        if (there.dev(), there.ino()) != (here.dev(), here.ino()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
    }
    std::fs::rename(from, to)?;
    platform::rename_sidecar(from, to)
}
/// Remove one file or empty folder for good.
pub fn remove(path: &Path, dir: bool) -> io::Result<()> {
    platform::remove_sidecar(path);
    if dir {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::fs::{File, FileTimes};
    use std::io;
    use std::os::macos::fs::FileTimesExt;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::time::SystemTime;

    extern "C" {
        fn getxattr(p: *const c_char, name: *const c_char, v: *mut c_void, n: usize, at: u32, options: c_int) -> isize;
        fn setxattr(
            p: *const c_char,
            name: *const c_char,
            v: *const c_void,
            n: usize,
            at: u32,
            options: c_int,
        ) -> c_int;
        fn removexattr(p: *const c_char, name: *const c_char, options: c_int) -> c_int;
    }
    const NOFOLLOW: c_int = 1;
    const FINDER: &std::ffi::CStr = c"com.apple.FinderInfo";
    const FORK: &std::ffi::CStr = c"com.apple.ResourceFork";

    fn c(path: &Path) -> io::Result<CString> {
        Ok(CString::new(path.as_os_str().as_bytes())?)
    }
    pub fn open_rsrc(path: &Path, write: bool) -> io::Result<(File, u64)> {
        let p = path.join("..namedfork/rsrc");
        // A file without this fork only gets one if asked to create it.
        Ok((File::options().read(true).write(write).create(write).truncate(false).open(p)?, 0))
    }
    pub fn finish_rsrc(_: &Path, _: u64) -> io::Result<()> {
        Ok(())
    }
    pub fn rsrc_len(path: &Path) -> u64 {
        let Ok(p) = c(path) else { return 0 };
        // SAFETY: valid strings; a null buffer asks for the size only.
        unsafe { getxattr(p.as_ptr(), FORK.as_ptr(), std::ptr::null_mut(), 0, 0, NOFOLLOW).max(0) as u64 }
    }
    pub fn finder_info(path: &Path) -> [u8; 32] {
        let mut b = [0; 32];
        if let Ok(p) = c(path) {
            // SAFETY: the buffer has the size given.
            unsafe { getxattr(p.as_ptr(), FINDER.as_ptr(), b.as_mut_ptr().cast(), 32, 0, NOFOLLOW) };
        }
        b
    }
    pub fn set_finder_info(path: &Path, info: &[u8; 32]) -> io::Result<()> {
        let p = c(path)?;
        // SAFETY: valid strings, and a buffer of the size given.
        let r = unsafe {
            if *info == [0; 32] {
                removexattr(p.as_ptr(), FINDER.as_ptr(), NOFOLLOW)
            } else {
                setxattr(p.as_ptr(), FINDER.as_ptr(), info.as_ptr().cast(), 32, 0, NOFOLLOW)
            }
        };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    pub fn with_created(t: FileTimes, created: SystemTime) -> FileTimes {
        t.set_created(created)
    }
    pub fn rename_sidecar(_: &Path, _: &Path) -> io::Result<()> {
        Ok(())
    }
    pub fn remove_sidecar(_: &Path) {}
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use std::fs::{File, FileTimes};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    /// Finder information at 50, resource fork at 82. Others lay the file out
    /// differently, but these files are only ever written here.
    const HEAD: usize = 82;

    fn sidecar(path: &Path) -> PathBuf {
        let mut name = std::ffi::OsString::from("._");
        name.push(path.file_name().unwrap_or_default());
        path.with_file_name(name)
    }
    fn head(path: &Path) -> Option<[u8; HEAD]> {
        let mut b = [0; HEAD];
        io::Read::read_exact(&mut File::open(sidecar(path)).ok()?, &mut b).ok()?;
        (b[..4] == [0, 5, 0x16, 7]).then_some(b)
    }
    fn put_head(path: &Path, finder: &[u8; 32], rsrc: u32) -> io::Result<()> {
        let mut b = vec![0, 5, 0x16, 7, 0, 2, 0, 0];
        b.resize(24, 0);
        b.extend([0, 2]);
        for v in [9, 50, 32, 2, HEAD as u32, rsrc] {
            b.extend(v.to_be_bytes());
        }
        b.extend(finder);
        let mut f = File::options().write(true).create(true).truncate(false).open(sidecar(path))?;
        io::Write::write_all(&mut f, &b)
    }
    pub fn open_rsrc(path: &Path, write: bool) -> io::Result<(File, u64)> {
        if write && head(path).is_none() {
            put_head(path, &[0; 32], 0)?;
        }
        Ok((File::options().read(true).write(write).open(sidecar(path))?, HEAD as u64))
    }
    pub fn finish_rsrc(path: &Path, len: u64) -> io::Result<()> {
        put_head(path, &finder_info(path), len as u32)
    }
    pub fn rsrc_len(path: &Path) -> u64 {
        head(path).map_or(0, |h| u32::from_be_bytes(h[46..50].try_into().unwrap()) as u64)
    }
    pub fn finder_info(path: &Path) -> [u8; 32] {
        head(path).map_or([0; 32], |h| h[50..].try_into().unwrap())
    }
    pub fn set_finder_info(path: &Path, info: &[u8; 32]) -> io::Result<()> {
        put_head(path, info, rsrc_len(path) as u32)
    }
    pub fn with_created(t: FileTimes, _: SystemTime) -> FileTimes {
        t
    }
    pub fn rename_sidecar(from: &Path, to: &Path) -> io::Result<()> {
        let from = sidecar(from);
        if from.exists() {
            std::fs::rename(from, sidecar(to))
        } else {
            Ok(())
        }
    }
    pub fn remove_sidecar(path: &Path) {
        let _ = std::fs::remove_file(sidecar(path));
    }
}
