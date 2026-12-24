//! Numbers and dates the way the user's Windows settings write them.

use nasdedup_controller::table::Locale;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, DATE_SHORTDATE, LOCALE_STHOUSAND,
    TIME_NOSECONDS,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// 1601 to 1970, in seconds.
const EPOCH_DIFF: i64 = 11_644_473_600;

pub struct UserLocale {
    thousands: String,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

impl UserLocale {
    pub fn new() -> Self {
        let mut buf = [0u16; 8];
        // SAFETY: a query into a local buffer; a null name is the user's locale.
        unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_STHOUSAND, Some(&mut buf)) };
        UserLocale {
            thousands: from_wide(&buf),
        }
    }
}

fn group(n: u64, separator: &str) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(separator);
        }
        out.push(d);
    }
    out
}

impl Locale for UserLocale {
    fn count(&self, n: u64) -> String {
        group(n, &self.thousands)
    }

    fn time(&self, unix: i64) -> String {
        let ticks = ((unix + EPOCH_DIFF).max(0) as u64).saturating_mul(10_000_000);
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        let (mut date, mut time) = ([0u16; 80], [0u16; 80]);
        // SAFETY: plain conversions between local structs and into local buffers.
        unsafe {
            if FileTimeToSystemTime(&ft, &mut utc).is_err()
                || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
            {
                return String::new();
            }
            let null = PCWSTR::null();
            GetDateFormatEx(
                null,
                DATE_SHORTDATE,
                Some(&local),
                null,
                Some(&mut date),
                null,
            );
            GetTimeFormatEx(null, TIME_NOSECONDS, Some(&local), null, Some(&mut time));
        }
        format!("{} {}", from_wide(&date), from_wide(&time))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digits_are_grouped_in_threes() {
        for (n, want) in [
            (0, "0"),
            (999, "999"),
            (1000, "1,000"),
            (1234567, "1,234,567"),
        ] {
            assert_eq!(group(n, ","), want);
        }
        assert!(UserLocale::new().time(1_766_400_000).contains("25"));
    }
}
