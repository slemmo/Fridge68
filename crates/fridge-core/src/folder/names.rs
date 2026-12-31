//! File names: MacRoman with a colon as separator on the Mac, UTF-8 with a
//! slash on the host. macOS swaps those two characters in the same way.

/// The upper half of MacRoman.
const HIGH: &str = "\
ÄÅÇÉÑÖÜáàâäãåçéè\
êëíìîïñóòôöõúùûü\
†°¢£§•¶ß®©™´¨≠ÆØ\
∞±≤≥¥µ∂∑∏π∫ªºΩæø\
¿¡¬√ƒ≈∆«»…\u{a0}ÀÃÕŒœ\
–—“”‘’÷◊ÿŸ⁄€‹›ﬁﬂ\
‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\
\u{f8ff}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";

/// Combining accent, base letters, and what they make. macOS may hand out
/// names in this decomposed form.
const ACCENTS: &[(char, &str, &str)] = &[
    ('\u{300}', "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
    ('\u{301}', "EaeiouAIOU", "ÉáéíóúÁÍÓÚ"),
    ('\u{302}', "aeiouAEIOU", "âêîôûÂÊÎÔÛ"),
    ('\u{303}', "NanoAO", "ÑãñõÃÕ"),
    ('\u{308}', "AOUaeiouyYEI", "ÄÖÜäëïöüÿŸËÏ"),
    ('\u{30a}', "Aa", "Åå"),
    ('\u{327}', "Cc", "Çç"),
    ('\u{338}', "=", "≠"),
];

/// The longest file name in HFS.
pub const LIMIT: usize = 31;

/// Sort position of each character in HFS catalogs: upper and lower case are
/// equal, accents are not. Measured by having the Mac Plus ROM compare all
/// pairs of characters with _RelString.
#[rustfmt::skip]
const ORDER: [u8; 256] = [
      0,   1,   2,   3,   4,   5,   6,   7,   8,   9,  10,  11,  12,  13,  14,  15,
     16,  17,  18,  19,  20,  21,  22,  23,  24,  25,  26,  27,  28,  29,  30,  31,
     32,  33,  34,  39,  40,  41,  42,  43,  46,  47,  48,  49,  50,  51,  52,  53,
     54,  55,  56,  57,  58,  59,  60,  61,  62,  63,  64,  65,  66,  67,  68,  69,
     70,  71,  81,  82,  84,  85,  90,  91,  92,  93,  98,  99, 100, 101, 102, 104,
    113, 114, 115, 116, 118, 119, 124, 125, 126, 127, 129, 130, 131, 132, 133, 134,
     77,  71,  81,  82,  84,  85,  90,  91,  92,  93,  98,  99, 100, 101, 102, 104,
    113, 114, 115, 116, 118, 119, 124, 125, 126, 127, 129, 135, 136, 137, 138, 139,
     73,  75,  83,  86, 103, 105, 120,  78,  72,  79,  73,  74,  75,  83,  86,  87,
     88,  89,  94,  95,  96,  97, 103, 109, 110, 111, 105, 106, 121, 122, 123, 120,
    140, 141, 142, 143, 144, 145, 146, 117, 147, 148, 149, 150, 151, 152,  76, 107,
    153, 154, 155, 156, 157, 158, 159, 160, 161, 162, 163,  80, 112, 164,  76, 107,
    165, 166, 167, 168, 169, 170, 171,  37,  38, 172,  32,  72,  74, 106, 108, 108,
    173, 174,  35,  36,  44,  45, 175, 176, 128, 177, 178, 179, 180, 181, 182, 183,
    184, 185, 186, 187, 188, 189, 190, 191, 192, 193, 194, 195, 196, 197, 198, 199,
    200, 201, 202, 203, 204, 205, 206, 207, 208, 209, 210, 211, 212, 213, 214, 215,
];

/// Sort position of one character.
pub fn order(c: u8) -> u8 {
    ORDER[c as usize]
}
pub fn compare(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    a.iter().map(|&c| ORDER[c as usize]).cmp(b.iter().map(|&c| ORDER[c as usize]))
}

fn compose(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        let whole = ACCENTS.iter().find(|a| a.0 == c).and_then(|(_, from, to)| {
            let last = out.chars().last()?;
            to.chars().nth(from.chars().position(|b| b == last)?)
        });
        if let Some(w) = whole {
            out.pop();
            out.push(w);
        } else {
            out.push(c);
        }
    }
    out
}

/// The Mac name for a host file. False if it had to be changed.
pub fn to_mac(host: &str) -> (Vec<u8>, bool) {
    let mut exact = true;
    let mut name: Vec<u8> = compose(host)
        .chars()
        .map(|c| match c {
            ':' => b'/',
            '\u{1}'..='\u{7f}' => c as u8,
            '\u{a4}' => 0xdb, // the currency sign, before the euro took its place
            _ => HIGH.chars().position(|h| h == c).map_or_else(
                || {
                    exact = false;
                    b'_'
                },
                |i| i as u8 + 0x80,
            ),
        })
        .collect();
    if name.len() > LIMIT {
        exact = false;
        name = shorten(&name, host, 0);
    }
    (name, exact)
}
/// Cut a name to fit, keeping its extension, with a mark made from the whole
/// name so that it is the same every time. `turn` makes different marks.
pub fn shorten(name: &[u8], host: &str, turn: u32) -> Vec<u8> {
    let mut hash = 0x811c_9dc5u32 ^ turn;
    for b in host.bytes() {
        hash = (hash ^ b as u32).wrapping_mul(0x0100_0193);
    }
    let mark = format!("#{:03X}", (hash ^ hash >> 12 ^ hash >> 24) & 0xfff);
    let dot = name.iter().rposition(|&c| c == b'.').filter(|&i| i > 0 && name.len() - i <= 6);
    let (stem, extension) = name.split_at(dot.unwrap_or(name.len()));
    let mut out = stem[..stem.len().min(LIMIT - mark.len() - extension.len())].to_vec();
    out.extend(mark.bytes());
    out.extend(extension);
    out
}

pub fn text(mac: &[u8]) -> String {
    mac.iter()
        .map(|&c| if c < 0x80 { c as char } else { HIGH.chars().nth(c as usize - 0x80).unwrap() })
        .collect()
}
/// The host name for a file made on the Mac. The host would hide a name that
/// starts with a dot, and so would we.
pub fn to_host(mac: &[u8]) -> String {
    let mut s: String = text(mac)
        .chars()
        .map(|c| match c {
            '/' => ':',
            '\0' => '_',
            c => c,
        })
        .collect();
    if s.starts_with('.') {
        s.insert(0, '_');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for c in (1..=255u8).filter(|&c| c != b':') {
            let name = [b'a', c, b'z'];
            assert_eq!(to_mac(&to_host(&name)), (name.to_vec(), true), "{c:#x}");
        }
        assert_eq!(to_mac("Bla\u{30a}ba\u{308}r"), (b"Bl\x8cb\x8ar".to_vec(), true));
        assert_eq!(to_mac("\u{65e5}.txt"), (b"_.txt".to_vec(), false));
        assert_eq!(to_host(b".x"), "_.x");
    }
    #[test]
    fn long_names() {
        let (a, exact) = to_mac("A long name from a modern Mac, first.sit");
        let (b, _) = to_mac("A long name from a modern Mac, second.sit");
        assert!(!exact && a.len() == LIMIT && a.ends_with(b".sit") && a != b);
    }
    #[test]
    fn order() {
        use std::cmp::Ordering::*;
        assert_eq!(compare(b"readme", b"ReadMe"), Equal);
        assert_eq!(compare(b"a", b"ab"), Less);
        assert_eq!(compare(b"\x8a", b"b"), Less);
        assert_eq!(compare(b"z", b"_"), Less);
    }
}
