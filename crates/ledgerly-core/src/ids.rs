//! Stable transaction IDs for sources that have none (YNAB) or non-unique ones (Sheet splits).
//!
//! The category is deliberately not part of the key, so recategorising never changes an ID.
//! Identical rows (YNAB has same-day duplicate transfers) are told apart by an occurrence number,
//! which is stable as long as the source file keeps its row order.

use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Default)]
pub struct OccurrenceCounter(HashMap<String, u32>);

impl OccurrenceCounter {
    pub fn derived_id(&mut self, source: &str, parts: &[&str]) -> String {
        let key = std::iter::once(source).chain(parts.iter().copied()).collect::<Vec<_>>().join("\u{1f}");
        let n = self.0.entry(key.clone()).or_insert(0);
        *n += 1;
        let digest = Sha256::digest(format!("{key}\u{1f}{n}").as_bytes());
        let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
        format!("{source}:{hex}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_rows_get_distinct_stable_ids() {
        let mut a = OccurrenceCounter::default();
        let first = a.derived_id("ynab", &["Maple", "2012-11-05", "-1600.00"]);
        let second = a.derived_id("ynab", &["Maple", "2012-11-05", "-1600.00"]);
        assert_ne!(first, second);

        let mut b = OccurrenceCounter::default();
        assert_eq!(b.derived_id("ynab", &["Maple", "2012-11-05", "-1600.00"]), first);
        assert_eq!(b.derived_id("ynab", &["Maple", "2012-11-05", "-1600.00"]), second);
    }

    #[test]
    fn source_is_part_of_the_id() {
        let mut c = OccurrenceCounter::default();
        assert!(c.derived_id("sheet", &["x"]).starts_with("sheet:"));
        assert_ne!(c.derived_id("a", &["x"]), c.derived_id("b", &["x"]));
    }
}
