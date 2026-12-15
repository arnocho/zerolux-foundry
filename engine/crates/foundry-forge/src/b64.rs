//! Standard base64 (RFC 4648 with padding), for `attachment.put` content. Small enough to own
//! rather than depend on a crate for.

#[cfg(test)]
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Whether `text` is canonical padded base64, as `BASE64_PATTERN` in
/// the workflow contract accepts it: groups of four alphabet characters,
/// the last one optionally padded. The empty string matches.
pub(crate) fn is_base64(text: &str) -> bool {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return false;
    }
    let padding = bytes.iter().rev().take_while(|byte| **byte == b'=').count();
    if padding > 2 {
        return false;
    }
    bytes[..bytes.len() - padding]
        .iter()
        .all(|byte| value_of(*byte).is_some())
}

/// The size Node's `Buffer.byteLength(text, 'base64')` reports: three bytes per four
/// characters once the padding is dropped, whether or not the text is valid base64.
pub(crate) fn decoded_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut len = bytes.len();
    if len > 0 && bytes[len - 1] == b'=' {
        len -= 1;
    }
    if len > 1 && bytes[len - 1] == b'=' {
        len -= 1;
    }
    (len * 3) >> 2
}

/// Decode padded or unpadded standard base64; `None` when a character is outside the alphabet.
/// Line breaks are skipped, as GitHub wraps the blobs it returns.
pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buffer: u32 = 0;
    let mut bits = 0u8;
    for byte in text.bytes() {
        if byte == b'=' || byte == b'\n' || byte == b'\r' {
            continue;
        }
        buffer = (buffer << 6) | u32::from(value_of(byte)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            // Truncation keeps the low byte, which is the decoded one.
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Encode with padding. Only the tests encode: the client passes a caller's base64 through.
#[cfg(test)]
pub(crate) fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(ALPHABET[usize::from(b0 >> 2)] as char);
        out.push(ALPHABET[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[usize::from(b2 & 0x3f)] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn value_of(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, decoded_len, encode, is_base64};

    #[test]
    fn round_trips_every_padding() {
        for text in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            let encoded = encode(text.as_bytes());
            assert!(is_base64(&encoded), "{encoded}");
            assert_eq!(decode(&encoded).as_deref(), Some(text.as_bytes()));
            assert_eq!(decoded_len(&encoded), text.len());
        }
        assert_eq!(encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode(b"fo"), "Zm8=");
    }

    #[test]
    fn refuses_what_the_pattern_refuses() {
        assert!(!is_base64("Zm9"));
        assert!(!is_base64("Zm9v===="));
        assert!(!is_base64("Zm9@"));
        assert!(!is_base64("Z==="));
        assert!(decode("Zm9@").is_none());
    }
}
