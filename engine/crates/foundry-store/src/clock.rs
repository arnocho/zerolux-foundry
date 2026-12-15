use time::format_description::well_known::Rfc3339;
use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

/// The current instant.
pub fn now() -> String {
    format(OffsetDateTime::now_utc())
}

/// The instant `ms` milliseconds after the Unix epoch; `None` outside the supported range.
pub fn from_unix_ms(ms: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .map(format)
}

/// Milliseconds since the Unix epoch of an instant in any form [`normalize`] reads.
pub fn to_unix_ms(text: &str) -> Option<i64> {
    let nanos = parse(text)?.unix_timestamp_nanos();
    i64::try_from(nanos.div_euclid(1_000_000)).ok()
}

/// An instant in the store's form, from an RFC 3339 time with any offset and precision, from
/// SQLite's `YYYY-MM-DD HH:MM:SS` (which is UTC), or from a date alone (UTC midnight).
/// `None` when the text is none of those.
pub fn normalize(text: &str) -> Option<String> {
    parse(text).map(format)
}

fn format(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

fn parse(text: &str) -> Option<OffsetDateTime> {
    let text = text.trim();
    if let Ok(at) = OffsetDateTime::parse(text, &Rfc3339) {
        return Some(at);
    }
    let bytes = text.as_bytes();
    if bytes.len() == 10 {
        return Some(PrimitiveDateTime::new(date(text)?, Time::MIDNIGHT).assume_utc());
    }
    // SQLite's datetime('now'): a space for the `T`, no offset, seconds or a fraction.
    if bytes.len() >= 19 && (bytes[10] == b' ' || bytes[10] == b'T') {
        let mut rfc = String::with_capacity(text.len() + 1);
        rfc.push_str(&text[..10]);
        rfc.push('T');
        rfc.push_str(&text[11..]);
        rfc.push('Z');
        return OffsetDateTime::parse(&rfc, &Rfc3339).ok();
    }
    None
}

fn date(text: &str) -> Option<Date> {
    let mut parts = text.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Date::from_calendar_date(year, Month::try_from(month).ok()?, day).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_has_the_fixed_width() {
        let at = now();
        assert_eq!(at.len(), 24);
        assert!(at.ends_with('Z'));
        assert_eq!(normalize(&at).as_deref(), Some(at.as_str()));
    }

    #[test]
    fn sqlite_times_are_utc() {
        assert_eq!(
            normalize("2026-12-11 10:22:50").as_deref(),
            Some("2026-12-11T10:22:50.000Z")
        );
        assert_eq!(
            normalize("2026-12-11 10:22:50.5").as_deref(),
            Some("2026-12-11T10:22:50.500Z")
        );
    }

    #[test]
    fn offsets_and_precision_are_folded() {
        assert_eq!(
            normalize("2026-12-09T20:32:51.221456+01:00").as_deref(),
            Some("2026-12-09T19:32:51.221Z")
        );
        assert_eq!(
            normalize("2026-12-09T19:27:35Z").as_deref(),
            Some("2026-12-09T19:27:35.000Z")
        );
        assert_eq!(
            normalize("2026-01-01").as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(normalize("yesterday"), None);
        assert_eq!(normalize("2026-13-01"), None);
    }

    #[test]
    fn unix_milliseconds_round_trip() {
        let ms = to_unix_ms("2026-12-14T09:52:25.123Z").expect("parses");
        assert_eq!(
            from_unix_ms(ms).as_deref(),
            Some("2026-12-14T09:52:25.123Z")
        );
        assert_eq!(to_unix_ms("1970-01-01T00:00:00.000Z"), Some(0));
    }
}
