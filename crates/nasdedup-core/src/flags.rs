//! Expansion flags: which rolled-up (level 0) folders are worth a closer look
//! (docs/BRIEF.md, "Expansion flags"). Worked out after each completed scan and
//! shown in reports; nothing acts on them.

use anyhow::Result;
use rusqlite::{params, Connection};

use crate::rules::Expansion;

/// Growth by a percentage only counts from here: a folder that doubles to 2 KiB is not news.
const GROWTH_FLOOR: u64 = 16 << 20;

struct Folder {
    entry_id: i64,
    bytes: u64,
    /// Its size at the last completed scan before this one that rolled it up.
    before: Option<u64>,
}

/// The reasons one folder is flagged, given its rank by size (0 is the largest).
fn reasons(
    f: &Folder,
    rank: usize,
    capacity: Option<u64>,
    e: &Expansion,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(cap) = capacity.filter(|c| *c > 0) {
        let share = f.bytes as u128 * 100;
        if share >= cap as u128 * e.volume_percent as u128 {
            let percent = share as f64 / cap as f64;
            out.push(("volume-share", format!("{percent:.1}% of the volume")));
        }
    }
    if rank < e.largest && f.bytes > 0 {
        out.push(("largest", format!("number {} by size", rank + 1)));
    }
    if let Some(before) = f.before {
        let grown = f.bytes.saturating_sub(before);
        let by_share = grown as u128 * 100 > before as u128 * e.growth_percent as u128;
        if grown > e.growth_bytes || (by_share && grown >= GROWTH_FLOOR) {
            out.push((
                "growth",
                format!("{grown} bytes more than at the last scan"),
            ));
        }
    }
    out
}

pub(crate) fn record(
    conn: &mut Connection,
    scan: i64,
    volume_id: &str,
    capacity: Option<u64>,
    expansion: &Expansion,
) -> Result<()> {
    let folders: Vec<Folder> = conn
        .prepare(
            "SELECT e.entry_id, e.rollup_bytes,
                    (SELECT r.bytes FROM rollups r JOIN scans s ON s.scan_id = r.scan_id
                     WHERE r.entry_id = e.entry_id AND r.scan_id < ?2 AND s.completed = 1
                       AND e.last_scan = ?2
                     ORDER BY r.scan_id DESC LIMIT 1)
             FROM entries e
             WHERE e.volume_id = ?1 AND e.deleted_in_scan IS NULL AND e.kind = 'dir'
               AND e.rollup_bytes IS NOT NULL
             ORDER BY e.rollup_bytes DESC, e.entry_id",
        )?
        .query_map(params![volume_id, scan], |r| {
            Ok(Folder {
                entry_id: r.get(0)?,
                bytes: r.get::<_, i64>(1)? as u64,
                before: r.get::<_, Option<i64>>(2)?.map(|b| b as u64),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let tx = conn.transaction()?;
    for (rank, f) in folders.iter().enumerate() {
        for (reason, detail) in reasons(f, rank, capacity, expansion) {
            tx.execute(
                "INSERT INTO expansion_flags (scan_id, entry_id, reason, detail)
                 VALUES (?1, ?2, ?3, ?4)",
                params![scan, f.entry_id, reason, detail],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why(bytes: u64, before: Option<u64>, rank: usize, cap: u64) -> Vec<&'static str> {
        let f = Folder {
            entry_id: 1,
            bytes,
            before,
        };
        reasons(&f, rank, Some(cap), &Expansion::default())
            .into_iter()
            .map(|r| r.0)
            .collect()
    }

    // The brief's three reasons: 2% of capacity, top 20, growth since the last completed scan.
    #[test]
    fn each_reason_stands_on_its_own() {
        const G: u64 = 1 << 30;
        assert_eq!(why(2 * G, None, 20, 100 * G), ["volume-share"]);
        assert!(why(2 * G - 1, None, 20, 100 * G).is_empty());
        assert_eq!(why(5, None, 19, 100 * G), ["largest"]);
        assert_eq!(why(10 * G + 1, Some(9 * G), 20, 1000 * G), ["growth"]);
        assert!(why(10 * G, Some(9 * G), 20, 1000 * G).is_empty());
        assert_eq!(why(40 << 20, Some(20 << 20), 20, 1000 * G), ["growth"]);
        assert!(
            why(4096, Some(1024), 20, 1000 * G).is_empty(),
            "too small to matter"
        );
        assert!(why(1024, Some(4096), 20, 1000 * G).is_empty(), "it shrank");
    }
}
