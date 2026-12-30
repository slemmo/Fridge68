//! Runs the 68000 core against github.com/SingleStepTests/m68000 (MIT), which
//! records every bus cycle. `scripts/get-vectors.sh` fetches the files, or set
//! FRIDGE_M68000_VECTORS to a `v1` directory. FRIDGE_ONLY=ADD filters files.

use fridge_cpu::{Bus, BusResult, M68000};
use std::path::PathBuf;

/// (kind, clocks, fc, address, data, upper strobe, lower strobe)
type Cycle = (u8, u32, u8, u32, u16, bool, bool);

struct TestBus {
    ram: Vec<u8>,
    log: Vec<Cycle>,
}
impl TestBus {
    fn word(&self, a: u32) -> u16 {
        (self.ram[a as usize] as u16) << 8 | self.ram[a as usize + 1] as u16
    }
    fn byte_lanes(a: u32, v: u8) -> u16 {
        if a & 1 == 0 { (v as u16) << 8 } else { v as u16 }
    }
}
impl Bus for TestBus {
    fn read16(&mut self, a: u32, fc: u8) -> BusResult<u16> {
        let v = self.word(a);
        self.log.push((2, 4, fc, a, v, true, true));
        Ok(v)
    }
    fn read8(&mut self, a: u32, fc: u8) -> BusResult<u8> {
        let v = self.ram[a as usize];
        self.log.push((2, 4, fc, a & !1, Self::byte_lanes(a, v), a & 1 == 0, a & 1 == 1));
        Ok(v)
    }
    fn write16(&mut self, a: u32, fc: u8, v: u16) -> BusResult<()> {
        self.log.push((1, 4, fc, a, v, true, true));
        self.ram[a as usize] = (v >> 8) as u8;
        self.ram[a as usize + 1] = v as u8;
        Ok(())
    }
    fn write8(&mut self, a: u32, fc: u8, v: u8) -> BusResult<()> {
        self.log.push((1, 4, fc, a & !1, Self::byte_lanes(a, v), a & 1 == 0, a & 1 == 1));
        self.ram[a as usize] = v;
        Ok(())
    }
    fn idle(&mut self, n: u32) {
        if n == 0 {
            return;
        }
        if let Some(l) = self.log.last_mut() {
            if l.0 == 0 {
                l.1 += n;
                return;
            }
        }
        self.log.push((0, n, 0, 0, 0, false, false));
    }
    fn misaligned(&mut self, a: u32, fc: u8, write: bool, data: u16) {
        self.log.push((if write { 5 } else { 4 }, 4, fc, a & !1, if write { data } else { 0 }, true, true));
    }
    fn ipl(&mut self) -> u8 {
        0
    }
}

struct Rd<'a>(&'a [u8], usize);
impl Rd<'_> {
    fn u32(&mut self) -> u32 {
        let v = u32::from_le_bytes(self.0[self.1..self.1 + 4].try_into().unwrap());
        self.1 += 4;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = u16::from_le_bytes(self.0[self.1..self.1 + 2].try_into().unwrap());
        self.1 += 2;
        v
    }
    fn u8(&mut self) -> u8 {
        self.1 += 1;
        self.0[self.1 - 1]
    }
}

#[derive(Debug, Clone, PartialEq)]
struct State {
    /// d0-7, a0-6, usp, ssp, sr, pc, prefetch x2
    regs: [u32; 21],
    ram: Vec<(u32, u16)>,
}
fn read_state(r: &mut Rd) -> State {
    r.u32();
    assert_eq!(r.u32(), 0x0123_4567);
    let mut regs = [0; 21];
    regs.iter_mut().for_each(|x| *x = r.u32());
    let n = r.u32();
    State { regs, ram: (0..n).map(|_| (r.u32(), r.u16())).collect() }
}

const NAMES: [&str; 21] = [
    "d0", "d1", "d2", "d3", "d4", "d5", "d6", "d7", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "usp", "ssp", "sr", "pc",
    "ir", "irc",
];

fn cpu_regs(c: &M68000) -> [u32; 21] {
    let mut r = [0; 21];
    r[..8].copy_from_slice(&c.d);
    r[8..15].copy_from_slice(&c.a[..7]);
    r[15] = c.usp();
    r[16] = c.ssp();
    r[17] = c.sr() as u32;
    r[18] = c.pc;
    r[19] = c.ir as u32;
    r[20] = c.irc as u32;
    r
}

fn run_file(path: &std::path::Path) -> (usize, usize, String) {
    let data = std::fs::read(path).unwrap();
    let mut r = Rd(&data, 0);
    assert_eq!(r.u32(), 0x1a3f_5d71);
    let count = r.u32() as usize;
    let mut bus = TestBus { ram: vec![0; 1 << 24], log: vec![] };
    let mut bad = 0;
    let mut report = String::new();
    let show: usize = std::env::var("FRIDGE_SHOW").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    for _ in 0..count {
        r.u32();
        assert_eq!(r.u32(), 0xabc1_2367);
        r.u32();
        assert_eq!(r.u32(), 0x89ab_cdef);
        let n = r.u32() as usize;
        let name = String::from_utf8_lossy(&data[r.1..r.1 + n]).into_owned();
        r.1 += n;
        let init = read_state(&mut r);
        let fin = read_state(&mut r);
        r.u32();
        assert_eq!(r.u32(), 0x4567_89ab);
        let length = r.u32();
        let nt = r.u32();
        let mut want: Vec<Cycle> = vec![];
        for _ in 0..nt {
            let k = r.u8();
            let cy = r.u32();
            if k == 0 {
                want.push((0, cy, 0, 0, 0, false, false));
            } else {
                let (fc, a, d, u, l) = (r.u32(), r.u32(), r.u32(), r.u32(), r.u32());
                // A faulting read shows whatever MAME had there; the
                // initial state does not say, so it can't be checked.
                let d = if k == 4 { 0 } else { d };
                want.push((k, cy, fc as u8, a, d as u16, u != 0, l != 0));
            }
        }

        for &(a, v) in &init.ram {
            bus.ram[a as usize] = (v >> 8) as u8;
            bus.ram[a as usize + 1] = v as u8;
        }
        bus.log.clear();
        let mut c = M68000::new();
        c.d.copy_from_slice(&init.regs[..8]);
        c.a[..7].copy_from_slice(&init.regs[8..15]);
        c.set_ssp(init.regs[16]);
        c.set_usp(init.regs[15]);
        c.set_sr(init.regs[17] as u16);
        c.pc = init.regs[18];
        c.ir = init.regs[19] as u16;
        c.irc = init.regs[20] as u16;
        c.step(&mut bus);

        let mut diff = String::new();
        let got = cpu_regs(&c);
        for i in 0..21 {
            if got[i] != fin.regs[i] {
                diff += &format!("  {} got {:x} want {:x} (was {:x})\n", NAMES[i], got[i], fin.regs[i], init.regs[i]);
            }
        }
        for &(a, v) in &fin.ram {
            if bus.word(a) != v {
                diff += &format!("  ram {a:06x} got {:04x} want {v:04x}\n", bus.word(a));
            }
        }
        // Known fault in the vectors (see their README): a trapping TRAPV in
        // user mode is shown fetching as supervisor.
        if init.regs[19] == 0x4e76 {
            want[0].2 = bus.log[0].2;
        }
        assert_eq!(length, want.iter().map(|c| c.1).sum::<u32>(), "{name}: bad vector");
        if bus.log != want {
            let f = |v: &[Cycle]| {
                v.iter()
                    .map(|c| match c.0 {
                        0 => format!("n{}", c.1),
                        k => format!(
                            "{}{}:{:06x}={:04x}{}",
                            ["n", "w", "r", "t", "re", "we"][k as usize],
                            c.2,
                            c.3,
                            c.4,
                            match (c.5, c.6) { (true, true) => "", (true, _) => "u", (_, true) => "l", _ => "?" }
                        ) + &if c.1 != 4 { format!("({})", c.1) } else { String::new() },
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            diff += &format!("  got  {}\n  want {}\n", f(&bus.log), f(&want));
        }
        if !diff.is_empty() {
            bad += 1;
            if bad <= show {
                report += &format!("  -- {name} sr={:04x} op={:04x} at {:x}\n{diff}", init.regs[17], init.regs[19], init.regs[18].wrapping_sub(4));
            }
        }
        // leave memory clean for the next test
        for &(a, _) in init.ram.iter().chain(&fin.ram) {
            bus.ram[a as usize] = 0;
            bus.ram[a as usize + 1] = 0;
        }
        for l in &bus.log {
            if l.0 != 0 {
                bus.ram[(l.3 & !1) as usize] = 0;
                bus.ram[(l.3 | 1) as usize] = 0;
            }
        }
    }
    (count, bad, report)
}

#[test]
fn single_step_vectors() {
    let dir = std::env::var_os("FRIDGE_M68000_VECTORS")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vectors/m68000/v1"));
    if !dir.is_dir() {
        if std::env::var_os("CI").is_some() {
            panic!("no 68000 vectors at {}", dir.display());
        }
        eprintln!("SKIPPED: no vectors at {}; run scripts/get-vectors.sh", dir.display());
        return;
    }
    let only = std::env::var("FRIDGE_ONLY").unwrap_or_default();
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".json.bin"))
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(&only))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let out = std::sync::Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(p) = files.get(i) else { break };
                let r = run_file(p);
                out.lock().unwrap().push((p.file_name().unwrap().to_string_lossy().into_owned(), r));
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.sort();
    let (mut total, mut bad) = (0, 0);
    for (name, (n, b, rep)) in &out {
        total += n;
        bad += b;
        if *b > 0 {
            println!("{name}: {b}/{n} fail\n{rep}");
        }
    }
    println!("{total} tests, {bad} failures, {} files", out.len());
    assert_eq!(bad, 0);
}
