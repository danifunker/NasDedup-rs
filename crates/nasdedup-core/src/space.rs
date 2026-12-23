//! Space accounting: what the OS says is used, what the scan saw, and what the
//! platform knows about the difference (docs/BRIEF.md, "Space accounting").

use std::collections::HashSet;
use std::path::Path;

use anyhow::Result;
use rusqlite::{params, Connection};

use crate::platform::{self, Kind, Measure, VolumeInfo};
use crate::rules::Rules;
use crate::scan::{now_secs, Counts};

/// Allocated bytes under a path, each hard-linked file once, never leaving its volume.
/// The flag is false when part of it could not be read, so the sum is a lower bound.
fn tally(root: &Path) -> (u64, bool) {
    let Ok(top) = platform::stat(root) else {
        return (0, false);
    };
    let (mut bytes, mut complete) = (top.allocated.unwrap_or(top.size), true);
    let mut links = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    if top.kind != Kind::Dir {
        return (bytes, true);
    }
    while let Some(dir) = stack.pop() {
        let Ok(listing) = std::fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        for path in listing.flatten().map(|e| e.path()) {
            let Ok(m) = platform::stat(&path) else {
                complete = false;
                continue;
            };
            if m.dev.is_some() && m.dev != top.dev {
                continue;
            }
            let first = match (&m.file_id, m.kind, m.nlink) {
                (Some(id), Kind::File, Some(2..)) => links.insert(id.clone()),
                _ => true,
            };
            if first {
                bytes += m.allocated.unwrap_or(m.size);
            }
            if m.kind == Kind::Dir {
                stack.push(path);
            }
        }
    }
    (bytes, complete)
}

// Whether the walk counted this path: nothing above it is excluded and it can be read.
fn was_scanned(path: &Path, mount_root: &Path, rules: &Rules) -> bool {
    let excluded = path
        .ancestors()
        .take_while(|p| p.starts_with(mount_root))
        .any(|p| rules.is_excluded(&platform::slashed(p)));
    !excluded && platform::stat(path).is_ok()
}

/// Store one scan's figures. The extras are only looked for when all that is mounted was scanned,
/// and the difference is only explained when that is the whole volume, not one share of it.
pub(crate) fn record(
    conn: &mut Connection,
    scan: i64,
    volume_id: &str,
    vol: &VolumeInfo,
    root: &Path,
    rules: &Rules,
    counts: &Counts,
) -> Result<()> {
    let mut items = Vec::new();
    if root == vol.mount_root {
        for c in platform::space_candidates(&vol.mount_root) {
            let (bytes, path, method) = match c.measure {
                Measure::Walk(path) => {
                    let (bytes, complete) = tally(&path);
                    let method = if complete {
                        c.method
                    } else {
                        format!(
                            "{}; part of it could not be read, so at least this",
                            c.method
                        )
                    };
                    (Some(bytes), Some(path), method)
                }
                Measure::Known(bytes, path) => (Some(bytes), path, c.method),
                Measure::Unknown => (None, None, c.method),
            };
            let in_scan = path.is_some_and(|p| was_scanned(&p, &vol.mount_root, rules));
            items.push((c.kind, c.detail, bytes, in_scan, method));
        }
    }
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO space (scan_id, volume_id, taken_at, whole_volume, capacity, free,
             scanned_bytes, scanned_allocated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            scan,
            volume_id,
            now_secs(),
            vol.is_all(root),
            vol.capacity.map(|v| v as i64),
            vol.free.map(|v| v as i64),
            (counts.bytes_unique + counts.rollup_bytes) as i64,
            counts.bytes_allocated as i64,
        ],
    )?;
    for (kind, detail, bytes, in_scan, method) in items {
        tx.execute(
            "INSERT INTO space_items (scan_id, kind, detail, bytes, in_scan, method)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![scan, kind, detail, bytes.map(|b| b as i64), in_scan, method],
        )?;
    }
    tx.commit()?;
    Ok(())
}
