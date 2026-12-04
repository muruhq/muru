//! The operator's caps on what an application asks for a request
//! (design specification section 4.6, ADR 0110), worked out as the edge
//! works them out, for what is reported: the limits a deploy, a start
//! or `deployment show --effective` says a cap lowered.
//!
//! An application asks, in its release's table, its requests rules and
//! a worker group's `queue_timeout`. What it does not ask is the
//! built-in default. The value is then lowered to the most specific cap
//! of the route's, the application's and the virtual host's `limits`,
//! and to the node's, which bounds everything.

use std::time::Duration;

use crate::model::{ReleaseSpec, ServedLimits};

/// How many limits there are.
pub const COUNT: usize = 6;

/// The limits, by the key a release's table gives each.
pub const KEYS: [&str; COUNT] = [
    "max_body_size",
    "timeouts.queue_timeout",
    "timeouts.request_deadline",
    "timeouts.body_idle_timeout",
    "timeouts.response_idle_timeout",
    "websocket_max_message_size",
];

/// The limits as numbers, in the order of `KEYS`: the sizes in bytes
/// and the timeouts in milliseconds.
pub type Values = [u64; COUNT];

/// What one level states of the limits, none where it says nothing.
pub type Stated = [Option<u64>; COUNT];

/// A level's limits as numbers.
pub fn stated(limits: &ServedLimits) -> Stated {
    [
        limits.max_body_size,
        limits.queue_timeout_ms,
        limits.request_deadline_ms,
        limits.body_idle_timeout_ms,
        limits.response_idle_timeout_ms,
        limits.websocket_max_message_size,
    ]
}

/// The edge's values as numbers.
pub fn values(values: &muru_edge::RequestValues) -> Values {
    let ms = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);

    [
        values.max_body_size,
        ms(values.queue_timeout),
        ms(values.request_deadline),
        ms(values.body_idle_timeout),
        ms(values.response_idle_timeout),
        values.websocket_max_message_size,
    ]
}

/// What a request has where its application asks for nothing.
pub fn defaults() -> Values {
    values(&muru_edge::RequestValues::DEFAULTS)
}

/// A value as a table writes it: a size for the first key and the
/// last, a duration for the others.
pub fn text(index: usize, value: u64) -> String {
    if index == 0 || index == COUNT - 1 {
        muru_config::format_size(value)
    } else {
        muru_config::format_duration(Duration::from_millis(value))
    }
}

/// One level of caps, with what a message calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level {
    /// Such as `host api's limits`.
    pub name: String,
    /// The caps it states.
    pub caps: Stated,
}

/// The caps one request comes under: those of the route, the
/// application and the host it came by, the most specific first, and
/// the node's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// The route's, the application's and the host's, in that order,
    /// those that state any.
    pub specific: Vec<Level>,
    /// The node's caps.
    pub node: Values,
    /// What a message calls the node's cap on each limit: the daemon's
    /// table, or the option that raises it for a run or a serve.
    pub node_names: [String; COUNT],
}

/// A limit as worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    /// The value in force.
    pub value: u64,
    /// What it was before a cap lowered it, with what the cap is
    /// called; none where no cap did.
    pub lowered: Option<(u64, String)>,
}

impl Context {
    /// The caps of a node alone, each called `name`.
    pub fn node(node: &muru_edge::RequestValues, name: &str) -> Self {
        Self {
            specific: Vec::new(),
            node: values(node),
            node_names: std::array::from_fn(|_| name.to_owned()),
        }
    }

    /// The limit at `index` for a request that asks `asked` of it.
    pub fn settle(&self, index: usize, asked: Option<u64>) -> Settled {
        let before = asked.unwrap_or(defaults()[index]);
        let mut value = before;
        let mut by = None;

        if let Some((cap, name)) = self
            .specific
            .iter()
            .find_map(|level| level.caps[index].map(|cap| (cap, &level.name)))
            && cap < value
        {
            value = cap;
            by = Some(name.clone());
        }

        if self.node[index] < value {
            value = self.node[index];
            by = Some(self.node_names[index].clone());
        }

        Settled {
            value,
            lowered: by.map(|name| (before, name)),
        }
    }
}

/// What one part of a release asks: the release itself, one of its
/// rules or a worker group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    /// What a message calls it: `the release`, a rule by its paths and
    /// match, or `group NAME`.
    pub who: String,
    /// What it asks.
    pub asked: Stated,
}

/// Everything a release asks: its own table's limits, each of its
/// rules' and each worker group's `queue_timeout`.
pub fn asks(spec: &ReleaseSpec) -> Vec<Ask> {
    let mut asks = vec![Ask {
        who: "the release".to_owned(),
        asked: stated(&spec.limits),
    }];

    asks.extend(
        crate::requests::limits_of(&spec.requests)
            .into_iter()
            .map(|(who, limits)| Ask {
                who,
                asked: stated(&limits),
            }),
    );
    asks.extend(spec.groups.iter().map(|group| Ask {
        who: format!("group {}", group.name),
        asked: stated(&group.limits),
    }));
    asks.retain(|ask| ask.asked.iter().any(Option::is_some));
    asks
}

/// Each limit asked that a cap lowers, in any of the contexts the
/// release's requests come by, one line each: who asks, for what, and
/// the cap it was lowered to with what the cap is called. A built-in
/// default that a cap lowers is no line, since nobody asked for it.
pub fn lowered(asks: &[Ask], contexts: &[Context]) -> Vec<String> {
    let mut lines = Vec::new();

    for ask in asks {
        for (index, asked) in ask.asked.iter().enumerate() {
            let Some(asked) = asked else {
                continue;
            };

            for context in contexts {
                let Settled {
                    value,
                    lowered: Some((_, name)),
                } = context.settle(index, Some(*asked))
                else {
                    continue;
                };

                let key = KEYS[index].trim_start_matches("timeouts.");
                let line = format!(
                    "{} asks for {key} {}; lowered to the cap of {} ({name})",
                    ask.who,
                    text(index, *asked),
                    text(index, value),
                );

                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
        }
    }

    lines
}

/// What the daemon's `[limits]` table is called in a message.
pub const NODE: &str = "the daemon's [limits]";

/// The caps of a `limits` table as numbers; nothing for a table that
/// does not check, which an apply refused.
pub fn table(limits: Option<&muru_config::RequestCaps>) -> Stated {
    stated(&ServedLimits::from_settings(
        &muru_config::check_request_caps(limits).unwrap_or_default(),
    ))
}

/// The contexts an application's requests come by under the daemon:
/// one for each route to it, with the route's, the application's and
/// the route's host's caps, or the application's alone when no route
/// reaches it.
pub fn contexts(store: &crate::store::Store, app: &str, node: &muru_edge::Limits) -> Vec<Context> {
    let own = Level {
        name: format!("application {app}'s limits"),
        caps: store
            .app(app)
            .map_or([None; COUNT], |app| stated(&app.settings.cap())),
    };
    let hosts: std::collections::BTreeMap<_, _> =
        store.hosts().unwrap_or_default().into_iter().collect();
    let node = Context::node(&node.caps, NODE);

    let mut contexts: Vec<Context> = store
        .routes()
        .unwrap_or_default()
        .iter()
        .filter(|route| route.app == app)
        .map(|route| Context {
            specific: vec![
                Level {
                    name: format!("route {} {}'s limits", route.host, route.key()),
                    caps: table(route.limits.as_ref()),
                },
                own.clone(),
                Level {
                    name: format!("host {}'s limits", route.host),
                    caps: table(hosts.get(&route.host).and_then(|host| host.limits.as_ref())),
                },
            ],
            ..node.clone()
        })
        .collect();

    if contexts.is_empty() {
        contexts.push(Context {
            specific: vec![own],
            ..node
        });
    }

    contexts
}

/// Each limit a release asks that a cap lowers now, under the daemon.
pub fn lowered_for(
    store: &crate::store::Store,
    app: &str,
    spec: &ReleaseSpec,
    node: &muru_edge::Limits,
) -> Vec<String> {
    lowered(&asks(spec), &contexts(store, app, node))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1024 * 1024;

    fn body(size: u64) -> Stated {
        [Some(size * MB), None, None, None, None, None]
    }

    #[test]
    fn a_limit_is_what_is_asked_or_the_default_under_the_most_specific_cap_and_the_nodes() {
        let node = muru_edge::RequestValues::CAPS;
        let mut context = Context::node(&node, "the daemon's [limits]");

        // Nothing asked and nothing but the node: the default.

        assert_eq!(context.settle(0, None).value, 10 * MB);
        assert_eq!(context.settle(2, None).value, 60_000);

        // The node bounds what is asked.

        let settled = context.settle(0, Some(500 * MB));
        assert_eq!(settled.value, 100 * MB);
        assert_eq!(
            settled.lowered,
            Some((500 * MB, "the daemon's [limits]".to_owned()))
        );

        // The most specific cap is the one used: the application's
        // before the host's, though the host's is the smaller.

        context.specific = vec![
            Level {
                name: "application shop's limits".to_owned(),
                caps: body(50),
            },
            Level {
                name: "host api's limits".to_owned(),
                caps: body(20),
            },
        ];
        assert_eq!(context.settle(0, Some(30 * MB)).lowered, None);
        assert_eq!(context.settle(0, Some(80 * MB)).value, 50 * MB);

        // A cap never supplies a value, and lowers the default.

        assert_eq!(context.settle(0, None).value, 10 * MB);
        context.specific[0].caps = body(1);
        assert_eq!(context.settle(0, None).value, MB);
    }

    #[test]
    fn what_a_cap_lowers_is_a_line_naming_who_asked_and_the_cap() {
        let asks = [
            Ask {
                who: "the release".to_owned(),
                asked: [Some(5 * MB), None, Some(3_600_000), None, None, None],
            },
            Ask {
                who: "/uploads".to_owned(),
                asked: body(500),
            },
        ];
        let node = Context::node(
            &muru_edge::RequestValues::CAPS,
            "raise it with --max-body-size",
        );

        assert_eq!(
            lowered(&asks, std::slice::from_ref(&node)),
            [
                "the release asks for request_deadline 3600s; lowered to the cap of 600s (raise it \
                 with --max-body-size)",
                "/uploads asks for max_body_size 500MB; lowered to the cap of 100MB (raise it \
                 with --max-body-size)",
            ]
        );

        // The default lowered is no line.

        let small = Context::node(
            &muru_edge::RequestValues {
                max_body_size: MB,
                ..muru_edge::RequestValues::CAPS
            },
            "the daemon's [limits]",
        );
        assert!(lowered(&[], &[small]).is_empty());
    }
}
