//! Whether two videos show the same, by the rhythm of their bytes alone.
//!
//! The mean size of the pictures in each half second goes up and down with what is shown, and does
//! so in every version. What counts is each half second against those around it. Two rhythms are laid
//! over each other at every shift, by a Fourier transform; the best shifts give a **score**: how
//! far they agree beyond chance, in standard deviations. Then each half minute is looked at
//! where the best shifts put it, which tells how much of one is in the other.
//!
//! Measured on 76 files, 2850 pairs: versions of one episode score 16 or more, whether H.264 or
//! HEVC, 480 to 1080 lines, television or web; other pairs 11 at most, also other episodes of one series.

use std::collections::HashMap;
use std::sync::Arc;

use rayon::prelude::*;
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// Half seconds kept: eight hours.
const MOST: usize = 8 * 7200;
const HALF_SECOND_MS: u64 = 500;
/// Half seconds in the piece that is looked at: half a minute.
const PIECE: usize = 60;
/// Less than this, a minute and a half, has no rhythm to speak of.
pub const LEAST: usize = 180;
/// A piece agrees that is this much alike; by chance it is none.
const FITS: f32 = 0.35;
/// Shifts that are tried for the pieces: a break for advertising moves all behind it.
const SHIFTS: usize = 6;

/// From this score on two videos have something in common, and from this one it is certain.
pub const DOUBTFUL: f32 = 9.0;
pub const CERTAIN: f32 = 12.0;

/// Collects the pictures' bytes.
#[derive(Debug, Clone, Default)]
pub struct Rhythm(Vec<(u64, u32)>);

impl Rhythm {
    pub fn add(&mut self, at_ms: u64, bytes: u64) {
        let at = (at_ms / HALF_SECOND_MS).min(MOST as u64) as usize;
        if at == MOST {
            return;
        }
        if self.0.len() <= at {
            self.0.resize(at + 1, (0, 0));
        }
        self.0[at].0 += bytes.min(1 << 40);
        self.0[at].1 = self.0[at].1.saturating_add(1);
    }

    /// One byte for each half second, a twelfth of a doubling apart; four to a number.
    pub fn print(&self) -> Vec<u32> {
        let byte = |(bytes, count): &(u64, u32)| match count {
            0 => 0,
            n => {
                let mean = *bytes as f32 / *n as f32 + 20.0;
                ((mean.log2() - 4.0) * 12.0).clamp(1.0, 255.0) as u8
            }
        };
        let bytes: Vec<u8> = self.0.iter().map(byte).collect();
        let whole = |c: &[u8]| {
            let mut four = [0; 4];
            four[..c.len()].copy_from_slice(c);
            u32::from_le_bytes(four)
        };
        bytes.chunks(4).map(whole).collect()
    }
}

/// A rhythm made ready to be compared: each half second against those around it.
pub fn beats(print: &[u32]) -> Vec<f32> {
    let bytes: Vec<f32> = print
        .iter()
        .flat_map(|n| n.to_le_bytes())
        .map(f32::from)
        .collect();
    let end = bytes.iter().rposition(|b| *b > 0.0).map_or(0, |at| at + 1);
    let bytes = &bytes[..end];
    let around = |at: usize, reach: usize| at.saturating_sub(reach)..(at + reach + 1).min(end);
    let mut near = Vec::new();
    let raised: Vec<f32> = (0..end)
        .map(|i| {
            near.clear();
            near.extend_from_slice(&bytes[around(i, 16)]);
            let middle = near.len() / 2;
            let (_, median, _) = near.select_nth_unstable_by(middle, f32::total_cmp);
            match bytes[i] {
                0.0 => 0.0,
                b => b - *median,
            }
        })
        .collect();
    // A busy stretch must not count more than a quiet one.
    let mut sums = vec![0.0f64];
    raised
        .iter()
        .for_each(|r| sums.push(sums[sums.len() - 1] + r.abs() as f64));
    let mut out: Vec<f32> = (0..end)
        .map(|i| {
            let near = around(i, 30);
            let mean = (sums[near.end] - sums[near.start]) as f32 / near.len() as f32;
            (raised[i] / (mean + 1.4)).clamp(-3.0, 3.0)
        })
        .collect();
    let mean = out.iter().sum::<f32>() / end.max(1) as f32;
    let spread = out.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / end.max(1) as f32;
    let spread = spread.sqrt().max(1e-3);
    out.iter_mut().for_each(|x| *x = (*x - mean) / spread);
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Likeness {
    /// Percent of the first that is in the second, and the other way round.
    pub first: u8,
    pub second: u8,
    pub score: f32,
}

/// There and back.
type Plans = (Arc<dyn RealToComplex<f32>>, Arc<dyn ComplexToReal<f32>>);
type Spectrum = Arc<Vec<Complex<f32>>>;

/// Compares many with many; keeps what it worked out of each for a while.
#[derive(Default)]
pub struct Comparer {
    planner: RealFftPlanner<f32>,
    plans: HashMap<usize, Plans>,
    known: HashMap<(usize, usize), Spectrum>,
    held: usize,
}

impl Comparer {
    /// Numbers kept, eight bytes each: 160 MB, enough for all episodes of one length of a large
    /// collection.
    const KEPT: usize = 20_000_000;

    fn spectrum(&mut self, id: usize, beats: &[f32], size: usize) -> Spectrum {
        if let Some(known) = self.known.get(&(id, size)) {
            return Arc::clone(known);
        }
        let forward = Arc::clone(&self.plan(size).0);
        let mut real = beats.to_vec();
        real.resize(size, 0.0);
        let mut out = forward.make_output_vec();
        // It can only fail when the lengths are wrong.
        let _ = forward.process(&mut real, &mut out);
        let out = Arc::new(out);
        if self.held + out.len() > Self::KEPT {
            self.known.clear();
            self.held = 0;
        }
        self.held += out.len();
        self.known.insert((id, size), Arc::clone(&out));
        out
    }

    fn plan(&mut self, size: usize) -> &Plans {
        let planner = &mut self.planner;
        self.plans.entry(size).or_insert_with(|| {
            (
                planner.plan_fft_forward(size),
                planner.plan_fft_inverse(size),
            )
        })
    }

    /// Compare one with others by their beats; the numbers name them. What has nothing in common is
    /// not in the answer.
    pub fn compare(
        &mut self,
        (one, a): (usize, &[f32]),
        others: &[(usize, &[f32])],
    ) -> Vec<(usize, Likeness)> {
        let long_enough = |b: &&(usize, &[f32])| a.len().min(b.1.len()) >= LEAST;
        let ready: Vec<_> = others
            .iter()
            .filter(long_enough)
            .map(|(other, b)| {
                let size = (a.len() + b.len()).next_power_of_two();
                let (x, y) = (self.spectrum(one, a, size), self.spectrum(*other, b, size));
                (*other, *b, x, y, size, Arc::clone(&self.plan(size).1))
            })
            .collect();
        let compared = ready.par_iter().filter_map(|(other, b, x, y, size, back)| {
            let mut both: Vec<Complex<f32>> =
                x.iter().zip(&**y).map(|(x, y)| x.conj() * y).collect();
            let mut sums = back.make_output_vec();
            let _ = back.process(&mut both, &mut sums);
            Some((*other, likeness(a, b, &sums, *size)?))
        });
        compared.collect()
    }
}

/// What the sums at every shift say of two; `None` when nothing is in common.
fn likeness(a: &[f32], b: &[f32], sums: &[f32], size: usize) -> Option<Likeness> {
    // At a shift of `s`, `a[i]` lies over `b[i + s]`.
    let least = (a.len().min(b.len()) / 3).max(1) as isize;
    let (la, lb) = (a.len() as isize, b.len() as isize);
    let score = |s: isize| {
        let over = la.min(lb - s) - (-s).max(0);
        let sum = sums[s.rem_euclid(size as isize) as usize] / size as f32;
        if over < least {
            f32::MIN
        } else {
            sum / (over as f32).sqrt()
        }
    };
    let mut best: Vec<(f32, isize)> = Vec::new();
    for s in least - la..=lb - least {
        let new = score(s);
        if best.len() == SHIFTS && new <= best[SHIFTS - 1].0 {
            continue;
        }
        // Of neighbours only the best counts.
        match best.iter().position(|(_, at)| (at - s).abs() <= 3) {
            Some(at) if best[at].0 >= new => continue,
            Some(at) => best[at] = (new, s),
            None => best.push((new, s)),
        }
        best.sort_by(|x, y| y.0.total_cmp(&x.0));
        best.truncate(SHIFTS);
    }
    let peak = best.first()?.0;
    if peak < DOUBTFUL {
        return None;
    }
    let shifts: Vec<isize> = best.iter().map(|(_, s)| *s).collect();
    let back: Vec<isize> = shifts.iter().map(|s| -s).collect();
    Some(Likeness {
        first: inside(a, b, &shifts),
        second: inside(b, a, &back),
        score: peak,
    })
}

/// How much of one is in the other at one of these shifts, in percent.
fn inside(a: &[f32], b: &[f32], shifts: &[isize]) -> u8 {
    let (mut all, mut there) = (0, 0);
    for (n, piece) in a.chunks_exact(PIECE).enumerate() {
        let at = (n * PIECE) as isize;
        let near = shifts.iter().flat_map(|s| [s - 1, *s, s + 1]);
        let fits = near.filter_map(|s| {
            let from = usize::try_from(at + s).ok()?;
            Some(alike(piece, b.get(from..from + PIECE)?))
        });
        all += 1;
        there += u32::from(fits.fold(0.0, f32::max) >= FITS);
    }
    (there * 100 / all.max(1)) as u8
}

/// The correlation of two pieces.
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len() as f32;
    let (ma, mb) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
    let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x - ma, y - mb);
        (ab, aa, bb) = (ab + x * y, aa + x * x, bb + y * y);
    }
    let both = (aa * bb).sqrt();
    if both < 1e-3 {
        0.0
    } else {
        ab / both
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A made-up film: scenes of random length and size. `version` changes how it is packed.
    pub fn film(halves: usize, seed: u64, version: u64) -> Vec<u32> {
        let random = |x: u64| {
            let x = (x ^ (x >> 31)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            ((x ^ (x >> 32)) & 0xFFFF) as f64 / 65535.0
        };
        let mut rhythm = Rhythm::default();
        for i in 0..halves as u64 {
            let scene = 2000.0 * (1.0 + 4.0 * random((seed << 40) + i));
            let size = scene * (0.7 + 0.6 * random((version << 50) + i)) / (1 + version) as f64;
            for picture in 0..12 {
                rhythm.add(i * 500 + picture * 41, size as u64);
            }
        }
        rhythm.print()
    }

    fn compared(a: &[u32], b: &[u32]) -> Option<Likeness> {
        let found = Comparer::default().compare((0, &beats(a)), &[(1, &beats(b))]);
        found.first().map(|f| f.1)
    }

    #[test]
    fn versions_of_a_film_agree_and_other_films_do_not() {
        let film_a = film(2600, 1, 0);
        let same = compared(&film_a, &film(2600, 1, 3)).unwrap();
        assert!(
            same.score > CERTAIN && same.first > 90 && same.second > 90,
            "{same:?}"
        );
        assert_eq!(compared(&film_a, &film(2600, 2, 0)), None);
        assert_eq!(compared(&film_a, &film_a[..20]), None);
    }

    #[test]
    fn a_cut_is_found_wherever_it_begins() {
        let long = film(3000, 5, 0);
        // Numbers hold four half seconds each.
        let part = compared(&long[250..500], &long).unwrap();
        assert!(
            part.first > 90 && (25..45).contains(&part.second),
            "{part:?}"
        );
        // A break of two minutes in the middle.
        let mut with_break = long[..400].to_vec();
        with_break.extend(film(240, 99, 0));
        with_break.extend(&long[400..]);
        let found = compared(&long, &with_break).unwrap();
        assert!(found.first > 90 && found.second > 80, "{found:?}");
    }
}
