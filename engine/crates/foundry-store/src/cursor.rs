use serde_json::Value;

use crate::clock;
use crate::error::{Result, StoreError};

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `bytes` in the URL-safe base64 alphabet, without padding.
pub(crate) fn base64url_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let group = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let sextets = [
            group[0] >> 2,
            ((group[0] & 0x03) << 4) | (group[1] >> 4),
            ((group[1] & 0x0f) << 2) | (group[2] >> 6),
            group[2] & 0x3f,
        ];
        // One byte gives two characters, two give three, three give four.
        for sextet in sextets.iter().take(chunk.len() + 1) {
            text.push(char::from(ALPHABET[usize::from(*sextet)]));
        }
    }
    text
}

/// The bytes a base64 text stands for, in either alphabet, padded or not; `None` when it is
/// not base64.
pub(crate) fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for character in text.trim_end_matches('=').bytes() {
        let sextet = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            // Truncation is the point: the low byte of what is left above the spare bits.
            bytes.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(bytes)
}

/// Where a page of the items window ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WindowCursor {
    /// The key of the project the window is read in.
    pub(crate) project: String,
    /// The window's start, in the store's time form.
    pub(crate) since: String,
    /// The window's end.
    pub(crate) until: String,
    /// The id of the last item of the page; empty for a placed read, which pages by `offset`.
    pub(crate) after: String,
    /// How many items of a placed read (`states`, `pack`) precede the next page.
    pub(crate) offset: Option<u64>,
}

fn not_a_cursor() -> StoreError {
    StoreError::invalid("after is not a cursor this read returned")
}

impl WindowCursor {
    /// The cursor as it is handed out. The keys keep the original order, so the text is the one
    /// Legacy would hand out for the same page.
    pub(crate) fn encode(&self) -> String {
        let quoted = |text: &str| Value::String(text.to_owned()).to_string();
        let mut json = format!(
            "{{\"project\":{},\"since\":{},\"until\":{},\"after\":{}",
            quoted(&self.project),
            quoted(&self.since),
            quoted(&self.until),
            quoted(&self.after)
        );
        if let Some(offset) = self.offset {
            json.push_str(&format!(",\"offset\":{offset}"));
        }
        json.push('}');
        base64url_encode(json.as_bytes())
    }

    /// Read a cursor handed out for `project_key`. Anything else is refused: a text that is
    /// no cursor, a cursor with a key this read never wrote, a cursor of another project.
    pub(crate) fn decode(text: &str, project_key: &str) -> Result<WindowCursor> {
        let bytes = base64url_decode(text).ok_or_else(not_a_cursor)?;
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| not_a_cursor())?;
        let object = value.as_object().ok_or_else(not_a_cursor)?;
        if object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "project" | "since" | "until" | "after" | "offset"
            )
        }) {
            return Err(not_a_cursor());
        }
        let text_of = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(not_a_cursor)
        };
        // A window bound is a full instant; anything else was not written by this read.
        let instant = |key: &str| -> Result<String> {
            let text = text_of(key)?;
            if !text.contains('T') {
                return Err(not_a_cursor());
            }
            clock::normalize(&text).ok_or_else(not_a_cursor)
        };
        let offset = match object.get("offset") {
            None => None,
            Some(offset) => Some(offset.as_u64().ok_or_else(not_a_cursor)?),
        };
        let cursor = WindowCursor {
            project: text_of("project")?,
            since: instant("since")?,
            until: instant("until")?,
            after: text_of("after")?,
            offset,
        };
        if cursor.project != project_key {
            return Err(StoreError::invalid(format!(
                "after is a cursor for another project, not {project_key}"
            )));
        }
        Ok(cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_matches_the_known_vectors() {
        // RFC 4648 test vectors, without padding.
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64url_encode(plain.as_bytes()), encoded);
            assert_eq!(base64url_decode(encoded).as_deref(), Some(plain.as_bytes()));
        }
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64url_decode("-_8"), Some(vec![0xfb, 0xff]));
        // The standard alphabet and padding read too, as Node reads them.
        assert_eq!(base64url_decode("+/8="), Some(vec![0xfb, 0xff]));
        assert_eq!(base64url_decode("not base64!"), None);
    }

    fn cursor() -> WindowCursor {
        WindowCursor {
            project: "acme/widgets".to_owned(),
            since: "2026-01-01T00:00:00.000Z".to_owned(),
            until: "2026-02-01T00:00:00.000Z".to_owned(),
            after: "0a1b".to_owned(),
            offset: None,
        }
    }

    #[test]
    fn a_cursor_reads_back_and_keeps_foundrys_key_order() {
        let text = cursor().encode();
        let json = String::from_utf8(base64url_decode(&text).expect("decodes")).expect("is text");
        assert_eq!(
            json,
            r#"{"project":"acme/widgets","since":"2026-01-01T00:00:00.000Z","until":"2026-02-01T00:00:00.000Z","after":"0a1b"}"#
        );
        assert_eq!(
            WindowCursor::decode(&text, "acme/widgets").expect("reads"),
            cursor()
        );

        let placed = WindowCursor {
            after: String::new(),
            offset: Some(20),
            ..cursor()
        };
        assert_eq!(
            WindowCursor::decode(&placed.encode(), "acme/widgets").expect("reads"),
            placed
        );
    }

    #[test]
    fn what_is_not_a_cursor_of_this_project_is_refused() {
        let refused = |text: &str| match WindowCursor::decode(text, "acme/widgets") {
            Err(StoreError::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert_eq!(refused("???"), "after is not a cursor this read returned");
        assert_eq!(
            refused(&base64url_encode(b"[1,2]")),
            "after is not a cursor this read returned"
        );
        // A key this read never wrote.
        assert_eq!(
            refused(&base64url_encode(
                br#"{"project":"acme/widgets","since":"2026-01-01T00:00:00.000Z","until":"2026-02-01T00:00:00.000Z","after":"x","extra":1}"#
            )),
            "after is not a cursor this read returned"
        );
        // A bound that is not an instant.
        assert_eq!(
            refused(&base64url_encode(
                br#"{"project":"acme/widgets","since":"2026-01-01","until":"2026-02-01T00:00:00.000Z","after":"x"}"#
            )),
            "after is not a cursor this read returned"
        );
        let other = WindowCursor {
            project: "acme/gears".to_owned(),
            ..cursor()
        };
        assert_eq!(
            refused(&other.encode()),
            "after is a cursor for another project, not acme/widgets"
        );
    }
}
