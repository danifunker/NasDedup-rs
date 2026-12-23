//! A report as a shell draws it: typed cells, so sizes and dates sort by value
//! and each shell words them in its system's own way.

use std::cmp::Ordering;

/// How a shell writes numbers and dates; each uses its system's settings.
pub trait Locale {
    fn count(&self, n: u64) -> String;
    /// A moment in Unix seconds, in local time.
    fn time(&self, unix: i64) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cell {
    Text(String),
    /// Bytes; `None` when not known.
    Size(Option<u64>),
    Count(u64),
    /// Unix seconds; `None` for never.
    Time(Option<i64>),
}

impl Cell {
    pub fn text(&self, locale: &dyn Locale) -> String {
        match self {
            Cell::Text(t) => t.clone(),
            Cell::Size(Some(b)) => format_size(*b),
            Cell::Size(None) => "Not known".into(),
            Cell::Count(n) => locale.count(*n),
            Cell::Time(Some(t)) => locale.time(*t),
            Cell::Time(None) => "Never".into(),
        }
    }

    fn compare(&self, other: &Cell) -> Ordering {
        match (self, other) {
            (Cell::Text(a), Cell::Text(b)) => a.to_lowercase().cmp(&b.to_lowercase()),
            (Cell::Size(a), Cell::Size(b)) => a.cmp(b),
            (Cell::Count(a), Cell::Count(b)) => a.cmp(b),
            (Cell::Time(a), Cell::Time(b)) => a.cmp(b),
            _ => Ordering::Equal,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub title: &'static str,
    /// Width in average characters.
    pub width: u16,
    /// Numbers line up on the right.
    pub right: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Names the row across refreshes and sorting; never shown.
    pub key: String,
    pub cells: Vec<Cell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
}

impl Table {
    pub(crate) fn sort(&mut self, by: Sort) {
        // Stable, so equal rows keep the order the report gave them.
        self.rows.sort_by(|a, b| {
            let order = match (a.cells.get(by.column), b.cells.get(by.column)) {
                (Some(a), Some(b)) => a.compare(b),
                _ => Ordering::Equal,
            };
            if by.descending {
                order.reverse()
            } else {
                order
            }
        });
    }
}

/// Bytes as a short human figure, binary units.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1023), "1023 B");
        assert_eq!(format_size(1536), "1.5 KiB");
        assert_eq!(format_size(5 * 1024 * 1024 * 1024), "5.0 GiB");
    }

    #[test]
    fn sizes_sort_by_value_and_ties_keep_their_order() {
        let row = |key: &str, size| Row {
            key: key.into(),
            cells: vec![Cell::Size(size)],
        };
        let mut t = Table {
            columns: Vec::new(),
            rows: vec![
                row("a", Some(900)),
                row("b", Some(2048)),
                row("c", Some(900)),
                row("d", None),
            ],
        };
        t.sort(Sort {
            column: 0,
            descending: true,
        });
        let keys: Vec<_> = t.rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["b", "a", "c", "d"]);
    }
}
