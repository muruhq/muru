//! The path templates of rewrite rules (design specification section
//! 4.23): a rule's `from`, matched against the whole of a request's path
//! on its segment boundaries, and its `to`, which the captures of `from`
//! are put into. `{name}` is exactly one segment, `{name...}` the rest of
//! the path, and anything else is literal. A template is written as
//! text and matched against a path in the canonical spelling of
//! [`crate::paths`], in which every comparison is one of decoded bytes;
//! what a capture held is in that spelling too, so it goes into a path
//! as it is. The configuration checks a rule with these and the edge
//! matches with them, so both read a template the same way.

use std::fmt::Write as _;

/// One segment of a `from` template.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// Text the path's segment must equal, in the canonical spelling.
    Literal(String),
    /// `{name}`: any one segment that is not empty.
    One(String),
    /// `{name...}`: the rest of the path, which may be empty.
    Rest(String),
}

/// A rule's `from`: a path in which `{name}` stands for one segment and
/// a last `{name...}` for all that follows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    segments: Vec<Segment>,
}

/// What a template's captures held in a path it matched, in the order
/// the template names them, as the path spells them.
pub type Captures<'a> = Vec<&'a str>;

/// Whether `name` can name a capture: ASCII letters, digits and
/// underscores, not starting with a digit.
fn is_name(name: &str) -> bool {
    let mut characters = name.chars();

    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

/// A `{name}` or `{name...}` written whole, as its name and whether it
/// is the rest form; none for text that is not one.
fn capture(text: &str) -> Option<(&str, bool)> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;

    match inner.strip_suffix("...") {
        Some(name) => Some((name, true)),
        None => Some((inner, false)),
    }
}

impl Template {
    /// Read a `from`: it begins with `/`, a capture is a whole segment,
    /// each has a name of its own, and `{name...}` comes last.
    pub fn parse(text: &str) -> Result<Self, String> {
        let Some(rest) = text.strip_prefix('/') else {
            return Err(format!("{text:?} must begin with /"));
        };

        if text.contains(['?', '#', '%']) {
            return Err(format!(
                "{text:?} is a path as it is compared, decoded: it holds no ?, # or %"
            ));
        }

        let mut segments = Vec::new();
        let mut names: Vec<&str> = Vec::new();
        let parts: Vec<&str> = rest.split('/').collect();

        for (index, part) in parts.iter().enumerate() {
            if !part.contains(['{', '}']) {
                segments.push(Segment::Literal(crate::paths::of_text(part)));
                continue;
            }

            let Some((name, rest)) = capture(part) else {
                return Err(format!(
                    "{text:?}: {part:?} must be a whole segment, {{name}} or {{name...}}"
                ));
            };

            if !is_name(name) {
                return Err(format!(
                    "{text:?}: {name:?} is not a capture's name (letters, digits and _)"
                ));
            }

            if names.contains(&name) {
                return Err(format!("{text:?} names {name} twice"));
            }

            if rest && index + 1 != parts.len() {
                return Err(format!("{text:?}: {{{name}...}} must be the last segment"));
            }

            names.push(name);
            segments.push(if rest {
                Segment::Rest(name.to_owned())
            } else {
                Segment::One(name.to_owned())
            });
        }

        Ok(Template { segments })
    }

    /// The captures the template names, in order, each with whether it
    /// is the rest form.
    pub fn names(&self) -> impl Iterator<Item = (&str, bool)> {
        self.segments.iter().filter_map(|segment| match segment {
            Segment::Literal(_) => None,
            Segment::One(name) => Some((name.as_str(), false)),
            Segment::Rest(name) => Some((name.as_str(), true)),
        })
    }

    /// Match the whole of `path`, a path in the canonical spelling,
    /// and give what the captures held.
    pub fn matches<'a>(&self, path: &'a str) -> Option<Captures<'a>> {
        let mut rest = path.strip_prefix('/')?;
        let mut captures = Vec::new();
        let last = self.segments.len().checked_sub(1)?;

        for (index, segment) in self.segments.iter().enumerate() {
            if let Segment::Rest(_) = segment {
                captures.push(rest);
                return Some(captures);
            }

            let (part, after) = match rest.split_once('/') {
                Some((part, after)) if index < last => (part, after),
                None if index == last => (rest, ""),
                _ => return None,
            };

            match segment {
                Segment::Literal(text) if text == part => {}
                Segment::One(_) if !part.is_empty() => captures.push(part),
                _ => return None,
            }

            rest = after;
        }

        Some(captures)
    }
}

/// One piece of a `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// Text sent as it stands: already encoded where it needed to be.
    Text(String),
    /// A capture of `from`, by its place among them.
    Capture(usize),
}

/// A rule's `to`: a path, or for a redirect an absolute URL, with the
/// captures of its `from` in it, and a query string of its own when it
/// has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pieces: Vec<Piece>,
    query: Option<Vec<Piece>>,
    url: bool,
}

/// Text of a query string as it is sent: the characters a query may
/// hold as they are, the rest percent-encoded.
fn query_text(text: &str) -> String {
    let mut out = String::new();

    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }

    out
}

/// What a capture held, for a query string: the characters that would
/// end a value or begin another are encoded, so the capture stays one
/// value.
fn query_value(capture: &str, out: &mut String) {
    for character in capture.chars() {
        match character {
            '&' | '=' | '+' | ';' => {
                let _ = write!(out, "%{:02X}", u32::from(character));
            }
            other => out.push(other),
        }
    }
}

/// The pieces of part of a `to`, whose captures must be ones `from`
/// names, written as it writes them.
fn pieces(
    part: &str,
    whole: &str,
    from: &Template,
    text_of: fn(&str) -> String,
) -> Result<Vec<Piece>, String> {
    let names: Vec<(&str, bool)> = from.names().collect();
    let mut pieces = Vec::new();
    let mut rest = part;

    while let Some(start) = rest.find(['{', '}']) {
        let Some(length) = rest[start..].find('}') else {
            return Err(format!("{whole:?} has a {{ or }} that is not a capture"));
        };

        let written = &rest[start..=start + length];

        let Some((name, is_rest)) = capture(written).filter(|_| rest[start..].starts_with('{'))
        else {
            return Err(format!("{whole:?} has a {{ or }} that is not a capture"));
        };

        let Some(index) = names.iter().position(|(known, _)| *known == name) else {
            return Err(format!(
                "{whole:?} uses {{{name}}}, which its from does not capture"
            ));
        };

        if names[index].1 != is_rest {
            let (asked, known) = if is_rest {
                (format!("{{{name}...}}"), format!("{{{name}}}"))
            } else {
                (format!("{{{name}}}"), format!("{{{name}...}}"))
            };

            return Err(format!(
                "{whole:?} writes {asked} where its from has {known}"
            ));
        }

        if start > 0 {
            pieces.push(Piece::Text(text_of(&rest[..start])));
        }

        pieces.push(Piece::Capture(index));
        rest = &rest[start + length + 1..];
    }

    if !rest.is_empty() {
        pieces.push(Piece::Text(text_of(rest)));
    }

    Ok(pieces)
}

impl Target {
    /// Read a `to` for a rule whose `from` is given: a path that begins
    /// with `/`, or an `http://` or `https://` URL, with a query string
    /// after a `?` when it has one.
    pub fn parse(text: &str, from: &Template) -> Result<Self, String> {
        if text.contains(['#', '%']) {
            return Err(format!(
                "{text:?} holds a # or a %: write the characters themselves, which are encoded as needed"
            ));
        }

        let (location, query) = match text.split_once('?') {
            Some((location, query)) => (location, Some(query)),
            None => (text, None),
        };

        let scheme = ["https://", "http://"]
            .into_iter()
            .find(|scheme| location.starts_with(scheme));

        let (origin, path) = match scheme {
            Some(scheme) => {
                let after = &location[scheme.len()..];

                let (authority, path) = match after.find('/') {
                    Some(at) => after.split_at(at),
                    None => (after, ""),
                };

                if authority.is_empty() || authority.contains(['{', '}']) {
                    return Err(format!(
                        "{text:?} needs a host written out, with no capture in it"
                    ));
                }

                (Some(format!("{scheme}{authority}")), path)
            }
            None if location.starts_with('/') && !location.starts_with("//") => (None, location),
            None => {
                return Err(format!(
                    "{text:?} must be a path beginning with one /, or an http:// or https:// URL"
                ));
            }
        };

        let mut all = Vec::new();

        if let Some(origin) = &origin {
            all.push(Piece::Text(origin.clone()));
        }

        all.extend(pieces(path, text, from, crate::paths::of_text)?);

        let query = query
            .map(|query| pieces(query, text, from, query_text))
            .transpose()?;

        Ok(Target {
            pieces: all,
            query,
            url: origin.is_some(),
        })
    }

    /// Whether the target is an absolute URL, which only a redirect may
    /// have.
    pub fn is_url(&self) -> bool {
        self.url
    }

    /// Whether the target carries a query string of its own.
    pub fn has_query(&self) -> bool {
        self.query.is_some()
    }

    /// The path, or the URL, with the captures in it, in the canonical
    /// spelling.
    pub fn location(&self, captures: &Captures<'_>) -> String {
        let mut out = String::new();

        for piece in &self.pieces {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Capture(index) => out.push_str(captures.get(*index).copied().unwrap_or("")),
            }
        }

        out
    }

    /// The target's own query string with the captures in it; none when
    /// it has none.
    pub fn query(&self, captures: &Captures<'_>) -> Option<String> {
        let pieces = self.query.as_deref()?;
        let mut out = String::new();

        for piece in pieces {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Capture(index) => {
                    query_value(captures.get(*index).copied().unwrap_or(""), &mut out);
                }
            }
        }

        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::{Target, Template};

    fn template(text: &str) -> Template {
        Template::parse(text).expect("parses")
    }

    #[test]
    fn a_template_matches_the_whole_path_on_segment_boundaries() {
        let one = template("/p/{id}");
        assert_eq!(one.matches("/p/7"), Some(vec!["7"]));
        assert_eq!(one.matches("/p/7/edit"), None);
        assert_eq!(one.matches("/p/7/"), None);
        assert_eq!(one.matches("/p/"), None, "a segment capture is not empty");
        assert_eq!(one.matches("/p"), None);
        assert_eq!(one.matches("/posts/7"), None);

        let rest = template("/app/{rest...}");
        assert_eq!(rest.matches("/app/"), Some(vec![""]));
        assert_eq!(rest.matches("/app/a/b"), Some(vec!["a/b"]));
        assert_eq!(rest.matches("/app"), None);
        assert_eq!(rest.matches("/apple/a"), None);

        let both = template("/{site}/files/{name...}");
        assert_eq!(both.matches("/a/files/x/y.txt"), Some(vec!["a", "x/y.txt"]));
        assert_eq!(both.matches("/a/b/files/x"), None);

        assert_eq!(template("/").matches("/"), Some(vec![]));
        assert_eq!(template("/").matches("/a"), None);
        assert_eq!(template("/old/").matches("/old/"), Some(vec![]));
        assert_eq!(template("/old/").matches("/old"), None);
        assert_eq!(template("/{all...}").matches("/"), Some(vec![""]));

        // A literal is text, compared with the path's canonical spelling.

        assert_eq!(
            template("/né w/{id}").matches("/n%C3%A9%20w/7"),
            Some(vec!["7"])
        );
    }

    #[test]
    fn a_template_that_cannot_be_read_says_why() {
        for (text, said) in [
            ("p/{id}", "must begin with /"),
            ("/p/{id}.html", "must be a whole segment"),
            ("/p/{id", "must be a whole segment"),
            ("/p/{}", "is not a capture's name"),
            ("/p/{1st}", "is not a capture's name"),
            ("/{a}/{a}", "names a twice"),
            ("/{rest...}/x", "must be the last segment"),
            ("/p?x=1", "holds no ?, # or %"),
            ("/p%20q", "holds no ?, # or %"),
        ] {
            let error = Template::parse(text).expect_err(text);
            assert!(error.contains(said), "{text}: {error}");
        }
    }

    #[test]
    fn a_target_takes_the_captures_encoded() {
        let from = template("/p/{id}/{rest...}");
        let captures = from.matches("/p/a%20b%3Fc&d/x%20y/z%231").expect("matches");

        let path = Target::parse("/posts/{id}/files/{rest...}", &from).unwrap();
        assert!(!path.is_url() && !path.has_query());
        assert_eq!(
            path.location(&captures),
            "/posts/a%20b%3Fc&d/files/x%20y/z%231"
        );
        assert_eq!(path.query(&captures), None);

        let literal = Target::parse("/né w/{id}.html", &from).unwrap();
        assert_eq!(literal.location(&captures), "/n%C3%A9%20w/a%20b%3Fc&d.html");

        let url = Target::parse(
            "https://files.example.com:8443/{rest...}?from={id}&v=1/2",
            &from,
        )
        .unwrap();
        assert!(url.is_url() && url.has_query());
        assert_eq!(
            url.location(&captures),
            "https://files.example.com:8443/x%20y/z%231"
        );
        assert_eq!(
            url.query(&captures).as_deref(),
            Some("from=a%20b%3Fc%26d&v=1/2"),
            "a capture stays one value of the query"
        );

        let bare = Target::parse("https://example.com", &from).unwrap();
        assert_eq!(bare.location(&captures), "https://example.com");
    }

    #[test]
    fn a_target_that_cannot_be_read_says_why() {
        let from = template("/p/{id}/{rest...}");

        for (text, said) in [
            ("posts/{id}", "must be a path beginning with one /"),
            ("//example.com/x", "must be a path beginning with one /"),
            ("ftp://example.com/x", "must be a path beginning with one /"),
            ("/posts/{slug}", "which its from does not capture"),
            ("/posts/{id...}", "where its from has {id}"),
            ("/posts/{rest}", "where its from has {rest...}"),
            ("/posts/{id", "that is not a capture"),
            ("/posts/id}", "that is not a capture"),
            ("https://{id}.example.com/", "with no capture in it"),
            ("https:///x", "needs a host written out"),
            ("/posts#top", "holds a # or a %"),
            ("/posts/%7Bid%7D", "holds a # or a %"),
        ] {
            let error = Target::parse(text, &from).expect_err(text);
            assert!(error.contains(said), "{text}: {error}");
        }
    }
}
