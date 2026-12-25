//! The automatic names of a user daemon (section 4.3, ADR 0114): each
//! application that serves is answered at `APP.localhost` and
//! `*.APP.localhost` on the listeners bound to a loopback address, as a
//! host of that name with a route at `/` to the application would
//! answer. Browsers resolve every `.localhost` name to loopback, so two
//! projects are reached side by side with no host declared. Where a
//! declared host serves the application, the automatic host takes that
//! host's routes and settings, so the name reaches the same site (ADR
//! 0134, issue 1278).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use muru_config::listen::Address;
use muru_config::{Host, Route};

use crate::daemon::Info;
use crate::locations::Mode;
use crate::store::Store;

/// The automatic names a node answers, as hosts and routes.
#[derive(Debug, Clone, Default)]
pub struct Names {
    /// A host for each application that serves, named as its first
    /// name; none where the names are not answered.
    pub hosts: Vec<(String, Host)>,
    /// The routes of those hosts: for each the route at `/` to its
    /// application, or the routes of the declared host it is like.
    pub routes: Vec<Route>,
    /// The declared host each automatic host takes its routes and
    /// settings from, by the automatic host's name; a host with a bare
    /// route at `/` has no entry.
    pub like: BTreeMap<String, String>,
    /// Whether the edge is given them as hosts. With no host declared
    /// and one application serving it takes every request, these names
    /// among them, and the edge is given no host at all.
    pub routed: bool,
    /// The applications a request for a bare loopback name is shown
    /// the addresses of: those that serve, when no host is declared
    /// and more than one does.
    pub listed: Vec<String>,
}

/// The name `app` is answered at.
pub fn name_of(app: &str) -> String {
    format!("{app}.localhost")
}

/// The listeners that answer automatic names: the loopback ones of a
/// user daemon that has them on.
pub fn listeners(mode: Mode, on: bool, listeners: &[(Address, bool)]) -> Vec<SocketAddr> {
    if !on || mode != Mode::User {
        return Vec::new();
    }

    // A Unix socket listener is no loopback address a browser opens a
    // name on, so it answers none.

    listeners
        .iter()
        .filter_map(|(address, _)| address.tcp())
        .filter(|address| address.ip().is_loopback())
        .collect()
}

/// Whether every listener answers automatic names, so that several
/// applications can serve with no host declared.
pub fn cover(mode: Mode, on: bool, all: &[(Address, bool)]) -> bool {
    !all.is_empty() && listeners(mode, on, all).len() == all.len()
}

/// Whether every listener of the running daemon answers them.
pub fn cover_of(info: &Info) -> bool {
    let all = info.listeners.read().expect("listeners poisoned");
    cover(info.locations.mode, info.local_names, &all)
}

/// The automatic names of the running daemon, for the applications
/// the store records as serving.
pub fn of(store: &Store, info: &Info) -> Names {
    let serving: BTreeSet<String> = store
        .apps()
        .unwrap_or_default()
        .into_iter()
        .filter(|app| app.current.is_some())
        .map(|app| app.name)
        .collect();

    of_serving(&serving, store, info)
}

/// The automatic names of the running daemon for the applications
/// `serving`, beside the routes as the store declares them.
pub fn of_serving(serving: &BTreeSet<String>, store: &Store, info: &Info) -> Names {
    of_routes(serving, &store.routes().unwrap_or_default(), store, info)
}

/// The automatic names of the running daemon for the applications
/// `serving`, beside `routes`: the declared routes as they are in
/// force, with the overlays and detours over them.
pub fn of_routes(
    serving: &BTreeSet<String>,
    routes: &[Route],
    store: &Store,
    info: &Info,
) -> Names {
    let all = info.listeners.read().expect("listeners poisoned").clone();
    let local = listeners(info.locations.mode, info.local_names, &all);

    names(
        serving,
        &store.hosts().unwrap_or_default(),
        routes,
        &local,
        local.len() == all.len(),
    )
}

/// The declared host that serves `app`, whose routes and settings the
/// application's automatic host takes (ADR 0134): the default host when
/// it routes to the application, else the first declared host with a
/// route at `/` to it, else the only declared host that routes to it.
/// None when no declared host routes to it, or several do and none of
/// them is marked out.
fn served_by<'a>(
    app: &str,
    declared: &'a [(String, Host)],
    routes: &[Route],
) -> Option<&'a (String, Host)> {
    let routed = |host: &str, root: bool| {
        routes
            .iter()
            .any(|route| route.host == host && route.app == app && (!root || route.path == "/"))
    };

    let serving: Vec<&(String, Host)> = declared
        .iter()
        .filter(|(name, _)| routed(name, false))
        .collect();

    serving
        .iter()
        .find(|(_, host)| host.default)
        .or_else(|| serving.iter().find(|(name, _)| routed(name, true)))
        .or_else(|| serving.first().filter(|_| serving.len() == 1))
        .copied()
}

/// The automatic host that is like the declared host `host`: what the
/// declared host does to a request and its response, under the
/// automatic `names` on the loopback listeners alone. What is the
/// declared host's own stays with it: its names, listeners and
/// certificate, its canonical name and the redirects to it and to
/// HTTPS, and being the default.
fn like(host: &Host, names: Vec<String>, local: &[SocketAddr]) -> Host {
    Host {
        names,
        listeners: local.iter().map(SocketAddr::to_string).collect(),
        tls: None,
        canonical: None,
        https_redirect: Default::default(),
        use_canonical_name: false,
        default: false,
        canonical_redirect: Default::default(),
        ..host.clone()
    }
}

/// The automatic names for the applications `serving`, beside the hosts
/// `declared` and their `routes`, on the listeners `local`, which are
/// every listener when `cover`. A name a declared host claims, exactly
/// or by a wildcard, is left to that host. An application a declared
/// host serves is answered at its automatic name as that host answers:
/// by its routes, under its settings.
pub fn names(
    serving: &BTreeSet<String>,
    declared: &[(String, Host)],
    routes: &[Route],
    local: &[SocketAddr],
    cover: bool,
) -> Names {
    if local.is_empty() || serving.is_empty() {
        return Names::default();
    }

    let routed = !declared.is_empty() || (serving.len() > 1 && cover);

    // With no host declared and a listener others can reach, one
    // application takes every request and several are answered 421.

    if !routed && serving.len() > 1 {
        return Names::default();
    }

    let claimed = |name: &str| {
        let wildcard = name
            .split_once('.')
            .map(|(_, rest)| format!("*.{rest}"))
            .filter(|_| !name.starts_with('*'));

        declared.iter().any(|(_, host)| {
            host.names.iter().any(|taken| {
                let taken = taken.trim_end_matches('.').to_ascii_lowercase();

                // A wildcard over several labels takes every name under
                // its suffix, the automatic wildcard's among them.

                let under = taken
                    .strip_prefix("**")
                    .is_some_and(|suffix| name.trim_start_matches('*').ends_with(suffix));

                taken == name || under || wildcard.as_deref() == Some(taken.as_str())
            })
        })
    };

    let mut found = Names {
        routed,
        ..Names::default()
    };

    let mut named = Vec::new();

    for app in serving {
        let name = name_of(app);

        let names: Vec<String> = [name.clone(), format!("*.{name}")]
            .into_iter()
            .filter(|name| !claimed(name))
            .collect();

        if names.is_empty() || declared.iter().any(|(host, _)| *host == name) {
            continue;
        }

        named.push(app.clone());

        // Issue 1278: the declared host that serves the application
        // gives the automatic one its routes, each under the automatic
        // host and with no name, which is unique among routes, and its
        // settings.

        if let Some((source, host)) = served_by(app, declared, routes) {
            found.hosts.push((name.clone(), like(host, names, local)));
            found.routes.extend(
                routes
                    .iter()
                    .filter(|route| route.host == *source)
                    .map(|route| Route {
                        name: None,
                        host: name.clone(),
                        ..route.clone()
                    }),
            );
            found.like.insert(name, source.clone());
            continue;
        }

        found.hosts.push((
            name.clone(),
            Host {
                names,
                listeners: local.iter().map(SocketAddr::to_string).collect(),
                ..Host::default()
            },
        ));
        found.routes.push(Route {
            host: name,
            path: "/".to_owned(),
            app: app.clone(),
            ..Route::default()
        });
    }

    if declared.is_empty() && serving.len() > 1 {
        found.listed = named;
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local() -> Vec<SocketAddr> {
        vec!["127.0.0.1:9080".parse().expect("an address")]
    }

    fn apps(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn host(names: &[&str]) -> Host {
        Host {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            ..Host::default()
        }
    }

    #[test]
    fn only_a_user_daemons_loopback_listeners_answer() {
        let all = [
            ("127.0.0.1:9080".parse().expect("an address"), false),
            ("[::1]:9443".parse().expect("an address"), true),
            ("0.0.0.0:8000".parse().expect("an address"), false),
        ];

        assert_eq!(listeners(Mode::User, true, &all).len(), 2);
        assert!(listeners(Mode::System, true, &all).is_empty());
        assert!(listeners(Mode::User, false, &all).is_empty());
        assert!(!cover(Mode::User, true, &all));
        assert!(cover(Mode::User, true, &all[..2]));
        assert!(!cover(Mode::User, true, &[]));

        // A Unix socket listener answers no name, so with one the
        // listeners do not all answer them.

        let with_socket = [
            all[0].clone(),
            (
                "unix:/run/muru/l/http.sock".parse().expect("an address"),
                false,
            ),
        ];
        assert_eq!(listeners(Mode::User, true, &with_socket).len(), 1);
        assert!(!cover(Mode::User, true, &with_socket));
    }

    #[test]
    fn one_application_with_no_host_is_named_and_not_routed() {
        let found = names(&apps(&["shop"]), &[], &[], &local(), true);

        assert!(!found.routed);
        assert!(found.listed.is_empty());
        assert_eq!(
            found.hosts[0].1.names,
            ["shop.localhost", "*.shop.localhost"]
        );
        assert_eq!(found.hosts[0].1.listeners, ["127.0.0.1:9080"]);
        assert_eq!(found.routes[0].app, "shop");
    }

    #[test]
    fn several_applications_are_routed_where_every_listener_is_loopback() {
        let found = names(&apps(&["blog", "shop"]), &[], &[], &local(), true);

        assert!(found.routed);
        assert_eq!(found.listed, ["blog", "shop"]);
        assert_eq!(found.hosts.len(), 2);

        let reachable = names(&apps(&["blog", "shop"]), &[], &[], &local(), false);

        assert!(!reachable.routed);
        assert!(reachable.hosts.is_empty());
    }

    #[test]
    fn a_declared_host_keeps_the_names_it_claims() {
        let declared = [
            ("main".to_owned(), host(&["Shop.localhost", "example.com"])),
            ("wild".to_owned(), host(&["*.localhost"])),
            ("api.localhost".to_owned(), host(&["api.example.com"])),
        ];
        let found = names(
            &apps(&["api", "blog", "shop"]),
            &declared,
            &[],
            &local(),
            false,
        );

        assert!(found.routed);
        assert!(found.listed.is_empty());

        let deep = [("deep".to_owned(), host(&["**.localhost"]))];
        assert!(
            names(&apps(&["shop"]), &deep, &[], &local(), true)
                .hosts
                .is_empty()
        );

        // The wildcard takes each first name, and the host named as
        // api's is the declared one.

        let hosts: Vec<(&str, &[String])> = found
            .hosts
            .iter()
            .map(|(name, host)| (name.as_str(), &host.names[..]))
            .collect();

        assert_eq!(
            hosts,
            [
                ("blog.localhost", &["*.blog.localhost".to_owned()][..]),
                ("shop.localhost", &["*.shop.localhost".to_owned()][..]),
            ]
        );
    }

    fn route(host: &str, path: &str, app: &str) -> Route {
        Route {
            host: host.to_owned(),
            path: path.to_owned(),
            app: app.to_owned(),
            ..Route::default()
        }
    }

    #[test]
    fn an_application_a_declared_host_serves_is_answered_as_that_host_answers() {
        // Issue 1278: the default host serves the shop with a static
        // route beside the application's, under limits of its own.

        let site = Host {
            default: true,
            canonical: Some("shop.example.com".to_owned()),
            access_log: Some(vec!["errors".to_owned()].into()),
            rate_limits: vec!["site".to_owned()],
            ..host(&["shop.example.com"])
        };
        let declared = [
            ("admin".to_owned(), host(&["admin.example.com"])),
            ("site".to_owned(), site),
        ];
        let files = Route {
            name: Some("files".to_owned()),
            static_dir: Some("/srv/static".to_owned()),
            ..route("site", "/static/", "")
        };
        let routes = [
            route("admin", "/", "shop"),
            files,
            route("site", "/", "shop"),
            route("site", "/blog/", "blog"),
            route("admin", "/tools/", "tools"),
        ];
        let found = names(
            &apps(&["blog", "shop", "tools"]),
            &declared,
            &routes,
            &local(),
            false,
        );

        // The shop is served by two hosts, and the default one is the
        // one its name is like; the blog by one host under a path, and
        // tools likewise, each of which its name is like.

        assert_eq!(
            found.like,
            BTreeMap::from([
                ("blog.localhost".to_owned(), "site".to_owned()),
                ("shop.localhost".to_owned(), "site".to_owned()),
                ("tools.localhost".to_owned(), "admin".to_owned()),
            ])
        );

        let of = |host: &str| -> Vec<(&str, &str)> {
            found
                .routes
                .iter()
                .filter(|route| route.host == host)
                .map(|route| (route.path.as_str(), route.app.as_str()))
                .collect()
        };

        assert_eq!(
            of("shop.localhost"),
            [("/static/", ""), ("/", "shop"), ("/blog/", "blog")]
        );
        assert_eq!(of("tools.localhost"), [("/", "shop"), ("/tools/", "tools")]);
        assert!(found.routes.iter().all(|route| route.name.is_none()));
        assert_eq!(
            found.routes[0].static_dir.as_deref(),
            Some("/srv/static"),
            "{:?}",
            found.routes[0]
        );

        // The settings are the declared host's, and what makes it the
        // host it is stays its own: the automatic host answers its own
        // names on the loopback listeners and is no default.

        let (_, shop) = found
            .hosts
            .iter()
            .find(|(name, _)| name == "shop.localhost")
            .expect("the shop's host");
        assert_eq!(shop.names, ["shop.localhost", "*.shop.localhost"]);
        assert_eq!(shop.listeners, ["127.0.0.1:9080"]);
        assert_eq!(shop.access_log.as_ref().unwrap().list(), ["errors"]);
        assert_eq!(shop.rate_limits, ["site"]);
        assert!(!shop.default && shop.canonical.is_none());

        // Two hosts that route to an application under paths, neither
        // the default nor at `/`, mark none out: the bare route.

        let declared = [
            ("one".to_owned(), host(&["one.example.com"])),
            ("two".to_owned(), host(&["two.example.com"])),
        ];
        let routes = [
            route("one", "/shop/", "shop"),
            route("two", "/shop/", "shop"),
        ];
        let found = names(&apps(&["shop"]), &declared, &routes, &local(), false);
        assert!(found.like.is_empty());
        assert_eq!(found.routes, [route("shop.localhost", "/", "shop")]);
    }
}
