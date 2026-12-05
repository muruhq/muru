//! The automatic names of a user daemon (section 4.3, ADR 0114): each
//! application that serves is answered at `APP.localhost` and
//! `*.APP.localhost` on the listeners bound to a loopback address, as a
//! host of that name with a route at `/` to the application would
//! answer. Browsers resolve every `.localhost` name to loopback, so two
//! projects are reached side by side with no host declared.

use std::collections::BTreeSet;
use std::net::SocketAddr;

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
    /// The route at `/` of each of those hosts.
    pub routes: Vec<Route>,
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
pub fn listeners(mode: Mode, on: bool, listeners: &[(SocketAddr, bool)]) -> Vec<SocketAddr> {
    if !on || mode != Mode::User {
        return Vec::new();
    }

    listeners
        .iter()
        .map(|(address, _)| *address)
        .filter(|address| address.ip().is_loopback())
        .collect()
}

/// Whether every listener answers automatic names, so that several
/// applications can serve with no host declared.
pub fn cover(mode: Mode, on: bool, all: &[(SocketAddr, bool)]) -> bool {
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
/// `serving`.
pub fn of_serving(serving: &BTreeSet<String>, store: &Store, info: &Info) -> Names {
    let all = info.listeners.read().expect("listeners poisoned").clone();
    let local = listeners(info.locations.mode, info.local_names, &all);

    names(
        serving,
        &store.hosts().unwrap_or_default(),
        &local,
        local.len() == all.len(),
    )
}

/// The automatic names for the applications `serving`, beside the hosts
/// `declared`, on the listeners `local`, which are every listener when
/// `cover`. A name a declared host claims, exactly or by a wildcard, is
/// left to that host.
pub fn names(
    serving: &BTreeSet<String>,
    declared: &[(String, Host)],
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

    for app in serving {
        let name = name_of(app);

        let names: Vec<String> = [name.clone(), format!("*.{name}")]
            .into_iter()
            .filter(|name| !claimed(name))
            .collect();

        if names.is_empty() || declared.iter().any(|(host, _)| *host == name) {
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
        found.listed = found.routes.iter().map(|route| route.app.clone()).collect();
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
    }

    #[test]
    fn one_application_with_no_host_is_named_and_not_routed() {
        let found = names(&apps(&["shop"]), &[], &local(), true);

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
        let found = names(&apps(&["blog", "shop"]), &[], &local(), true);

        assert!(found.routed);
        assert_eq!(found.listed, ["blog", "shop"]);
        assert_eq!(found.hosts.len(), 2);

        let reachable = names(&apps(&["blog", "shop"]), &[], &local(), false);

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
        let found = names(&apps(&["api", "blog", "shop"]), &declared, &local(), false);

        assert!(found.routed);
        assert!(found.listed.is_empty());

        let deep = [("deep".to_owned(), host(&["**.localhost"]))];
        assert!(
            names(&apps(&["shop"]), &deep, &local(), true)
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
}
