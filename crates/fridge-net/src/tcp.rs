//! One TCP connection: this side of it towards the Mac, and a socket of the
//! host for the other.

use crate::{be16, be32, checksum, pseudo, waits, Flow, Wire, MAC, TCP};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const PSH: u8 = 8;
const ACK: u8 = 16;

const CONNECT_TIME: Duration = Duration::from_secs(20);
/// Send again what the Mac has not confirmed after this long, and twice as
/// long each time.
const RESEND: Duration = Duration::from_millis(500);
const MOST_RESENDS: u32 = 8;
/// Bytes on their way to the host that the Mac may be ahead.
const WINDOW: usize = 32 * 1024;
/// Bytes kept for the Mac.
const BUFFER: usize = 64 * 1024;
/// Forget a connection that is half closed and silent.
const HALF_CLOSED: Duration = Duration::from_secs(120);

pub struct Connection {
    connecting: Option<Receiver<std::io::Result<TcpStream>>>,
    host: Option<TcpStream>,

    /// The first number of our own, the first not confirmed, and the next.
    first: u32,
    confirmed: u32,
    next: u32,
    /// How far the Mac lets us go, and its largest segment.
    window: usize,
    most: usize,
    /// Unconfirmed and unsent bytes, from `confirmed` on.
    to_mac: VecDeque<u8>,
    /// The host has no more to say; and our FIN is out, or even confirmed.
    host_done: bool,
    fin_sent: bool,
    fin_confirmed: bool,

    /// The number expected from the Mac.
    expected: u32,
    to_host: VecDeque<u8>,
    mac_done: bool,
    host_told: bool,
    /// The Mac has been told that there is no room.
    was_full: bool,

    resend: Option<Instant>,
    resends: u32,
    repeated: u32,
    active: Instant,
}

/// Whether `a` comes before `b`; the numbers wrap around.
fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}
fn data(d: &[u8]) -> &[u8] {
    d.get((d[12] >> 4) as usize * 4..).unwrap_or(&[])
}
fn send(flow: &Flow, seq: u32, ack: u32, flags: u8, window: usize, options: &[u8], body: &[u8], wire: &mut Wire) {
    let mut d = [flow.2, flow.0].map(u16::to_be_bytes).concat();
    d.extend(seq.to_be_bytes());
    d.extend(ack.to_be_bytes());
    d.extend([((20 + options.len()) as u8 / 4) << 4, flags]);
    d.extend((window as u16).to_be_bytes());
    d.extend([0; 4]);
    d.extend(options);
    d.extend(body);
    let sum = checksum(&[&pseudo(flow.1, MAC, TCP, d.len()), &d]);
    d[16..18].copy_from_slice(&sum.to_be_bytes());
    wire.ip(flow.1, MAC, TCP, &d);
}
/// Answer a segment that belongs to no connection.
pub fn refuse(flow: &Flow, d: &[u8], wire: &mut Wire) {
    if d[13] & RST != 0 {
        return;
    }
    if d[13] & ACK != 0 {
        send(flow, be32(d, 8), 0, RST, 0, &[], &[], wire);
    } else {
        let end = be32(d, 4).wrapping_add(data(d).len() as u32 + (d[13] & (SYN | FIN)).count_ones());
        send(flow, 0, end, RST | ACK, 0, &[], &[], wire);
    }
}

impl Connection {
    pub fn starts(d: &[u8]) -> bool {
        d[13] & (SYN | ACK | RST) == SYN
    }
    /// The Mac uses the same port again for something new.
    pub fn is_new_start(&self, d: &[u8]) -> bool {
        Self::starts(d) && be32(d, 4).wrapping_add(1) != self.expected
    }
    pub fn new(flow: &Flow, d: &[u8]) -> Self {
        // The largest segment it takes is in an option.
        let mut most = 536;
        let head = ((d[12] >> 4) as usize * 4).clamp(20, d.len());
        let mut options = &d[20..head];
        while let [kind, rest @ ..] = options {
            options = match (kind, rest) {
                (0, _) => &[],
                (1, _) => rest,
                (_, [n, ..]) if *n >= 2 => {
                    if (*kind, *n) == (2, 4) && options.len() >= 4 {
                        most = (be16(options, 2) as usize).clamp(64, 1460);
                    }
                    options.get(*n as usize..).unwrap_or(&[])
                }
                _ => &[],
            };
        }
        let other = SocketAddr::new(flow.1.into(), flow.2);
        let (done, connecting) = channel();
        std::thread::spawn(move || {
            let _ = done.send(TcpStream::connect_timeout(&other, CONNECT_TIME));
        });
        let now = Instant::now();
        // A start that is hard to repeat; connections do not outlive the program.
        let first = std::time::UNIX_EPOCH.elapsed().map_or(1, |t| (t.as_nanos() >> 12) as u32);
        Self {
            connecting: Some(connecting),
            host: None,
            first,
            confirmed: first,
            next: first,
            window: be16(d, 14) as usize,
            most,
            to_mac: VecDeque::new(),
            host_done: false,
            fin_sent: false,
            fin_confirmed: false,
            expected: be32(d, 4).wrapping_add(1),
            to_host: VecDeque::new(),
            mac_done: false,
            host_told: false,
            was_full: false,
            resend: None,
            resends: 0,
            repeated: 0,
            active: now,
        }
    }
    fn room(&self) -> usize {
        WINDOW - self.to_host.len().min(WINDOW)
    }
    fn started(&self) -> bool {
        self.confirmed != self.first
    }
    fn emit(&mut self, flow: &Flow, seq: u32, flags: u8, body: &[u8], wire: &mut Wire) {
        let room = self.room();
        self.was_full = room < self.most;
        send(flow, seq, self.expected, flags | ACK, room, &[], body, wire);
    }
    fn emit_start(&mut self, flow: &Flow, wire: &mut Wire) {
        let options = [2, 4, (1460 >> 8) as u8, 1460u16 as u8];
        send(flow, self.first, self.expected, SYN | ACK, self.room(), &options, &[], wire);
        self.next = self.first.wrapping_add(1);
        self.resend.get_or_insert(Instant::now() + RESEND);
    }

    /// A segment from the Mac. False if the connection is over.
    pub fn segment(&mut self, flow: &Flow, d: &[u8], wire: &mut Wire) -> bool {
        let (seq, ack, flags) = (be32(d, 4), be32(d, 8), d[13]);
        let body = data(d);
        self.active = Instant::now();
        if flags & RST != 0 {
            return false;
        }
        if self.host.is_none() {
            return true; // still connecting: the Mac asks again by itself
        }
        if flags & SYN != 0 {
            self.emit_start(flow, wire);
            return true;
        }
        if flags & ACK == 0 {
            return true;
        }
        let window = be16(d, 14) as usize;
        if before(self.confirmed, ack) && !before(self.next, ack) {
            let mut n = ack.wrapping_sub(self.confirmed) as usize;
            if !self.started() {
                n -= 1; // our SYN counts as a byte
            }
            if n > self.to_mac.len() {
                (self.fin_confirmed, n) = (true, self.to_mac.len());
            }
            self.to_mac.drain(..n);
            self.confirmed = ack;
            (self.resends, self.repeated) = (0, 0);
            self.resend = (self.confirmed != self.next).then(|| Instant::now() + RESEND);
        } else if ack == self.confirmed && body.is_empty() && window == self.window && self.next != ack {
            self.repeated += 1;
            if self.repeated == 3 {
                self.resend = Some(Instant::now()); // it misses a segment
            }
        }
        self.window = window;
        if window == 0 {
            self.resends = 0; // it is there, but busy
        }

        let old = self.expected.wrapping_sub(seq);
        let skip = if before(seq, self.expected) { old as usize } else { 0 };
        let mut answer = !body.is_empty() || flags & FIN != 0;
        if !before(self.expected, seq) && !self.mac_done {
            let new = body.get(skip..).unwrap_or(&[]);
            let n = new.len().min(self.room());
            self.to_host.extend(&new[..n]);
            self.expected = self.expected.wrapping_add(n as u32);
            if flags & FIN != 0 && n == new.len() && skip <= body.len() {
                self.expected = self.expected.wrapping_add(1);
                self.mac_done = true;
            }
        }
        // Asks whether we are still there.
        answer |= body.is_empty() && before(seq, self.expected) && flags & FIN == 0 && !self.mac_done;
        if answer {
            self.emit(flow, self.next, 0, &[], wire);
        }
        true
    }

    /// Move data between the two sides. False if the connection is over.
    pub fn poll(&mut self, flow: &Flow, now: Instant, wire: &mut Wire) -> bool {
        if let Some(c) = &self.connecting {
            match c.try_recv() {
                Err(TryRecvError::Empty) => return true,
                Ok(Ok(s)) if s.set_nonblocking(true).is_ok() => {
                    let _ = s.set_nodelay(true);
                    (self.host, self.connecting) = (Some(s), None);
                    self.emit_start(flow, wire);
                }
                _ => {
                    send(flow, 0, self.expected, RST | ACK, 0, &[], &[], wire);
                    return false;
                }
            }
        }
        if !self.exchange() {
            send(flow, self.next, self.expected, RST | ACK, 0, &[], &[], wire);
            return false;
        }
        if self.was_full && self.room() >= WINDOW / 2 {
            self.emit(flow, self.next, 0, &[], wire); // there is room again
        }
        let late = self.resend.is_some_and(|t| now >= t);
        if late {
            self.resends += 1;
            if self.resends > MOST_RESENDS {
                return false;
            }
            self.resend = Some(now + RESEND * (1 << self.resends.min(6)));
            if !self.started() {
                self.emit_start(flow, wire);
                return true;
            }
            // All of it again from the first that is missing.
            self.next = self.confirmed;
            self.fin_sent = false;
        }
        if self.started() {
            self.send_data(flow, now, late, wire);
        }
        let over = self.fin_confirmed && self.host_told;
        let half = self.fin_confirmed || self.mac_done;
        !over && !(half && now - self.active > HALF_CLOSED)
    }
    /// False if the other end broke the connection.
    fn exchange(&mut self) -> bool {
        let Some(host) = &mut self.host else { return true };
        let mut buffer = [0; 16 * 1024];
        while !self.host_done && self.to_mac.len() < BUFFER {
            match host.read(&mut buffer) {
                Ok(0) => self.host_done = true,
                Ok(n) => {
                    self.to_mac.extend(&buffer[..n]);
                    self.active = Instant::now();
                }
                Err(e) if waits(&e) => break,
                Err(_) => return false,
            }
        }
        while !self.to_host.is_empty() {
            match host.write(self.to_host.as_slices().0) {
                Ok(n) => drop(self.to_host.drain(..n)),
                Err(e) if waits(&e) => break,
                Err(_) => return false,
            }
        }
        if self.mac_done && self.to_host.is_empty() && !self.host_told {
            let _ = host.shutdown(Shutdown::Write);
            self.host_told = true;
        }
        true
    }
    fn send_data(&mut self, flow: &Flow, now: Instant, late: bool, wire: &mut Wire) {
        // One byte finds out whether a closed window has opened.
        let window = if late { self.window.max(1) } else { self.window };
        loop {
            let sent = self.next.wrapping_sub(self.confirmed) as usize;
            let left = self.to_mac.len().saturating_sub(sent);
            let n = left.min(self.most).min(window.saturating_sub(sent));
            if n == 0 {
                break;
            }
            let body: Vec<u8> = self.to_mac.range(sent..sent + n).copied().collect();
            self.emit(flow, self.next, if n == left { PSH } else { 0 }, &body, wire);
            self.next = self.next.wrapping_add(n as u32);
            self.resend.get_or_insert(now + RESEND);
        }
        let all_out = self.next.wrapping_sub(self.confirmed) as usize == self.to_mac.len();
        if self.host_done && all_out && !self.fin_sent && !self.fin_confirmed {
            self.emit(flow, self.next, FIN, &[], wire);
            self.next = self.next.wrapping_add(1);
            self.fin_sent = true;
        }
        if !self.to_mac.is_empty() || self.fin_sent && !self.fin_confirmed {
            self.resend.get_or_insert(now + RESEND);
        }
    }
}
