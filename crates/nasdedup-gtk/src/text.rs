//! Numbers and dates the way the user's locale writes them.

use gtk::glib;
use nasdedup_controller::table::Locale;

pub struct UserLocale {
    thousands: String,
}

impl UserLocale {
    /// GTK has set the program to the user's locale by then.
    pub fn new() -> Self {
        // SAFETY: the C library's own text, which is copied before anything can change it.
        let thousands = unsafe {
            let text = libc::nl_langinfo(libc::THOUSEP);
            match text.is_null() {
                true => String::new(),
                false => std::ffi::CStr::from_ptr(text)
                    .to_string_lossy()
                    .into_owned(),
            }
        };
        UserLocale { thousands }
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
        let at = glib::DateTime::from_unix_local(unix);
        let text = at.and_then(|t| t.format("%x %R"));
        text.map_or(String::new(), |t| t.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Milestone 7: numbers and dates read as the system writes them.
    #[test]
    fn numbers_and_dates_are_the_systems() {
        assert_eq!(group(1_234_567, ","), "1,234,567");
        assert_eq!(group(999, ","), "999");
        assert!(UserLocale::new().time(1_766_400_000).contains("25"));
    }
}
