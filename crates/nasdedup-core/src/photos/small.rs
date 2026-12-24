//! A picture as a very small copy, and how alike two of them are.
//!
//! The copy has 32 by 32 cells of brightness and 8 by 8 of colour. What tells pictures apart is
//! their **detail**: how much brighter each cell is than those around it. Measured on
//! photos and film scenes, a version that was made smaller, saved at a low quality,
//! or given other colours keeps 0.97 of it and more; of 700,000 pairs of strangers two had above
//! 0.95. The next shot of the same scene can be as alike as a copy, though, and only the
//! camera's clock tells that ([`crate::photos`]).
//!
//! To compare very many, each has a **sketch** first: 256 bits, which cells of 16 by 16 are
//! brighter than the middle one, and their detail in a byte each.

const SIDE: usize = 32;
const COLOUR: usize = 8;
const HALF: usize = SIDE / 2;

/// Bits that may differ in the sketches of two versions.
const BITS: u32 = 44;
/// And how alike their coarse detail has to be, of 1000.
const COARSE: i32 = 860;

#[derive(Debug, Clone, PartialEq)]
pub struct Small {
    bright: Vec<u8>,
    /// Blue and red against the brightness, 128 for none.
    colour: [Vec<u8>; 2],
}

fn mean(values: &[f32]) -> f32 {
    values.iter().sum::<f32>() / values.len().max(1) as f32
}

/// Row and column in a square of `side`, before it was turned as EXIF counts turns.
fn before(turned: u32, side: usize, (r, c): (usize, usize)) -> usize {
    let last = side - 1;
    let (r, c) = match turned {
        2 => (r, last - c),
        3 => (last - r, last - c),
        4 => (last - r, c),
        5 => (c, r),
        6 => (last - c, r),
        7 => (last - c, last - r),
        8 => (c, last - r),
        _ => (r, c),
    };
    r * side + c
}

fn turn(values: &[u8], side: usize, turned: u32) -> Vec<u8> {
    let cells = (0..side * side).map(|n| (n / side, n % side));
    cells.map(|at| values[before(turned, side, at)]).collect()
}

impl Small {
    /// From the pixels of a picture, row by row.
    pub fn of(width: usize, pixels: impl ExactSizeIterator<Item = [u8; 3]>) -> Self {
        let width = width.max(1);
        let height = (pixels.len() / width).max(1);
        let mut sums = vec![([0u64; 3], 0u64); SIDE * SIDE];
        let columns: Vec<usize> = (0..width).map(|x| x * SIDE / width).collect();
        for (n, pixel) in pixels.enumerate() {
            let row = (n / width * SIDE / height).min(SIDE - 1);
            let (sum, count) = &mut sums[row * SIDE + columns[n % width]];
            (0..3).for_each(|i| sum[i] += pixel[i] as u64);
            *count += 1;
        }
        let cell = |(sum, count): &([u64; 3], u64)| {
            let [r, g, b] = sum.map(|s| s as f32 / (*count).max(1) as f32);
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            [y, 128.0 + (b - y) * 0.564, 128.0 + (r - y) * 0.713]
        };
        let cells: Vec<[f32; 3]> = sums.iter().map(cell).collect();
        let wide = SIDE / COLOUR;
        let colour = |i: usize| -> Vec<u8> {
            let at = (0..COLOUR * COLOUR).map(|n| (n / COLOUR * wide, n % COLOUR * wide));
            at.map(|(r, c)| {
                let all = (0..wide * wide).map(|n| (r + n / wide) * SIDE + c + n % wide);
                let all: Vec<f32> = all.map(|n| cells[n][i]).collect();
                mean(&all).round() as u8
            })
            .collect()
        };
        Small {
            bright: cells.iter().map(|c| c[0].round() as u8).collect(),
            colour: [colour(1), colour(2)],
        }
    }

    pub fn is_grey(&self) -> bool {
        self.colour.iter().flatten().all(|v| v.abs_diff(128) <= 2)
    }

    /// The way it is to be shown, by EXIF's number for how the camera was held.
    pub fn turned(&self, turned: u32) -> Self {
        Small {
            bright: turn(&self.bright, SIDE, turned),
            colour: [0, 1].map(|i| turn(&self.colour[i], COLOUR, turned)),
        }
    }

    /// Empty for a picture that shows next to nothing, which would be like many.
    pub fn print(&self) -> Vec<u32> {
        let values: Vec<f32> = self.bright.iter().map(|b| *b as f32).collect();
        if spread(&values) < 4.0 {
            return Vec::new();
        }
        let all = self
            .bright
            .iter()
            .chain(&self.colour[0])
            .chain(&self.colour[1]);
        let bytes: Vec<u8> = all.copied().collect();
        crate::handler::print_from(&bytes)
    }

    pub(super) fn from_print(print: &[u32]) -> Option<Self> {
        let bytes: Vec<u8> = print.iter().flat_map(|n| n.to_le_bytes()).collect();
        let (cells, colours) = (SIDE * SIDE, COLOUR * COLOUR);
        (bytes.len() == cells + 2 * colours).then(|| Small {
            bright: bytes[..cells].to_vec(),
            colour: [
                bytes[cells..cells + colours].to_vec(),
                bytes[cells + colours..].to_vec(),
            ],
        })
    }

    /// The whole copy as a BMP, which is no more than its pixels.
    pub(super) fn bmp(&self) -> Vec<u8> {
        let side = SIDE as u32;
        let pixels = side * side * 3;
        let mut out = b"BM".to_vec();
        for n in [
            54 + pixels,
            0,
            54,
            40,
            side,
            side,
            1 | 24 << 16,
            0,
            pixels,
            0,
            0,
            0,
            0,
        ] {
            out.extend(n.to_le_bytes());
        }
        // From the bottom up; 96 bytes a row need no filling.
        for row in (0..SIDE).rev() {
            for column in 0..SIDE {
                let y = self.bright[row * SIDE + column] as f32;
                let wide = SIDE / COLOUR;
                let at = row / wide * COLOUR + column / wide;
                let [b, r] = [0, 1].map(|i| self.colour[i][at] as f32 - 128.0);
                let blue = y + b / 0.564;
                let red = y + r / 0.713;
                let green = (y - 0.299 * red - 0.114 * blue) / 0.587;
                out.extend([blue, green, red].map(|v| v.round().clamp(0.0, 255.0) as u8));
            }
        }
        out
    }

    fn halved(&self) -> Vec<f32> {
        let four = |n: usize| {
            let at = n / HALF * 2 * SIDE + n % HALF * 2;
            let cells = [at, at + 1, at + SIDE, at + SIDE + 1];
            cells.iter().map(|i| self.bright[*i] as f32).sum::<f32>() / 4.0
        };
        (0..HALF * HALF).map(four).collect()
    }

    pub(super) fn sketch(&self) -> Sketch {
        let cells = self.halved();
        let mut sorted = cells.clone();
        sorted.sort_by(f32::total_cmp);
        let middle = sorted[sorted.len() / 2];
        let mut bits = [0u64; 4];
        for (n, _) in cells.iter().enumerate().filter(|(_, c)| **c > middle) {
            bits[n / 64] |= 1 << (n % 64);
        }
        let detail = unit(&detail(&cells, HALF));
        // Of 256 cells none is far above a quarter; twice that has room.
        let byte = |v: &f32| (v * 254.0).round().clamp(-127.0, 127.0) as i8;
        Sketch {
            bits,
            detail: detail.iter().map(byte).collect(),
        }
    }

    pub(super) fn likeness(&self, other: &Small) -> Likeness {
        let values = |s: &Small| -> Vec<f32> { s.bright.iter().map(|b| *b as f32).collect() };
        let (a, b) = (values(self), values(other));
        let product = |a: Vec<f32>, b: Vec<f32>| a.iter().zip(&b).map(|(a, b)| a * b).sum();
        let tone = (mean(&a) - mean(&b)).abs() + (spread(&a) - spread(&b)).abs();
        let colours = self
            .colour
            .iter()
            .flatten()
            .zip(other.colour.iter().flatten());
        let apart: Vec<f32> = colours.map(|(a, b)| a.abs_diff(*b) as f32).collect();
        Likeness {
            detail: product(unit(&detail(&a, SIDE)), unit(&detail(&b, SIDE))),
            whole: product(unit(&a), unit(&b)),
            tone,
            colour: mean(&apart),
        }
    }
}

fn spread(values: &[f32]) -> f32 {
    let middle = mean(values);
    let squares: Vec<f32> = values.iter().map(|v| (v - middle).powi(2)).collect();
    mean(&squares).sqrt()
}

/// Each cell against the eight around it; at the edge those that are there count again.
fn detail(cells: &[f32], side: usize) -> Vec<f32> {
    let last = side as isize - 1;
    let at =
        |r: isize, c: isize| cells[(r.clamp(0, last) * side as isize + c.clamp(0, last)) as usize];
    let one = |n: usize| {
        let (r, c) = ((n / side) as isize, (n % side) as isize);
        let mut around = -at(r, c);
        for dr in -1..=1 {
            for dc in -1..=1 {
                around += at(r + dr, c + dc);
            }
        }
        at(r, c) - around / 8.0
    };
    (0..side * side).map(one).collect()
}

/// Without its mean, and of length one.
fn unit(values: &[f32]) -> Vec<f32> {
    let middle = mean(values);
    let length = values
        .iter()
        .map(|v| (v - middle).powi(2))
        .sum::<f32>()
        .sqrt()
        + 1e-6;
    values.iter().map(|v| (v - middle) / length).collect()
}

/// How alike two pictures are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Likeness {
    /// One for the same.
    pub detail: f32,
    pub whole: f32,
    /// How far apart brightness and contrast are, and the colours, in steps of 255.
    pub tone: f32,
    pub colour: f32,
}

#[derive(Debug, Clone)]
pub(super) struct Sketch {
    bits: [u64; 4],
    detail: Vec<i8>,
}

impl Sketch {
    /// Whether they may be versions of one picture; quick, for very many.
    pub fn may_match(&self, other: &Sketch) -> bool {
        let apart = |i: usize| (self.bits[i] ^ other.bits[i]).count_ones();
        if apart(0) + apart(1) > BITS || (0..4).map(apart).sum::<u32>() > BITS {
            return false;
        }
        let both = self.detail.iter().zip(&other.detail);
        let sum: i32 = both.map(|(a, b)| *a as i32 * *b as i32).sum();
        sum as i64 * 1000 >= COARSE as i64 * 254 * 254
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A made-up scene of soft spots; `change` is applied to every value.
    pub fn scene(seed: u64, change: impl Fn(f32) -> f32) -> Small {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 24) as f32
        };
        let spots: Vec<[f32; 4]> = (0..60)
            .map(|_| {
                [
                    random() * 96.0,
                    random() * 96.0,
                    3.0 + random() * 9.0,
                    random() * 160.0 - 70.0,
                ]
            })
            .collect();
        let pixel = |n: usize| {
            let (x, y) = ((n % 96) as f32, (n / 96) as f32);
            let near = |s: &[f32; 4]| {
                let away = (x - s[0]).powi(2) + (y - s[1]).powi(2);
                s[3] * (-away / (s[2] * s[2])).exp()
            };
            let v = change(100.0 + spots.iter().map(near).sum::<f32>()).clamp(0.0, 255.0);
            [v as u8, (v * 0.9) as u8, (v * 0.7) as u8]
        };
        let pixels: Vec<[u8; 3]> = (0..96 * 96).map(pixel).collect();
        Small::of(96, pixels.into_iter())
    }

    #[test]
    fn a_print_keeps_the_copy_and_nothing_has_none() {
        let small = scene(1, |v| v);
        assert_eq!(Small::from_print(&small.print()), Some(small));
        assert_eq!(scene(1, |_| 90.0).print(), Vec::<u32>::new());
    }

    #[test]
    fn versions_agree_and_strangers_do_not() {
        let one = scene(1, |v| v);
        let coarse = scene(1, |v| (v / 4.0).round() * 4.0);
        assert!(one.likeness(&coarse).detail > 0.96);
        assert!(one.sketch().may_match(&coarse.sketch()));
        let bright = one.likeness(&scene(1, |v| v * 1.25));
        assert!(bright.detail > 0.95 && bright.tone > 14.0, "{bright:?}");
        for other in 2..40 {
            let other = scene(other, |v| v);
            assert!(one.likeness(&other).detail < 0.7);
            assert!(!one.sketch().may_match(&other.sketch()));
        }
    }

    #[test]
    fn a_small_copy_can_be_looked_at() {
        let red = Small::of(64, vec![[200u8, 30, 40]; 64 * 64].into_iter());
        let bmp = red.bmp();
        assert_eq!((&bmp[..2], bmp.len()), (&b"BM"[..], 54 + 32 * 32 * 3));
        let near = |a: u8, b: u8| a.abs_diff(b) <= 3;
        assert!(
            near(bmp[54], 40) && near(bmp[55], 30) && near(bmp[56], 200),
            "{:?}",
            &bmp[54..57]
        );
    }

    #[test]
    fn a_picture_is_turned_and_turned_back() {
        let one = scene(3, |v| v);
        for (there, back) in [(2, 2), (3, 3), (4, 4), (5, 5), (6, 8), (7, 7), (8, 6)] {
            assert_ne!(one.turned(there), one);
            assert_eq!(one.turned(there).turned(back), one, "{there}");
        }
    }
}
