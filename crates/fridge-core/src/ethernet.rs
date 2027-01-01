//! What an Ethernet chip shares with the program around the machine, and what
//! all such chips do.

use fridge_cpu::state;
use std::collections::VecDeque;

/// Packets without preamble and checksum.
#[derive(Default)]
pub struct Cable {
    /// Whether there is a network. Without one, packets go nowhere.
    pub connected: bool,
    /// From the Mac, for the program around it to collect.
    pub sent: VecDeque<Vec<u8>>,
    /// For the Mac. The chip takes them at the speed of the cable.
    pub arriving: VecDeque<Vec<u8>>,
}

const MOST_SENT: usize = 256;

impl Cable {
    pub(crate) fn send(&mut self, packet: Vec<u8>) {
        if self.connected && self.sent.len() < MOST_SENT && packet.len() >= 14 {
            self.sent.push_back(packet);
        }
    }
    /// The next packet, with its checksum.
    pub(crate) fn take(&mut self) -> Option<Vec<u8>> {
        let mut p = self.arriving.pop_front()?;
        p.resize(p.len().max(60), 0);
        p.extend(checksum(&p).to_le_bytes());
        Some(p)
    }
}

/// Clocks that a packet of this size is on the cable, checksum included: at
/// least the shortest one, with its preamble and the gap after it.
pub(crate) fn airtime(size: usize, hz: u64) -> u64 {
    ((size as u64 + 8).max(72) * 8 + 96) * hz / 10_000_000
}

/// The CRC-32 at the end of an Ethernet packet.
pub(crate) fn checksum(d: &[u8]) -> u32 {
    !d.iter().fold(!0, |c, &b| (0..8).fold(c ^ b as u32, |c, _| c >> 1 ^ if c & 1 != 0 { 0xedb8_8320 } else { 0 }))
}

state!(Cable { connected, sent, arriving });

#[cfg(test)]
mod tests {
    #[test]
    fn checksum_of_the_standard_text() {
        assert_eq!(super::checksum(b"123456789"), 0xcbf4_3926);
    }
}
