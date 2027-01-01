//! C interface for the app. See include/fridge.h.
//!
//! Every function taking a session needs the pointer `fridge_start` returned,
//! before `fridge_stop`. Strings are UTF-8 and end in a zero byte.
#![allow(clippy::missing_safety_doc)]

pub mod session;
pub mod states;

use fridge_core::screen::Monitor;
use fridge_core::video_in::Frame;
use fridge_core::Model;
use session::{Command, Config, Session, Speed, Status, MAX_HEIGHT, MAX_WIDTH};
use std::ffi::{c_char, CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

#[repr(C)]
pub struct FridgeHardDisk {
    path: *const c_char,
    scsi_id: u32,
    read_only: bool,
}
#[repr(C)]
pub struct FridgeConfig {
    rom: *const c_char,
    ram_kb: u32,
    floppy_drives: u32,
    hard_disks: *const FridgeHardDisk,
    hard_disk_count: usize,
    pram: *const c_char,
    clock: u32,
    trash: Option<session::TrashFn>,
    cd_id: i32,
    network: bool,
    monitor: u32,
    fpu: i32,
    state: *const c_char,
    full_test: bool,
}

unsafe fn path(p: *const c_char) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(CStr::from_ptr(p).to_bytes()))
}
/// Copy a message, cut at a character boundary if it is too long.
unsafe fn put(text: &str, out: *mut c_char, size: usize) {
    if out.is_null() || size == 0 {
        return;
    }
    let mut n = text.len().min(size - 1);
    while !text.is_char_boundary(n) {
        n -= 1;
    }
    std::ptr::copy_nonoverlapping(text.as_ptr(), out.cast(), n);
    *out.add(n) = 0;
}

#[no_mangle]
pub unsafe extern "C" fn fridge_start(c: *const FridgeConfig, error: *mut c_char, size: usize) -> *mut Session {
    let c = &*c;
    let disks = if c.hard_disk_count == 0 { &[] } else { std::slice::from_raw_parts(c.hard_disks, c.hard_disk_count) };
    let config = Config {
        rom: path(c.rom),
        ram_kb: c.ram_kb as usize,
        floppy_drives: c.floppy_drives as usize,
        hard_disks: disks.iter().map(|d| (d.scsi_id as usize, path(d.path), d.read_only)).collect(),
        pram: (!c.pram.is_null()).then(|| path(c.pram)),
        clock: c.clock,
        trash: c.trash,
        cd: usize::try_from(c.cd_id).ok(),
        network: c.network,
        monitor: Monitor::ALL.get(c.monitor as usize).copied().unwrap_or_default(),
        card: c.monitor == 7,
        fpu: (c.fpu != 0).then_some(c.fpu > 0),
        full_test: c.full_test,
        state: (!c.state.is_null()).then(|| path(c.state)),
    };
    match Session::start(config) {
        Ok(s) => Box::into_raw(Box::new(s)),
        Err(e) => {
            put(&e, error, size);
            std::ptr::null_mut()
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn fridge_stop(s: *mut Session) {
    if !s.is_null() {
        drop(Box::from_raw(s));
    }
}

#[no_mangle]
pub unsafe extern "C" fn fridge_key(s: *mut Session, code: u8, down: bool) {
    (*s).send(Command::Key(code, down));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_release_keys(s: *mut Session) {
    (*s).send(Command::ReleaseKeys);
}
#[no_mangle]
pub unsafe extern "C" fn fridge_mouse(s: *mut Session, dx: i32, dy: i32) {
    (*s).send(Command::Mouse(dx, dy));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_point(s: *mut Session, x: i32, y: i32) {
    (*s).send(Command::Point(x.clamp(0, 0x7fff) as i16, y.clamp(0, 0x7fff) as i16));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_type(s: *mut Session, text: *const u8, size: usize) {
    (*s).send(Command::Type(std::slice::from_raw_parts(text, size).to_vec()));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_clipboard(
    s: *mut Session,
    seen: u64,
    text: *mut u8,
    room: usize,
    size: *mut usize,
) -> u64 {
    let (n, t) = (*s).clipboard(seen);
    let t = t.unwrap_or_default();
    *size = t.len().min(room);
    text.copy_from_nonoverlapping(t.as_ptr(), *size);
    n
}
#[no_mangle]
pub unsafe extern "C" fn fridge_button(s: *mut Session, down: bool) {
    (*s).send(Command::Button(down));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_reset(s: *mut Session) {
    (*s).send(Command::Reset);
}
#[no_mangle]
pub unsafe extern "C" fn fridge_interrupt(s: *mut Session, down: bool) {
    (*s).send(Command::Interrupt(down));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_pause(s: *mut Session, paused: bool) {
    (*s).send(Command::Pause(paused));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_speed(s: *mut Session, speed: u32) {
    (*s).send(Command::Speed(match speed {
        1 => Speed::Unlimited,
        2 => Speed::Accelerated,
        _ => Speed::Exact,
    }));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_insert(s: *mut Session, drive: u32, p: *const c_char, read_only: bool) {
    (*s).send(Command::Insert { drive: drive as usize, path: path(p), read_only });
}
#[no_mangle]
pub unsafe extern "C" fn fridge_eject(s: *mut Session, drive: u32) {
    (*s).send(Command::Eject(drive as usize));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_insert_cd(s: *mut Session, p: *const c_char) {
    (*s).send(Command::InsertCd(path(p)));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_eject_cd(s: *mut Session) {
    (*s).send(Command::EjectCd);
}

#[no_mangle]
pub unsafe extern "C" fn fridge_video(
    s: *mut Session,
    pixels: *const u8,
    width: u32,
    height: u32,
    row_bytes: usize,
    fill: bool,
) {
    if pixels.is_null() || width == 0 || height == 0 {
        return (*s).send(Command::Video(None));
    }
    let (w, h) = (width as usize, height as usize);
    let bgra = std::slice::from_raw_parts(pixels, row_bytes * (h - 1) + w * 4);
    if let Some(f) = Frame::from_bgra(bgra, w, h, row_bytes, fill) {
        (*s).send(Command::Video(Some(f)));
    }
}
#[no_mangle]
pub unsafe extern "C" fn fridge_test_video(s: *mut Session) {
    (*s).send(Command::TestVideo);
}

#[no_mangle]
pub unsafe extern "C" fn fridge_sound_in(s: *mut Session, samples: *const i16, count: usize) {
    let sound = (!samples.is_null()).then(|| std::slice::from_raw_parts(samples, count).to_vec());
    (*s).send(Command::SoundIn(sound));
}

#[no_mangle]
pub unsafe extern "C" fn fridge_frame(
    s: *mut Session,
    seen: u64,
    pixels: *mut u8,
    width: *mut u32,
    height: *mut u32,
) -> u64 {
    let (n, w, h) = (*s).frame(seen, std::slice::from_raw_parts_mut(pixels, MAX_WIDTH * MAX_HEIGHT * 4));
    (*width, *height) = (w as u32, h as u32);
    n
}
#[no_mangle]
pub unsafe extern "C" fn fridge_audio(s: *mut Session, samples: *mut i16, count: usize) {
    (*s).audio(std::slice::from_raw_parts_mut(samples, count));
}
#[no_mangle]
pub unsafe extern "C" fn fridge_status(s: *mut Session) -> Status {
    (*s).status()
}
/// Paths are cut if they do not fit.
#[no_mangle]
pub unsafe extern "C" fn fridge_disk(s: *mut Session, drive: u32, text: *mut c_char, size: usize) -> bool {
    (*s).disk(drive as usize).map(|p| put(&p.to_string_lossy(), text, size)).is_some()
}
#[no_mangle]
pub unsafe extern "C" fn fridge_cd(s: *mut Session, text: *mut c_char, size: usize) -> bool {
    (*s).cd().map(|p| put(&p.to_string_lossy(), text, size)).is_some()
}
#[no_mangle]
pub unsafe extern "C" fn fridge_message(s: *mut Session, text: *mut c_char, size: usize) -> bool {
    (*s).message().map(|m| put(&m, text, size)).is_some()
}

#[no_mangle]
pub unsafe extern "C" fn fridge_check_rom(p: *const c_char, text: *mut c_char, size: usize) -> u32 {
    let r = std::fs::read(path(p)).map_err(|e| e.to_string());
    let r = r.and_then(|rom| Model::of_rom(&rom));
    put(r.as_ref().map_or_else(|e| e.as_str(), |r| r.1), text, size);
    r.map_or(0, |r| r.0 as u32)
}
#[no_mangle]
pub unsafe extern "C" fn fridge_ram_sizes(model: u32, count: *mut usize) -> *const u32 {
    let sizes = Model::ALL.iter().find(|m| **m as u32 == model).map_or(&[][..], |m| m.ram_sizes());
    *count = sizes.len();
    sizes.as_ptr()
}
#[no_mangle]
pub unsafe extern "C" fn fridge_create_image(p: *const c_char, bytes: u64, error: *mut c_char, size: usize) -> bool {
    match session::create_image(&path(p), bytes) {
        Ok(()) => true,
        Err(e) => {
            put(&e.to_string(), error, size);
            false
        }
    }
}

/// Report a failure. Returns whether all went well.
unsafe fn tell(r: Result<(), String>, error: *mut c_char, size: usize) -> bool {
    r.map_err(|e| put(&e, error, size)).is_ok()
}
#[no_mangle]
pub unsafe extern "C" fn fridge_save_state(
    s: *mut Session,
    p: *const c_char,
    settings: *const u8,
    settings_size: usize,
    error: *mut c_char,
    size: usize,
) -> bool {
    let settings = if settings_size == 0 { &[] } else { std::slice::from_raw_parts(settings, settings_size) };
    tell((*s).save_state(path(p), settings.to_vec()), error, size)
}
#[no_mangle]
pub unsafe extern "C" fn fridge_state_changes(p: *const c_char, text: *mut c_char, size: usize) -> i32 {
    match states::changed(&path(p)) {
        Ok(all) => {
            put(&all.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n"), text, size);
            all.len() as i32
        }
        Err(e) => {
            put(&e, text, size);
            -1
        }
    }
}
#[no_mangle]
pub unsafe extern "C" fn fridge_restore_disks(p: *const c_char, keep: bool, error: *mut c_char, size: usize) -> bool {
    tell(states::restore(&path(p), keep), error, size)
}
#[no_mangle]
pub unsafe extern "C" fn fridge_remove_state(p: *const c_char, error: *mut c_char, size: usize) -> bool {
    tell(states::remove(&path(p)), error, size)
}
