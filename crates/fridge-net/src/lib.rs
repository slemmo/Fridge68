//! The network behind an emulated Ethernet socket: a small router with DHCP and
//! DNS. It ends the Mac's TCP and UDP itself and carries the data on with
//! ordinary sockets of the host, so it needs no special rights.
//!
//! Nothing outside can open a connection to the Mac.

mod tcp;

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};
use tcp::Connection;

pub const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 68, 1);
pub const MAC: Ipv4Addr = Ipv4Addr::new(192, 168, 68, 2);
const MASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
const ROUTER_ADDRESS: [u8; 6] = [0x52, 0x46, 0x68, 0, 0, 1];
const MTU: usize = 1500;
/// Forget a UDP exchange after this long without a packet.
const UDP_IDLE: Duration = Duration::from_secs(60);
const MOST_FLOWS: usize = 256;

const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;

/// The Mac's port, and the other end.
type Flow = (u16, Ipv4Addr, u16);

struct UdpFlow {
    socket: UdpSocket,
    used: Instant,
}

/// Packets on their way to the Mac.
#[derive(Default)]
struct Wire {
    mac: [u8; 6],
    packets: VecDeque<Vec<u8>>,
    id: u16,
}

#[derive(Default)]
pub struct Router {
    wire: Wire,
    udp: HashMap<Flow, UdpFlow>,
    tcp: HashMap<Flow, Connection>,
}

fn be16(d: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([d[at], d[at + 1]])
}
fn be32(d: &[u8], at: usize) -> u32 {
    (be16(d, at) as u32) << 16 | be16(d, at + 2) as u32
}
fn ip(d: &[u8], at: usize) -> Ipv4Addr {
    be32(d, at).into()
}
/// The Internet checksum over several parts, each of an even length but the last.
fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum = 0u32;
    for p in parts {
        sum += p.chunks(2).map(|c| (c[0] as u32) << 8 | *c.get(1).unwrap_or(&0) as u32).sum::<u32>();
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !sum as u16
}
/// The addresses, protocol and length that TCP and UDP checksums cover too.
fn pseudo(from: Ipv4Addr, to: Ipv4Addr, protocol: u8, len: usize) -> [u8; 12] {
    let mut p = [0; 12];
    p[..4].copy_from_slice(&from.octets());
    p[4..8].copy_from_slice(&to.octets());
    p[9] = protocol;
    p[10..].copy_from_slice(&(len as u16).to_be_bytes());
    p
}

impl Wire {
    fn ethernet(&mut self, to: [u8; 6], kind: u16, body: &[&[u8]]) {
        let mut f = [&to[..], &ROUTER_ADDRESS, &kind.to_be_bytes()].concat();
        body.iter().for_each(|b| f.extend(*b));
        f.resize(f.len().max(60), 0);
        self.packets.push_back(f);
    }
    /// In fragments if it is too long for one packet.
    fn ip(&mut self, from: Ipv4Addr, to: Ipv4Addr, protocol: u8, body: &[u8]) {
        self.id = self.id.wrapping_add(1);
        let link = if to == Ipv4Addr::BROADCAST { [0xff; 6] } else { self.mac };
        let most = MTU - 20;
        let count = body.len().div_ceil(most).max(1);
        for (i, part) in body.chunks(most).enumerate() {
            let more = ((i + 1 < count) as u16) << 13;
            let mut h = [0; 20];
            h[0] = 0x45;
            h[2..4].copy_from_slice(&(20 + part.len() as u16).to_be_bytes());
            h[4..6].copy_from_slice(&self.id.to_be_bytes());
            h[6..8].copy_from_slice(&(more | (i * most / 8) as u16).to_be_bytes());
            (h[8], h[9]) = (64, protocol);
            h[12..16].copy_from_slice(&from.octets());
            h[16..].copy_from_slice(&to.octets());
            let sum = checksum(&[&h]);
            h[10..12].copy_from_slice(&sum.to_be_bytes());
            self.ethernet(link, 0x0800, &[&h, part]);
        }
    }
    fn udp(&mut self, from: (Ipv4Addr, u16), to: (Ipv4Addr, u16), data: &[u8]) {
        let mut d = [from.1, to.1, 8 + data.len() as u16, 0].map(u16::to_be_bytes).concat();
        d.extend(data);
        let sum = checksum(&[&pseudo(from.0, to.0, UDP, d.len()), &d]);
        d[6..8].copy_from_slice(&if sum == 0 { 0xffff } else { sum }.to_be_bytes());
        self.ip(from.0, to.0, UDP, &d);
    }
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }
    /// Carry packets between the Mac's cable and the host. Call it often.
    pub fn exchange(&mut self, sent: &mut VecDeque<Vec<u8>>, arriving: &mut VecDeque<Vec<u8>>) {
        sent.drain(..).for_each(|p| self.send(&p));
        self.poll();
        while arriving.len() < 32 {
            let Some(p) = self.receive() else { break };
            arriving.push_back(p);
        }
    }
    /// A packet from the Mac, without its checksum.
    pub fn send(&mut self, f: &[u8]) {
        if f.len() < 14 || f[0] & 1 == 0 && f[..6] != ROUTER_ADDRESS {
            return;
        }
        self.wire.mac.copy_from_slice(&f[6..12]);
        match be16(f, 12) {
            0x0806 => self.arp(&f[14..]),
            0x0800 => self.internet(&f[14..]),
            _ => {} // AppleTalk and others: nobody else is there
        }
    }
    /// The next packet for the Mac, without its checksum.
    pub fn receive(&mut self) -> Option<Vec<u8>> {
        self.wire.packets.pop_front()
    }
    /// Look after the sockets. Call it often.
    pub fn poll(&mut self) {
        let now = Instant::now();
        // The Mac is behind: leave the rest where it is.
        if self.wire.packets.len() > 64 {
            return;
        }
        let mut buffer = [0; 0xffff];
        let wire = &mut self.wire;
        self.udp.retain(|flow, u| {
            for _ in 0..16 {
                match u.socket.recv(&mut buffer) {
                    Ok(n) => {
                        u.used = now;
                        wire.udp((flow.1, flow.2), (MAC, flow.0), &buffer[..n]);
                    }
                    Err(_) => break, // nothing there, or nobody at the other end
                }
            }
            now - u.used < UDP_IDLE
        });
        self.tcp.retain(|flow, c| c.poll(flow, now, wire));
    }

    fn arp(&mut self, d: &[u8]) {
        if d.len() < 28 || be16(d, 6) != 1 || ip(d, 24) != ROUTER {
            return;
        }
        let mut r = vec![0, 1, 8, 0, 6, 4, 0, 2];
        r.extend(ROUTER_ADDRESS);
        r.extend(ROUTER.octets());
        r.extend(&d[8..18]);
        self.wire.ethernet(self.wire.mac, 0x0806, &[&r]);
    }
    fn internet(&mut self, d: &[u8]) {
        let head = (*d.first().unwrap_or(&0) as usize & 15) * 4;
        if d.len() < 20 || d[0] >> 4 != 4 || head < 20 {
            return;
        }
        let len = be16(d, 2) as usize;
        if len < head || len > d.len() || checksum(&[&d[..head]]) != 0 || be16(d, 6) & 0x3fff != 0 {
            return; // damaged, or in fragments, which the Mac has no reason to send
        }
        let (from, to, body) = (ip(d, 12), ip(d, 16), &d[head..len]);
        match d[9] {
            UDP if body.len() >= 8 && be16(body, 4) as usize >= 8 && be16(body, 4) as usize <= body.len() => {
                let (port, other) = (be16(body, 0), be16(body, 2));
                let data = &body[8..be16(body, 4) as usize];
                if other == 67 {
                    self.dhcp(data);
                } else if from == MAC {
                    self.datagram((port, to, other), data);
                }
            }
            TCP if from == MAC && body.len() >= 20 => self.segment(to, body),
            ICMP if from == MAC && to == ROUTER && body.len() >= 8 && body[0] == 8 => {
                let mut r = body.to_vec();
                (r[0], r[2], r[3]) = (0, 0, 0);
                let sum = checksum(&[&r]);
                r[2..4].copy_from_slice(&sum.to_be_bytes());
                self.wire.ip(ROUTER, MAC, ICMP, &r);
            }
            _ => {}
        }
    }
    fn datagram(&mut self, flow: Flow, data: &[u8]) {
        let now = Instant::now();
        if !self.udp.contains_key(&flow) {
            let other = match flow {
                (_, ROUTER, 53) => host_dns(),
                (_, a, port) => outside(a).then_some(SocketAddr::new(a.into(), port)),
            };
            let Some(other) = other.filter(|_| self.udp.len() < MOST_FLOWS) else { return };
            let Ok(socket) = udp_socket(other) else { return };
            self.udp.insert(flow, UdpFlow { socket, used: now });
        }
        if let Some(u) = self.udp.get_mut(&flow) {
            u.used = now;
            let _ = u.socket.send(data); // like any datagram, it may get lost
        }
    }
    fn segment(&mut self, to: Ipv4Addr, d: &[u8]) {
        if checksum(&[&pseudo(MAC, to, TCP, d.len()), d]) != 0 {
            return;
        }
        let flow = (be16(d, 0), to, be16(d, 2));
        if let Some(c) = self.tcp.get_mut(&flow) {
            if !c.is_new_start(d) {
                if !c.segment(&flow, d, &mut self.wire) {
                    self.tcp.remove(&flow);
                }
                return;
            }
        }
        if outside(to) && self.tcp.len() < MOST_FLOWS && Connection::starts(d) {
            self.tcp.insert(flow, Connection::new(&flow, d));
        } else {
            tcp::refuse(&flow, d, &mut self.wire);
        }
    }

    /// Give the Mac its address.
    fn dhcp(&mut self, d: &[u8]) {
        if d.len() < 240 || d[0] != 1 || be32(d, 236) != 0x6382_5363 {
            return;
        }
        let mut kind = None;
        let mut asked = Ipv4Addr::from(be32(d, 12)); // its address if it has one
        let mut server = None;
        let mut options = &d[240..];
        while let [code, rest @ ..] = options {
            if *code == 0 {
                options = rest;
                continue;
            }
            let Some((n, rest)) = rest.split_first().filter(|_| *code != 255) else { break };
            let Some((value, rest)) = rest.split_at_checked(*n as usize) else { break };
            match (code, value.len()) {
                (50, 4) => asked = ip(value, 0),
                (53, 1) => kind = Some(value[0]),
                (54, 4) => server = Some(ip(value, 0)),
                _ => {}
            }
            options = rest;
        }
        let answer = match kind {
            Some(1) => Some(2),                                       // discover: offer
            Some(3) if server.is_some_and(|s| s != ROUTER) => return, // took another offer
            Some(3) if asked != MAC => Some(6),                       // an address of another network
            Some(3) | Some(8) => Some(5),                             // request, inform: yes
            None => None,                                             // BOOTP, from before DHCP
            _ => return,
        };
        let mut r = vec![0; 236];
        r[..8].copy_from_slice(&d[..8]);
        (r[0], r[3]) = (2, 0);
        r[10..12].copy_from_slice(&d[10..12]);
        r[12..16].copy_from_slice(&d[12..16]);
        if answer != Some(6) {
            r[16..20].copy_from_slice(&MAC.octets());
        }
        r[20..24].copy_from_slice(&ROUTER.octets());
        r[28..44].copy_from_slice(&d[28..44]);
        r.extend([0x63, 0x82, 0x53, 0x63]);
        let mut option = |code: u8, value: &[u8]| {
            r.extend([code, value.len() as u8]);
            r.extend(value);
        };
        if let Some(a) = answer {
            option(53, &[a]);
            option(54, &ROUTER.octets());
        }
        if answer != Some(6) {
            option(1, &MASK.octets());
            option(3, &ROUTER.octets());
            option(6, &ROUTER.octets());
            if answer.is_some() && kind != Some(8) {
                option(51, &86400u32.to_be_bytes());
            }
        }
        r.push(255);
        r.resize(r.len().max(300), 0);
        self.wire.udp((ROUTER, 67), (Ipv4Addr::BROADCAST, 68), &r);
    }
}

/// Whether the Mac may talk to this address: not to the host itself through its
/// loopback, and not to groups.
fn outside(a: Ipv4Addr) -> bool {
    let own = a.octets()[..3] == ROUTER.octets()[..3];
    !(own
        || a.is_loopback() && !cfg!(test)
        || a.is_multicast()
        || a.is_broadcast()
        || a.is_unspecified()
        || a.is_link_local())
}
fn udp_socket(other: SocketAddr) -> std::io::Result<UdpSocket> {
    let any: IpAddr = if other.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    let s = UdpSocket::bind((any, 0))?;
    s.set_nonblocking(true)?;
    s.connect(other)?;
    Ok(s)
}
/// The name server that the host uses. Looked up each time, because it changes
/// with the network.
fn host_dns() -> Option<SocketAddr> {
    let text = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    let servers = text.lines().filter_map(|l| l.trim().strip_prefix("nameserver")?.trim().parse::<IpAddr>().ok());
    servers.min_by_key(IpAddr::is_ipv6).map(|a| SocketAddr::new(a, 53))
}
/// Whether a socket only has nothing to do at the moment.
fn waits(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    const ME: [u8; 6] = [8, 0, 7, 1, 2, 3];
    const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;

    fn packet(from: Ipv4Addr, to: Ipv4Addr, protocol: u8, body: &[u8]) -> Vec<u8> {
        let mut w = Wire { mac: ROUTER_ADDRESS, ..Default::default() };
        w.ip(from, to, protocol, body);
        let mut f = w.packets.pop_front().unwrap();
        f[6..12].copy_from_slice(&ME);
        f
    }
    fn datagram(from: (Ipv4Addr, u16), to: (Ipv4Addr, u16), data: &[u8]) -> Vec<u8> {
        let mut w = Wire { mac: ROUTER_ADDRESS, ..Default::default() };
        w.udp(from, to, data);
        let mut f = w.packets.pop_front().unwrap();
        f[6..12].copy_from_slice(&ME);
        f
    }
    /// Wait for a packet and check its frame.
    fn next(r: &mut Router) -> Vec<u8> {
        for _ in 0..2000 {
            r.poll();
            if let Some(f) = r.receive() {
                if be16(&f, 12) == 0x0800 {
                    assert_eq!(checksum(&[&f[14..34]]), 0);
                    assert!(f.len() >= 60 && f.len() <= 1514);
                }
                return f;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("nothing came")
    }

    #[test]
    fn address_by_dhcp() {
        let mut r = Router::new();
        let mut ask = |options: &[u8]| {
            let mut d = vec![0; 236];
            (d[0], d[1], d[2], d[7]) = (1, 1, 6, 42);
            d[28..34].copy_from_slice(&ME);
            d.extend([0x63, 0x82, 0x53, 0x63]);
            d.extend(options);
            d.push(255);
            let mut f = datagram((Ipv4Addr::UNSPECIFIED, 68), (Ipv4Addr::BROADCAST, 67), &d);
            f[..6].fill(0xff);
            r.send(&f);
            r.receive().map(|f| (f[..6].to_vec(), f[42..].to_vec()))
        };
        let (to, offer) = ask(&[53, 1, 1]).unwrap();
        assert_eq!((to, offer[0], offer[7], ip(&offer, 16)), (vec![0xff; 6], 2, 42, MAC));
        assert_eq!(offer[240..243], [53, 1, 2]);
        assert_eq!(ask(&[53, 1, 3, 50, 4, 192, 168, 68, 2]).unwrap().1[242], 5);
        assert_eq!(ask(&[53, 1, 3, 50, 4, 10, 0, 0, 9]).unwrap().1[242], 6);
        assert!(ask(&[53, 1, 3, 54, 4, 10, 0, 0, 1]).is_none());
        assert!(ask(&[53]).is_some(), "a cut option is ignored");
    }

    #[test]
    fn arp_and_ping() {
        let mut r = Router::new();
        let mut f = [&[0xff; 6][..], &ME, &[8, 6, 0, 1, 8, 0, 6, 4, 0, 1], &ME, &MAC.octets(), &[0; 6]].concat();
        f.extend(ROUTER.octets());
        r.send(&f);
        let a = r.receive().unwrap();
        assert_eq!((&a[..6], &a[20..28], ip(&a, 28)), (&ME[..], &[0, 2, 0x52, 0x46, 0x68, 0, 0, 1][..], ROUTER));
        *f.last_mut().unwrap() = 77;
        r.send(&f);
        assert!(r.receive().is_none());
        let mut ping = vec![8, 0, 0, 0, 1, 2, 3, 4, 5];
        let sum = checksum(&[&ping]);
        ping[2..4].copy_from_slice(&sum.to_be_bytes());
        r.send(&packet(MAC, ROUTER, ICMP, &ping));
        let a = r.receive().unwrap();
        assert_eq!((a[34], &a[38..43], checksum(&[&a[34..43]])), (0, &ping[4..], 0));
    }

    #[test]
    fn udp_there_and_back() {
        let server = UdpSocket::bind((HERE, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let mut r = Router::new();
        r.send(&datagram((MAC, 5000), (HERE, port), b"hello"));
        let mut b = [0; 100];
        let (n, from) = server.recv_from(&mut b).unwrap();
        assert_eq!(&b[..n], b"hello");
        let long: Vec<u8> = (0..4000).map(|i| i as u8).collect();
        server.send_to(&long, from).unwrap();
        let mut whole = vec![];
        loop {
            let f = next(&mut r);
            assert_eq!((be16(&f, 20) as usize & 0x1fff) * 8, whole.len());
            whole.extend(&f[34..14 + be16(&f, 16) as usize]);
            if f[20] & 0x20 == 0 {
                break;
            }
        }
        assert_eq!((be16(&whole, 0), be16(&whole, 2), &whole[8..]), (port, 5000, &long[..]));
        assert_eq!(checksum(&[&pseudo(HERE, MAC, UDP, whole.len()), &whole]), 0);
    }

    /// The Mac's side of a connection, which loses every seventh packet.
    struct Peer {
        r: Router,
        port: u16,
        seq: u32,
        ack: u32,
        got: Vec<u8>,
        heard: u32,
        count: u32,
        done: bool,
    }
    impl Peer {
        fn send(&mut self, flags: u8, window: u16, body: &[u8]) {
            let mut d = [6000, self.port].map(u16::to_be_bytes).concat();
            d.extend(self.seq.to_be_bytes());
            d.extend(self.ack.to_be_bytes());
            d.extend([0x50, flags]);
            d.extend(window.to_be_bytes());
            d.extend([0; 4]);
            d.extend(body);
            let sum = checksum(&[&pseudo(MAC, HERE, TCP, d.len()), &d]);
            d[16..18].copy_from_slice(&sum.to_be_bytes());
            self.r.send(&packet(MAC, HERE, TCP, &d));
        }
        fn hear(&mut self) -> u8 {
            let f = next(&mut self.r);
            let d = &f[34..14 + be16(&f, 16) as usize];
            assert_eq!(checksum(&[&pseudo(HERE, MAC, TCP, d.len()), d]), 0);
            let (seq, flags) = (be32(d, 4), d[13]);
            self.heard = be32(d, 8);
            if flags & 2 != 0 {
                self.ack = seq.wrapping_add(1);
                return flags;
            }
            self.count += 1;
            let body = &d[(d[12] >> 4) as usize * 4..];
            if !self.count.is_multiple_of(7) && seq == self.ack {
                self.got.extend(body);
                self.ack = self.ack.wrapping_add(body.len() as u32 + (flags & 1) as u32);
                self.done |= flags & 1 != 0;
            }
            if !body.is_empty() || flags & 1 != 0 {
                self.send(16, 8000, &[]);
            }
            flags
        }
    }

    #[test]
    fn tcp_with_losses() {
        let server = TcpListener::bind((HERE, 0)).unwrap();
        let port = server.local_addr().unwrap().port();
        let answer: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(i) >> 7) as u8).collect();
        let expected = answer.clone();
        let host = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut all = vec![];
            s.read_to_end(&mut all).unwrap();
            s.write_all(&answer).unwrap();
            all
        });
        let seq = u32::MAX - 1000; // the numbers wrap around on the way
        let mut p = Peer { r: Router::new(), port, seq, ack: 0, got: vec![], heard: 0, count: 0, done: false };
        p.send(2, 8000, &[]);
        assert_eq!(p.hear(), 18);
        p.seq = p.seq.wrapping_add(1);
        p.send(16, 8000, &[]);
        let question: Vec<u8> = (0..20_000).map(|i| (i % 251) as u8).collect();
        for part in question.chunks(1000) {
            p.send(24, 8000, part);
            p.send(24, 8000, part); // twice does no harm
            p.seq = p.seq.wrapping_add(part.len() as u32);
            while p.heard != p.seq {
                p.hear();
            }
        }
        p.send(17, 8000, &[]);
        p.seq = p.seq.wrapping_add(1);
        while !p.done {
            p.hear();
        }
        assert!(p.got == expected);
        assert_eq!(p.heard, p.seq);
        assert!(host.join().unwrap() == question);
        p.r.poll();
        assert!(p.r.tcp.is_empty(), "closed on both sides");
    }

    #[test]
    fn nobody_listens() {
        let port = TcpListener::bind((HERE, 0)).unwrap().local_addr().unwrap().port();
        let mut p = Peer { r: Router::new(), port, seq: 9, ack: 0, got: vec![], heard: 0, count: 0, done: false };
        p.send(2, 8000, &[]);
        assert_eq!((p.hear() & 4, p.heard), (4, 10));
        // A segment out of nowhere.
        p.send(16, 8000, &[]);
        assert_eq!(p.hear() & 4, 4);
        assert!(!Router::new().tcp.contains_key(&(1, HERE, 1)));
    }

    #[test]
    fn rubbish_does_no_harm() {
        let mut r = Router::new();
        let mut seed = 1u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        };
        for i in 0..200_000 {
            let len = random() as usize + 1;
            let mut body: Vec<u8> = (0..len).map(|_| random()).collect();
            let kind = [ICMP, TCP, UDP][i % 3];
            if kind == UDP && len > 8 {
                body[2..4].copy_from_slice(&[0, 67]);
                body[4..6].copy_from_slice(&(len as u16).to_be_bytes());
                if len > 248 {
                    body[8] = 1;
                    body[244..248].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
                }
            }
            let mut f = packet(MAC, ROUTER, kind, &body);
            if i % 5 == 0 {
                let at = 14 + random() as usize % 20;
                f[at] = random();
            }
            f.truncate(f.len() - i % 3);
            r.send(&f);
            while r.receive().is_some() {}
        }
    }
}
