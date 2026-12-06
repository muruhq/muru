//! How a URL path is compared (section 4.5 of the specification, ADR
//! 0121): as its decoded bytes. A request's path is percent-decoded
//! before anything matches it, and a path written in the configuration
//! is Unicode text compared as its UTF-8 bytes, so `/café` in a file is
//! `/caf%C3%A9`, `/caf%c3%a9` and `/c%61f%C3%A9` on the wire.
//!
//! Both sides are brought to one spelling, the canonical one, in which
//! two paths are the same text exactly when their decoded bytes are the
//! same: a byte that may stand in a path as it is does, and every other
//! byte is a `%XX` escape in upper case. Comparing canonical paths as
//! strings is then comparing decoded bytes, and a canonical path is still
//! a path a request can carry.
//!
//! A request path that decodes to a slash from an escape, a backslash or
//! a NUL is refused, and so is a `%` that begins no escape. With no
//! encoded slash, a path's segments are the same before and after
//! decoding, so a split made after some segments of the canonical path is
//! made after as many of the path as the client spelled it.

use std::borrow::Cow;
use std::fmt;

/// Why a request's path is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A `%` that is not followed by two hexadecimal digits.
    Escape,
    /// `%2F`: a slash that is no segment boundary.
    Slash,
    /// A backslash, as itself or as `%5C`.
    Backslash,
    /// `%00`.
    Nul,
}

impl fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Escape => "a % that begins no escape",
            Self::Slash => "an encoded slash, %2F",
            Self::Backslash => "a backslash",
            Self::Nul => "an encoded NUL, %00",
        })
    }
}

/// Whether a decoded byte stands in a canonical path as itself: the
/// unreserved characters of RFC 3986 and the others a path segment may
/// hold unescaped.
fn plain(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&byte)
}

/// Add a decoded byte to a canonical path.
fn push(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    if plain(byte) {
        out.push(char::from(byte));
    } else {
        out.push('%');
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 15)]));
    }
}

/// The value of a hexadecimal digit.
fn hex(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).map(|value| value as u8)
}

/// A request's path in its canonical spelling, or why the path is
/// refused. The path is borrowed when it is canonical already, as most
/// are.
pub fn canonical(path: &str) -> Result<Cow<'_, str>, Refusal> {
    let bytes = path.as_bytes();
    let mut out: Option<String> = None;
    let mut index = 0;

    while index < bytes.len() {
        let (byte, escaped) = match bytes[index] {
            b'%' => {
                let high = bytes.get(index + 1).copied().and_then(hex);
                let low = bytes.get(index + 2).copied().and_then(hex);

                match (high, low) {
                    (Some(high), Some(low)) => (high << 4 | low, true),
                    _ => return Err(Refusal::Escape),
                }
            }
            byte => (byte, false),
        };

        match byte {
            b'/' if escaped => return Err(Refusal::Slash),
            b'\\' => return Err(Refusal::Backslash),
            0 => return Err(Refusal::Nul),
            _ => {}
        }

        // The path is copied from the first byte that is spelled some
        // other way than the canonical one.

        let kept = if escaped {
            !plain(byte)
                && !bytes[index + 1..index + 3]
                    .iter()
                    .any(u8::is_ascii_lowercase)
        } else {
            byte == b'/' || plain(byte)
        };

        if !kept && out.is_none() {
            out = Some(path[..index].to_owned());
        }

        if let Some(out) = &mut out {
            if byte == b'/' {
                out.push('/');
            } else {
                push(out, byte);
            }
        }

        index += if escaped { 3 } else { 1 };
    }

    Ok(out.map_or(Cow::Borrowed(path), Cow::Owned))
}

/// A request target, a path with or without a query, with its path in
/// the canonical spelling and its query as it is.
pub fn canonical_target(target: &str) -> Result<Cow<'_, str>, Refusal> {
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };

    Ok(match (canonical(path)?, query) {
        (Cow::Borrowed(_), _) => Cow::Borrowed(target),
        (Cow::Owned(path), Some(query)) => Cow::Owned(format!("{path}?{query}")),
        (Cow::Owned(path), None) => Cow::Owned(path),
    })
}

/// A path written in the configuration, in the canonical spelling a
/// request's path is compared with: its text as UTF-8, each byte that
/// cannot stand in a path as itself escaped. A `*` stays, since a pattern
/// reads it as any one segment.
pub fn of_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());

    for byte in text.bytes() {
        if byte == b'/' {
            out.push('/');
        } else {
            push(&mut out, byte);
        }
    }

    out
}

/// A request target written in the configuration, its path as
/// [`of_text`] gives it and its query as written.
pub fn of_target_text(text: &str) -> String {
    match text.split_once('?') {
        Some((path, query)) => format!("{}?{query}", of_text(path)),
        None => of_text(text),
    }
}

/// Whether a path may be written in the configuration: it is text, so an
/// escape has no place in it, and neither has what a request's path is
/// refused for. The error says what to write instead where it can.
pub fn check_text(text: &str) -> Result<(), String> {
    if text.contains('%') {
        let decoded = decoded(text.as_bytes());

        return Err(match String::from_utf8(decoded) {
            Ok(decoded) if decoded != text && !decoded.contains('%') => format!(
                "{text}: a path is written as text, not percent-encoded; write it decoded, \
                 {decoded}"
            ),
            _ => format!("{text}: a path is written as text, and a % has no place in one"),
        });
    }

    if text.contains('\\') {
        return Err(format!("{text}: a path has no backslash"));
    }

    if text.contains('\0') {
        return Err(format!("{text:?}: a path has no NUL"));
    }

    Ok(())
}

/// The bytes a path stands for: each `%XX` escape as its byte, and a `%`
/// that begins no escape as itself.
pub fn decoded(path: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len());
    let mut index = 0;

    while index < path.len() {
        let high = path.get(index + 1).copied().and_then(hex);
        let low = path.get(index + 2).copied().and_then(hex);

        match (path[index], high, low) {
            (b'%', Some(high), Some(low)) => {
                out.push(high << 4 | low);
                index += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                index += 1;
            }
        }
    }

    out
}

/// How many segments a canonical path prefix has: 2 for `/sub/path`, none
/// for the empty prefix. A trailing slash is no segment.
pub fn segments(prefix: &str) -> usize {
    prefix.trim_end_matches('/').matches('/').count()
}

/// What is left of a path once its first `count` segments are off: empty
/// when it has no more than those. The path is one a client spelled, and
/// the count comes from its canonical spelling, which has the same
/// segments.
pub fn after_segments(path: &str, count: usize) -> &str {
    if count == 0 {
        return path;
    }

    path.match_indices('/')
        .nth(count)
        .map_or("", |(index, _)| &path[index..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_path_is_brought_to_one_spelling() {
        let same = |path: &str| matches!(canonical(path), Ok(Cow::Borrowed(_)));
        assert!(same("/"));
        assert!(same("/app/users;v=1/a+b@c:d"));
        assert!(same("/caf%C3%A9/a%20b"));
        assert!(same("/app/../x//y/."));

        let spelled = |path: &str| canonical(path).unwrap().into_owned();
        assert_eq!(spelled("/%61pp/foo"), "/app/foo");
        assert_eq!(spelled("/ap%70/foo"), "/app/foo");
        assert_eq!(spelled("/caf%c3%a9/menu"), "/caf%C3%A9/menu");
        assert_eq!(spelled("/c%61f%C3%A9"), "/caf%C3%A9");
        assert_eq!(spelled("/a%3Bb/%2E%2E"), "/a;b/..");
        assert_eq!(spelled("/a\"b{c}|d"), "/a%22b%7Bc%7D%7Cd");
        assert_eq!(spelled("/%25"), "/%25");
    }

    #[test]
    fn what_decoding_would_lose_is_refused() {
        assert_eq!(canonical("/files/a%2Fb"), Err(Refusal::Slash));
        assert_eq!(canonical("/files/a%2fb"), Err(Refusal::Slash));
        assert_eq!(canonical("/files/a%5Cb"), Err(Refusal::Backslash));
        assert_eq!(canonical("/files/a\\b"), Err(Refusal::Backslash));
        assert_eq!(canonical("/files/a%00"), Err(Refusal::Nul));
        assert_eq!(canonical("/files/100%"), Err(Refusal::Escape));
        assert_eq!(canonical("/files/%zz"), Err(Refusal::Escape));
        assert_eq!(canonical("/files/%4"), Err(Refusal::Escape));
    }

    #[test]
    fn a_target_keeps_its_query() {
        assert_eq!(canonical_target("/%61?x=%61").unwrap(), "/a?x=%61");
        assert_eq!(canonical_target("/a?x=%2F").unwrap(), "/a?x=%2F");
        assert!(canonical_target("/a%2Fb?x").is_err());
        assert_eq!(of_target_text("/café?next=/é"), "/caf%C3%A9?next=/é");
    }

    #[test]
    fn a_configuration_path_is_text() {
        assert_eq!(of_text("/café"), "/caf%C3%A9");
        assert_eq!(of_text("/a b/*"), "/a%20b/*");
        assert_eq!(of_text("/sub/path/"), "/sub/path/");
        assert_eq!(of_text("/"), "/");

        // The text and every spelling of it on the wire meet.

        for sent in ["/caf%C3%A9", "/caf%c3%a9", "/c%61f%C3%A9"] {
            assert_eq!(canonical(sent).unwrap(), of_text("/café"));
        }

        assert!(check_text("/café/a b").is_ok());
        let said = check_text("/caf%C3%A9").unwrap_err();
        assert!(said.contains("write it decoded, /café"), "{said}");
        let said = check_text("/100%").unwrap_err();
        assert!(said.contains("a % has no place"), "{said}");
        assert!(check_text("/a\\b").unwrap_err().contains("backslash"));
    }

    #[test]
    fn decoding_gives_the_bytes() {
        assert_eq!(decoded(b"/caf%C3%A9/a%20b"), "/café/a b".as_bytes());
        assert_eq!(decoded(b"/%ff%zz%"), b"/\xff%zz%");
    }

    #[test]
    fn segments_split_a_path_as_it_was_spelled() {
        assert_eq!(segments(""), 0);
        assert_eq!(segments("/app"), 1);
        assert_eq!(segments("/sub/path/"), 2);
        assert_eq!(after_segments("/%61pp/x", 1), "/x");
        assert_eq!(after_segments("/app", 1), "");
        assert_eq!(after_segments("/app/", 1), "/");
        assert_eq!(after_segments("/sub/p%61th/v1/orders", 2), "/v1/orders");
        assert_eq!(after_segments("/x", 0), "/x");
    }
}
