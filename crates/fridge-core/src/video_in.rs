//! Video from outside, as the 840AV takes it in: a decoder (Philips SAA7191)
//! and a scaler (SAA7186), both set up over the two-wire bus of Cuda, which
//! write one field after the other into the second half of the video memory.
use fridge_cpu::state;

/// Addresses on the two-wire bus. The lowest bit is set to read.
pub const DECODER: u8 = 0x8a;
pub const SCALER: u8 = 0xb8;

/// The source is always American television, 640 by 480 at 59.94 fields.
const WIDTH: usize = 640;
const FIELD_LINES: usize = 240;
/// Where the scaler's counters are when the picture begins.
const FIRST_PIXEL: usize = 12;
const FIRST_LINE: usize = 15;

// Decoder.
const LUMINANCE: usize = 0x06;
const INPUTS: usize = 0x0e;
const COLOR_GAIN: usize = 0x11;
/// Where the black level is measured: Apple makes the picture brighter or
/// darker with it.
const CLAMP: usize = 0x15;

// Scaler.
const MODE: usize = 0x00;
const SIZES_X: usize = 0x04;
const SIZES_Y: usize = 0x08;
const PORT: usize = 0x10;

/// A picture from the host, of any size: red, green, blue and an unused byte.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<[u8; 4]>,
}

impl Frame {
    /// Make a picture of the size of American television from a host's, whose
    /// pixels are blue, green, red and an unused byte, with lines `row` bytes
    /// apart. Another shape is cut off at the sides if `fill`, or else gets
    /// black bars.
    pub fn from_bgra(bgra: &[u8], width: usize, height: usize, row: usize, fill: bool) -> Option<Self> {
        let fits = width != 0 && height != 0 && row >= width * 4 && bgra.len() >= row * (height - 1) + width * 4;
        if !fits {
            return None;
        }
        let (to_w, to_h) = (WIDTH, 2 * FIELD_LINES);
        // What is seen of the host's picture, and where it goes.
        let wide = width * to_h > height * to_w;
        let (mut seen, mut place) = ((width, height), (to_w, to_h));
        match (fill, wide) {
            (true, true) => seen.0 = (height * to_w / to_h).max(1),
            (true, false) => seen.1 = (width * to_h / to_w).max(1),
            (false, true) => place.1 = (to_w * height / width).max(1),
            (false, false) => place.0 = (to_h * width / height).max(1),
        }
        let from = ((width - seen.0) / 2, (height - seen.1) / 2);
        let at = ((to_w - place.0) / 2, (to_h - place.1) / 2);
        let span = |i: usize, first: usize, seen: usize, place: usize| {
            let a = i * seen / place;
            (first + a, first + ((i + 1) * seen / place).max(a + 1))
        };
        let mut pixels = vec![[0, 0, 0, 255]; to_w * to_h];
        for y in 0..place.1 {
            let (top, bottom) = span(y, from.1, seen.1, place.1);
            let out = &mut pixels[(at.1 + y) * to_w + at.0..][..place.0];
            for (x, out) in out.iter_mut().enumerate() {
                let (left, right) = span(x, from.0, seen.0, place.0);
                let mut sum = [0u32; 3];
                for y in top..bottom {
                    for p in bgra[y * row + left * 4..y * row + right * 4].chunks_exact(4) {
                        (0..3).for_each(|i| sum[i] += p[2 - i] as u32);
                    }
                }
                let n = ((bottom - top) * (right - left)) as u32;
                (0..3).for_each(|i| out[i] = (sum[i] / n) as u8);
            }
        }
        Some(Self { width: to_w, height: to_h, pixels })
    }
}

/// How pixels lie in the video memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Format {
    /// Five bits a colour.
    Rgb,
    /// Two pixels share a colour: Y, U, Y, V.
    #[default]
    Yuv,
    /// Eight bits of grey.
    Grey,
}

#[derive(Clone, Debug)]
pub struct VideoIn {
    decoder: [u8; 32],
    scaler: [u8; 32],
    /// What the camera sees now. None if nothing is connected.
    pub frame: Option<Frame>,
    /// The field that comes next is the one with the odd lines.
    pub odd: bool,
    pub format: Format,
    /// U and V have a sign; grey is not inverted.
    pub signed: bool,
}

impl Default for VideoIn {
    fn default() -> Self {
        Self { decoder: [0; 32], scaler: [0; 32], frame: None, odd: false, format: Format::default(), signed: false }
    }
}

impl VideoIn {
    /// Whether the decoder has found the signal. It comes in at the composite
    /// socket; the other inputs have none.
    fn locked(&self) -> bool {
        self.frame.is_some() && self.decoder[INPUTS] & 1 == 0
    }
    /// The status of the decoder: bit 6 without a signal, 5 for 60 Hz and 0 for
    /// colour.
    fn status(&self) -> u8 {
        if self.locked() {
            0x20 | (self.decoder[LUMINANCE] & 0x80 == 0) as u8
        } else {
            0x60
        }
    }
    /// A message on the two-wire bus: the address, and what is written. The
    /// answer is what was read, or None if nobody has that address.
    pub fn message(&mut self, m: &[u8]) -> Option<Vec<u8>> {
        let (&address, data) = m.split_first()?;
        let registers = match address & !1 {
            DECODER => &mut self.decoder,
            SCALER => &mut self.scaler,
            _ => return None,
        };
        if address & 1 != 0 {
            return Some(vec![if address & !1 == DECODER { self.status() } else { 0 }]);
        }
        if let Some((&first, values)) = data.split_first() {
            for (i, &v) in values.iter().enumerate() {
                registers[(first as usize + i) & 31] = v;
            }
        }
        Some(vec![])
    }

    /// A field is over. Put it into the video memory, where lines are `row`
    /// bytes apart, unless that is stopped. True if there was a signal.
    pub fn field(&mut self, vram: &mut [u8], row: usize, stopped: bool) -> bool {
        let odd = self.odd;
        self.odd = !odd;
        if !self.locked() {
            return false;
        }
        let mode = self.scaler[MODE];
        // Both fields woven together, both in the same place, or one of them.
        let (from, step) = match mode >> 5 & 3 {
            0 => (odd as usize, 2),
            1 => (0, 1),
            2 if odd => (0, 1),
            3 if !odd => (0, 1),
            _ => return true,
        };
        if stopped || mode & 0x10 == 0 {
            return true;
        }
        self.format = match mode & 3 {
            1 => Format::Yuv,
            3 => Format::Grey,
            _ => Format::Rgb,
        };
        self.signed = self.scaler[PORT] & 0x10 != 0;
        let s = &self.scaler;
        let size = |low: usize, high: usize, shift: usize| s[low] as usize | (s[high] as usize >> shift & 3) << 8;
        let (to_x, from_x) = (size(1, SIZES_X, 0), size(2, SIZES_X, 2).max(1));
        let (to_y, from_y) = (size(5, SIZES_Y, 0), size(6, SIZES_Y, 2).max(1));
        let first_x = s[3] as usize | (s[SIZES_X] as usize >> 4 & 1) << 8;
        let first_y = s[7] as usize | (s[SIZES_Y] as usize >> 4 & 1) << 8;
        let Some(frame) = self.frame.as_ref().filter(|f| f.width * f.height != 0) else { return true };

        // From a place in the output to one in the frame.
        let place = |i: usize, first: usize, offset: usize, from: usize, to: usize, whole: usize, real: usize| {
            let at = ((first * to + i * from) / to).saturating_sub(offset).min(whole);
            at * real / whole
        };
        let columns: Vec<(usize, usize)> = (0..to_x)
            .map(|x| {
                let at = |x| place(x, first_x, FIRST_PIXEL, from_x, to_x, WIDTH, frame.width);
                let a = at(x).min(frame.width - 1);
                (a, at(x + 1).clamp(a + 1, frame.width))
            })
            .collect();
        let mut line = Vec::with_capacity(to_x);
        let (gain, light) = self.adjustment();
        for y in 0..to_y {
            let at = |y| place(y, first_y, FIRST_LINE, from_y, to_y, FIELD_LINES, frame.height);
            // Woven fields have lines of their own.
            let (a, b) = (at(y).min(frame.height - 1), at(y + 1));
            let half = if step == 2 { (b.max(a) - a) / 2 } else { 0 };
            let top = a + if odd { half } else { 0 };
            let bottom = (if half != 0 { top + half } else { b }).clamp(top + 1, frame.height.max(top + 1));
            line.clear();
            line.extend(columns.iter().map(|&(l, r)| {
                let mut sum = [0u32; 3];
                for y in top..bottom.min(frame.height) {
                    for p in &frame.pixels[y * frame.width..][l..r] {
                        (0..3).for_each(|i| sum[i] += p[i] as u32);
                    }
                }
                let n = ((bottom - top) * (r - l)) as u32;
                let c = sum.map(|v| (v / n) as i32);
                if (gain, light) == (256, 0) {
                    return c.map(|v| v as u8);
                }
                let grey = (77 * c[0] + 150 * c[1] + 29 * c[2]) >> 8;
                c.map(|v| (grey + ((v - grey) * gain >> 8) + light).clamp(0, 255) as u8)
            }));
            let start = (from + y * step) * row;
            let end = (start + row).min(vram.len());
            let Some(out) = vram.get_mut(start..end) else { break };
            self.store(&line, out);
        }
        true
    }
    /// The sliders of Apple's digitizer: how strong the colours are (256 as
    /// they come in), and how much brighter the picture is. The chip's numbers
    /// are known, but not how the picture looked on a real Mac, so both ends of
    /// the scale are a guess. What Apple's programs begin with changes nothing.
    fn adjustment(&self) -> (i32, i32) {
        let gain = match self.decoder[COLOR_GAIN] as i32 {
            v @ 0..0x2c => v * 256 / 0x2c,
            0x2c..0x80 => 256,
            v => 256 + (v - 0x7f),
        };
        let light = match self.decoder[CLAMP] {
            0x0a => 0, // the digitizer's own beginning
            v => -(v.wrapping_sub(0xda) as i8 as i32) * 3 / 2,
        };
        (gain, light)
    }
    fn store(&self, line: &[[u8; 3]], out: &mut [u8]) {
        match self.format {
            Format::Rgb => {
                for (o, p) in out.chunks_exact_mut(2).zip(line) {
                    let v = (p[0] as u16 >> 3) << 10 | (p[1] as u16 >> 3) << 5 | p[2] as u16 >> 3;
                    o.copy_from_slice(&v.to_be_bytes());
                }
            }
            Format::Yuv => {
                let turn = if self.signed { 0x80 } else { 0 };
                for (o, p) in out.chunks_exact_mut(4).zip(line.chunks(2)) {
                    let (a, b) = (yuv(p[0]), yuv(p[p.len() - 1]));
                    o.copy_from_slice(&[a[0], a[1] ^ turn, b[0], a[2] ^ turn]);
                }
            }
            Format::Grey => {
                let turn = if self.signed { 0 } else { 0xff };
                for (o, &p) in out.iter_mut().zip(line) {
                    *o = yuv(p)[0] ^ turn;
                }
            }
        }
    }
}

/// As studios have it: Y from 16 to 235, U and V around 128.
fn yuv(p: [u8; 3]) -> [u8; 3] {
    let [r, g, b] = p.map(|v| v as i32);
    [
        (16 + (66 * r + 129 * g + 25 * b + 128 >> 8)) as u8,
        (128 + (-38 * r - 74 * g + 112 * b + 128 >> 8)) as u8,
        (128 + (112 * r - 94 * g - 18 * b + 128 >> 8)) as u8,
    ]
}
pub fn rgb(y: u8, u: u8, v: u8) -> [u8; 3] {
    let (y, u, v) = (298 * (y as i32 - 16) + 128, u as i32 - 128, v as i32 - 128);
    [y + 409 * v, y - 100 * u - 208 * v, y + 516 * u].map(|c| (c >> 8).clamp(0, 255) as u8)
}

/// Colour bars with a white box that moves, to see that pictures come in.
pub fn test_picture(n: u64) -> Frame {
    const BARS: [[u8; 4]; 8] = [
        [235, 235, 235, 255],
        [235, 235, 16, 255],
        [16, 235, 235, 255],
        [16, 235, 16, 255],
        [235, 16, 235, 255],
        [235, 16, 16, 255],
        [16, 16, 235, 255],
        [16, 16, 16, 255],
    ];
    let (width, height) = (WIDTH, 2 * FIELD_LINES);
    let at = (n * 4 % (width as u64 - 48)) as usize;
    let pixels = (0..width * height)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            if y < 360 {
                BARS[x / 80]
            } else if (396..444).contains(&y) && (at..at + 48).contains(&x) {
                [255; 4]
            } else {
                let grey = (x * 255 / (width - 1)) as u8;
                [grey, grey, grey, 255]
            }
        })
        .collect();
    Frame { width, height, pixels }
}

state!(Frame { width, height, pixels });
state!(
    enum Format {
        Rgb,
        Yuv,
        Grey,
    }
);
state!(VideoIn { decoder, scaler, frame, odd, format, signed });

#[cfg(test)]
mod tests {
    use super::*;

    fn set_up(mode: u8) -> VideoIn {
        let mut v = VideoIn { frame: Some(test_picture(0)), ..VideoIn::default() };
        // 320 by 240 from the whole picture, as Apple's digitizer asks for it.
        for (r, x) in
            [(0, mode), (1, 0x40), (2, 0x80), (3, 0x0c), (4, 0x89), (5, 0xf0), (6, 0xf0), (7, 0x0f), (8, 0xa0)]
        {
            assert_eq!(v.message(&[SCALER, r, x]), Some(vec![]));
        }
        v.message(&[SCALER, 0x10, 0x10]);
        v.message(&[DECODER, 0x11, 0x2c, 0, 0, 0x34, 0x0a]);
        v
    }

    #[test]
    fn status() {
        let mut v = set_up(0xf1);
        assert_eq!(v.message(&[DECODER | 1]), Some(vec![0x21]));
        v.message(&[DECODER, 0x0e, 0x79]);
        assert_eq!(v.message(&[DECODER | 1]).unwrap()[0] & 0x40, 0x40);
        assert_eq!(v.message(&[0x41]), None);
    }
    #[test]
    fn one_field() {
        let mut v = set_up(0xf1);
        let mut vram = vec![0; 1 << 20];
        assert!(v.field(&mut vram, 1024, false)); // even
        assert!(vram[320 * 2 - 4..][..4] != [0; 4]);
        assert_eq!(vram[320 * 2..1024], [0; 384], "nothing beside the picture");
        assert!(vram[239 * 1024] != 0 && vram[240 * 1024] == 0);
        // The second bar is yellow.
        let p = &vram[100 * 1024 + 60 * 2..][..4];
        let c = rgb(p[0], p[1] ^ 0x80, p[3] ^ 0x80);
        assert!(c[0] > 225 && c[1] > 225 && c[2] < 30, "{c:?}");
        vram.fill(0);
        assert!(v.field(&mut vram, 1024, false)); // odd: not asked for
        assert!(vram.iter().all(|&b| b == 0));
        assert!(v.field(&mut vram, 1024, true)); // stopped
        assert!(vram.iter().all(|&b| b == 0));
    }
    #[test]
    fn sliders() {
        let mut v = set_up(0xf0);
        let mut vram = vec![0; 1 << 20];
        v.message(&[DECODER, 0x11, 0]);
        v.message(&[DECODER, 0x15, 0xf2]); // darker
        v.field(&mut vram, 1024, false);
        let c = crate::machine::rgb555(vram[100 * 1024 + 220 * 2], vram[100 * 1024 + 220 * 2 + 1]);
        assert!(c[0] == c[1] && c[1] == c[2], "red is grey: {c:?}");
        assert!(vram[100 * 1024] >> 2 & 31 < 27, "white is grey");
    }
    #[test]
    fn shapes() {
        // Red above, blue below, twice as wide as high, with a gap after each line.
        let (w, h, row) = (1200, 600, 4900);
        let mut bgra = vec![9; row * h];
        for y in 0..h {
            for p in bgra[y * row..][..w * 4].chunks_exact_mut(4) {
                p.copy_from_slice(if y < h / 2 { &[0, 0, 200, 0] } else { &[200, 0, 0, 0] });
            }
        }
        let f = Frame::from_bgra(&bgra, w, h, row, true).unwrap();
        assert_eq!((f.width, f.height, f.pixels[0]), (640, 480, [200, 0, 0, 255]));
        assert_eq!(f.pixels[640 * 480 - 1], [0, 0, 200, 255]);
        let f = Frame::from_bgra(&bgra, w, h, row, false).unwrap();
        assert_eq!(
            (f.pixels[0], f.pixels[79 * 640], f.pixels[80 * 640]),
            ([0, 0, 0, 255], [0, 0, 0, 255], [200, 0, 0, 255])
        );
        assert!(Frame::from_bgra(&bgra, w, h + 1, row, true).is_none());
        assert!(Frame::from_bgra(&[], 0, 0, 0, true).is_none());
    }
    #[test]
    fn woven() {
        let mut v = set_up(0x90);
        let mut vram = vec![0; 1 << 20];
        v.field(&mut vram, 1024, false);
        assert!(vram[0] != 0 && vram[1024] == 0 && vram[2048] != 0);
        v.field(&mut vram, 1024, false);
        assert!(vram[1024] != 0 && vram[479 * 1024 + 600] != 0);
        assert_eq!(v.format, Format::Rgb);
    }
}
