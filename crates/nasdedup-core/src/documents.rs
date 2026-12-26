//! Documents with much the same text: drafts, copies in another format, letters written from the
//! same one. For keeping order; nothing here is ever counted as a copy.
//!
//! A document is compared by its words, whatever it was written with. Every run of
//! [`RUN`] words gets a number, and of all these numbers a document keeps [`HANDS`] in
//! a way that two documents have as many of them in common as they share of their
//! text (MinHash). Layout, pictures and formulas are not looked at, and a scan without
//! text cannot be compared.
//!
//! Families are made around the newest document: each other one belongs to the newest it is
//! at least [`SIMILAR`] percent like. So a family does not grow from a letter to a bill by way
//! of all that lies between.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::Hasher;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::alike::{known, stored, Known, Place};
use crate::db::Db;
use crate::handler::{Look, LookKind};

pub(crate) const NAME: &str = "documents";

/// What a handler finds out about a document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Facts {
    /// `PDF`, `Word` and so on.
    pub format: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub words: u64,
    /// How it begins.
    pub start: String,
    /// SHA-256 of all its words; none when it has none.
    pub text: Option<String>,
}

const RUN: usize = 4;
const HANDS: usize = 128;
/// Documents that have all of any so many in common are compared: at half the same text nine of
/// ten pairs are found, at two thirds all but a few of a thousand.
const BAND: usize = 4;
/// Shorter ones are only compared as a whole.
const LEAST_WORDS: usize = 24;
/// Percent of the text.
const SIMILAR: u32 = 50;
/// More documents than this in one band have a form in common, not a text.
const CROWD: usize = 200;
/// Letters kept of its beginning, and of title and author.
const START: usize = 100;

/// FNV-1a, which is the same on every machine and in every version.
struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ *b as u64).wrapping_mul(0x0100_0000_01B3);
        }
    }
}

/// Reads a document's words as they come, and keeps nothing of them.
pub struct Reader {
    /// A word that may go on.
    word: String,
    last: [u64; RUN],
    words: u64,
    all: Sha256,
    hands: [u32; HANDS],
    start: String,
}

impl Default for Reader {
    fn default() -> Self {
        Reader {
            word: String::new(),
            last: [0; RUN],
            words: 0,
            all: Sha256::new(),
            hands: [u32::MAX; HANDS],
            start: String::new(),
        }
    }
}

impl Reader {
    pub fn text(&mut self, text: &str) {
        for c in text.chars() {
            if self.start.chars().count() < START {
                let gap = c.is_whitespace() || c.is_control();
                if !gap {
                    self.start.push(c);
                } else if !self.start.is_empty() && !self.start.ends_with(' ') {
                    self.start.push(' ');
                }
            }
            // A soft hyphen is no part of a word.
            if c == '\u{ad}' {
                continue;
            }
            if c.is_alphanumeric() && self.word.len() < 200 {
                self.word.extend(c.to_lowercase());
            } else {
                self.end_word();
            }
        }
    }

    /// Between paragraphs, cells and pages.
    pub fn end_word(&mut self) {
        if self.word.is_empty() {
            return;
        }
        self.all.update(self.word.as_bytes());
        self.all.update(b" ");
        let mut hash = Fnv(0xCBF2_9CE4_8422_2325);
        hash.write(self.word.as_bytes());
        self.word.clear();
        self.last.rotate_left(1);
        self.last[RUN - 1] = hash.finish();
        self.words += 1;
        if self.words < RUN as u64 {
            return;
        }
        let mut run = Fnv(0xCBF2_9CE4_8422_2325);
        self.last.iter().for_each(|w| run.write(&w.to_le_bytes()));
        let mut n = run.finish();
        for hand in &mut self.hands {
            // Another number for each hand: SplitMix64.
            n = n.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = n;
            z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
            *hand = (*hand).min((z ^ z >> 31) as u32);
        }
    }

    pub fn finish(mut self, format: &str, title: Option<String>, author: Option<String>) -> Look {
        self.end_word();
        let short = |s: Option<String>| {
            let s: String = s?.trim().chars().take(START).collect();
            (!s.is_empty()).then_some(s)
        };
        let facts = Facts {
            format: format.into(),
            title: short(title),
            author: short(author),
            words: self.words,
            start: self.start.trim().to_string(),
            text: (self.words > 0).then(|| crate::hash::hex(&self.all.finalize())),
        };
        Look {
            kind: LookKind::Document,
            facts: serde_json::to_string(&facts).expect("plain fields"),
            print: match self.words >= LEAST_WORDS as u64 {
                true => self.hands.to_vec(),
                false => Vec::new(),
            },
        }
    }
}

/// Percent of the text that two have in common.
fn alike(a: &[u32], b: &[u32]) -> u32 {
    if a.len() != HANDS || b.len() != HANDS {
        return 0;
    }
    let same = a.iter().zip(b).filter(|(x, y)| x == y).count();
    (same * 100 / HANDS) as u32
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub file: Place,
    pub facts: Facts,
    /// Of the text of the newest; 100 when all words are the same.
    pub percent: u32,
    pub same_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FamilyRow {
    /// The newest first, then those most like it.
    pub drafts: Vec<Draft>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentReport {
    pub rows: Vec<FamilyRow>,
    /// Documents that were read, and those of them without any text.
    pub files: u64,
    pub without_text: u64,
    /// Families, also those `rows` has no room for, and the documents in them.
    pub families: u64,
    pub alike: u64,
}

const FAMILIES: usize = 10_000;

/// What the last scan's refresh found.
pub fn documents(db: &Db) -> Result<DocumentReport> {
    match stored(db, NAME)? {
        Some(report) => Ok(report),
        None if db.kept_only => Ok(DocumentReport::default()),
        None => Ok(work_out(db, &|| false)?.unwrap_or_default()),
    }
}

/// `None` when stopped.
pub(crate) fn work_out(db: &Db, stopped: &dyn Fn() -> bool) -> Result<Option<DocumentReport>> {
    let mut all: Vec<Known<Facts>> = known(&db.conn, "document", true)?;
    let changed = |k: &Known<Facts>| k.files.iter().filter_map(|f| f.changed_at).max();
    all.sort_by_key(|k| std::cmp::Reverse(changed(k)));
    let mut report = DocumentReport {
        files: all.iter().map(|k| k.files.len() as u64).sum(),
        ..DocumentReport::default()
    };
    let no_text = all.iter().filter(|k| k.facts.text.is_none());
    report.without_text = no_text.map(|k| k.files.len() as u64).sum();
    let Some(families) = families(&all, stopped) else {
        return Ok(None);
    };
    for (newest, others) in families {
        let first = &all[newest];
        let mut drafts = Vec::new();
        let members = std::iter::once((newest, 100)).chain(others);
        for (i, percent) in members {
            for file in &all[i].files {
                drafts.push(Draft {
                    file: file.clone(),
                    facts: all[i].facts.clone(),
                    percent,
                    same_text: all[i].facts.text == first.facts.text,
                });
            }
        }
        report.families += 1;
        report.alike += drafts.len() as u64;
        report.rows.push(FamilyRow { drafts });
    }
    report
        .rows
        .sort_by_key(|r| std::cmp::Reverse(r.drafts.len()));
    report.rows.truncate(FAMILIES);
    Ok(Some(report))
}

type Family = (usize, Vec<(usize, u32)>);

/// `all` with the newest first. Exact copies are one entry of it already, and make no family.
fn families(all: &[Known<Facts>], stopped: &dyn Fn() -> bool) -> Option<Vec<Family>> {
    let mut bands: HashMap<(usize, &[u32]), Vec<usize>> = HashMap::new();
    let mut texts: HashMap<&str, usize> = HashMap::new();
    let mut members: BTreeMap<usize, Vec<(usize, u32)>> = BTreeMap::new();
    for (i, k) in all.iter().enumerate() {
        if i % 256 == 0 && stopped() {
            return None;
        }
        let Some(text) = &k.facts.text else {
            continue;
        };
        // Only those that began a family are looked for.
        if let Some(first) = texts.get(text.as_str()) {
            members.entry(*first).or_default().push((i, 100));
            continue;
        }
        let keys = || k.print.chunks(BAND).enumerate();
        let near: HashSet<usize> = keys()
            .filter_map(|key| bands.get(&key))
            .filter(|found| found.len() <= CROWD)
            .flatten()
            .copied()
            .collect();
        let near = near
            .into_iter()
            .map(|n| (alike(&all[n].print, &k.print), n));
        // The most alike, and of those the newest.
        let best = near.max_by_key(|(percent, n)| (*percent, std::cmp::Reverse(*n)));
        match best.filter(|(percent, _)| *percent >= SIMILAR) {
            // Few words may differ too little to show, but they are not the same.
            Some((percent, n)) => members.entry(n).or_default().push((i, percent.min(99))),
            None => {
                texts.insert(text, i);
                for key in keys() {
                    bands.entry(key).or_default().push(i);
                }
            }
        }
    }
    let sorted = members.into_iter().map(|(first, mut others)| {
        others.sort_by_key(|(i, percent)| (std::cmp::Reverse(*percent), *i));
        (first, others)
    });
    Some(sorted.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: &str, changed_at: i64) -> Known<Facts> {
        let mut reader = Reader::default();
        // In pieces, as they come out of a file.
        let (a, b) = text.split_at(text.len() / 2);
        reader.text(a);
        reader.text(b);
        let look = reader.finish("Text", None, None);
        assert!(look.is_sound());
        Known {
            hash: Vec::new(),
            facts: serde_json::from_str(&look.facts).unwrap(),
            print: look.print,
            files: vec![Place {
                volume_id: "v".into(),
                path: changed_at.to_string(),
                bytes: 1,
                changed_at: Some(changed_at),

                title: 0,
            }],
        }
    }

    // M7: a draft, the same text laid out otherwise, and another document.
    #[test]
    fn drafts_of_one_document_are_a_family() {
        let words = |from: u32, to: u32| {
            let all: Vec<String> = (from..to)
                .map(|n| format!("word{}", n * 7919 % 1000))
                .collect();
            all.join(" ")
        };
        let last = words(0, 400);
        let laid_out = last.replace(' ', ",\n\t").to_uppercase();
        let draft = format!("{} {}", words(0, 330), words(900, 950));
        let all = [
            document(&last, 9),
            document(&laid_out, 8),
            document(&draft, 7),
            document(&words(500, 900), 6),
            document("too short", 5),
            document("too short", 4),
            document("", 3),
            document("", 2),
        ];
        let found = families(&all, &|| false).unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        let (newest, others) = &found[0];
        assert_eq!((*newest, others[0]), (0, (1, 100)));
        assert!(
            others[1].0 == 2 && (60..95).contains(&others[1].1),
            "{others:?}"
        );
        assert_eq!(found[1], (4, vec![(5, 100)]));
        assert_eq!(all[0].facts.words, 400);
        assert!(all[0].facts.start.starts_with("word0 word919"));
    }
}
