//! The gate of a development run's tunnel (design specification section
//! 13.17, ADR 0141, issue 1322). `muructl run --tunnel` gives the run a
//! public address, which the tunnel's agent serves by connecting to a
//! listener of its own. On that listener alone the edge answers paths
//! under `/_muru/tunnel/` itself and, unless the tunnel is open to
//! anyone, refuses a request that carries no gate cookie and asks for
//! none of the open paths.
//!
//! The entry machinery is release preview's (section 4.22): a one-time
//! token kept by its hash, exchanged for a cookie and a redirect. The
//! gate is not a preview. A preview chooses a release and falls through
//! to the serving one without its cookie; the gate refuses. Its cookie
//! is its own too, since routing expires a preview cookie that is no
//! release's, and a visitor may need both at once.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use http::request::Parts;
use http::{Method, Response, StatusCode};

use crate::metrics::Sample;
use crate::preview;

/// The paths the edge answers itself on the tunnel's listener.
pub const PREFIX: &str = "/_muru/tunnel/";

/// The path an entry link names, with its token in the query.
pub const ENTER: &str = "enter";

/// The path that drops the gate cookie.
pub const LEAVE: &str = "leave";

/// The gate cookie.
pub const COOKIE: &str = "muru_tunnel";

/// What a run's tunnel's listener is called wherever a listener is
/// named, in place of its address, which is a loopback port chosen at
/// random. A named tunnel's listener is called by its own name, which
/// is this one when its configuration gives none (section 13.18).
pub const LISTENER: &str = "tunnel";

/// Whether a listener's name, as a record or a label carries it, is a
/// tunnel's. Every other listener is named by its address, `IP:PORT` or
/// `unix:` and a path, each of which has a colon, and a tunnel's name
/// has none.
pub fn names(listener: &str) -> bool {
    !listener.is_empty() && !listener.contains(':')
}

/// The family of the requests that arrived through the tunnel.
pub const REQUESTS: &str = "muru_tunnel_requests_total";

/// The family of the gate's own answers.
pub const GATE: &str = "muru_tunnel_gate_total";

/// The reason of a request refused for want of the gate cookie.
pub const PRIVATE: &str = "tunnel_private";

/// The reason of an entry link that is unknown, used or expired.
pub const LINK_INVALID: &str = "tunnel_link_invalid";

/// The reason of an entry link that let its visitor in.
pub const ENTERED: &str = "tunnel_entered";

/// The reason of the answer that drops the gate cookie.
pub const LEFT: &str = "tunnel_left";

/// The reason of any other answer under the gate's paths.
pub const NO_PAGE: &str = "tunnel_no_page";

/// The body type the edge answers with.
type Body = crate::ResponseBody;

/// Who may use the tunnel's address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Whoever entered by an entry link, and anyone for the open paths.
    Link,
    /// Anyone who has the address.
    Open,
}

/// The gate of one run's tunnel.
#[derive(Debug)]
pub struct Gate {
    access: Access,
    /// Path prefixes served without the cookie, in canonical spelling.
    open_paths: Vec<String>,
    /// The gate cookie's value, made when the run starts and kept in
    /// memory alone.
    secret: String,
    tokens: preview::Tokens,
    /// The tunnel's public name as it is now, which the toolbar's Host
    /// check takes for a request through the tunnel; none while the
    /// tunnel is down.
    hostname: RwLock<Option<String>>,
    refused: AtomicU64,
    entered: AtomicU64,
    entry_refused: AtomicU64,
}

/// What the gate answers a request with itself.
pub(crate) struct Answer {
    /// The reason the request's record carries.
    pub reason: &'static str,
    /// The response.
    pub response: Response<Body>,
    /// The size of the response's body.
    pub bytes: u64,
}

/// A random value of 32 bytes as hexadecimal: the gate cookie's value,
/// or an entry token.
fn random() -> String {
    use ring::rand::SecureRandom as _;

    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system gives random bytes");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The path and query of the entry link for a token.
pub fn entry_target(token: &str) -> String {
    format!("{PREFIX}{ENTER}?token={token}")
}

/// Whether a path is one the edge answers itself on the tunnel's
/// listener.
pub fn reserved(path: &str) -> bool {
    path.starts_with(PREFIX) || path == PREFIX.trim_end_matches('/')
}

/// The value of the `token` parameter of a query.
fn token_in(query: Option<&str>) -> Option<&str> {
    query?
        .split('&')
        .filter_map(|parameter| parameter.split_once('='))
        .find(|(name, _)| *name == "token")
        .map(|(_, value)| value)
}

impl Gate {
    /// A gate with a new secret. The open paths are brought to the
    /// spelling request paths are compared in.
    pub fn new(access: Access, open_paths: &[String]) -> Self {
        Self {
            access,
            open_paths: open_paths
                .iter()
                .map(|path| muru_common::paths::of_text(path))
                .collect(),
            secret: random(),
            tokens: preview::Tokens::default(),
            hostname: RwLock::new(None),
            refused: AtomicU64::new(0),
            entered: AtomicU64::new(0),
            entry_refused: AtomicU64::new(0),
        }
    }

    /// Who may use the tunnel's address.
    pub fn access(&self) -> Access {
        self.access
    }

    /// The path prefixes served without the cookie.
    pub fn open_paths(&self) -> &[String] {
        &self.open_paths
    }

    /// Make a one-time entry token that lasts `valid_for`, and give the
    /// path and query of its entry link. Only its hash is kept.
    pub fn mint(&self, valid_for: Duration) -> String {
        let token = random();
        self.tokens
            .add(preview::hash(&token), "", "", "/", valid_for);
        entry_target(&token)
    }

    /// Tell the gate the tunnel's public name, each time the tunnel
    /// comes up, or that it has none while the tunnel is down.
    pub fn set_hostname(&self, hostname: Option<&str>) {
        *self.hostname.write().expect("tunnel name poisoned") = hostname.map(str::to_owned);
    }

    /// The tunnel's public name as it is now.
    pub(crate) fn hostname(&self) -> Option<String> {
        self.hostname.read().expect("tunnel name poisoned").clone()
    }

    /// Whether a request carries the gate cookie, its value compared in
    /// constant time.
    pub(crate) fn admits(&self, headers: &http::HeaderMap) -> bool {
        crate::routing::cookie(headers, COOKIE)
            .is_some_and(|given| crate::routing::same_secret(&self.secret, &given))
    }

    /// The cookie that lets its browser through the gate: for the
    /// session, for the host the request named and every path on it. It
    /// is always `Secure`, a tunnel's public side being HTTPS alone.
    fn set_cookie(&self) -> String {
        format!(
            "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Secure",
            self.secret
        )
    }

    /// What the gate answers a request that arrived on the tunnel's
    /// listener with, or nothing for a request that goes on to be
    /// served. A request for an entry link has its token masked in
    /// `parts`, so no record of the request holds it.
    pub(crate) fn answer(&self, parts: &mut Parts) -> Option<Answer> {
        let path = parts.uri.path().to_owned();

        if reserved(&path) {
            return Some(self.answer_reserved(parts, &path));
        }

        if self.access == Access::Open
            || self
                .open_paths
                .iter()
                .any(|prefix| crate::routing::prefix_matches(prefix, &path))
            || self.admits(&parts.headers)
        {
            return None;
        }

        self.refused.fetch_add(1, Ordering::Relaxed);
        Some(page(
            StatusCode::FORBIDDEN,
            PRIVATE,
            "This server is private. Ask its owner for a link.",
            None,
            None,
        ))
    }

    /// Answer a path under the gate's prefix: an entry link, `leave`, or
    /// nothing. Only GET and HEAD are answered.
    fn answer_reserved(&self, parts: &mut Parts, path: &str) -> Answer {
        let rest = path.strip_prefix(PREFIX).unwrap_or_default();
        let token = token_in(parts.uri.query()).map(str::to_owned);

        // The token is a secret until it is used, and a used one says
        // nothing: the request's target is recorded without it.

        if token.is_some()
            && let Ok(masked) =
                format!("{path}?token={}", crate::recorder::MASKED).parse::<http::Uri>()
        {
            parts.uri = masked;
        }

        if parts.method != Method::GET && parts.method != Method::HEAD {
            return page(
                StatusCode::METHOD_NOT_ALLOWED,
                NO_PAGE,
                "Only GET opens an entry link.",
                None,
                None,
            );
        }

        match rest {
            ENTER => match token.and_then(|token| self.tokens.take(&token)) {
                Some(entry) => {
                    self.entered.fetch_add(1, Ordering::Relaxed);
                    page(
                        StatusCode::SEE_OTHER,
                        ENTERED,
                        "You are in.",
                        Some(&entry.path),
                        Some(self.set_cookie()),
                    )
                }
                None => {
                    self.entry_refused.fetch_add(1, Ordering::Relaxed);
                    page(
                        StatusCode::FORBIDDEN,
                        LINK_INVALID,
                        "This link is unknown, used or expired. A link works once, for as long \
                         as it was made to last. Ask the server's owner for a new one.",
                        None,
                        None,
                    )
                }
            },
            LEAVE => page(
                StatusCode::OK,
                LEFT,
                "You have left. This browser needs a new link to come back.",
                None,
                Some(format!(
                    "{COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax; Secure"
                )),
            ),
            _ => page(
                StatusCode::NOT_FOUND,
                NO_PAGE,
                "There is nothing here.",
                None,
                None,
            ),
        }
    }

    /// The gate's own answers (section 11.1), every outcome from the
    /// start so a rate over one is never of a series that just appeared.
    pub fn samples(&self) -> Vec<Sample> {
        [
            ("refused", &self.refused),
            ("entered", &self.entered),
            ("entry_refused", &self.entry_refused),
        ]
        .into_iter()
        .map(|(outcome, count)| {
            Sample::new(
                GATE,
                &[("outcome", outcome)],
                count.load(Ordering::Relaxed) as f64,
            )
        })
        .collect()
    }
}

/// One of the gate's pages as an answer.
fn page(
    status: StatusCode,
    reason: &'static str,
    text: &str,
    location: Option<&str>,
    cookie: Option<String>,
) -> Answer {
    let (response, bytes) = preview::titled_page("Muru tunnel", status, text, location, cookie);

    Answer {
        reason,
        response,
        bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: Method, target: &str, cookie: Option<&str>) -> Parts {
        let mut builder = http::Request::builder().method(method).uri(target);

        if let Some(cookie) = cookie {
            builder = builder.header("cookie", cookie);
        }

        builder.body(()).unwrap().into_parts().0
    }

    fn get(gate: &Gate, target: &str, cookie: Option<&str>) -> Option<Answer> {
        gate.answer(&mut request(Method::GET, target, cookie))
    }

    fn header<'a>(answer: &'a Answer, name: &str) -> &'a str {
        answer
            .response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    fn count(gate: &Gate, outcome: &str) -> f64 {
        gate.samples()
            .into_iter()
            .find(|sample| sample.labels == [("outcome".to_owned(), outcome.to_owned())])
            .map(|sample| sample.value)
            .unwrap()
    }

    #[test]
    fn a_request_without_the_cookie_is_refused_but_for_the_open_paths() {
        let gate = Gate::new(Access::Link, &["/webhooks/".to_owned(), "/hook".to_owned()]);

        let refused = get(&gate, "/", None).unwrap();
        assert_eq!(refused.response.status(), StatusCode::FORBIDDEN);
        assert_eq!(refused.reason, PRIVATE);
        assert_eq!(header(&refused, "cache-control"), "no-store");
        assert!(refused.bytes > 0);

        // An open path covers itself and what is under it, on a segment
        // boundary, as a route's prefix does.

        for open in ["/webhooks/", "/webhooks/stripe", "/hook", "/hook/a?b=c"] {
            assert!(get(&gate, open, None).is_none(), "{open}");
        }

        for shut in ["/webhooksx", "/hooks", "/_muru/toolbar/toolbar.js"] {
            assert!(get(&gate, shut, None).is_some(), "{shut}");
        }

        // Another cookie, or a wrong value, is no cookie.

        assert!(get(&gate, "/", Some("muru_preview=r1.0f; muru_tunnel=wrong")).is_some());
        assert_eq!(count(&gate, "refused"), 5.0);
        assert_eq!(count(&gate, "entered"), 0.0);
    }

    #[test]
    fn an_entry_link_works_once_and_its_cookie_opens_the_gate() {
        let gate = Gate::new(Access::Link, &[]);
        let link = gate.mint(Duration::from_secs(60));
        assert!(link.starts_with("/_muru/tunnel/enter?token="));

        let mut parts = request(Method::GET, &link, None);
        let entered = gate.answer(&mut parts).unwrap();
        assert_eq!(entered.response.status(), StatusCode::SEE_OTHER);
        assert_eq!(entered.reason, ENTERED);
        assert_eq!(header(&entered, "location"), "/");

        // The request's target no longer holds the token.

        assert_eq!(parts.uri, "/_muru/tunnel/enter?token=***");

        let cookie = header(&entered, "set-cookie").to_owned();
        let (pair, attributes) = cookie.split_once("; ").unwrap();
        assert!(pair.starts_with("muru_tunnel="));
        assert_eq!(attributes, "Path=/; HttpOnly; SameSite=Lax; Secure");
        assert!(get(&gate, "/", Some(pair)).is_none());
        assert!(get(&gate, "/", Some(&format!("session=1; {pair}"))).is_none());

        // Used once, the link enters no more; neither does one that
        // expired, one never made, or one with no token.

        let expired = gate.mint(Duration::ZERO);

        for target in [
            link.as_str(),
            expired.as_str(),
            "/_muru/tunnel/enter?token=never",
            "/_muru/tunnel/enter",
        ] {
            let refused = get(&gate, target, None).unwrap();
            assert_eq!(refused.response.status(), StatusCode::FORBIDDEN, "{target}");
            assert_eq!(refused.reason, LINK_INVALID);
            assert!(refused.response.headers().get("set-cookie").is_none());
        }

        assert_eq!(count(&gate, "entered"), 1.0);
        assert_eq!(count(&gate, "entry_refused"), 4.0);
        assert_eq!(count(&gate, "refused"), 0.0);

        // Another gate's cookie is not this one's.

        assert!(get(&Gate::new(Access::Link, &[]), "/", Some(pair)).is_some());
    }

    #[test]
    fn leaving_drops_the_cookie_and_other_paths_under_the_prefix_are_nothing() {
        let gate = Gate::new(Access::Link, &[]);

        let left = get(&gate, "/_muru/tunnel/leave", None).unwrap();
        assert_eq!(left.response.status(), StatusCode::OK);
        assert_eq!(
            header(&left, "set-cookie"),
            "muru_tunnel=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax; Secure"
        );

        for target in ["/_muru/tunnel", "/_muru/tunnel/", "/_muru/tunnel/other"] {
            let nothing = get(&gate, target, None).unwrap();
            assert_eq!(nothing.response.status(), StatusCode::NOT_FOUND, "{target}");
        }

        let posted = gate
            .answer(&mut request(Method::POST, "/_muru/tunnel/leave", None))
            .unwrap();
        assert_eq!(posted.response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn an_open_tunnel_refuses_nothing_and_still_answers_its_own_paths() {
        let gate = Gate::new(Access::Open, &[]);

        assert!(get(&gate, "/", None).is_none());
        assert!(get(&gate, "/_muru/tunnel/leave", None).is_some());

        let link = gate.mint(Duration::from_secs(60));
        assert_eq!(
            get(&gate, &link, None).unwrap().response.status(),
            StatusCode::SEE_OTHER
        );
    }
}
