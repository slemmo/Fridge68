//! Saved states on the host: folders that hold the Mac, and its disks as they
//! were.
//!
//! A Mac remembers in its memory what is on its disks, so a state is only safe
//! with the disks it was saved with. Copies are made with `clonefile` where the
//! disk can do that: they are made at once and take space only for what changes.

use fridge_core::saved;
use fridge_cpu::state;
use fridge_cpu::state::{Reader, State};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAC: &str = "mac.state";
const SETTINGS: &str = "settings";
/// For copies that can't be in the state's own folder without taking space.
const ELSEWHERE: &str = "Fridge68 Saved States";

/// A disk image that the Mac was using.
#[derive(Default)]
pub struct Image {
    path: Vec<u8>,
    size: u64,
    modified: (u64, u32),
    /// Where the copy is: inside the state's folder, or a whole path.
    copy: Option<Vec<u8>>,
}
state!(Image { path, size, modified, copy });

/// What the session wants to remember besides the Mac.
#[derive(Default)]
pub struct Session {
    /// SCSI ID, path, and what a folder needs.
    pub disks: Vec<(usize, Vec<u8>, Vec<u8>)>,
    pub floppies: [Option<Vec<u8>>; 2],
    pub cd: Option<Vec<u8>>,
    pub images: Vec<Image>,
}
state!(Session { disks, floppies, cd, images });

pub fn bytes(p: &Path) -> Vec<u8> {
    p.as_os_str().as_bytes().to_vec()
}
pub fn path(b: &[u8]) -> PathBuf {
    OsStr::from_bytes(b).into()
}
fn shown(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}
fn error(p: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", p.display())
}
fn beside(p: &Path, ending: &str) -> PathBuf {
    let mut name = p.file_name().unwrap_or_default().to_os_string();
    name.push(ending);
    p.with_file_name(name)
}

/// Copy a file without using space for it, or fail.
#[cfg(target_os = "macos")]
fn clone(from: &Path, to: &Path) -> bool {
    extern "C" {
        fn clonefile(from: *const std::ffi::c_char, to: *const std::ffi::c_char, flags: u32) -> i32;
    }
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let (Ok(from), Ok(to)) = (c(from), c(to)) else { return false };
    // SAFETY: both are C strings that live until it returns.
    unsafe { clonefile(from.as_ptr(), to.as_ptr(), 0) == 0 }
}
#[cfg(not(target_os = "macos"))]
fn clone(_: &Path, _: &Path) -> bool {
    false
}
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    if clone(from, to) {
        return Ok(());
    }
    fs::copy(from, to).map(|_| ()).map_err(|e| {
        let _ = fs::remove_file(to);
        format!("Could not copy {}: {e}", shown(from))
    })
}

fn stamp(p: &Path) -> std::io::Result<(u64, (u64, u32))> {
    let m = fs::metadata(p)?;
    let t = m.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default();
    Ok((m.len(), (t.as_secs(), t.subsec_nanos())))
}

impl Image {
    /// Note an image, and copy it unless the Mac can't change it.
    fn take(p: &Path, number: usize, keep: bool, dir: &Path) -> Result<Self, String> {
        let p = &fs::canonicalize(p).map_err(|e| error(p, e))?;
        let (size, modified) = stamp(p).map_err(|e| error(p, e))?;
        let mut image = Self { path: bytes(p), size, modified, copy: None };
        if !keep {
            return Ok(image);
        }
        let inside = format!("disk{number}.img");
        if clone(p, &dir.join(&inside)) {
            image.copy = Some(inside.into());
            return Ok(image);
        }
        // On another disk. A copy next to the image can share its space.
        let place = p.with_file_name(ELSEWHERE);
        let made = fs::create_dir(&place).is_ok();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let to = place.join(format!("{}-{number} {}", now.as_millis(), shown(p)));
        if place.is_dir() && copy(p, &to).is_ok() {
            image.copy = Some(bytes(&to));
            return Ok(image);
        }
        if made {
            let _ = fs::remove_dir(&place);
        }
        copy(p, &dir.join(&inside))?;
        image.copy = Some(inside.into());
        Ok(image)
    }
    fn copy_in(&self, state: &Path) -> Option<PathBuf> {
        self.copy.as_ref().map(|c| state.join(path(c)))
    }
    /// Whether the image is still as it was.
    fn same(&self, state: &Path) -> bool {
        let p = path(&self.path);
        if stamp(&p).ok() != Some((self.size, self.modified)) {
            return false;
        }
        // Some disks keep times so roughly that a change can hide in them.
        match self.copy_in(state) {
            Some(c) if self.modified.1 % 10_000_000 == 0 => same_contents(&p, &c).unwrap_or(false),
            _ => true,
        }
    }
    fn remove_copy(&self, state: &Path) {
        let Some(c) = self.copy_in(state) else { return };
        let Some(place) = c.parent().filter(|d| d.file_name() == Some(ELSEWHERE.as_ref())) else { return };
        let _ = fs::remove_file(&c);
        let _ = fs::remove_dir(place); // only if it is empty now
    }
}
fn same_contents(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::io::Read;
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let mut left = a.metadata()?.len();
    if left != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    while left > 0 {
        let n = left.min(1 << 20) as usize;
        a.read_exact(&mut x[..n])?;
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(true)
}

/// Save a state as the folder `to`, in place of an older one. `images`: disks
/// in use, and whether the Mac could change them. `mac` gets what to remember
/// and returns the state.
pub fn save(
    to: &Path,
    settings: &[u8],
    mut session: Session,
    images: &[(PathBuf, bool)],
    mac: impl FnOnce(&[u8]) -> Vec<u8>,
) -> Result<(), String> {
    if to.exists() && !to.join(MAC).exists() {
        return Err(format!("{} is not a saved state.", to.display()));
    }
    let new = beside(to, ".new");
    let _ = remove(&new);
    fs::create_dir(&new).map_err(|e| error(&new, e))?;
    let result = (|| {
        for (i, (p, keep)) in images.iter().enumerate() {
            session.images.push(Image::take(p, i, *keep, &new)?);
        }
        let mut more = vec![];
        session.save(&mut more);
        fs::write(new.join(SETTINGS), settings).map_err(|e| error(to, e))?;
        fs::write(new.join(MAC), mac(&more)).map_err(|e| error(to, e))?;
        let old = beside(to, ".old");
        if to.exists() {
            let _ = remove(&old);
            fs::rename(to, &old).map_err(|e| error(to, e))?;
        }
        fs::rename(&new, to).map_err(|e| {
            let _ = fs::rename(&old, to);
            error(to, e)
        })?;
        let _ = remove(&old);
        Ok(())
    })();
    if result.is_err() {
        session.images.iter().for_each(|i| i.remove_copy(&new));
        let _ = fs::remove_dir_all(&new);
    }
    result
}

pub fn read(state: &Path) -> Result<Vec<u8>, String> {
    let p = state.join(MAC);
    fs::read(&p).map_err(|e| error(&p, e))
}
pub fn session(more: &[u8]) -> Result<Session, String> {
    let mut s = Session::default();
    s.load(&mut Reader(more)).map_err(|_| "This state was saved by another version of Fridge68.")?;
    Ok(s)
}
fn session_of(state: &Path) -> Result<Session, String> {
    session(&saved::open(&read(state)?)?.more)
}

/// Delete a state and its copies of disks.
pub fn remove(state: &Path) -> Result<(), String> {
    if !state.join(MAC).exists() {
        // Left half done. It has nothing but our own files.
        return if state.exists() { remove_folder(state) } else { Ok(()) };
    }
    if let Ok(s) = session_of(state) {
        s.images.iter().for_each(|i| i.remove_copy(state));
    }
    remove_folder(state)
}
/// Delete a state's folder, but nothing in it that is not ours.
fn remove_folder(state: &Path) -> Result<(), String> {
    for f in fs::read_dir(state).map_err(|e| error(state, e))?.flatten() {
        let name = f.file_name();
        let name = name.to_string_lossy();
        if [MAC, SETTINGS, "picture.png", ".DS_Store"].contains(&&*name) || name.starts_with("disk") {
            fs::remove_file(f.path()).map_err(|e| error(&f.path(), e))?;
        }
    }
    fs::remove_dir(state).map_err(|e| error(state, e))
}

/// The disk images that have changed since the state was saved.
pub fn changed(state: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(session_of(state)?.changed(state))
}
impl Session {
    pub fn changed(&self, state: &Path) -> Vec<PathBuf> {
        self.images.iter().filter(|i| !i.same(state)).map(|i| path(&i.path)).collect()
    }
}

/// Put the disk images back as they were. With `keep`, what they are now stays
/// next to them under another name.
pub fn restore(state: &Path, keep: bool) -> Result<(), String> {
    let s = session_of(state)?;
    let changed: Vec<&Image> = s.images.iter().filter(|i| !i.same(state)).collect();
    for i in &changed {
        if !i.copy_in(state).is_some_and(|c| stamp(&c).is_ok_and(|s| s.0 == i.size)) {
            let name = shown(&path(&i.path));
            return Err(format!("{name} has changed since this state was saved, and the state has no copy of it."));
        }
    }
    // Copy them all before any is replaced.
    let temp = |i: &Image| beside(&path(&i.path), ".fridge68-tmp");
    let copied = changed.iter().try_for_each(|i| {
        let t = temp(i);
        let _ = fs::remove_file(&t);
        copy(&i.copy_in(state).unwrap(), &t)?;
        let time = UNIX_EPOCH + Duration::new(i.modified.0, i.modified.1);
        let f = fs::File::options().write(true).open(&t).map_err(|e| error(&t, e))?;
        f.set_modified(time).map_err(|e| error(&t, e))
    });
    let done = copied.and_then(|()| {
        changed.iter().try_for_each(|i| {
            let p = path(&i.path);
            if keep && p.exists() {
                let other = newer_name(&p);
                fs::rename(&p, &other).map_err(|e| error(&other, e))?;
            }
            fs::rename(temp(i), &p).map_err(|e| error(&p, e))
        })
    });
    if done.is_err() {
        changed.iter().for_each(|i| _ = fs::remove_file(temp(i)));
    }
    done
}
/// A free name for the disk as it is now: "Disk (newer).img".
fn newer_name(p: &Path) -> PathBuf {
    let name = |n: u32| {
        let mut s: OsString = p.file_stem().unwrap_or_default().into();
        s.push(if n == 1 { " (newer)".into() } else { format!(" (newer {n})") });
        if let Some(e) = p.extension() {
            s.push(".");
            s.push(e);
        }
        p.with_file_name(OsString::from_vec(s.into_vec()))
    };
    (1..).map(name).find(|p| p.symlink_metadata().is_err()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fridge68-states-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::canonicalize(d).unwrap()
    }

    #[test]
    fn disks_go_back() {
        let d = dir("disks");
        let (a, b, state) = (d.join("a.img"), d.join("b"), d.join("one"));
        fs::write(&a, [1; 5000]).unwrap();
        fs::write(&b, [2; 700]).unwrap();
        // The Mac part is made up: only its header is read here.
        let mac = |more: &[u8]| {
            let m = fridge_core::Model::ALL[0];
            let m = m.build(vec![0; 0x2_0000], 1 << 20).unwrap();
            saved::save(&*m, 1, more)
        };
        let images = [(a.clone(), true), (b.clone(), false)];
        let save = || super::save(&state, b"mine", Session::default(), &images, mac);
        save().unwrap();
        assert_eq!(fs::read(state.join(SETTINGS)).unwrap(), b"mine");
        assert!(changed(&state).unwrap().is_empty());

        // Overwriting leaves no copies behind.
        save().unwrap();
        let copies = session_of(&state).unwrap().images;
        assert!(copies[0].copy_in(&state).unwrap().exists() && copies[1].copy.is_none());
        if let Ok(l) = fs::read_dir(d.join(ELSEWHERE)) {
            assert_eq!(l.count(), 1);
        }

        for (keep, others) in [(true, 1), (true, 2), (false, 2)] {
            fs::write(&a, [3; 6000]).unwrap();
            assert_eq!(changed(&state).unwrap(), [a.clone()]);
            restore(&state, keep).unwrap();
            assert!(changed(&state).unwrap().is_empty());
            assert_eq!(fs::read(&a).unwrap(), [1; 5000]);
            let newer = |e: fs::DirEntry| e.file_name().to_string_lossy().contains("(newer").then_some(e.path());
            let newer: Vec<_> = fs::read_dir(&d).unwrap().flatten().filter_map(newer).collect();
            assert_eq!(newer.len(), others);
            assert!(newer.iter().all(|p| fs::read(p).unwrap() == [3; 6000]));
        }
        fs::remove_file(&a).unwrap();
        restore(&state, true).unwrap();
        assert_eq!(fs::read(&a).unwrap(), [1; 5000]);

        // No copy of b: nothing may be touched, a neither.
        fs::write(&b, [9; 700]).unwrap();
        fs::write(&a, [4; 10]).unwrap();
        assert!(restore(&state, true).unwrap_err().starts_with("b has changed"));
        assert_eq!(fs::read(&a).unwrap(), [4; 10]);

        remove(&state).unwrap();
        assert!(!state.exists() && !d.join(ELSEWHERE).exists());

        // Never in place of something else.
        fs::create_dir(&state).unwrap();
        fs::write(state.join("letter"), b"dear").unwrap();
        assert!(save().unwrap_err().contains("not a saved state"));
        assert!(remove(&state).is_err() && state.join("letter").exists());
        fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn hidden_change() {
        let d = dir("hidden");
        let (p, c) = (d.join("p"), d.join("c"));
        fs::write(&p, [1; 3000]).unwrap();
        fs::write(&c, [1; 3000]).unwrap();
        let t = UNIX_EPOCH + Duration::from_secs(1_000_000);
        fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        let i = Image { path: bytes(&p), size: 3000, modified: (1_000_000, 0), copy: Some(bytes(&c)) };
        assert!(i.same(&d));
        fs::write(&c, [2; 3000]).unwrap();
        assert!(!i.same(&d));
        fs::remove_dir_all(d).unwrap();
    }
}
