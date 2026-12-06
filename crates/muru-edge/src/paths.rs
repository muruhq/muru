//! Request paths as the edge compares them (section 4.5 of the
//! specification, ADR 0121): decoded. A request's path is brought to its
//! canonical spelling when it arrives, before anything matches it, and
//! the paths of a snapshot are brought to the same spelling when it is
//! compiled, so every comparison the edge makes is one of decoded bytes.
//! The path as the client spelled it is kept beside the request, for a
//! worker's `raw_path` and for what an upstream is sent.

use http::StatusCode;
use http::Uri;
use http::request::Parts;
use muru_common::paths::Refusal;
use muru_common::paths::after_segments;
use muru_common::paths::canonical;
use muru_common::paths::canonical_target;
use muru_common::paths::of_target_text;
use muru_common::paths::of_text;
use muru_common::paths::segments;
use muru_proto::edge::v1 as pb;
use std::borrow::Cow;

use crate::errors::Problem;

/// The path of a request as its client spelled it, kept in the request's
/// extensions when the canonical spelling differs.
#[derive(Debug, Clone)]
pub struct Received(pub String);

/// The same URI with another path and query.
fn with_target(uri: &Uri, target: &str) -> Option<Uri> {
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// Bring an arriving request's path to its canonical spelling, keeping
/// the client's beside it, or say why the path is refused. A refused
/// request is left as it arrived.
pub fn arrive(parts: &mut Parts) -> Result<(), Refusal> {
    let Cow::Owned(path) = canonical(parts.uri.path())? else {
        return Ok(());
    };

    let target = match parts.uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path,
    };

    if let Some(uri) = with_target(&parts.uri, &target) {
        let received = Received(parts.uri.path().to_owned());
        parts.uri = uri;
        parts.extensions.insert(received);
    }

    Ok(())
}

/// Point a request at another target, a path with or without a query,
/// for a sub-request: an internal redirect's, or an error page's
/// handler. The target is brought to its canonical spelling, and nothing
/// of the path the request had is kept.
pub fn retarget(parts: &mut Parts, target: &str) -> Result<(), Refusal> {
    let target = canonical_target(target)?;
    parts.uri = target.parse().map_err(|_| Refusal::Escape)?;
    parts.extensions.remove::<Received>();

    Ok(())
}

/// The request's path as its client spelled it.
pub fn received(parts: &Parts) -> &str {
    parts
        .extensions
        .get::<Received>()
        .map_or_else(|| parts.uri.path(), |received| received.0.as_str())
}

/// What is left of the path as the client spelled it once a route's
/// stripped part is off (section 4.5): the split is after the part's
/// segments, which the client's spelling has in the same places. Empty
/// for the part itself.
pub fn received_after_strip<'a>(parts: &'a Parts, stripped: &str) -> &'a str {
    let path = received(parts);

    if crate::routing::after_strip(parts.uri.path(), stripped).len() == parts.uri.path().len() {
        return path;
    }

    after_segments(path, segments(stripped))
}

/// The answer to a request whose path is refused.
pub fn refused(refusal: Refusal) -> Problem {
    Problem::new(
        StatusCode::BAD_REQUEST,
        "bad_path",
        format!("The request's path has {refusal}."),
    )
}

/// The answer to an internal redirect whose target cannot be routed.
pub fn redirect_refused() -> Problem {
    Problem::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "bad_redirect",
        "The application redirected internally to a path that cannot be routed.",
    )
}

/// A snapshot with every URL path in it in the canonical spelling
/// requests are compared in: the paths of routes, mounts, worker groups,
/// request rules, static directories, detours and maintenance
/// exemptions, and the targets of authentication and error page
/// sub-requests.
pub fn compared(snapshot: &pb::Snapshot) -> pb::Snapshot {
    let mut snapshot = snapshot.clone();
    let texts = |paths: &mut Vec<String>| paths.iter_mut().for_each(|path| *path = of_text(path));

    let pages = |pages: &mut Vec<pb::ErrorPage>| {
        for page in pages.iter_mut() {
            page.path = of_target_text(&page.path);
        }
    };

    pages(&mut snapshot.error_pages);

    for host in &mut snapshot.hosts {
        pages(&mut host.error_pages);

        if let Some(maintenance) = &mut host.maintenance {
            texts(&mut maintenance.exempt_paths);
        }
    }

    for route in &mut snapshot.routes {
        route.path = of_text(&route.path);
        route.strip_prefix = of_text(&route.strip_prefix);
        pages(&mut route.error_pages);

        if let Some(auth) = &mut route.auth {
            auth.path = of_target_text(&auth.path);
        }
    }

    for app in &mut snapshot.apps {
        pages(&mut app.error_pages);
        texts(&mut app.detour_paths);

        if let Some(maintenance) = &mut app.maintenance {
            texts(&mut maintenance.exempt_paths);
        }

        for mount in &mut app.mounts {
            mount.path = of_text(&mount.path);
        }

        for group in &mut app.groups {
            texts(&mut group.paths);
        }

        for rule in &mut app.requests {
            texts(&mut rule.paths);
        }

        for directory in &mut app.static_dirs {
            directory.path = of_text(&directory.path);
        }
    }

    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(target: &str) -> Parts {
        let (mut parts, ()) = http::Request::new(()).into_parts();
        parts.uri = target.parse().unwrap();
        parts
    }

    #[test]
    fn an_arriving_path_is_made_canonical_and_the_clients_kept() {
        let mut plain = parts("/app/foo?x=%61");
        arrive(&mut plain).unwrap();
        assert_eq!(plain.uri, "/app/foo?x=%61");
        assert_eq!(received(&plain), "/app/foo");

        let mut spelled = parts("/%61pp/caf%c3%a9?x=%61");
        arrive(&mut spelled).unwrap();
        assert_eq!(spelled.uri, "/app/caf%C3%A9?x=%61");
        assert_eq!(received(&spelled), "/%61pp/caf%c3%a9");
        assert_eq!(received_after_strip(&spelled, "/app"), "/caf%c3%a9");
        assert_eq!(received_after_strip(&spelled, "/other"), "/%61pp/caf%c3%a9");
        assert_eq!(received_after_strip(&spelled, ""), "/%61pp/caf%c3%a9");

        // The authority of an absolute target stays.

        let mut absolute = parts("http://site.test/%61pp");
        arrive(&mut absolute).unwrap();
        assert_eq!(absolute.uri, "http://site.test/app");

        let mut refused = parts("/files/a%2Fb");
        assert_eq!(arrive(&mut refused), Err(Refusal::Slash));
        assert_eq!(refused.uri, "/files/a%2Fb");

        // A sub-request's target is canonical too, and the client's
        // spelling of the path it replaces is gone.

        retarget(&mut spelled, "/p%61ge?next=%2F").unwrap();
        assert_eq!(spelled.uri, "/page?next=%2F");
        assert_eq!(received(&spelled), "/page");
        assert!(retarget(&mut spelled, "/a%2Fb").is_err());
    }

    #[test]
    fn a_snapshots_paths_are_made_canonical() {
        let snapshot = compared(&pb::Snapshot {
            routes: vec![pb::Route {
                path: "/café/".to_owned(),
                strip_prefix: "/café".to_owned(),
                auth: Some(pb::Auth {
                    path: "/auth check?next=/é".to_owned(),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            apps: vec![pb::AppWorkers {
                mounts: vec![pb::Mount {
                    path: "/a b".to_owned(),
                    ..Default::default()
                }],
                groups: vec![pb::Group {
                    paths: vec!["/é/*".to_owned()],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        });

        assert_eq!(snapshot.routes[0].path, "/caf%C3%A9/");
        assert_eq!(snapshot.routes[0].strip_prefix, "/caf%C3%A9");
        assert_eq!(
            snapshot.routes[0].auth.as_ref().unwrap().path,
            "/auth%20check?next=/é"
        );
        assert_eq!(snapshot.apps[0].mounts[0].path, "/a%20b");
        assert_eq!(snapshot.apps[0].groups[0].paths[0], "/%C3%A9/*");
    }
}
