/// The moment `millis` milliseconds after the Unix epoch; `None` outside the range a
/// calendar date can express.
pub(crate) fn iso_from_unix_millis(millis: i128) -> Option<String> {
    let moment =
        time::OffsetDateTime::from_unix_timestamp_nanos(millis.checked_mul(1_000_000)?).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        moment.year(),
        u8::from(moment.month()),
        moment.day(),
        moment.hour(),
        moment.minute(),
        moment.second(),
        moment.millisecond()
    ))
}

/// Now.
pub(crate) fn iso_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    iso_from_unix_millis(now.unix_timestamp_nanos() / 1_000_000).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_print_as_javascript_prints_them() {
        assert_eq!(
            iso_from_unix_millis(0).as_deref(),
            Some("1970-01-01T00:00:00.000Z")
        );
        assert_eq!(
            iso_from_unix_millis(1_797_246_000_123).as_deref(),
            Some("2026-12-14T11:00:00.123Z")
        );
        assert_eq!(iso_from_unix_millis(i128::MAX), None);
        assert_eq!(iso_now().len(), 24);
    }
}
