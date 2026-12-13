//! A release's rules for some of its requests (design specification
//! section 4.6, ADR 0109): the `[[tool.muru.requests]]` entries of its
//! project, compiled for the request path.
//!
//! A rule selects requests as a worker group does, by path and by what
//! it asks of the request beside it: the client's class, the host and
//! the method. A request takes each setting from the rule that ranks
//! first among those that match it and set it. A rule asking with more
//! lists ranks before one asking with fewer; among rules asking as much
//! the one whose path has more segments does, and between paths of a
//! length the one with a literal segment where the other first has `*`.

use std::sync::Arc;

use muru_common::patterns::Pattern;
use muru_proto::edge::v1 as pb;

use crate::routing::Client;

/// What a rule or a worker group asks of a request beside its path
/// (ADR 0033): every list given must name the request's class, host or
/// method.
#[derive(Debug, Clone, Default)]
pub struct Asks {
    /// The client classes taken (section 4.14); every class when empty.
    pub classes: Vec<String>,
    /// The hosts taken, lower case; every host when empty.
    pub hosts: Vec<String>,
    /// The methods taken; every method when empty.
    pub methods: Vec<String>,
}

impl Asks {
    /// How many lists are given, for the rank.
    pub fn lists(&self) -> usize {
        [
            !self.classes.is_empty(),
            !self.hosts.is_empty(),
            !self.methods.is_empty(),
        ]
        .into_iter()
        .filter(|given| *given)
        .count()
    }

    /// Whether a request of the client's class, carrying `carried` as
    /// its host to the client's virtual host, with its method, satisfies
    /// every list given. A host is named by the name carried, by the
    /// virtual host's own, or by that of the declared host an automatic
    /// host is like.
    pub fn takes(&self, client: &Client<'_>, carried: Option<&str>) -> bool {
        (self.classes.is_empty() || self.classes.iter().any(|name| name == client.client_class))
            && (self.hosts.is_empty()
                || self.hosts.iter().any(|host| {
                    let host = Some(host.as_str());
                    host == carried || host == client.virtual_host || host == client.like
                }))
            && (self.methods.is_empty()
                || self
                    .methods
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(client.method)))
    }
}

/// What the rules that match a request set for it.
#[derive(Debug, Clone, Default)]
pub struct Applied {
    /// The limits (section 4.6), each from the first rule that sets it.
    pub limits: crate::RequestLimits,
    /// How its upload is received (section 4.11): the upload keys of the
    /// first rule that sets `upload`, together.
    pub upload: Option<Arc<crate::uploads::Policy>>,
    /// What becomes of the request's body (section 4.6), each key from
    /// the first rule that sets it.
    pub bodies: crate::body::Asked,
    /// The compression settings (section 4.17), each key from the first
    /// rule that sets it.
    pub compression: Option<Arc<pb::CompressionChoice>>,
    /// The rules for response headers (section 4.7) of the first rule
    /// that has any.
    pub response_headers: Option<Arc<crate::headers::Rules>>,
}

/// One path of a rule, with what the rule asks and sets.
#[derive(Debug)]
struct Entry {
    pattern: Pattern,
    exact: bool,
    asks: Asks,
    settings: Arc<Applied>,
}

/// A release's rules, the first in rank first.
#[derive(Debug, Default)]
pub struct Rules {
    entries: Vec<Entry>,
}

impl Rules {
    /// The rules a snapshot or a run carries, compiled and ranked. One
    /// the edge cannot read is reported, with the path it is for.
    pub fn compile(messages: &[pb::RequestRule]) -> Result<Self, String> {
        let mut entries = Vec::new();

        for message in messages {
            let named = || {
                if message.paths.is_empty() {
                    "a rule for every path".to_owned()
                } else {
                    format!("the rule for {}", message.paths.join(", "))
                }
            };

            let upload = match &message.upload {
                Some(upload) => Some(
                    crate::uploads::Policy::from_message(upload)
                        .ok_or_else(|| format!("{}: upload {:?}", named(), upload.mode))?,
                ),
                None => None,
            };

            if let Some(choice) = &message.compression {
                crate::compression::Compression::default()
                    .with(choice)
                    .map_err(|error| format!("{}: compression: {error}", named()))?;
            }

            let settings = Arc::new(Applied {
                limits: crate::RequestLimits::from_message(message.limits.as_ref()),
                upload,
                bodies: crate::body::Asked::from_keys(
                    &message.chunked_body,
                    &message.request_encoding,
                )
                .map_err(|error| format!("{}: {error}", named()))?,
                compression: message.compression.clone().map(Arc::new),
                response_headers: crate::headers::rules_of(message.response_headers.as_ref())
                    .map_err(|error| format!("{}: response_headers: {error}", named()))?,
            });
            let asks = Asks {
                classes: message.client_classes.clone(),
                hosts: message.hosts.clone(),
                methods: message.methods.clone(),
            };

            // A rule without paths covers every path, and ranks as `/`.

            let root = ["/".to_owned()];

            let paths = if message.paths.is_empty() {
                &root[..]
            } else {
                &message.paths[..]
            };

            for path in paths {
                entries.push(Entry {
                    pattern: Pattern::parse(path).map_err(|error| format!("a rule: {error}"))?,
                    exact: message.exact && !message.paths.is_empty(),
                    asks: asks.clone(),
                    settings: Arc::clone(&settings),
                });
            }
        }

        // The sort is stable, so two rules of one rank stay in the order
        // written.

        entries.sort_by(|one, other| {
            other
                .asks
                .lists()
                .cmp(&one.asks.lists())
                .then_with(|| one.pattern.rank(&other.pattern))
        });

        Ok(Self { entries })
    }

    /// Whether the release has no rules.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The request deadlines the rules set, for the longest in force.
    pub fn deadlines(&self) -> impl Iterator<Item = std::time::Duration> + '_ {
        self.entries
            .iter()
            .filter_map(|entry| entry.settings.limits.request_deadline)
    }

    /// What the rules set for a request: each setting from the first
    /// rule in rank that matches the request and sets it. `path` is the
    /// path the release sees, after a route's stripped part, and
    /// `carried` the host the request names.
    pub fn apply(&self, path: &str, client: &Client<'_>, carried: Option<&str>) -> Applied {
        let mut applied = Applied::default();

        if self.entries.is_empty() {
            return applied;
        }

        let mut seen: Option<&Arc<Applied>> = None;

        for entry in &self.entries {
            if !entry.pattern.matches(path, entry.exact) || !entry.asks.takes(client, carried) {
                continue;
            }

            // A rule with several paths that match is one rule.

            if seen.is_some_and(|settings| Arc::ptr_eq(settings, &entry.settings)) {
                continue;
            }

            seen = Some(&entry.settings);
            let own = &entry.settings;
            applied.limits = applied.limits.or(own.limits);
            applied.bodies = applied.bodies.or(own.bodies);

            if applied.upload.is_none() {
                applied.upload.clone_from(&own.upload);
            }

            if applied.response_headers.is_none() {
                applied.response_headers.clone_from(&own.response_headers);
            }

            applied.compression = match (applied.compression.take(), &own.compression) {
                (None, wider) => wider.clone(),
                (narrower, None) => narrower,
                (Some(narrower), Some(wider)) => Some(Arc::new(choice_over(&narrower, wider))),
            };
        }

        applied
    }
}

/// One compression choice laid over a wider one, key by key.
fn choice_over(
    narrower: &pb::CompressionChoice,
    wider: &pb::CompressionChoice,
) -> pb::CompressionChoice {
    pb::CompressionChoice {
        enabled: narrower.enabled.or(wider.enabled),
        encodings: if narrower.encodings.is_empty() {
            wider.encodings.clone()
        } else {
            narrower.encodings.clone()
        },
        min_size: if narrower.min_size == 0 {
            wider.min_size
        } else {
            narrower.min_size
        },
        types: if narrower.types.is_empty() {
            wider.types.clone()
        } else {
            narrower.types.clone()
        },
        level: if narrower.level.is_empty() {
            wider.level.clone()
        } else {
            narrower.level.clone()
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http::HeaderMap;

    use super::*;

    fn limits(body: u64, deadline_s: u64) -> Option<pb::RequestLimits> {
        Some(pb::RequestLimits {
            max_body_size: body,
            request_deadline_ms: deadline_s * 1000,
            ..Default::default()
        })
    }

    fn applied(rules: &Rules, path: &str, method: &str, class: &str) -> Applied {
        let headers = HeaderMap::new();
        let ids = crate::errors::RequestIds::default();

        rules.apply(
            path,
            &Client {
                headers: &headers,
                peer: crate::Peer::Tcp("127.0.0.1:0".parse().expect("an address")),
                secure: false,
                ids: &ids,
                client_class: class,
                host: Some("example.com"),
                virtual_host: None,
                like: None,
                method,
                ja4: None,
                verifier: None,
            },
            Some("example.com"),
        )
    }

    #[test]
    fn a_host_list_names_the_carried_name_the_host_or_the_host_it_is_like() {
        // Issue 1281: a request by an application's automatic name is in
        // the automatic host, which is like the declared host `shop`.

        let headers = HeaderMap::new();
        let ids = crate::errors::RequestIds::default();
        let client = Client {
            headers: &headers,
            peer: crate::Peer::Tcp("127.0.0.1:0".parse().expect("an address")),
            secure: false,
            ids: &ids,
            client_class: "default",
            host: Some("api.shop.localhost"),
            virtual_host: Some("shop.localhost"),
            like: Some("shop"),
            method: "GET",
            ja4: None,
            verifier: None,
        };
        let takes = |host: &str, client: &Client<'_>| {
            let asks = Asks {
                hosts: vec![host.to_owned()],
                ..Asks::default()
            };

            asks.takes(client, client.host)
        };

        assert!(takes("api.shop.localhost", &client));
        assert!(takes("shop.localhost", &client));
        assert!(takes("shop", &client));
        assert!(!takes("blog", &client));

        let alone = Client {
            like: None,
            ..client
        };

        assert!(!takes("shop", &alone));
    }

    #[test]
    fn each_setting_comes_from_the_first_rule_in_rank_that_sets_it() {
        let rules = Rules::compile(&[
            pb::RequestRule {
                paths: vec!["/api".to_owned()],
                limits: limits(1024, 30),
                compression: Some(pb::CompressionChoice {
                    level: "best".to_owned(),
                    min_size: 10,
                    ..Default::default()
                }),
                ..Default::default()
            },
            pb::RequestRule {
                paths: vec!["/api/imports".to_owned(), "/api/*/imports".to_owned()],
                limits: limits(50_000, 0),
                compression: Some(pb::CompressionChoice {
                    enabled: Some(false),
                    min_size: 20,
                    ..Default::default()
                }),
                ..Default::default()
            },
            pb::RequestRule {
                client_classes: vec!["ai-crawler".to_owned()],
                limits: limits(0, 15),
                ..Default::default()
            },
            pb::RequestRule {
                paths: vec!["/api".to_owned()],
                chunked_body: "stream".to_owned(),
                ..Default::default()
            },
            pb::RequestRule {
                paths: vec!["/api/forms".to_owned()],
                chunked_body: "reject".to_owned(),
                ..Default::default()
            },
            pb::RequestRule {
                paths: vec!["/api/imports".to_owned()],
                exact: true,
                methods: vec!["POST".to_owned()],
                upload: Some(pb::Upload {
                    mode: "raw".to_owned(),
                    precheck: true,
                    ..Default::default()
                }),
                response_headers: Some(pb::HeaderRules {
                    set: vec![pb::HeaderField {
                        name: "x-frame-options".to_owned(),
                        value: "DENY".to_owned(),
                    }],
                    ..Default::default()
                }),
                ..Default::default()
            },
        ])
        .expect("compiles");

        // The body from the narrower path, the deadline from the only
        // rule that sets one, the compression key by key.

        let own = applied(&rules, "/api/imports/csv", "POST", "default");
        assert_eq!(own.limits.max_body_size, Some(50_000));
        assert_eq!(own.limits.request_deadline, Some(Duration::from_secs(30)));
        assert!(own.upload.is_none());
        let compression = own.compression.expect("compression");
        assert_eq!(compression.enabled, Some(false));
        assert_eq!(compression.min_size, 20);
        assert_eq!(compression.level, "best");

        // A rule asking more of the request comes before any path.

        let crawler = applied(&rules, "/api/items", "GET", "ai-crawler");
        assert_eq!(crawler.limits.max_body_size, Some(1024));
        assert_eq!(
            crawler.limits.request_deadline,
            Some(Duration::from_secs(15))
        );

        // An exact path and a method.

        let posted = applied(&rules, "/api/imports", "POST", "default");
        assert!(posted.upload.is_some_and(|upload| upload.precheck));
        assert!(posted.response_headers.is_some());
        assert!(
            applied(&rules, "/api/imports", "GET", "default")
                .upload
                .is_none()
        );

        // What becomes of a body without a length: the narrower rule's
        // word over the wider's, and nothing where no rule says.

        use crate::body::Undeclared;
        let chunked = |path: &str| applied(&rules, path, "POST", "default").bodies.chunked;
        assert_eq!(chunked("/api/items"), Some(Undeclared::Stream));
        assert_eq!(chunked("/api/forms/1"), Some(Undeclared::Reject));
        assert_eq!(chunked("/other"), None);

        // A path no rule covers.

        let other = applied(&rules, "/other", "GET", "default");
        assert!(other.limits.is_empty());
        assert!(other.compression.is_none());

        assert_eq!(
            rules.deadlines().max(),
            Some(Duration::from_secs(30)),
            "the longest deadline a rule sets"
        );
    }

    #[test]
    fn a_rule_the_edge_cannot_read_is_reported() {
        let error = Rules::compile(&[pb::RequestRule {
            paths: vec!["/a/**".to_owned()],
            ..Default::default()
        }])
        .unwrap_err();
        assert!(error.contains("one whole segment"), "{error}");

        let error = Rules::compile(&[pb::RequestRule {
            paths: vec!["/a".to_owned()],
            upload: Some(pb::Upload {
                mode: "chunked".to_owned(),
                ..Default::default()
            }),
            ..Default::default()
        }])
        .unwrap_err();
        assert!(error.contains("the rule for /a"), "{error}");
    }
}
