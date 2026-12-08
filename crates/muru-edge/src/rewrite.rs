//! Rewrite rules (design specification section 4.23): a release's, tried
//! against the path the release sees, and a route's, tried against the
//! path the client sent. A list's rules are tried in order and the first
//! whose `from` matches the whole path is used: the request is served as
//! the rule's `to`, with its method and body kept, or answered with a
//! redirect there. Each list is tried once for a request, so a rewritten
//! path is never rewritten by the same list again.

use std::sync::Arc;

use http::StatusCode;
use muru_common::rewrite::{Target, Template};
use muru_proto::edge::v1 as pb;

/// Whose rule rewrote a request, as `muru.rewritten_by` says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// A rule of the operator's route.
    Route,
    /// A rule of the release's project.
    Project,
}

impl Level {
    /// The word the application and the access log are given.
    pub fn name(self) -> &'static str {
        match self {
            Level::Route => "route",
            Level::Project => "project",
        }
    }
}

/// What a rule does with the client's query string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Query {
    Keep,
    Drop,
    Merge,
}

#[derive(Debug)]
struct Rule {
    from: Template,
    to: Target,
    query: Query,
    redirect: Option<StatusCode>,
    name: Arc<str>,
}

/// A list of rules, in the order they are tried.
#[derive(Debug, Default)]
pub struct Rules {
    rules: Vec<Rule>,
}

/// What the rule that matched a request's path makes of it.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The rule, by its `from`.
    pub rule: Arc<str>,
    /// The status of the redirect the rule answers; none for a rewrite,
    /// which is served.
    pub redirect: Option<StatusCode>,
    /// Where the request goes: a path in the canonical spelling, or
    /// for a redirect it may be a URL.
    pub location: String,
    /// The location is a URL, sent as it is.
    pub url: bool,
    own_query: Option<String>,
    query: Query,
}

impl Outcome {
    /// The query string the request goes on with, given the client's.
    pub fn query(&self, client: Option<&str>) -> Option<String> {
        let client = client.filter(|query| !query.is_empty());
        let own = self.own_query.as_deref().filter(|query| !query.is_empty());

        match self.query {
            Query::Keep => client.map(str::to_owned),
            Query::Drop => own.map(str::to_owned),
            Query::Merge => match (own, client) {
                (Some(own), Some(client)) => Some(format!("{own}&{client}")),
                (own, client) => own.or(client).map(str::to_owned),
            },
        }
    }

    /// The location with `prefix` in front of a path, which a URL does
    /// not take, and the query string after it.
    pub fn target(&self, prefix: &str, client_query: Option<&str>) -> String {
        let prefix = if self.url { "" } else { prefix };

        match self.query(client_query) {
            Some(query) => format!("{prefix}{}?{query}", self.location),
            None => format!("{prefix}{}", self.location),
        }
    }
}

impl Rules {
    /// Compile the rules of a snapshot or a run, which the
    /// configuration checked; one that cannot be read is refused with
    /// its `from`.
    pub fn compile(messages: &[pb::RewriteRule]) -> Result<Self, String> {
        let mut rules = Vec::with_capacity(messages.len());

        for message in messages {
            let from =
                Template::parse(&message.from).map_err(|error| format!("rewrite: from {error}"))?;
            let to = Target::parse(&message.to, &from)
                .map_err(|error| format!("rewrite {}: to {error}", message.from))?;

            let query = match message.query.as_str() {
                "" | "keep" => Query::Keep,
                "drop" => Query::Drop,
                "merge" => Query::Merge,
                other => {
                    return Err(format!(
                        "rewrite {}: query is keep, drop or merge, not {other:?}",
                        message.from
                    ));
                }
            };

            let redirect = match (message.redirect.as_str(), message.get) {
                ("", false) => None,
                ("temporary", false) => Some(StatusCode::TEMPORARY_REDIRECT),
                ("temporary", true) => Some(StatusCode::FOUND),
                ("permanent", false) => Some(StatusCode::PERMANENT_REDIRECT),
                ("permanent", true) => Some(StatusCode::MOVED_PERMANENTLY),
                ("", true) => {
                    return Err(format!(
                        "rewrite {}: method is for a redirect",
                        message.from
                    ));
                }
                (other, _) => {
                    return Err(format!(
                        "rewrite {}: redirect is temporary or permanent, not {other:?}",
                        message.from
                    ));
                }
            };

            if redirect.is_none() && to.is_url() {
                return Err(format!(
                    "rewrite {}: to is a URL, which only a redirect can go to",
                    message.from
                ));
            }

            rules.push(Rule {
                from,
                to,
                query,
                redirect,
                name: Arc::from(message.from.as_str()),
            });
        }

        Ok(Rules { rules })
    }

    /// Whether there are no rules.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// What the first rule that matches `path`, a path in the canonical
    /// spelling, makes of it; none when no rule matches.
    pub fn apply(&self, path: &str) -> Option<Outcome> {
        self.rules.iter().find_map(|rule| {
            let captures = rule.from.matches(path)?;

            Some(Outcome {
                rule: Arc::clone(&rule.name),
                redirect: rule.redirect,
                location: rule.to.location(&captures),
                url: rule.to.is_url(),
                own_query: rule.to.query(&captures),
                query: rule.query,
            })
        })
    }
}

/// A rewrite a request went through, for its record and for what the
/// application is told.
#[derive(Debug, Clone)]
pub struct Applied {
    /// Whose rule it was.
    pub level: Level,
    /// The rule, by its `from`.
    pub rule: Arc<str>,
    /// The path the request went on as.
    pub path: String,
}

impl Applied {
    /// The rewrite as the access log names it.
    pub fn noted(&self) -> String {
        format!("{} {} -> {}", self.level.name(), self.rule, self.path)
    }
}

#[cfg(test)]
mod tests {
    use http::StatusCode;
    use muru_proto::edge::v1 as pb;

    use super::Rules;

    fn rule(from: &str, to: &str) -> pb::RewriteRule {
        pb::RewriteRule {
            from: from.to_owned(),
            to: to.to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn the_first_rule_that_matches_is_used() {
        let rules = Rules::compile(&[
            pb::RewriteRule {
                redirect: "permanent".to_owned(),
                ..rule("/p/old", "/gone")
            },
            rule("/p/{id}", "/posts/{id}"),
            rule("/p/{rest...}", "/never"),
        ])
        .unwrap();

        let redirect = rules.apply("/p/old").unwrap();
        assert_eq!(redirect.redirect, Some(StatusCode::PERMANENT_REDIRECT));
        assert_eq!(redirect.target("/blog", Some("x=1")), "/blog/gone?x=1");

        let rewrite = rules.apply("/p/a%20b").unwrap();
        assert_eq!(rewrite.redirect, None);
        assert_eq!(&*rewrite.rule, "/p/{id}");
        assert_eq!(rewrite.target("", None), "/posts/a%20b");
        assert!(rules.apply("/q/7").is_none());
    }

    #[test]
    fn a_rule_says_what_becomes_of_the_query_and_which_redirect_it_is() {
        let with = |query: &str, redirect: &str, get: bool| {
            Rules::compile(&[pb::RewriteRule {
                query: query.to_owned(),
                redirect: redirect.to_owned(),
                get,
                ..rule("/a", "https://example.com/b?own=1")
            }])
            .unwrap()
            .apply("/a")
            .unwrap()
        };

        let merged = with("merge", "temporary", false);
        assert_eq!(merged.redirect, Some(StatusCode::TEMPORARY_REDIRECT));
        assert_eq!(
            merged.target("/blog", Some("x=1")),
            "https://example.com/b?own=1&x=1",
            "a URL takes no prefix"
        );
        assert_eq!(merged.target("", None), "https://example.com/b?own=1");

        let dropped = with("drop", "temporary", true);
        assert_eq!(dropped.redirect, Some(StatusCode::FOUND));
        assert_eq!(
            dropped.target("", Some("x=1")),
            "https://example.com/b?own=1"
        );
        assert_eq!(
            with("drop", "permanent", true).redirect,
            Some(StatusCode::MOVED_PERMANENTLY)
        );

        for (message, said) in [
            (rule("/a", "https://example.com/"), "only a redirect"),
            (
                pb::RewriteRule {
                    get: true,
                    ..rule("/a", "/b")
                },
                "method is for a redirect",
            ),
            (
                pb::RewriteRule {
                    query: "append".to_owned(),
                    ..rule("/a", "/b")
                },
                "keep, drop or merge",
            ),
            (rule("/a/{id}", "/b/{other}"), "does not capture"),
        ] {
            let error = Rules::compile(&[message]).unwrap_err();
            assert!(error.contains(said), "{error}");
        }
    }
}
