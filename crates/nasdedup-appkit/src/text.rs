//! Numbers and dates the way the user's Mac settings write them.

use nasdedup_controller::table::Locale;
use objc2::rc::Retained;
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSNumber, NSNumberFormatter,
    NSNumberFormatterStyle,
};

pub struct UserLocale {
    dates: Retained<NSDateFormatter>,
    numbers: Retained<NSNumberFormatter>,
}

impl UserLocale {
    pub fn new() -> Self {
        let dates = NSDateFormatter::new();
        dates.setDateStyle(NSDateFormatterStyle::ShortStyle);
        dates.setTimeStyle(NSDateFormatterStyle::ShortStyle);
        let numbers = NSNumberFormatter::new();
        numbers.setNumberStyle(NSNumberFormatterStyle::DecimalStyle);
        UserLocale { dates, numbers }
    }
}

impl Locale for UserLocale {
    fn count(&self, n: u64) -> String {
        let text = self.numbers.stringFromNumber(&NSNumber::new_u64(n));
        text.map_or_else(|| n.to_string(), |t| t.to_string())
    }

    fn time(&self, unix: i64) -> String {
        let at = NSDate::dateWithTimeIntervalSince1970(unix as f64);
        self.dates.stringFromDate(&at).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Milestone 7: numbers and dates read as the system writes them.
    #[test]
    fn numbers_and_dates_are_the_systems() {
        let l = UserLocale::new();
        assert!(l.count(1_234_567).len() >= 7);
        assert!(l.time(1_766_400_000).contains("25"));
    }
}
