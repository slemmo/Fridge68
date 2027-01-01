//! A machine running on its own thread, paced to real time.

use crate::states;
use fridge_core::cdrom::{self, Cdrom};
use fridge_core::disk::{Disk, FileDisk};
use fridge_core::floppy::Floppy;
use fridge_core::folder::{self, FolderDisk};
use fridge_core::machine::Picture;
use fridge_core::screen::Monitor;
use fridge_core::video_in::{test_picture, Frame as VideoFrame};
use fridge_core::{pace, saved, Machine, Model};
use fridge_cpu::state::Reader;
use fridge_net::Router;
use std::collections::VecDeque;
use std::ffi::{c_char, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Sound buffered before playback starts, and the most that is kept.
const AUDIO_START: usize = 3 * 370;
const AUDIO_LIMIT: usize = 8 * 370;
/// How much of its time the host may spend on an accelerated Mac.
const HOST_SHARE: f64 = 0.7;
const MOST_ACCELERATION: f64 = 256.0;
/// Seconds that an ejected CD stays in the open drive. A Mac that restarts to
/// change its settings ejects the disc it is starting from, and needs it again.
const CD_WAITS: u64 = 10;
/// Emulated seconds of silence and a black screen before the host hurries through
/// the memory test, and when it gives up.
const TEST_AFTER: u64 = 2;
const TEST_MOST: u64 = 240;
/// The largest picture of any Mac here.
pub use fridge_core::card::{MAX_HEIGHT, MAX_WIDTH};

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
    /// SCSI ID of a CD-ROM drive.
    pub cd: Option<usize>,
    /// Connect the Ethernet port, if there is one.
    pub network: bool,
    pub monitor: Monitor,
    /// Our own graphics card, in place of the built-in video.
    pub card: bool,
    /// With or without a floating-point unit, on the Macs with a choice.
    pub fpu: Option<bool>,
    /// Where parameter RAM is kept between runs.
    pub pram: Option<PathBuf>,
    /// Seconds since 1904 in local time.
    pub clock: u32,
    /// Without this, what the Mac deletes from a folder is gone for good.
    pub trash: Option<TrashFn>,
    /// Let the memory test at power-on, with its black screen, take all of its
    /// own time. For the Mac it does in any case.
    pub full_test: bool,
    /// Go on from this saved state. Everything else has to be as it was then.
    pub state: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Speed {
    /// The original Mac's speed.
    #[default]
    Exact,
    /// The whole machine as fast as the host can run it, without sound.
    Unlimited,
    /// The processor as fast as the host can run it, everything else exact.
    Accelerated,
}

pub enum Command {
    Key(u8, bool),
    ReleaseKeys,
    Mouse(i32, i32),
    Button(bool),
    /// Put the pointer at a place on the screen.
    Point(i16, i16),
    /// Text in Mac OS Roman to type into Mac OS. A key press ends it early.
    Type(Vec<u8>),
    Reset,
    /// The programmer's interrupt switch.
    Interrupt(bool),
    Pause(bool),
    Speed(Speed),
    /// Waits if the drive is occupied, until its disk is ejected.
    Insert {
        drive: usize,
        path: PathBuf,
        read_only: bool,
    },
    /// Take the disk out by force, like a paperclip in the drive.
    Eject(usize),
    /// Waits like a floppy.
    InsertCd(PathBuf),
    EjectCd,
    /// The next picture for the video input, or None to pull the plug.
    Video(Option<VideoFrame>),
    /// What the microphone hears, or None to pull the plug.
    SoundIn(Option<Vec<i16>>),
    /// A moving test picture for the video input.
    TestVideo,
    /// Save a state as this folder, with the app's own notes in it.
    SaveState {
        path: PathBuf,
        settings: Vec<u8>,
        done: Sender<Result<(), String>>,
    },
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
    /// The Mac has switched itself off.
    pub powered_off: u8,
    /// A disc is waiting for the CD-ROM drive to become free.
    pub cd_waiting: u8,
    /// How many times as fast as the original the processor runs.
    pub acceleration: f32,
    /// The Mac has shown nothing since it was switched on.
    pub testing: u8,
}

#[derive(Default)]
struct Audio {
    ring: VecDeque<i16>,
    playing: bool,
    last: i16,
}

/// A copy of the machine's picture.
#[derive(Default)]
struct Frame {
    number: u64,
    width: usize,
    height: usize,
    depth: usize,
    row_bytes: usize,
    pixels: Vec<u8>,
    palette: Vec<[u8; 3]>,
}

#[derive(Default)]
struct Shared {
    frame: Mutex<Frame>,
    audio: Mutex<Audio>,
    status: Mutex<Status>,
    messages: Mutex<VecDeque<String>>,
    /// The image in each drive.
    disks: Mutex<[Option<PathBuf>; 2]>,
    cd: Mutex<Option<PathBuf>>,
    /// The last text copied in Mac OS, and how many there were.
    clipboard: Mutex<(u64, Vec<u8>)>,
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
        let (model, _) = Model::of_rom(&rom)?;
        let rom_id = u32::from_be_bytes(rom[..4].try_into().unwrap());
        let mut mac = model.build(rom, config.ram_kb * 1024)?;
        mac.set_monitor(config.monitor);
        if let Some(fpu) = config.fpu {
            mac.set_fpu(fpu);
        }
        if config.card {
            mac.install_card();
        }
        for (id, path, read_only) in &config.hard_disks {
            if *id > 6 {
                return Err(format!("SCSI ID {id} is not 0 to 6"));
            }
            let disk: Box<dyn Disk> = if path.is_dir() {
                Box::new(open_folder(path, *read_only, &config)?)
            } else {
                Box::new(FileDisk::open(path, *read_only).map_err(|e| format!("{}: {e}", path.display()))?)
            };
            mac.scsi().attach(*id, disk);
        }
        if let Some(id) = config.cd {
            if id > 6 || mac.scsi().answers(id) {
                return Err(format!("SCSI ID {id} is not free for the CD-ROM drive"));
            }
            mac.scsi().cdroms[id] = Some(Cdrom::new(None));
        }
        for d in mac.drives().iter_mut().take(config.floppy_drives.max(1)) {
            d.connected = true;
        }
        mac.rtc().seconds = config.clock;
        if let Some(p) = config.pram.as_ref().and_then(|p| std::fs::read(p).ok()).filter(|p| p.len() == 256) {
            mac.rtc().pram.copy_from_slice(&p);
        }
        let saved_pram = mac.rtc().pram;
        let mut disks = [None, None];
        let mut disc = None;
        if let Some(path) = &config.state {
            (disks, disc) = resume(&mut *mac, rom_id, path, &config)?;
        }
        let network = mac.ethernet().filter(|_| config.network).map(|c| {
            c.connected = true;
            Router::new()
        });
        let shared = Arc::new(Shared::default());
        *lock(&shared.disks) = disks.clone();
        *lock(&shared.cd) = disc;
        let (commands, receiver) = channel();
        let worker = Worker {
            mac,
            shared: shared.clone(),
            receiver,
            rom_id,
            hard_disks: config.hard_disks,
            floppies: disks,
            queue: Default::default(),
            cd: config.cd,
            cd_queue: None,
            cd_since: None,
            network,
            pram: config.pram,
            saved_pram,
            speed: Speed::Exact,
            acceleration: 1.0,
            paused: false,
            quit: false,
            test_video: None,
            typing: VecDeque::new(),
            scrap: None,
            news: false,
            testing: config.state.is_none().then_some((0, 0)),
            hurry: !config.full_test,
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
    /// Waits until the state is saved.
    pub fn save_state(&self, path: PathBuf, settings: Vec<u8>) -> Result<(), String> {
        let (done, result) = channel();
        self.send(Command::SaveState { path, settings, done });
        result.recv().unwrap_or_else(|_| Err("The Mac has stopped.".into()))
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
    pub fn cd(&self) -> Option<PathBuf> {
        lock(&self.shared.cd).clone()
    }
    /// The number of the last text copied in Mac OS, with the text if that is
    /// not `seen`.
    pub fn clipboard(&self, seen: u64) -> (u64, Option<Vec<u8>>) {
        let c = lock(&self.shared.clipboard);
        (c.0, (c.0 != seen).then(|| c.1.clone()))
    }
    /// Expand the picture to red, green, blue and opacity bytes if it is newer
    /// than `seen`. Returns its number, width and height.
    pub fn frame(&self, seen: u64, out: &mut [u8]) -> (u64, usize, usize) {
        let f = lock(&self.shared.frame);
        if f.number != seen {
            let (out, _) = out.as_chunks_mut::<4>();
            let p = Picture {
                width: f.width,
                height: f.height,
                depth: f.depth,
                row_bytes: f.row_bytes,
                pixels: &f.pixels,
                palette: &f.palette,
            };
            for (y, row) in out.chunks_exact_mut(f.width.max(1)).take(f.height).enumerate() {
                p.rgba_line(y, row);
            }
        }
        (f.number, f.width, f.height)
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
    mac: Box<dyn Machine>,
    /// The checksum at the start of the ROM.
    rom_id: u32,
    hard_disks: Vec<(usize, PathBuf, bool)>,
    shared: Arc<Shared>,
    receiver: Receiver<Command>,
    /// The image file of the disk in each drive.
    floppies: [Option<PathBuf>; 2],
    queue: [VecDeque<(PathBuf, bool)>; 2],
    /// SCSI ID of the CD-ROM drive, the disc to go in next, and when the Mac
    /// ejected the one that is there.
    cd: Option<usize>,
    cd_queue: Option<PathBuf>,
    cd_since: Option<u64>,
    network: Option<Router>,
    pram: Option<PathBuf>,
    saved_pram: [u8; 256],
    speed: Speed,
    /// How many times as fast as the original the processor runs.
    acceleration: f64,
    paused: bool,
    quit: bool,
    /// The number of the next test picture.
    test_video: Option<u64>,
    /// Text that is still to be typed.
    typing: VecDeque<u8>,
    /// The number of its clipboard, and if something was copied since.
    scrap: Option<u16>,
    news: bool,
    /// While nothing has shown on the screen since power-on or a reset: when that
    /// was, and the last sound.
    testing: Option<(u64, u64)>,
    /// Hurry through the memory test.
    hurry: bool,
}

impl Worker {
    fn run(mut self) {
        be_interactive();
        let clock_hz = self.mac.clock_hz();
        let tick = Duration::from_nanos(self.mac.frame_clocks() * 1_000_000_000 / clock_hz);
        let mut deadline = Instant::now();
        let mut measured = (Instant::now(), self.mac.now(), self.mac.instructions());
        let mut saved = Instant::now();
        while !self.quit {
            self.take_commands();
            if self.paused || self.mac.powered_off() {
                std::thread::sleep(Duration::from_millis(10));
                deadline = Instant::now();
            } else {
                match if self.hurries() { Speed::Unlimited } else { self.speed } {
                    Speed::Exact | Speed::Accelerated => {
                        let started = Instant::now();
                        if self.speed == Speed::Exact {
                            self.mac.run_frame();
                        } else {
                            self.run_accelerated_frame(started + tick.mul_f64(HOST_SHARE));
                            self.adjust(started.elapsed().as_secs_f64() / tick.as_secs_f64());
                        }
                        self.after_frame();
                        deadline += tick;
                        let now = Instant::now();
                        if deadline > now {
                            std::thread::sleep(deadline - now);
                        } else if now - deadline > 6 * tick {
                            deadline = now; // the host was busy or asleep: do not race to catch up
                        }
                    }
                    Speed::Unlimited => {
                        let until = Instant::now() + tick;
                        let hurries = self.hurries();
                        while Instant::now() < until && hurries == self.hurries() {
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
                let (time, count) = (self.mac.now(), self.mac.instructions());
                let mut s = lock(&self.shared.status);
                s.speed_percent = ((time - measured.1) as f64 / clock_hz as f64 / took * 100.0) as f32;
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
                Command::Key(code, down) => {
                    let modifier = matches!(code, 0x36..=0x3f);
                    if down && !modifier {
                        self.typing.clear();
                    }
                    self.mac.key(code, down);
                }
                Command::ReleaseKeys => self.mac.release_input(),
                Command::Mouse(x, y) => self.mac.move_mouse(x, y),
                Command::Button(down) => self.mac.set_button(down),
                Command::Point(x, y) => _ = self.mac.point(x, y),
                Command::Type(text) => self.typing.extend(text.into_iter().filter(|c| *c != 0)),
                Command::Reset => {
                    self.typing.clear();
                    self.mac.reset();
                    self.testing = Some((self.mac.now(), self.mac.now()));
                }
                Command::Interrupt(down) => self.mac.interrupt(down),
                Command::Pause(p) => self.paused = p,
                Command::Speed(s) => {
                    self.speed = s;
                    self.accelerate(1.0);
                }
                Command::Insert { drive, path, read_only } if drive < 2 => {
                    self.queue[drive].push_back((path, read_only))
                }
                Command::Insert { .. } => {}
                Command::Eject(d) if d < 2 => {
                    self.queue[d].clear();
                    if let Some(disk) = self.mac.drives()[d].disk.take() {
                        self.ejected(d, disk);
                    }
                }
                Command::Eject(_) => {}
                Command::InsertCd(path) => self.cd_queue = self.cd.map(|_| path),
                Command::EjectCd => {
                    self.cd_queue = None;
                    self.remove_cd();
                }
                Command::Video(frame) => {
                    self.test_video = None;
                    self.mac.set_video(frame);
                }
                Command::SoundIn(sound) => {
                    if let Some(s) = self.mac.sound_in() {
                        s.connected = sound.is_some();
                        match sound {
                            Some(new) => s.push(&new),
                            None => s.unplug(),
                        }
                    }
                }
                Command::SaveState { path, settings, done } => _ = done.send(self.save_state(&path, &settings)),
                Command::TestVideo => self.test_video = Some(0),
                Command::Quit => {
                    self.quit = true;
                    return;
                }
            }
            if self.paused || self.mac.frames() == 0 {
                self.change_disks();
                self.change_cd();
            }
        }
    }

    /// How much work a frame is only shows while it runs: a program that was
    /// waiting for a disk may start to calculate. If the frame is not over by
    /// `limit`, the rest of it runs at the original speed.
    fn run_accelerated_frame(&mut self, limit: Instant) {
        let frame = self.mac.frames();
        while !self.mac.run_part(frame, 2000) {
            if Instant::now() > limit {
                self.mac.set_pace(pace::EXACT);
                return self.mac.run_frame();
            }
        }
    }
    /// Follow what the host can do. `used` is the share of its time that the
    /// last frame took.
    fn adjust(&mut self, used: f64) {
        self.accelerate(self.acceleration * (HOST_SHARE / used.max(0.001)).clamp(0.5, 1.1));
    }
    fn accelerate(&mut self, times: f64) {
        self.acceleration = times.clamp(1.0, MOST_ACCELERATION);
        self.mac.set_pace((pace::EXACT as f64 / self.acceleration) as u32);
    }

    /// Pass on what was copied in Mac OS. The text it starts with, from the last
    /// time, is not news.
    fn look_at_clipboard(&mut self) {
        let Some((count, text)) = self.mac.clipboard() else { return };
        self.news |= self.scrap.replace(count).is_some_and(|c| c != count);
        let Some(text) = text.filter(|t| self.news && !t.is_empty()) else { return };
        self.news = false;
        let mut c = lock(&self.shared.clipboard);
        if c.1 != text {
            *c = (c.0 + 1, text);
        }
    }
    /// Large Quadras test their memory for most of a minute before anything
    /// shows. Nothing can be heard or done meanwhile, so the host need not wait.
    fn hurries(&self) -> bool {
        let second = self.mac.clock_hz();
        let now = self.mac.now();
        self.hurry
            && self
                .testing
                .is_some_and(|(since, sound)| now - sound > TEST_AFTER * second && now - since < TEST_MOST * second)
    }
    fn watch_test(&mut self, sound: &[i16]) {
        let Some((_, last)) = &mut self.testing else { return };
        let p = self.mac.picture();
        let black = |v: u8| match p.depth {
            1 | 2 | 4 | 8 => p.palette.get(v as usize >> (8 - p.depth)).is_none_or(|c| *c == [0; 3]),
            _ => v == 0,
        };
        let first = p.pixels.first().copied().unwrap_or(0);
        if !black(first) || p.pixels.iter().any(|&v| v != first) {
            self.testing = None;
        } else if sound.iter().any(|s| s.unsigned_abs() > 100) {
            *last = self.mac.now();
        }
    }
    fn after_frame(&mut self) {
        let sound = std::mem::take(self.mac.audio());
        self.watch_test(&sound);
        if self.speed != Speed::Unlimited && !self.hurries() {
            let mut a = lock(&self.shared.audio);
            a.ring.extend(sound);
            if a.ring.len() > AUDIO_LIMIT {
                let drop = a.ring.len() - AUDIO_START;
                a.ring.drain(..drop);
            }
        }
        if let (Some(n), Some(c)) = (&mut self.network, self.mac.ethernet()) {
            n.exchange(&mut c.sent, &mut c.arriving);
        }
        if let Some(n) = &mut self.test_video {
            self.mac.set_video(Some(test_picture(*n)));
            *n += 1;
        }
        if !self.typing.is_empty() {
            let n = self.mac.type_text(self.typing.make_contiguous());
            self.typing.drain(..n);
        }
        if self.mac.frames() % 16 == 0 {
            self.look_at_clipboard();
        }
        self.change_cd();
        for d in 0..2 {
            if let Some(disk) = self.mac.drives()[d].ejected.take() {
                self.ejected(d, disk);
                return; // the drive stays empty for a frame, so that the Mac notices
            }
        }
        self.change_disks();
    }
    fn change_disks(&mut self) {
        for d in 0..2 {
            let drive = &self.mac.drives()[d];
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
                    self.mac.drives()[d].disk = Some(f);
                    self.floppies[d] = Some(path.clone());
                    lock(&self.shared.disks)[d] = Some(path);
                }
                Err(e) => self.say(e),
            }
        }
    }
    fn change_cd(&mut self) {
        let now = self.mac.now();
        let wait = CD_WAITS * self.mac.clock_hz();
        let Some(drive) = self.cd.and_then(|id| self.mac.scsi().cdroms[id].as_mut()) else { return };
        if drive.ejected {
            let since = *self.cd_since.get_or_insert(now);
            if self.cd_queue.is_some() || now - since > wait {
                self.remove_cd();
            }
            return;
        }
        self.cd_since = None;
        if drive.has_disc() {
            return;
        }
        let Some(path) = self.cd_queue.take() else { return };
        match cdrom::open(&path) {
            Ok(d) => {
                drive.insert(d);
                *lock(&self.shared.cd) = Some(path);
            }
            Err(e) => self.say(format!("{}: {e}", path.display())),
        }
    }
    fn remove_cd(&mut self) {
        if let Some(drive) = self.cd.and_then(|id| self.mac.scsi().cdroms[id].as_mut()) {
            drive.remove();
        }
        self.cd_since = None;
        *lock(&self.shared.cd) = None;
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
    fn save_floppies(&mut self, always: bool) {
        for d in 0..2 {
            let drive = &mut self.mac.drives()[d];
            if drive.disk.as_ref().is_some_and(|f| f.modified) && (always || !drive.motor_on()) {
                let mut disk = drive.disk.take().unwrap();
                if let Some(path) = &self.floppies[d] {
                    self.save_floppy(path, &mut disk);
                }
                self.mac.drives()[d].disk = Some(disk);
            }
        }
    }
    /// Write changed disks and parameter RAM to the host.
    fn save(&mut self, always: bool) {
        self.save_floppies(always);
        for t in self.mac.scsi().targets.iter_mut().flatten() {
            let messages = t.disk.sync(always);
            lock(&self.shared.messages).extend(messages);
        }
        let pram = self.mac.rtc().pram;
        if let Some(path) = self.pram.as_ref().filter(|_| pram != self.saved_pram) {
            if let Err(e) = replace(path, &pram) {
                self.say(format!("Could not save the Mac's settings: {e}"));
            }
            self.saved_pram = pram;
        }
    }

    fn save_state(&mut self, path: &Path, settings: &[u8]) -> Result<(), String> {
        if self.mac.powered_off() {
            return Err("The Mac is switched off.".into());
        }
        self.save_floppies(true);
        let mut images = vec![];
        let mut s = states::Session::default();
        for (id, path, read_only) in &self.hard_disks {
            let mut more = vec![];
            if let Some(t) = &self.mac.scsi().targets[*id] {
                t.disk.save(&mut more);
            }
            s.disks.push((*id, states::bytes(path), more));
            if !path.is_dir() {
                images.push((path.clone(), !read_only));
            }
        }
        for (kept, path) in s.floppies.iter_mut().zip(&self.floppies) {
            if let Some(p) = path {
                *kept = Some(states::bytes(p));
                images.push((p.clone(), true));
            }
        }
        if let Some(p) = &*lock(&self.shared.cd) {
            s.cd = Some(states::bytes(p));
            images.push((p.clone(), false));
        }
        states::save(path, settings, s, &images, |more| saved::save(&*self.mac, self.rom_id, more))
    }

    fn publish(&mut self) {
        let mut f = lock(&self.shared.frame);
        // A saved state starts with a picture that has not changed, but is new here.
        if f.number != self.mac.frames() && (self.mac.picture_changed() || f.width == 0) {
            let p = self.mac.picture();
            f.number = self.mac.frames();
            (f.width, f.height, f.depth, f.row_bytes) = (p.width, p.height, p.depth, p.row_bytes);
            f.pixels.clear();
            f.pixels.extend_from_slice(p.pixels);
            f.palette.clear();
            f.palette.extend(p.palette);
        }
    }
    fn publish_status(&mut self) {
        let mut s = lock(&self.shared.status);
        for (d, drive) in self.mac.drives().iter().enumerate() {
            s.drives[d] = DriveStatus {
                present: drive.disk.is_some() as u8,
                motor: drive.motor_on() as u8,
                track: drive.track_number() as u8,
                waiting: !self.queue[d].is_empty() as u8,
            };
        }
        s.hd_activity = self.mac.scsi().activity;
        s.paused = self.paused as u8;
        s.halted = self.mac.halted() as u8;
        s.cd_waiting = self.cd_queue.is_some() as u8;
        s.powered_off = self.mac.powered_off() as u8;
        s.acceleration = self.acceleration as f32;
        s.testing = self.testing.is_some() as u8;
    }
    fn say(&self, m: String) {
        lock(&self.shared.messages).push_back(m);
    }
}

/// Put a saved state in a new Mac. Returns the images in its drives.
fn resume(
    mac: &mut dyn Machine,
    rom_id: u32,
    path: &Path,
    config: &Config,
) -> Result<([Option<PathBuf>; 2], Option<PathBuf>), String> {
    let file = states::read(path)?;
    let state = saved::open(&file)?;
    let s = states::session(&state.more)?;
    if let Some(p) = s.changed(path).first() {
        return Err(format!("{} has changed since this state was saved.", p.display()));
    }
    let same = |(a, b): (&(usize, PathBuf, bool), &(usize, Vec<u8>, Vec<u8>))| a.0 == b.0 && states::bytes(&a.1) == b.1;
    if config.hard_disks.len() != s.disks.len() || !config.hard_disks.iter().zip(&s.disks).all(same) {
        return Err("This state was saved with other hard disks.".into());
    }
    // The disc has to be there first: the drive's state is about it.
    let disc = s.cd.as_deref().map(states::path);
    if let Some(p) = &disc {
        let disc = cdrom::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
        if let Some(d) = config.cd.and_then(|id| mac.scsi().cdroms[id].as_mut()) {
            d.insert(disc);
        }
    }
    state.load(mac, rom_id)?;
    for (id, path, more) in &s.disks {
        if let Some(t) = &mut mac.scsi().targets[*id] {
            let bad = |_| format!("The state of {} can't be used.", path.escape_ascii());
            t.disk.load(&mut Reader(more)).map_err(bad)?;
        }
    }
    // The world has gone on.
    mac.set_clock(config.clock);
    mac.release_input();
    mac.set_video(None);
    if let Some(s) = mac.sound_in() {
        s.connected = false;
        s.unplug();
    }
    mac.set_pace(pace::EXACT);
    Ok((s.floppies.map(|f| f.as_deref().map(states::path)), disc))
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

    /// Needs the ROM of a Quadra: FRIDGE_ROM.
    #[test]
    #[ignore]
    fn memory_test() {
        let rom: PathBuf = std::env::var("FRIDGE_ROM").unwrap().into();
        let model = Model::of_rom(&std::fs::read(&rom).unwrap()).unwrap().0;
        if !matches!(model, Model::Quadra700 | Model::Quadra800 | Model::Quadra840av) {
            return;
        }
        let time = |full_test| {
            let config = Config {
                rom: rom.clone(),
                ram_kb: if model == Model::Quadra700 { 20 << 10 } else { 16 << 10 },
                clock: 3_000_000_000,
                full_test,
                ..Default::default()
            };
            let started = Instant::now();
            let s = Session::start(config).unwrap();
            while started.elapsed().as_secs() < 3 || s.status().testing != 0 {
                assert!(started.elapsed().as_secs() < 60);
                std::thread::sleep(Duration::from_millis(50));
            }
            started.elapsed()
        };
        let (full, short) = (time(true), time(false));
        println!("{full:?}, {short:?}");
        assert!(full.as_secs_f64() > short.as_secs_f64() * 1.2);
    }
    /// Save a state while a Mac starts from a floppy, with a disk, a folder and
    /// parameter RAM, and go back to it after the disks have changed.
    #[test]
    #[ignore]
    fn saved_state() {
        let d = std::fs::canonicalize(dir("state")).unwrap();
        let (floppy, hd, folder, state) = (d.join("f.img"), d.join("hd.img"), d.join("folder"), d.join("s"));
        std::fs::copy(std::env::var("FRIDGE_FLOPPY").unwrap(), &floppy).unwrap();
        create_image(&hd, 2 << 20).unwrap();
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("letter"), "dear").unwrap();
        let rom: PathBuf = std::env::var("FRIDGE_ROM").unwrap().into();
        let model = Model::of_rom(&std::fs::read(&rom).unwrap()).unwrap().0;
        let config = Config {
            rom,
            ram_kb: model.ram_sizes()[0] as usize,
            hard_disks: vec![(0, hd.clone(), false), (1, folder, false)],
            card: std::env::var("FRIDGE_CARD").is_ok(),
            clock: 3_000_000_000,
            ..Default::default()
        };
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let s = Session::start(config.clone()).unwrap();
        s.send(Command::Insert { drive: 0, path: floppy.clone(), read_only: false });
        s.send(Command::Speed(Speed::Unlimited));
        wait(3000);
        s.send(Command::Pause(true));
        s.save_state(state.clone(), b"settings".to_vec()).unwrap();
        let picture = |s: &Session| {
            let mut p = vec![0; MAX_WIDTH * MAX_HEIGHT * 4];
            let (_, w, h) = s.frame(0, &mut p);
            p.truncate(w * h * 4);
            p
        };
        let then = picture(&s);
        drop(s);
        assert!(states::changed(&state).unwrap().is_empty());

        for changed in [false, true] {
            if changed {
                std::fs::write(&hd, vec![1; 2 << 20]).unwrap();
                std::fs::write(&floppy, vec![1; 819_200]).unwrap();
                let c = Config { state: Some(state.clone()), ..config.clone() };
                assert!(Session::start(c).err().unwrap().contains("has changed"));
                assert_eq!(states::changed(&state).unwrap().len(), 2);
                states::restore(&state, false).unwrap();
            }
            let s = Session::start(Config { state: Some(state.clone()), ..config.clone() }).unwrap();
            assert_eq!(s.disk(0), Some(floppy.clone()));
            wait(40);
            s.send(Command::Pause(true));
            wait(40);
            let now = picture(&s);
            let other = now.iter().zip(&then).filter(|(a, b)| a != b).count();
            assert!(now.len() == then.len() && other * 20 < then.len(), "{other} of {} differ", then.len());
            assert!(s.status().powered_off == 0 && s.status().halted == 0);
            assert_eq!(s.message(), None);
            drop(s);
            states::restore(&state, false).unwrap(); // the Mac may have written
        }
        let other = Config { state: Some(state.clone()), hard_disks: vec![], ..config.clone() };
        assert!(Session::start(other).err().unwrap().contains("other hard disks"));
        states::remove(&state).unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }
    /// Needs a ROM and a System 6 floppy: FRIDGE_ROM, FRIDGE_FLOPPY.
    /// Needs a hard disk with System 6 whose Finder window shows nothing but the
    /// System Folder. Works on a copy.
    #[test]
    #[ignore]
    fn text_goes_in_and_out() {
        let d = dir("text");
        let disk = d.join("hd.img");
        std::fs::copy(std::env::var("FRIDGE_HD").unwrap(), &disk).unwrap();
        let s = Session::start(Config {
            rom: std::env::var("FRIDGE_ROM").unwrap().into(),
            ram_kb: 4096,
            hard_disks: vec![(0, disk, false)],
            clock: 3_000_000_000,
            ..Default::default()
        })
        .unwrap();
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let command = |key| {
            for (k, down) in [(0x37, true), (key, true), (key, false), (0x37, false)] {
                s.send(Command::Key(k, down));
                wait(50);
            }
        };
        s.send(Command::Speed(Speed::Unlimited));
        wait(4000);
        s.send(Command::Speed(Speed::Exact));
        assert_eq!(s.clipboard(0).0, 0);
        command(0x1f); // Open
        wait(8000);
        command(0x2d); // New Folder
        wait(5000);
        s.send(Command::Type(b"\x9a@\xbf~".to_vec()));
        wait(1500);
        for (x, down) in [(33, false), (33, true), (45, true), (70, true), (70, false)] {
            s.send(Command::Point(x, 129));
            wait(100);
            s.send(Command::Button(down));
            wait(100);
        }
        command(0x08); // Copy
        wait(1500);
        assert_eq!(s.clipboard(0), (1, Some(b"\x9a@\xbf~".to_vec())));
        assert_eq!(s.clipboard(1), (1, None));
    }

    #[test]
    #[ignore]
    fn runs_at_the_right_speed() {
        let d = dir("run");
        let floppy = d.join("system.img");
        std::fs::write(&floppy, std::fs::read(std::env::var("FRIDGE_FLOPPY").unwrap()).unwrap()).unwrap();
        let rom = std::fs::read(std::env::var("FRIDGE_ROM").unwrap()).unwrap();
        let ram_kb = *Model::of_rom(&rom).unwrap().0.ram_sizes().iter().rfind(|kb| **kb <= 8192).unwrap() as usize;
        let s = Session::start(Config {
            rom: std::env::var("FRIDGE_ROM").unwrap().into(),
            ram_kb,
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

        s.send(Command::Speed(Speed::Accelerated));
        wait(1000); // for the average to forget the exact speed
        let gap = Instant::now() + Duration::from_secs(3);
        while Instant::now() < gap {
            wait(10);
            s.audio(&mut [0; 222]);
        }
        let st = s.status();
        println!("{st:?}");
        assert!((98.0..102.0).contains(&st.speed_percent) && st.acceleration > 1.5);
        assert!(lock(&s.shared.audio).playing, "sound without gaps");

        s.send(Command::Speed(Speed::Unlimited));
        wait(4000);
        let st = s.status();
        println!("{st:?}");
        assert!(st.speed_percent > 200.0);
        let mut px = vec![9; MAX_WIDTH * MAX_HEIGHT * 4];
        let (n, w, h) = s.frame(0, &mut px);
        assert!(n > 1000 && [(512, 342), (640, 480)].contains(&(w, h)));
        assert!(
            px[..w * h * 4].as_chunks::<4>().0.iter().all(|p| p[3] == 255) && px[w * h * 4..].iter().all(|p| *p == 9)
        );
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
