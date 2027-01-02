//! Boots a Mac without a window. A script of timed actions drives the mouse
//! and keyboard and saves screenshots, which makes boots testable anywhere.

use fridge_core::cdrom::{self, Cdrom};
use fridge_core::disk::{open_hard_disk, Disk};
use fridge_core::floppy::Floppy;
use fridge_core::folder::{self, FolderDisk};
use fridge_core::machine::{Machine, Picture};
use fridge_core::saved;
use fridge_core::screen::Monitor;
use fridge_core::sound_in;
use fridge_core::video_in::test_picture;
use fridge_core::Model;
use std::path::{Path, PathBuf};

const USAGE: &str = "\
usage: fridge68 --rom FILE [options]

The ROM decides which Mac this is: Plus, SE, SE FDHD, Classic, II, SE/30,
IIsi, IIci, Quadra 605, 700, 800 or 840AV, or Power Macintosh 6100.

  --ram MB            1, 2, 2.5 or 4 (default 4); up to 128 in the SE/30 and
                      IIci, 8 to 136 in the Quadra 800,
                      8 to 128 in the Quadra 840AV, 8 to 136 in the 6100
  --accelerate N      processor N times as fast; everything else as usual
  --floppy FILE       disk in the internal drive (repeat for the external one)
  --hd ID=FILE        SCSI hard disk image, opened read-only unless --write
  --folder ID=DIR     a folder as a SCSI hard disk, read-only unless --write
  --cd FILE           disc in a CD-ROM drive, with SCSI ID 3
  --monitor N         0 multiple scan, 1 13-inch, 2 12-inch, 3 16-inch, 4 19-inch,
                      5 21-inch, 6 portrait
  --test-sound        a tone of 440 Hz, and 660 Hz every other half second, at
                      the sound input (Quadra 840AV, 6100)
  --test-video        a moving test picture at the video socket (Quadra 840AV)
  --card              our own graphics card in a slot, with up to 2560 x 1440, in
                      place of the built-in video (IIci, IIsi, Quadras, 6100)
  --mac-ii            a Macintosh II with the SE/30's ROM, which was its upgrade
                      for 1.44 MB floppies
  --no-fpu            without the floating-point unit, as an IIsi was sold
  --fpu               with one, as in a Quadra 605 with a full 68040
  --network           connect the Ethernet port, through the host's sockets
  --write             let the Mac change the disk image files and folders. What
                      it deletes from a folder is gone for good
  --seconds N         emulated time to run (default 30)
  --out DIR           where screenshots go (default .)
  --wav FILE          save the sound
  --do T:ACTION       at T seconds: shot=NAME, move=DX,DY, click, down, up,
                      key=CODE, keydown=CODE, keyup=CODE (Mac key codes),
                      to=X,Y (mouse), point=X,Y,
                      type=TEXT (_ is a space), clipboard (print it), floppy=FILE (insert into the internal
                      drive), wait=SECONDS, record=SECONDS,NAME (sound),
                      profile=SECONDS,NAME (how often each instruction runs
                      and its clocks, as a text file), poke=ADDR,BYTES (both
                      hexadecimal)
                      save=NAME (a saved state, NAME.state)
  --load FILE         go on from a saved state, made with the same options
  --interactive       after --seconds, take actions from standard input, one on
                      a line, until it ends
  --state             print the machine state at the end
  --peek ADDR,LEN     dump memory at the end (hexadecimal)
  --trace N           print the last N instruction addresses at the end
  --traps T           print every system call from T seconds on
";

fn fail(m: impl std::fmt::Display) -> ! {
    eprintln!("fridge68: {m}");
    std::process::exit(1)
}
fn load(p: &str) -> Vec<u8> {
    std::fs::read(p).unwrap_or_else(|e| fail(format!("{p}: {e}")))
}
fn open_floppy(p: &str, write: bool) -> Floppy {
    let mut f = Floppy::from_file(load(p)).unwrap_or_else(|e| fail(format!("{p}: {e}")));
    f.write_protected = !write;
    f
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut rom, mut ram, mut seconds) = (None, 4.0f64, 30.0f64);
    let (mut floppies, mut disks, mut cds, mut actions) = (vec![], vec![], vec![], vec![]);
    let (mut interactive, mut network, mut card, mut mac_ii) = (false, false, false, false);
    let (mut test_video, mut test_sound) = (false, false);
    let mut monitor = Monitor::default();
    let mut fpu = None;
    let mut load_state = None;
    let (mut write, mut state, mut trace, mut wav) = (false, false, 0usize, None);
    let mut peeks = vec![];
    let mut accelerate = 1.0f64;
    let mut traps = f64::INFINITY;
    let mut out = PathBuf::from(".");
    while let Some(a) = args.next() {
        let mut val = || args.next().unwrap_or_else(|| fail(format!("{a} needs a value\n{USAGE}")));
        match a.as_str() {
            "--rom" => rom = Some(val()),
            "--ram" => ram = val().parse().unwrap_or_else(|_| fail("bad --ram")),
            "--floppy" => floppies.push(val()),
            "--hd" | "--folder" => {
                let v = val();
                let (id, f) = v.split_once('=').unwrap_or_else(|| fail(format!("{a} wants ID=PATH")));
                let id = id.parse::<usize>().ok().filter(|&i| i < 7).unwrap_or_else(|| fail("SCSI IDs are 0 to 6"));
                disks.push((id, f.to_string(), a == "--folder"));
            }
            "--cd" => cds.push(val()),
            "--accelerate" => accelerate = val().parse().unwrap_or_else(|_| fail("bad --accelerate")),
            "--write" => write = true,
            "--seconds" => seconds = val().parse().unwrap_or_else(|_| fail("bad --seconds")),
            "--out" => out = val().into(),
            "--wav" => wav = Some(val()),
            "--do" => {
                let v = val();
                let (t, act) = v.split_once(':').unwrap_or_else(|| fail("--do wants T:ACTION"));
                actions.push((t.parse::<f64>().unwrap_or_else(|_| fail("bad time in --do")), act.to_string()));
            }
            "--state" => state = true,
            "--network" => network = true,
            "--no-fpu" => fpu = Some(false),
            "--fpu" => fpu = Some(true),
            "--card" => card = true,
            "--mac-ii" => mac_ii = true,
            "--test-video" => test_video = true,
            "--test-sound" => test_sound = true,
            "--monitor" => {
                let v = val().parse::<usize>().ok();
                monitor = *v.and_then(|v| Monitor::ALL.get(v)).unwrap_or_else(|| fail("monitors are 0 to 6"));
            }
            "--interactive" => interactive = true,
            "--peek" => {
                let v = val();
                let mut n = v.split(',').map(|h| usize::from_str_radix(h, 16).unwrap_or_else(|_| fail("bad --peek")));
                peeks.push((n.next().unwrap_or(0), n.next().unwrap_or(16)));
            }
            "--load" => load_state = Some(val()),
            "--trace" => trace = val().parse().unwrap_or_else(|_| fail("bad --trace")),
            "--traps" => traps = val().parse().unwrap_or_else(|_| fail("bad --traps")),
            "--help" | "-h" => return print!("{USAGE}"),
            _ => fail(format!("unknown option {a}\n{USAGE}")),
        }
    }
    let rom = load(&rom.unwrap_or_else(|| fail(USAGE)));
    let ram = (ram * 1048576.0) as usize;
    ROM.set(rom.first_chunk().map_or(0, |b| u32::from_be_bytes(*b)));
    let (model, _) = Model::of_rom(&rom).unwrap_or_else(|e| fail(e));
    let model = if mac_ii && model == Model::Se30 { Model::Ii } else { model };
    let mut mac = model.build(rom, ram).unwrap_or_else(|e| fail(e));
    let mac = &mut *mac;
    mac.set_monitor(monitor);
    if fpu.is_some_and(|f| !mac.set_fpu(f)) {
        fail("this Mac's floating-point unit can't be changed");
    }
    if test_video && !mac.set_video(Some(test_picture(0))) {
        fail("this Mac has no video input");
    }
    TEST_VIDEO.set(test_video);
    if test_sound {
        match mac.sound_in() {
            Some(s) => s.connected = true,
            None => fail("this Mac has no sound input"),
        }
    }
    if card && !mac.install_card() {
        fail("this Mac has no slot for the graphics card");
    }
    mac.set_pace((fridge_core::pace::EXACT as f64 / accelerate) as u32);
    let clock_hz = mac.clock_hz();
    for (i, f) in floppies.iter().take(2).enumerate() {
        mac.drives()[i].connected = true;
        mac.drives()[i].disk = Some(open_floppy(f, write));
    }
    floppies.resize(2, String::new());
    for (id, f, folder) in &disks {
        let path = Path::new(f);
        let d: Box<dyn Disk> = if *folder {
            let options = folder::Options { read_only: !write, ..Default::default() };
            Box::new(FolderDisk::open(path, options).unwrap_or_else(|e| fail(e)))
        } else {
            open_hard_disk(path, !write).unwrap_or_else(|e| fail(format!("{f}: {e}")))
        };
        mac.scsi().attach(*id, d);
    }

    for f in &cds {
        let d = cdrom::open(Path::new(f)).unwrap_or_else(|e| fail(format!("{f}: {e}")));
        let mut drive = Cdrom::new(None);
        drive.insert(d);
        mac.scsi().cdroms[3] = Some(drive);
    }

    if network {
        mac.ethernet().unwrap_or_else(|| fail("this Mac has no Ethernet port")).connected = true;
        NETWORK.set(Some(fridge_net::Router::new()));
    }

    if let Some(f) = load_state {
        let bytes = load(&f);
        let done = saved::open(&bytes).and_then(|s| s.load(mac, ROM.get()));
        done.unwrap_or_else(|e| fail(format!("{f}: {e}")));
        mac.set_pace((fridge_core::pace::EXACT as f64 / accelerate) as u32);
    }

    actions.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut actions = actions.into_iter().peekable();
    let started = std::time::Instant::now();
    let mut sound = vec![];
    let mut ring = std::collections::VecDeque::new();
    let end = (seconds * clock_hz as f64) as u64;
    while mac.now() < end {
        while let Some((_, act)) = actions.next_if(|a| a.0 * clock_hz as f64 <= mac.now() as f64) {
            if let Some(f) = act.strip_prefix("floppy=") {
                floppies[0] = f.to_string();
            }
            perform(mac, &act, &out, write);
        }
        if mac.now() as f64 >= traps * clock_hz as f64 {
            let f = mac.frames();
            while mac.frames() == f {
                if let Some(op) = mac.opcode().filter(|op| op >> 12 == 10) {
                    println!("{:.4} {:08x}: {op:04x}", mac.now() as f64 / clock_hz as f64, mac.pc());
                }
                mac.step();
            }
        } else if trace > 0 {
            let f = mac.frames();
            while mac.frames() == f {
                if ring.len() == trace {
                    ring.pop_front();
                }
                ring.push_back(mac.pc());
                mac.step();
            }
        } else {
            run_frame(mac);
        }
        if wav.is_some() {
            sound.append(mac.audio());
        } else {
            mac.audio().clear();
        }
        if mac.powered_off() {
            eprintln!("[{:.2}s] the Mac has switched itself off", mac.now() as f64 / clock_hz as f64);
            break;
        }
        if mac.frames() % 60 == 0 {
            sync(mac, false);
        }
        for d in 0..2 {
            if let Some(disk) = mac.drives()[d].ejected.take() {
                save_floppy(&floppies[d], disk);
                eprintln!("[{:.2}s] drive {d}: disk ejected", mac.now() as f64 / clock_hz as f64);
            }
        }
    }
    if interactive {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            for act in line.split_whitespace() {
                perform(mac, act, &out, write);
                mac.audio().clear();
            }
            println!("[{:.2}s] {line}", mac.now() as f64 / clock_hz as f64);
        }
    }
    sync(mac, true);
    let seconds = mac.now() as f64 / clock_hz as f64;
    let took = started.elapsed().as_secs_f64();
    eprintln!(
        "{seconds:.0} emulated seconds in {took:.2} s ({:.0}x), {:.2} MIPS emulated",
        seconds / took,
        mac.instructions() as f64 / seconds / 1e6
    );
    for a in ring {
        println!("{a:08x}");
    }
    if state {
        println!("{}", mac.describe());
        for (i, d) in mac.drives().iter().enumerate() {
            println!("drive {i}: track {} motor {} disk {}", d.track_number(), d.motor_on(), d.disk.is_some());
        }
    }
    for (a, n) in peeks {
        let ram = mac.ram_at(a as u32);
        println!("{a:06x}: {:02x?}", &ram[..n.min(ram.len())]);
    }
    if let Some(p) = wav {
        std::fs::write(&p, wav_file(&sound)).unwrap_or_else(|e| fail(format!("{p}: {e}")));
    }
    for (i, f) in floppies.iter().enumerate() {
        if let Some(d) = mac.drives()[i].disk.take() {
            save_floppy(f, d);
        }
    }
}

/// Save changes to the hard disks, and pass on what they have to say.
fn sync(mac: &mut dyn Machine, last: bool) {
    let time = mac.now() as f64 / mac.clock_hz() as f64;
    for t in mac.scsi().targets.iter_mut().flatten() {
        for m in t.disk.sync(last) {
            eprintln!("[{time:.2}s] {m}");
        }
    }
}

fn save_floppy(f: &str, mut d: Floppy) {
    if d.modified && !d.write_protected {
        std::fs::write(f, d.to_file()).unwrap_or_else(|e| fail(format!("{f}: {e}")));
    }
}

thread_local! {
    static ROM: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static NETWORK: std::cell::RefCell<Option<fridge_net::Router>> = const { std::cell::RefCell::new(None) };
    static TEST_VIDEO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
fn run_frame(mac: &mut dyn Machine) {
    let before = mac.now();
    mac.run_frame();
    let (now, hz) = (mac.now(), mac.clock_hz());
    if let Some(s) = mac.sound_in().filter(|s| s.connected) {
        let at = |clock: u64| clock * sound_in::RATE as u64 / hz;
        let tone = |i: u64| {
            let t = i as f64 / sound_in::RATE as f64;
            let pitch = if (t * 2.0) as u64 % 2 == 0 { 440.0 } else { 660.0 };
            ((t * pitch * std::f64::consts::TAU).sin() * 8000.0) as i16
        };
        s.push(&(at(before)..at(now)).map(tone).collect::<Vec<_>>());
    }
    if TEST_VIDEO.get() && mac.frames() % 2 == 0 {
        mac.set_video(Some(test_picture(mac.frames() / 2)));
    }
    NETWORK.with_borrow_mut(|n| {
        if let (Some(n), Some(c)) = (n, mac.ethernet()) {
            n.exchange(&mut c.sent, &mut c.arriving);
        }
    });
}

fn perform(mac: &mut dyn Machine, act: &str, out: &Path, write: bool) {
    let (name, arg) = act.split_once('=').unwrap_or((act, ""));
    let code = || {
        let a = arg.trim_start_matches("0x");
        u8::from_str_radix(a, if a.len() < arg.len() { 16 } else { 10 })
            .unwrap_or_else(|_| fail(format!("bad key {arg}")))
    };
    let wait = |mac: &mut dyn Machine, frames| (0..frames).for_each(|_| run_frame(mac));
    match name {
        "shot" => {
            let p = out.join(format!("{arg}.png"));
            std::fs::write(&p, png(&mac.picture())).unwrap_or_else(|e| fail(format!("{}: {e}", p.display())));
        }
        "move" => {
            let (x, y) = arg.split_once(',').unwrap_or_else(|| fail("move=DX,DY"));
            let n = |s: &str| s.parse().unwrap_or_else(|_| fail(format!("bad number {s}")));
            // Slowly, so that the Mac's mouse acceleration stays out of it.
            let (mut x, mut y): (i32, i32) = (n(x), n(y));
            while (x, y) != (0, 0) {
                let (sx, sy) = (x.clamp(-2, 2), y.clamp(-2, 2));
                mac.move_mouse(sx, sy);
                (x, y) = (x - sx, y - sy);
                wait(mac, 1);
            }
        }
        "to" => {
            // The system keeps the mouse position at $830, vertical first.
            let (x, y) = arg.split_once(',').unwrap_or_else(|| fail("to=X,Y"));
            let n = |s: &str| s.parse::<i16>().unwrap_or_else(|_| fail(format!("bad number {s}")));
            let (x, y) = (n(x), n(y));
            for _ in 0..2000 {
                let m = mac.ram_at(0x830);
                let (dy, dx) = (y - i16::from_be_bytes([m[0], m[1]]), x - i16::from_be_bytes([m[2], m[3]]));
                if dx.abs() <= 1 && dy.abs() <= 1 {
                    break;
                }
                let step = |d: i16| (d as i32 / 4).clamp(-6, 6) + if d.abs() < 4 { d.signum() as i32 } else { 0 };
                mac.move_mouse(step(dx), step(dy));
                wait(mac, 2);
            }
        }
        "point" => {
            let (x, y) = arg.split_once(',').unwrap_or_else(|| fail("point=X,Y"));
            let n = |s: &str| s.parse::<i16>().unwrap_or_else(|_| fail(format!("bad number {s}")));
            println!("point {}", mac.point(n(x), n(y)));
            wait(mac, 3);
        }
        "type" => {
            let mut text = arg.replace('_', " ").into_bytes();
            for _ in 0..600 {
                let n = mac.type_text(&text);
                text.drain(..n);
                wait(mac, 1);
            }
            println!("{} characters left", text.len());
        }
        "clipboard" => println!(
            "clipboard {:?}",
            mac.clipboard().map(|(n, t)| (n, t.map(|t| String::from_utf8_lossy(&t).into_owned())))
        ),
        "wait" => {
            let s = arg.parse::<f64>().unwrap_or_else(|_| fail(format!("bad number {arg}")));
            let until = mac.now() + (s * mac.clock_hz() as f64) as u64;
            while mac.now() < until && !mac.powered_off() {
                run_frame(mac);
                mac.audio().clear();
                if mac.frames() % 60 == 0 {
                    sync(mac, false);
                }
            }
        }
        "record" => {
            let (time, file) = arg.split_once(',').unwrap_or_else(|| fail("record=SECONDS,NAME"));
            let s = time.parse::<f64>().unwrap_or_else(|_| fail(format!("bad number {time}")));
            mac.audio().clear();
            let frames = s * mac.clock_hz() as f64 / mac.frame_clocks() as f64;
            wait(mac, frames as u64);
            let p = out.join(format!("{file}.wav"));
            std::fs::write(&p, wav_file(mac.audio())).unwrap_or_else(|e| fail(format!("{}: {e}", p.display())));
        }
        "profile" => {
            let (time, file) = arg.split_once(',').unwrap_or_else(|| fail("profile=SECONDS,NAME"));
            let s = time.parse::<f64>().unwrap_or_else(|_| fail(format!("bad number {time}")));
            let until = mac.now() + (s * mac.clock_hz() as f64) as u64;
            let mut seen = std::collections::BTreeMap::<u32, (u16, u64, u64)>::new();
            while mac.now() < until && !mac.powered_off() {
                let (at, op, before) = (mac.pc(), mac.opcode(), mac.now());
                mac.step();
                let e = seen.entry(at).or_default();
                *e = (op.unwrap_or(e.0), e.1 + 1, e.2 + mac.now() - before);
                mac.audio().clear();
            }
            let text: String =
                seen.iter().map(|(a, (op, n, clocks))| format!("{a:08x} {op:04x} {n} {clocks}\n")).collect();
            let p = out.join(format!("{file}.txt"));
            std::fs::write(&p, text).unwrap_or_else(|e| fail(format!("{}: {e}", p.display())));
        }
        "save" => {
            let p = out.join(format!("{arg}.state"));
            let s = saved::save(mac, ROM.get(), &[]);
            std::fs::write(&p, s).unwrap_or_else(|e| fail(format!("{}: {e}", p.display())));
        }
        "down" | "up" => mac.set_button(name == "down"),
        "click" => {
            mac.set_button(true);
            wait(mac, 6);
            mac.set_button(false);
            wait(mac, 6);
        }
        "key" => {
            mac.key(code(), true);
            wait(mac, 4);
            mac.key(code(), false);
            wait(mac, 4);
        }
        "peek" => {
            let mut n = arg.split(',').filter_map(|h| u32::from_str_radix(h, 16).ok());
            let (at, n) = (n.next().unwrap_or(0), n.next().unwrap_or(16) as usize);
            println!("{at:08x} {:02x?}", &mac.ram_at(at)[..n]);
        }
        "poke" => {
            let bad = || fail("poke=ADDR,BYTES");
            let (at, hex) = arg.split_once(',').unwrap_or_else(bad);
            let hex = hex.as_bytes().chunks(2).map(|h| std::str::from_utf8(h).unwrap());
            let v: Vec<u8> = hex.map(|h| u8::from_str_radix(h, 16).unwrap_or_else(|_| fail("bad bytes"))).collect();
            let at = u32::from_str_radix(at, 16).unwrap_or_else(|_| fail("bad address"));
            mac.ram_at_mut(at)[..v.len()].copy_from_slice(&v);
        }
        "state" => println!("{}", mac.describe()),
        "keydown" => mac.key(code(), true),
        "keyup" => mac.key(code(), false),
        "floppy" => mac.drives()[0].disk = Some(open_floppy(arg, write)),
        _ => fail(format!("unknown action {act}")),
    }
}

/// RGB PNG, using stored (uncompressed) deflate blocks.
fn png(p: &Picture) -> Vec<u8> {
    let mut raw = vec![];
    for y in 0..p.height {
        raw.push(0);
        (0..p.width).for_each(|x| raw.extend(p.rgb(x, y)));
    }
    let mut z = vec![0x78, 1];
    let mut blocks = raw.chunks(0xffff).peekable();
    while let Some(c) = blocks.next() {
        let n = c.len() as u16;
        z.push(blocks.peek().is_none() as u8);
        z.extend(n.to_le_bytes());
        z.extend((!n).to_le_bytes());
        z.extend(c);
    }
    let (a, b) = raw.iter().fold((1u32, 0u32), |(a, b), &v| {
        let a = (a + v as u32) % 65521;
        (a, (b + a) % 65521)
    });
    z.extend((b << 16 | a).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], body: &[u8]| {
        out.extend((body.len() as u32).to_be_bytes());
        let mut crc = !0u32;
        for &b in kind.iter().chain(body) {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = crc >> 1 ^ if crc & 1 != 0 { 0xedb8_8320 } else { 0 };
            }
        }
        out.extend(kind);
        out.extend(body);
        out.extend((!crc).to_be_bytes());
    };
    let mut head = vec![];
    head.extend((p.width as u32).to_be_bytes());
    head.extend((p.height as u32).to_be_bytes());
    head.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &head);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn wav_file(s: &[i16]) -> Vec<u8> {
    let (rate, bytes) = (22_255u32, s.len() as u32 * 2);
    let mut o = b"RIFF".to_vec();
    o.extend((36 + bytes).to_le_bytes());
    o.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    o.extend(rate.to_le_bytes());
    o.extend((rate * 2).to_le_bytes());
    o.extend(b"\x02\0\x10\0data");
    o.extend(bytes.to_le_bytes());
    s.iter().for_each(|v| o.extend(v.to_le_bytes()));
    o
}
