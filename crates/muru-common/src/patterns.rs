//! The path patterns of a worker group's `paths` and of a
//! `[[tool.muru.requests]]` rule's (sections 4.6 and 7.1 of the
//! specification, ADR 0109): a prefix on segment boundaries, in which `*`
//! stands for exactly one segment. `/reports` covers `/reports` and every
//! path under it, and `/sites/*/deploys` covers `/sites/a/deploys` and
//! what lies under that, never `/sites/deploys`.

use std::cmp::Ordering;

/// One segment of a pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    /// This text, exactly.
    Literal(String),
    /// Any one segment, never none.
    Any,
}

/// A path pattern, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    segments: Vec<Segment>,
}

impl Pattern {
    /// Parse a pattern: a path from `/`, its segments literal or `*`. A
    /// trailing slash says nothing, so `/reports/` is `/reports`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let Some(rest) = text.strip_prefix('/') else {
            return Err(format!("{text:?} is not a path from /"));
        };

        let rest = rest.strip_suffix('/').unwrap_or(rest);

        if rest.is_empty() {
            return Ok(Self {
                segments: Vec::new(),
            });
        }

        let mut segments = Vec::new();

        for segment in rest.split('/') {
            segments.push(match segment {
                "" => return Err(format!("{text:?} has an empty segment")),
                "*" => Segment::Any,
                other if other.contains('*') => {
                    return Err(format!(
                        "{text:?}: a * stands for one whole segment, so {other:?} is not a segment \
                         a pattern takes"
                    ));
                }
                other => Segment::Literal(other.to_owned()),
            });
        }

        Ok(Self { segments })
    }

    /// The pattern as it is written, without a trailing slash: `/` for
    /// the pattern of every path.
    pub fn text(&self) -> String {
        if self.segments.is_empty() {
            return "/".to_owned();
        }

        self.segments
            .iter()
            .map(|segment| match segment {
                Segment::Literal(text) => format!("/{text}"),
                Segment::Any => "/*".to_owned(),
            })
            .collect()
    }

    /// How many segments the pattern has; none for `/`.
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    /// Whether the pattern is `/`, which covers every path.
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Whether the pattern covers a request's path: the path's first
    /// segments are the pattern's, and with `exact` the path has no
    /// more. A trailing slash on the path is no segment.
    pub fn matches(&self, path: &str, exact: bool) -> bool {
        let rest = path.strip_prefix('/').unwrap_or(path);
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let mut given = rest.split('/').filter(|_| !rest.is_empty());

        for segment in &self.segments {
            match (segment, given.next()) {
                (_, None) => return false,
                (Segment::Any, Some("")) => return false,
                (Segment::Any, Some(_)) => {}
                (Segment::Literal(own), Some(text)) if own == text => {}
                (Segment::Literal(_), Some(_)) => return false,
            }
        }

        !exact || given.next().is_none()
    }

    /// Which of two patterns is the more specific, the more specific
    /// first: the one with more segments, and between two of a length
    /// the one with a literal where the other first has `*`.
    pub fn rank(&self, other: &Self) -> Ordering {
        other.len().cmp(&self.len()).then_with(|| {
            for (own, theirs) in self.segments.iter().zip(&other.segments) {
                match (own, theirs) {
                    (Segment::Literal(_), Segment::Any) => return Ordering::Less,
                    (Segment::Any, Segment::Literal(_)) => return Ordering::Greater,
                    _ => {}
                }
            }

            Ordering::Equal
        })
    }

    /// Whether some path lies under both this pattern and a plain path
    /// prefix: one covers the other, a `*` standing for whatever the
    /// prefix has there.
    pub fn meets(&self, prefix: &str) -> bool {
        let rest = prefix.trim_matches('/');
        let mut given = rest.split('/').filter(|_| !rest.is_empty());

        for segment in &self.segments {
            match (segment, given.next()) {
                (_, None) => return true,
                (Segment::Any, Some(_)) => {}
                (Segment::Literal(own), Some(text)) if own == text => {}
                (Segment::Literal(_), Some(_)) => return false,
            }
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> Pattern {
        Pattern::parse(text).expect("a pattern")
    }

    #[test]
    fn a_pattern_is_a_prefix_on_segment_boundaries() {
        let reports = pattern("/reports");
        assert!(reports.matches("/reports", false));
        assert!(reports.matches("/reports/", false));
        assert!(reports.matches("/reports/daily", false));
        assert!(reports.matches("/reports/daily/pdf", false));
        assert!(!reports.matches("/reportsx", false));
        assert!(!reports.matches("/", false));

        // Exact turns the prefix off.

        assert!(reports.matches("/reports", true));
        assert!(reports.matches("/reports/", true));
        assert!(!reports.matches("/reports/daily", true));

        // The pattern of every path.

        let root = pattern("/");
        assert!(root.is_empty());
        assert!(root.matches("/", false));
        assert!(root.matches("/anything/at/all", false));
        assert!(root.matches("/", true));
        assert!(!root.matches("/a", true));

        assert_eq!(pattern("/reports/").text(), "/reports");
        assert_eq!(root.text(), "/");
    }

    #[test]
    fn a_star_is_exactly_one_segment() {
        let under = pattern("/reports/*");
        assert!(!under.matches("/reports", false));
        assert!(!under.matches("/reports/", false));
        assert!(under.matches("/reports/daily", false));
        assert!(under.matches("/reports/daily/pdf", false));
        assert!(!under.matches("/reportsx/daily", false));
        assert!(under.matches("/reports/daily", true));
        assert!(!under.matches("/reports/daily/pdf", true));

        let deploys = pattern("/api/v1/sites/*/*/deploys");
        assert!(deploys.matches("/api/v1/sites/acme/shop/deploys", false));
        assert!(!deploys.matches("/api/v1/sites/acme/deploys", false));
        assert!(!deploys.matches("/api/v1/sites//shop/deploys", false));
        assert_eq!(deploys.text(), "/api/v1/sites/*/*/deploys");
    }

    #[test]
    fn what_is_no_pattern_is_refused() {
        assert!(Pattern::parse("reports").unwrap_err().contains("from /"));
        assert!(
            Pattern::parse("/a//b")
                .unwrap_err()
                .contains("empty segment")
        );

        for text in ["/a/**", "/a/**/b", "/a/b*", "/a/*.pdf"] {
            assert!(
                Pattern::parse(text)
                    .unwrap_err()
                    .contains("one whole segment"),
                "{text}"
            );
        }
    }

    #[test]
    fn the_longer_pattern_ranks_first_and_a_literal_beats_a_star() {
        let first = |one: &str, other: &str| match pattern(one).rank(&pattern(other)) {
            Ordering::Less => one.to_owned(),
            Ordering::Greater => other.to_owned(),
            Ordering::Equal => "neither".to_owned(),
        };

        assert_eq!(first("/api", "/api/*/export"), "/api/*/export");
        assert_eq!(first("/api/v1", "/api/*/export"), "/api/*/export");
        assert_eq!(
            first("/api/v1/export", "/api/*/export/csv"),
            "/api/*/export/csv"
        );
        assert_eq!(first("/a/*/c", "/a/b/*"), "/a/b/*");
        assert_eq!(first("/a/b", "/a/c"), "neither");
        assert_eq!(first("/", "/a"), "/a");
    }

    #[test]
    fn a_pattern_meets_a_prefix_one_of_them_covers() {
        assert!(pattern("/reports").meets("/reports/admin"));
        assert!(pattern("/reports/admin").meets("/reports"));
        assert!(pattern("/reports/*").meets("/reports/admin"));
        assert!(pattern("/*/admin").meets("/reports"));
        assert!(!pattern("/reports").meets("/admin"));
        assert!(!pattern("/reports/*/x").meets("/reports/a/y"));
        assert!(pattern("/").meets("/admin"));
    }
}
