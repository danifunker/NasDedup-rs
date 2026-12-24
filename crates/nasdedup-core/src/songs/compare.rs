//! Whether two recordings are the same, by their fingerprints alone.
//!
//! A fingerprint has eight numbers a second, whose bits say how the pitches change; loudness is
//! not in them. One song is cut into pieces of eight seconds, and for each the place in
//! the other song is looked for where it fits. That gives how much of each is in the
//! other, and how well the pieces fit.
//!
//! The limits were measured on 628 pairs of versions of 30 songs: the same recording agrees in
//! 0.90 of its bits or more, whatever the format and also when remastered; another mix with the
//! same voice in 0.80 to 0.88, in some places; other recordings nowhere.

use std::collections::{BTreeMap, HashMap};

/// Numbers in one piece: eight seconds.
const PIECE: usize = 65;
/// Less than this, five seconds, is not compared at all.
const LEAST: usize = 40;
/// Bits that agree in a piece that is in both. By chance it is a half.
const FITS: f64 = 0.78;
/// Places tried for each piece, those that most numbers speak for.
const PLACES: usize = 12;
/// A number that comes more often than this in one song is a tone that is held, or silence.
const COMMON: usize = 40;

/// How much of a song has to be in the other, in percent, for it to be all there.
const ALL: u8 = 93;
/// And how well it has to fit to be the same recording.
const SAME: f64 = 0.89;
/// Less in common than this is a sample or a chance.
const SOME: u8 = 20;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Likeness {
    /// Percent of the first that is in the second, and the other way round.
    pub first: u8,
    pub second: u8,
    /// Bits that agree there, 0 to 1.
    pub fit: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Same,
    /// All of one is in the other, which goes on.
    PartOf,
    /// Both are there from beginning to end, but not quite the same.
    Unsure,
    /// They have parts in common.
    OtherMix,
    Different,
}

impl Likeness {
    pub fn verdict(&self) -> Verdict {
        let (least, most) = (self.first.min(self.second), self.first.max(self.second));
        match () {
            _ if most < SOME => Verdict::Different,
            _ if least >= ALL && self.fit >= SAME => Verdict::Same,
            _ if most >= ALL && self.fit >= SAME => Verdict::PartOf,
            _ if least >= ALL => Verdict::Unsure,
            _ => Verdict::OtherMix,
        }
    }
}

pub fn compare(a: &[u32], b: &[u32]) -> Likeness {
    let ((first, fit), (second, other)) = (inside(a, b), inside(b, a));
    Likeness {
        first,
        second,
        fit: fit.max(other),
    }
}

/// How much of one song is in another, in percent, and how well it fits there.
fn inside(a: &[u32], b: &[u32]) -> (u8, f64) {
    let piece = PIECE.min(a.len()).min(b.len());
    if piece < LEAST {
        return (0, 0.0);
    }
    let mut places: HashMap<u32, Vec<u32>> = HashMap::new();
    for (j, n) in b.iter().enumerate() {
        // The upper bits, of which fewer change than of all.
        places.entry(n >> 12).or_default().push(j as u32);
    }
    let mut votes: BTreeMap<isize, u32> = BTreeMap::new();
    for (i, n) in a.iter().enumerate() {
        let found = places.get(&(n >> 12)).filter(|f| f.len() < COMMON);
        for j in found.into_iter().flatten() {
            *votes.entry(*j as isize - i as isize).or_default() += 1;
        }
    }
    let mut best: Vec<(u32, isize)> = votes.into_iter().map(|(off, n)| (n, off)).collect();
    best.sort_unstable_by(|x, y| y.cmp(x));
    let mut offsets: Vec<isize> = best
        .iter()
        .take(PLACES)
        .flat_map(|(_, off)| [off - 1, *off, off + 1])
        .collect();
    offsets.sort_unstable();
    offsets.dedup();
    let (mut all, mut fitting, mut sum) = (0u32, 0u32, 0.0);
    for (n, part) in a.chunks_exact(piece).enumerate() {
        // Silence fits any other silence, and says nothing.
        if part.windows(2).filter(|w| w[0] != w[1]).count() < piece / 8 {
            continue;
        }
        all += 1;
        let at = (n * piece) as isize;
        let there = offsets.iter().filter_map(|off| {
            let from = usize::try_from(at + off).ok()?;
            Some(agreement(part, b.get(from..from + piece)?))
        });
        let best = there.fold(0.0, f64::max);
        if best >= FITS {
            fitting += 1;
            sum += best;
        }
    }
    if fitting == 0 {
        return (0, 0.0);
    }
    ((fitting * 100 / all) as u8, sum / fitting as f64)
}

fn agreement(a: &[u32], b: &[u32]) -> f64 {
    let same: u32 = a.iter().zip(b).map(|(x, y)| (x ^ y).count_zeros()).sum();
    same as f64 / (a.len() * 32) as f64
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn noise(len: usize, mut seed: u32) -> Vec<u32> {
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        (0..len).map(|_| next()).collect()
    }

    /// With `bits` of every number changed in three of four of them.
    pub fn near(song: &[u32], bits: u32) -> Vec<u32> {
        let changed = song.iter().enumerate();
        changed
            .map(|(i, n)| if i % 4 == 0 { *n } else { n ^ bits })
            .collect()
    }

    #[test]
    fn a_recording_is_known_wherever_it_begins_and_however_it_is_packed() {
        let song = noise(1500, 7);
        assert_eq!(compare(&song, &song).verdict(), Verdict::Same);
        // A second of silence in front, and three bits of each number other than before.
        let mut other = vec![5; 9];
        other.extend(near(&song, 0b1011));
        assert_eq!(compare(&song, &other).verdict(), Verdict::Same);
        let stranger = compare(&song, &noise(1500, 99));
        assert_eq!(stranger.verdict(), Verdict::Different);
        assert_eq!(compare(&[], &song).verdict(), Verdict::Different);
        assert_eq!(compare(&[1; 900], &[1; 900]).verdict(), Verdict::Different);
    }

    #[test]
    fn a_cut_another_mix_and_a_doubtful_one_are_told_apart() {
        let song = noise(1560, 7);
        let part = compare(&song[..780], &song);
        assert_eq!((part.first, part.second), (100, 50));
        assert_eq!(part.verdict(), Verdict::PartOf);
        // The same voice for half of the time, over other music, and in another place.
        let mut mix = noise(400, 21);
        mix.extend(near(&song[390..1170], 0x0078_000F));
        mix.extend(noise(300, 22));
        assert_eq!(compare(&song, &mix).verdict(), Verdict::OtherMix);
        let doubtful = compare(&song, &near(&song, 0x003F_0000));
        assert_eq!(doubtful.verdict(), Verdict::Unsure, "{doubtful:?}");
    }
}
