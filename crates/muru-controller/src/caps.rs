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

use std::collections::BTreeMap;
use std::time::Duration;

use muru_proto::admin::v1 as pb;

use crate::config::{Action, Change};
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

/// The caps an application's requests come under before the node's:
/// its own, and those of each route to it with its host's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Around {
    /// The application's name.
    pub app: String,
    /// The application's own caps.
    pub own: Stated,
    /// The routes to it.
    pub routes: Vec<Reaching>,
}

impl Around {
    /// The caps as the store has them, with planned `changes` made
    /// (issue 1428), so that a plan says of a release what the daemon
    /// says of it once the plan is carried out.
    pub fn after(store: &crate::store::Store, app: &str, changes: &[Change]) -> Self {
        let own = crate::config::app_after(store.app(app).ok(), app, changes);
        let mut hosts: BTreeMap<String, Stated> = store
            .hosts()
            .unwrap_or_default()
            .into_iter()
            .map(|(name, host)| (name, table(host.limits.as_ref())))
            .collect();
        let mut routes: BTreeMap<(String, String), muru_config::Route> = store
            .routes()
            .unwrap_or_default()
            .into_iter()
            .map(|route| ((route.host.clone(), route.key()), route))
            .collect();

        for change in changes {
            match &change.action {
                Action::PutHost { name, host, .. } => {
                    hosts.insert(name.clone(), table(host.limits.as_ref()));
                }
                Action::RemoveHost { name } => {
                    hosts.remove(name);
                    routes.retain(|(host, _), _| host != name);
                }
                Action::PutRoute { route, .. } => {
                    routes.insert((route.host.clone(), route.key()), (**route).clone());
                }
                Action::RemoveRoute { host, path } => {
                    routes.remove(&(host.clone(), path.clone()));
                }
                _ => {}
            }
        }

        Self {
            app: app.to_owned(),
            own: stated(&own.settings.cap()),
            routes: routes
                .into_iter()
                .filter(|(_, route)| route.app == app)
                .map(|((host, path), route)| Reaching {
                    route: table(route.limits.as_ref()),
                    host_caps: hosts.get(&host).copied().unwrap_or([None; COUNT]),
                    host,
                    path,
                })
                .collect(),
        }
    }

    /// The contexts the application's requests come by under the
    /// daemon: one for each route to it, with the route's, the
    /// application's and the route's host's caps, or the application's
    /// alone when no route reaches it.
    fn contexts(&self, node: &muru_edge::Limits) -> Vec<Context> {
        let own = Level {
            name: format!("application {}'s limits", self.app),
            caps: self.own,
        };
        let node = Context::node(&node.caps, NODE);

        if self.routes.is_empty() {
            return vec![Context {
                specific: vec![own],
                ..node
            }];
        }

        self.routes
            .iter()
            .map(|route| Context {
                specific: vec![
                    Level {
                        name: format!("route {} {}'s limits", route.host, route.path),
                        caps: route.route,
                    },
                    own.clone(),
                    Level {
                        name: format!("host {}'s limits", route.host),
                        caps: route.host_caps,
                    },
                ],
                ..node.clone()
            })
            .collect()
    }

    /// Each limit a release asks that one of these caps or the node's
    /// lowers.
    pub fn lowered(&self, spec: &ReleaseSpec, node: &muru_edge::Limits) -> Vec<String> {
        lowered(&asks(spec), &self.contexts(node))
    }

    /// The caps in force for the application, as [`in_force`] gives
    /// them; the node's alone for one that does not exist.
    pub fn in_force(
        &self,
        node: &muru_edge::Limits,
        stated_by_node: &[bool; COUNT],
    ) -> Vec<pb::RequestCap> {
        in_force(
            &values(&node.caps),
            &node_from(stated_by_node),
            &self.own,
            &self.routes,
        )
    }
}

/// Each limit a release asks that a cap lowers now, under the daemon.
pub fn lowered_for(
    store: &crate::store::Store,
    app: &str,
    spec: &ReleaseSpec,
    node: &muru_edge::Limits,
) -> Vec<String> {
    Around::after(store, app, &[]).lowered(spec, node)
}

/// What a cap that nothing set is said to come from.
pub const BUILT_IN: &str = "built-in";

/// What an application's own cap is said to come from.
pub const APPLICATION: &str = "the application";

/// A limit's key as a `limits` table writes it.
pub fn key(index: usize) -> &'static str {
    KEYS[index].trim_start_matches("timeouts.")
}

/// A cap as the configuration writes it: a size as `100MB`, a duration
/// in the largest of hours, minutes, seconds and milliseconds that
/// divides it, as `5m`.
pub fn written(index: usize, value: u64) -> String {
    if index == 0 || index == COUNT - 1 {
        return muru_config::format_size(value);
    }

    for (scale, unit) in [(3_600_000, "h"), (60_000, "m"), (1000, "s")] {
        if value != 0 && value.is_multiple_of(scale) {
            return format!("{}{unit}", value / scale);
        }
    }

    format!("{value}ms")
}

/// Which of the node's caps the daemon's `[limits]` table states.
pub fn node_stated(limits: Option<&muru_config::Limits>) -> [bool; COUNT] {
    let Some(limits) = limits else {
        return [false; COUNT];
    };

    [
        limits.max_body_size.is_some(),
        limits.queue_timeout.is_some(),
        limits.request_deadline.is_some(),
        limits.body_idle_timeout.is_some(),
        limits.response_idle_timeout.is_some(),
        limits.websocket_max_message_size.is_some(),
    ]
}

/// What each of the daemon's caps is said to come from: its `[limits]`
/// where the table states the key, built-in where it does not.
pub fn node_from(stated: &[bool; COUNT]) -> [String; COUNT] {
    stated.map(|stated| if stated { NODE } else { BUILT_IN }.to_owned())
}

fn cap(index: usize, value: u64, from: &str, host: &str, path: &str) -> pb::RequestCap {
    pb::RequestCap {
        key: key(index).to_owned(),
        value,
        text: written(index, value),
        from: from.to_owned(),
        host: host.to_owned(),
        path: path.to_owned(),
    }
}

/// The node's caps as the admin API gives them: every key, each with
/// what it comes from.
pub fn node_caps(node: &Values, from: &[String; COUNT]) -> Vec<pb::RequestCap> {
    (0..COUNT)
        .map(|index| cap(index, node[index], &from[index], "", ""))
        .collect()
}

/// A route that reaches an application, with the caps it and its host
/// state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaching {
    /// The route's virtual host.
    pub host: String,
    /// What identifies the route within its host.
    pub path: String,
    /// The route's own caps.
    pub route: Stated,
    /// Its host's caps.
    pub host_caps: Stated,
}

/// The caps in force on what an application may ask for a request
/// (ADR 0110), as the admin API gives them. First every key for a
/// request that no host or route caps: the application's own cap where
/// it states one, else the node's. Then one for each host that states
/// a key the application does not, which holds for requests by that
/// host, and one for each key a route states, which holds for requests
/// by that route: the most specific of the route, the application and
/// the host is the cap, so a host's cap on a key the application caps
/// is not in force and is not listed. Each is lowered to the node's
/// cap, and then says it comes from the node.
pub fn in_force(
    node: &Values,
    node_from: &[String; COUNT],
    own: &Stated,
    routes: &[Reaching],
) -> Vec<pb::RequestCap> {
    let bounded = |index: usize, stated: u64, from: &str, host: &str, path: &str| {
        if stated <= node[index] {
            cap(index, stated, from, host, path)
        } else {
            cap(index, node[index], &node_from[index], host, path)
        }
    };

    let mut caps: Vec<pb::RequestCap> = (0..COUNT)
        .map(|index| match own[index] {
            Some(stated) => bounded(index, stated, APPLICATION, "", ""),
            None => cap(index, node[index], &node_from[index], "", ""),
        })
        .collect();

    // Each host once, in the order its routes come.

    let mut hosts: Vec<&Reaching> = Vec::new();

    for route in routes {
        if !hosts.iter().any(|seen| seen.host == route.host) {
            hosts.push(route);
        }
    }

    for route in hosts {
        let from = format!("host {}", route.host);

        for (index, stated) in route.host_caps.iter().enumerate() {
            if let (Some(stated), None) = (stated, own[index]) {
                caps.push(bounded(index, *stated, &from, &route.host, ""));
            }
        }
    }

    for route in routes {
        let from = format!("route {}{}", route.host, route.path);

        for (index, stated) in route.route.iter().enumerate() {
            if let Some(stated) = stated {
                caps.push(bounded(index, *stated, &from, &route.host, &route.path));
            }
        }
    }

    caps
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

    #[test]
    fn the_caps_in_force_are_the_most_specific_of_route_application_and_host_under_the_nodes() {
        let node = values(&muru_edge::RequestValues {
            request_deadline: Duration::from_secs(300),
            ..muru_edge::RequestValues::CAPS
        });
        let from = node_from(&[false, false, true, false, false, false]);
        let brief = |caps: &[pb::RequestCap]| -> Vec<String> {
            caps.iter()
                .map(|cap| {
                    format!(
                        "{} {} {} [{}{}]",
                        cap.key, cap.text, cap.from, cap.host, cap.path
                    )
                })
                .collect()
        };

        // Nothing but the node: every key, the daemon's where its table
        // states it and built-in where it does not.

        assert_eq!(
            brief(&in_force(&node, &from, &[None; COUNT], &[])),
            [
                "max_body_size 100MB built-in []",
                "queue_timeout 30s built-in []",
                "request_deadline 5m the daemon's [limits] []",
                "body_idle_timeout 5m built-in []",
                "response_idle_timeout 5m built-in []",
                "websocket_max_message_size 64MB built-in []",
            ]
        );

        // The application's own cap holds where it states one, and the
        // node's bounds it. A host's cap is in force only on a key the
        // application leaves alone; a route's is, whatever the others
        // state, and the node's bounds that too.

        let own = [Some(50 * MB), None, Some(3_600_000), None, None, None];
        let routes = [
            Reaching {
                host: "shop.example".to_owned(),
                path: "/".to_owned(),
                route: [None; COUNT],
                host_caps: [Some(20 * MB), Some(2000), None, None, None, None],
            },
            Reaching {
                host: "shop.example".to_owned(),
                path: "/uploads".to_owned(),
                route: [Some(500 * MB), Some(10_000), None, None, None, None],
                host_caps: [Some(20 * MB), Some(2000), None, None, None, None],
            },
        ];
        let caps = brief(&in_force(&node, &from, &own, &routes));

        assert_eq!(caps[0], "max_body_size 50MB the application []");
        assert_eq!(caps[2], "request_deadline 5m the daemon's [limits] []");
        assert_eq!(
            caps[COUNT..],
            [
                "queue_timeout 2s host shop.example [shop.example]",
                "max_body_size 100MB built-in [shop.example/uploads]",
                "queue_timeout 10s route shop.example/uploads [shop.example/uploads]",
            ]
        );
    }
}
