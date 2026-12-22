//! Presentation of stored inbox instants in the viewing device's time zone.

use chrono::{DateTime, FixedOffset, Local, NaiveDateTime, TimeZone};

pub(super) struct LocalTimestamp<'a> {
    stored: &'a str,
    local: Option<DateTime<FixedOffset>>,
}

impl<'a> LocalTimestamp<'a> {
    pub(super) fn new(stored: &'a str) -> Self {
        Self::in_zone(stored, &Local)
    }

    fn in_zone(stored: &'a str, zone: &impl TimeZone) -> Self {
        let instant = DateTime::parse_from_rfc3339(stored).or_else(|_| {
            // Older SQLite rows can omit the explicit UTC designator.
            NaiveDateTime::parse_from_str(stored, "%Y-%m-%d %H:%M:%S%.f")
                .map(|utc| utc.and_utc().fixed_offset())
        });
        Self {
            stored,
            local: instant
                .ok()
                .map(|instant| instant.with_timezone(zone).fixed_offset()),
        }
    }

    pub(super) fn minute(&self) -> String {
        self.format("%H:%M")
    }

    pub(super) fn compact(&self) -> String {
        self.format("%Y-%m-%d %H:%M")
    }

    pub(super) fn full(&self) -> String {
        self.format("%Y-%m-%d %H:%M:%S %:z")
    }

    fn format(&self, format: &str) -> String {
        self.local.as_ref().map_or_else(
            || self.stored.to_owned(),
            |local| local.format(format).to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_display_moves_to_the_viewers_calendar_day() {
        let korea = FixedOffset::east_opt(9 * 3600).unwrap();
        let timestamp = LocalTimestamp::in_zone("2026-12-06T16:30:42Z", &korea);
        assert_eq!(timestamp.minute(), "01:30");
        assert_eq!(timestamp.compact(), "2026-12-07 01:30");
        assert_eq!(timestamp.full(), "2026-12-07 01:30:42 +09:00");
    }

    #[test]
    fn offset_and_legacy_utc_rows_convert_the_same_instant() {
        let india = FixedOffset::east_opt(5 * 3600 + 30 * 60).unwrap();
        for stored in [
            "2026-12-06T09:00:42+09:00",
            "2026-12-06T00:00:42Z",
            "2026-12-06 00:00:42",
        ] {
            let timestamp = LocalTimestamp::in_zone(stored, &india);
            assert_eq!(timestamp.full(), "2026-12-06 05:30:42 +05:30");
        }
    }

    #[test]
    fn unrecognized_timestamp_remains_available() {
        assert_eq!(LocalTimestamp::new("unknown").full(), "unknown");
    }
}
