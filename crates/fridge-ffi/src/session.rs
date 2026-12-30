//! A machine running on its own thread, paced to real time.

use fridge_core::disk::{Disk, FileDisk};
use fridge_core::floppy::Floppy;
use fridge_core::folder::{self, FolderDisk};
use fridge_core::plus::{CLOCK_HZ, FRAME, HEIGHT, LINES, WIDTH};
use fridge_core::MacPlus;
use std::collections::VecDeque;
use std::ffi::{c_char, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Sound buffered before playback starts, and the most that is kept.
const AUDIO_START: usize = 3 * LINES as usize;
const AUDIO_LIMIT: usize = 8 * LINES as usize;
const TICK: Duration = Duration::from_nanos(FRAME * 1_000_000_000 / CLOCK_HZ);

/// Moves a file or folder to the Trash.
pub type TrashFn = extern "C" fn(*const c_char) -> bool;

#[derive(Clone, Default)]
pub struct Config {
    pub rom: PathBuf,
    pub ram_kb: usize,
    /// How many floppy drives are connected, 1 or 2.
    pub floppy_drives: usize,
    /// SCSI ID, image or folder, read-only.
    pub hard_disks: Vec<(usize, PathBuf, bool)>,
    /// Where parameter RAM is kept between runs.
    pub pram: Option<PathBuf>,
    /// Seconds since 1904 in local time.
    pub clock: u32,
    /// Without this, what the Mac deletes from a folder is gone for good.
    pub trash: Option<TrashFn>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Speed {
    /// The original Mac's speed.
    #[default]
    Exact,
    /// The whole machine as fast as the host can run it, without sound.
    Unlimited,
}

pub enum Command {
    Key(u8, bool),
    ReleaseKeys,
    Mouse(i32, i32),
    Button(bool),
    Reset,
    /// The programmer's interrupt switch.
    Interrupt(bool),
    Pause(bool),
    Speed(Speed),
    /// Waits if the drive is occupied, until its disk is ejected.
    Insert { drive: usize, path: PathBuf, read_only: bool },
    /// Take the disk out by force, like a paperclip in the drive.
    Eject(usize),
    Quit,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct DriveStatus {
    pub present: u8,
    pub motor: u8,
    pub track: u8,
    /// A disk is waiting for the drive to become free.
    pub waiting: u8,
}
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct Status {
    /// 100 is the original speed.
    pub speed_percent: f32,
    pub mips: f32,
    pub hd_activity: u64,
    pub drives: [DriveStatus; 2],
    pub paused: u8,
    pub halted: u8,
}

#[derive(Default)]
struct Audio {
    ring: VecDeque<i16>,
    playing: bool,
    last: i16,
}

#[derive(Default)]
struct Shared {
    /// Number of the frame and its 1-bit picture.
    frame: Mutex<(u64, Vec<u8>)>,
    audio: Mutex<Audio>,
    status: Mutex<Status>,
    messages: Mutex<VecDeque<String>>,
    /// The image in each drive.
    disks: Mutex<[Option<PathBuf>; 2]>,
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Session {
    shared: Arc<Shared>,
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    pub fn start(config: Config) -> Result<Self, String> {
        let rom = read(&config.rom)?;
        rom_version(&rom)?;
        let mut mac = MacPlus::new(rom, config.ram_kb * 1024)?;
        for (id, path, read_only) in &config.hard_disks {
            if *id > 6 {
                return Err(format!("SCSI ID {id} is not 0 to 6"));
            }
            let disk: Box<dyn Disk> = if path.is_dir() {
                Box::new(open_folder(path, *read_only, &config)?)
            } else {
                Box::new(FileDisk::open(path, *read_only).map_err(|e| format!("{}: {e}", path.display()))?)
            };
            mac.bus.scsi.attach(*id, disk);
        }
        for d in mac.bus.iwm.drives.iter_mut().take(config.floppy_drives.max(1)) {
            d.connected = true;
        }
        mac.bus.rtc.seconds = config.clock;
        if let Some(p) = config.pram.as_ref().and_then(|p| std::fs::read(p).ok()).filter(|p| p.len() == 256) {
            mac.bus.rtc.pram.copy_from_slice(&p);
        }
        let shared = Arc::new(Shared::default());
        lock(&shared.frame).1 = vec![0; WIDTH / 8 * HEIGHT];
        let (commands, receiver) = channel();
        let saved_pram = mac.bus.rtc.pram;
        let worker = Worker {
            mac,
            shared: shared.clone(),
            receiver,
            floppies: Default::default(),
            queue: Default::default(),
            pram: config.pram,
            saved_pram,
            speed: Speed::Exact,
            paused: false,
            quit: false,
        };
        let thread = std::thread::Builder::new()
            .name("fridge68".into())
            .spawn(move || {
                let messages = worker.shared.clone();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run())).is_err() {
                    lock(&messages.status).halted = 1;
                    lock(&messages.messages).push_back("The emulator hit an internal error and stopped.".into());
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { shared, commands, thread: Some(thread) })
    }
    pub fn send(&self, c: Command) {
        let _ = self.commands.send(c);
    }
    pub fn status(&self) -> Status {
        *lock(&self.shared.status)
    }
    pub fn message(&self) -> Option<String> {
        lock(&self.shared.messages).pop_front()
    }
    pub fn disk(&self, drive: usize) -> Option<PathBuf> {
        lock(&self.shared.disks).get(drive)?.clone()
    }
    /// Expand the picture to one byte per pixel if it is newer than `seen`.
    pub fn frame(&self, seen: u64, out: &mut [u8]) -> u64 {
        let f = lock(&self.shared.frame);
        if f.0 != seen {
            for (px, byte) in out.chunks_exact_mut(8).zip(&f.1) {
                for (i, p) in px.iter_mut().enumerate() {
                    *p = if byte << i & 0x80 != 0 { 0 } else { 255 };
                }
            }
        }
        f.0
    }
    /// Fill `out` with sound at 22254.5 Hz. Never waits for the emulator.
    pub fn audio(&self, out: &mut [i16]) {
        let mut a = lock(&self.shared.audio);
        if !a.playing && a.ring.len() >= AUDIO_START {
            a.playing = true;
        }
        for o in out {
            if a.playing {
                match a.ring.pop_front() {
                    Some(s) => a.last = s,
                    None => a.playing = false,
                }
            } else {
                a.last -= a.last / 64 + a.last.signum(); // fade to silence without a click
            }
            *o = a.last;
        }
    }
}
impl Drop for Session {
    /// Stops the machine and saves its disks.
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Worker {
    mac: MacPlus,
    shared: Arc<Shared>,
    receiver: Receiver<Command>,
    /// The image file of the disk in each drive.
    floppies: [Option<PathBuf>; 2],
    queue: [VecDeque<(PathBuf, bool)>; 2],
    pram: Option<PathBuf>,
    saved_pram: [u8; 256],
    speed: Speed,
    paused: bool,
    quit: bool,
}

impl Worker {
    fn run(mut self) {
        be_interactive();
        let mut deadline = Instant::now();
        let mut measured = (Instant::now(), self.mac.bus.now, self.mac.cpu.instructions);
        let mut saved = Instant::now();
        while !self.quit {
            self.take_commands();
            if self.paused {
                std::thread::sleep(Duration::from_millis(10));
                deadline = Instant::now();
            } else {
                match self.speed {
                    Speed::Exact => {
                        self.mac.run_frame();
                        self.after_frame();
                        deadline += TICK;
                        let now = Instant::now();
                        if deadline > now {
                            std::thread::sleep(deadline - now);
                        } else if now - deadline > 6 * TICK {
                            deadline = now; // the host was busy or asleep: do not race to catch up
                        }
                    }
                    Speed::Unlimited => {
                        let until = Instant::now() + TICK;
                        while Instant::now() < until {
                            self.mac.run_frame();
                            self.after_frame();
                        }
                        deadline = Instant::now();
                    }
                }
                self.publish();
            }
            let took = measured.0.elapsed().as_secs_f64();
            if took >= 0.5 {
                let (time, count) = (self.mac.bus.now, self.mac.cpu.instructions);
                let mut s = lock(&self.shared.status);
                s.speed_percent = ((time - measured.1) as f64 / CLOCK_HZ as f64 / took * 100.0) as f32;
                s.mips = ((count - measured.2) as f64 / took / 1e6) as f32;
                measured = (Instant::now(), time, count);
            }
            if saved.elapsed() >= Duration::from_secs(1) {
                self.save(false);
                saved = Instant::now();
            }
            self.publish_status();
        }
        self.save(true);
    }

    fn take_commands(&mut self) {
        loop {
            let c = match self.receiver.try_recv() {
                Ok(c) => c,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => Command::Quit,
            };
            match c {
                Command::Key(code, down) => self.mac.key(code, down),
                Command::ReleaseKeys => self.mac.release_input(),
                Command::Mouse(x, y) => self.mac.move_mouse(x, y),
                Command::Button(down) => self.mac.bus.mouse_button = down,
                Command::Reset => self.mac.reset(),
                Command::Interrupt(down) => self.mac.bus.interrupt_switch = down,
                Command::Pause(p) => self.paused = p,
                Command::Speed(s) => self.speed = s,
                Command::Insert { drive, path, read_only } if drive < 2 => self.queue[drive].push_back((path, read_only)),
                Command::Insert { .. } => {}
                Command::Eject(d) if d < 2 => {
                    self.queue[d].clear();
                    if let Some(disk) = self.mac.bus.iwm.drives[d].disk.take() {
                        self.ejected(d, disk);
                    }
                }
                Command::Eject(_) => {}
                Command::Quit => {
                    self.quit = true;
                    return;
                }
            }
            if self.paused {
                self.change_disks();
            }
        }
    }

    fn after_frame(&mut self) {
        let sound = std::mem::take(&mut self.mac.bus.audio);
        if self.speed == Speed::Exact {
            let mut a = lock(&self.shared.audio);
            a.ring.extend(sound);
            if a.ring.len() > AUDIO_LIMIT {
                let drop = a.ring.len() - AUDIO_START;
                a.ring.drain(..drop);
            }
        }
        for d in 0..2 {
            if let Some(disk) = self.mac.bus.iwm.drives[d].ejected.take() {
                self.ejected(d, disk);
                return; // the drive stays empty for a frame, so that the Mac notices
            }
        }
        self.change_disks();
    }
    fn change_disks(&mut self) {
        for d in 0..2 {
            let drive = &self.mac.bus.iwm.drives[d];
            if drive.disk.is_some() || !drive.connected {
                continue;
            }
            let Some((path, read_only)) = self.queue[d].pop_front() else { continue };
            if self.floppies.iter().flatten().any(|p| *p == path) {
                self.say(format!("{} is already in the other drive.", path.display()));
                continue;
            }
            match open_floppy(&path, read_only) {
                Ok(f) => {
                    self.mac.bus.iwm.drives[d].disk = Some(f);
                    self.floppies[d] = Some(path.clone());
                    lock(&self.shared.disks)[d] = Some(path);
                }
                Err(e) => self.say(e),
            }
        }
    }
    fn ejected(&mut self, d: usize, mut disk: Floppy) {
        lock(&self.shared.disks)[d] = None;
        if let Some(path) = self.floppies[d].take() {
            self.save_floppy(&path, &mut disk);
        }
    }
    fn save_floppy(&self, path: &Path, disk: &mut Floppy) {
        if disk.modified {
            disk.modified = false;
            if let Err(e) = replace(path, &disk.to_file()) {
                self.say(format!("Could not save {}: {e}", path.display()));
            }
        }
    }
    /// Write changed disks and parameter RAM to the host.
    fn save(&mut self, always: bool) {
        for d in 0..2 {
            let drive = &mut self.mac.bus.iwm.drives[d];
            if drive.disk.as_ref().is_some_and(|f| f.modified) && (always || !drive.motor_on()) {
                let mut disk = drive.disk.take().unwrap();
                if let Some(path) = &self.floppies[d] {
                    self.save_floppy(path, &mut disk);
                }
                self.mac.bus.iwm.drives[d].disk = Some(disk);
            }
        }
        for t in self.mac.bus.scsi.targets.iter_mut().flatten() {
            let messages = t.disk.sync(always);
            lock(&self.shared.messages).extend(messages);
        }
        let pram = self.mac.bus.rtc.pram;
        if let Some(path) = self.pram.as_ref().filter(|_| pram != self.saved_pram) {
            if let Err(e) = replace(path, &pram) {
                self.say(format!("Could not save the Mac's settings: {e}"));
            }
            self.saved_pram = pram;
        }
    }

    fn publish(&self) {
        let mut f = lock(&self.shared.frame);
        if f.0 != self.mac.bus.frames {
            f.0 = self.mac.bus.frames;
            f.1.copy_from_slice(&self.mac.bus.screen);
        }
    }
    fn publish_status(&self) {
        let mut s = lock(&self.shared.status);
        for (d, drive) in self.mac.bus.iwm.drives.iter().enumerate() {
            s.drives[d] = DriveStatus {
                present: drive.disk.is_some() as u8,
                motor: drive.motor_on() as u8,
                track: drive.track_number() as u8,
                waiting: !self.queue[d].is_empty() as u8,
            };
        }
        s.hd_activity = self.mac.bus.scsi.activity;
        s.paused = self.paused as u8;
        s.halted = self.mac.cpu.is_halted() as u8;
    }
    fn say(&self, m: String) {
        lock(&self.shared.messages).push_back(m);
    }
}

fn read(p: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))
}
fn open_folder(path: &Path, read_only: bool, config: &Config) -> Result<FolderDisk, String> {
    let utc = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    // Time zones differ by quarters of an hour. The rest is delay.
    let ahead = config.clock as i64 - utc - 2_082_844_800;
    let utc_offset = (ahead + 450).div_euclid(900) * 900;
    let trash = config.trash.map(|trash| -> folder::Trash {
        Box::new(move |p| match CString::new(p.as_os_str().as_bytes()) {
            Ok(c) if trash(c.as_ptr()) => Ok(()),
            _ => Err("it could not be moved to the Trash".into()),
        })
    });
    FolderDisk::open(path, folder::Options { read_only, utc_offset, trash })
}
fn open_floppy(path: &Path, read_only: bool) -> Result<Floppy, String> {
    let mut f = Floppy::from_file(read(path)?).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_protected = read_only || std::fs::OpenOptions::new().write(true).open(path).is_err();
    Ok(f)
}
/// Replace a file in one step, so that a crash cannot leave half of it.
fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let real = std::fs::canonicalize(path).unwrap_or(path.to_path_buf());
    let mut name = real.file_name().unwrap_or_default().to_os_string();
    name.push(".fridge68-tmp");
    let temp = real.with_file_name(name);
    let result = std::fs::write(&temp, data).and_then(|()| {
        if let Ok(m) = std::fs::metadata(&real) {
            let _ = std::fs::set_permissions(&temp, m.permissions());
        }
        std::fs::rename(&temp, &real)
    });
    match result {
        // The folder may not allow new files. Same length, so write in place.
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let mut f = std::fs::OpenOptions::new().write(true).open(&real)?;
            std::io::Write::write_all(&mut f, data)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&temp);
            Err(e)
        }
        ok => ok,
    }
}

/// Which Mac Plus ROM this is, after checking its built-in checksum.
pub fn rom_version(rom: &[u8]) -> Result<&'static str, String> {
    if rom.len() != 0x20000 {
        return Err(format!("This ROM is {} KB. A Mac Plus ROM is 128 KB.", rom.len() / 1024));
    }
    let sum = rom[4..].chunks_exact(2).fold(0u32, |s, w| s.wrapping_add(u16::from_be_bytes([w[0], w[1]]) as u32));
    let stored = u32::from_be_bytes(rom[..4].try_into().unwrap());
    let name = match stored {
        0x4d1e_eee1 => "Mac Plus ROM version 1",
        0x4d1e_eae1 => "Mac Plus ROM version 2",
        0x4d1f_8172 => "Mac Plus ROM version 3",
        _ => return Err("This is not a Mac Plus ROM.".into()),
    };
    if sum != stored {
        return Err(format!("{name}, but the file is damaged."));
    }
    Ok(name)
}

/// Create an empty disk image. Fails if the file exists.
pub fn create_image(path: &Path, bytes: u64) -> std::io::Result<()> {
    std::fs::File::create_new(path)?.set_len(bytes)
}

#[cfg(target_os = "macos")]
fn be_interactive() {
    extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }
    // SAFETY: only changes the scheduling class of this thread.
    unsafe { pthread_set_qos_class_self_np(0x21, 0) }; // QOS_CLASS_USER_INTERACTIVE
}
#[cfg(not(target_os = "macos"))]
fn be_interactive() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fridge68-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn files() {
        let d = dir("files");
        let p = d.join("a.img");
        create_image(&p, 819_200).unwrap();
        assert!(create_image(&p, 1).is_err(), "never overwrites");
        assert!(!open_floppy(&p, false).unwrap().write_protected);
        assert!(open_floppy(&p, true).unwrap().write_protected);
        replace(&p, &[7; 819_200]).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), [7; 819_200]);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temporary file left");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn roms() {
        assert!(rom_version(&[0; 0x20000]).unwrap_err().contains("not a Mac Plus"));
        assert!(rom_version(&[0; 0x40000]).unwrap_err().contains("256 KB"));
        let mut r = vec![0; 0x20000];
        r[..4].copy_from_slice(&[0x4d, 0x1f, 0x81, 0x72]);
        assert!(rom_version(&r).unwrap_err().contains("damaged"));
    }

    /// Needs a ROM and a System 6 floppy: FRIDGE_PLUS_ROM, FRIDGE_FLOPPY.
    #[test]
    #[ignore]
    fn runs_at_the_right_speed() {
        let d = dir("run");
        let floppy = d.join("system.img");
        std::fs::write(&floppy, std::fs::read(std::env::var("FRIDGE_FLOPPY").unwrap()).unwrap()).unwrap();
        let s = Session::start(Config {
            rom: std::env::var("FRIDGE_PLUS_ROM").unwrap().into(),
            ram_kb: 1024,
            floppy_drives: 1,
            pram: Some(d.join("pram")),
            clock: 3_000_000_000,
            ..Default::default()
        })
        .unwrap();
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        s.send(Command::Insert { drive: 0, path: floppy.clone(), read_only: false });
        s.send(Command::Insert { drive: 0, path: floppy.clone(), read_only: false });
        // Take sound like an audio device, and count gaps after the start.
        let (start, mut taken, mut loud) = (Instant::now(), 0, 0);
        while start.elapsed() < Duration::from_secs(4) {
            wait(10);
            let due = (start.elapsed().as_secs_f64() * 22254.5) as usize - taken;
            let mut b = vec![0; due];
            s.audio(&mut b);
            taken += due;
            loud += b.iter().filter(|v| v.abs() > 5000).count();
        }
        let st = s.status();
        println!("{st:?}, loud samples {loud}, buffered {}", lock(&s.shared.audio).ring.len());
        assert!((99.0..101.0).contains(&st.speed_percent));
        assert!(loud > 5000, "the startup beep");
        assert!(lock(&s.shared.audio).playing, "sound without gaps");
        assert_eq!((st.drives[0].present, st.drives[0].waiting), (1, 1));

        s.send(Command::Speed(Speed::Unlimited));
        wait(4000);
        let st = s.status();
        println!("{st:?}");
        assert!(st.speed_percent > 500.0);
        let mut px = vec![9; WIDTH * HEIGHT];
        let n = s.frame(0, &mut px);
        assert!(n > 1000 && px.iter().all(|p| *p == 0 || *p == 255));
        assert_eq!(s.message(), None);

        s.send(Command::Eject(0));
        s.send(Command::Pause(true));
        wait(200);
        let st = s.status();
        assert_eq!((st.drives[0].present, st.drives[0].waiting, st.paused), (0, 0, 1));
        drop(s);
        assert_eq!(std::fs::read(d.join("pram")).unwrap().len(), 256);
        std::fs::remove_dir_all(d).unwrap();
    }
}
