//! Virtual hosts and routes (design specification sections 4.3 to 4.5):
//! the tables a snapshot compiles into, consulted once per request.
//!
//! Without any host the edge serves one application, as in development
//! mode: every request goes to its workers. With hosts, a request's host
//! name selects the virtual host (exact name, then the wildcard with the
//! longest suffix, then the listener's default host, else 421), the
//! longest route prefix selects the application, and the route's traffic
//! policy, when it has one, selects the release (section 9.4: a preview
//! header or cookie, then a sticky cookie, then the bucket the client's
//! key hashes to), else the application's serving release takes the
//! request. Within a release, the most specific worker group path selects
//! the group's workers, else the default group's (section 7.1).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;

use http::HeaderMap;
use muru_common::listen::Address;
use muru_proto::edge::v1 as pb;

use crate::errors::{Chain, ErrorPolicy, Problem};
use crate::link::LinkPool;
use crate::proxy::{Network, Peer, Trust};
use crate::upstream::Upstream;

/// What the snapshot says about one virtual host.
#[derive(Debug, Clone)]
pub struct Host {
    /// The host's name in the configuration.
    pub name: String,
    /// The same, shared with the requests the host takes.
    pub label: Arc<str>,
    /// The declared host an automatic host takes its routes and
    /// settings from (section 4.3), which what is for that host by its
    /// name is for too; none for any other host.
    pub like: Option<String>,
    /// The listener addresses it answers on; every listener when empty.
    pub listeners: Vec<String>,
    /// Plain HTTP requests are redirected to HTTPS.
    pub https_redirect: bool,
    /// That redirect is a 308, where it is otherwise a 307.
    pub https_permanent: bool,
    /// The redirect to the canonical name is a 308.
    pub canonical_permanent: bool,
    /// The name the application sees as SERVER_NAME.
    pub server_name: String,
    /// The host's error pages and override (section 4.12).
    pub errors: Arc<ErrorPolicy>,
    /// The rate limits every request for the host draws from (section
    /// 4.15).
    pub rate_limits: Vec<Arc<crate::ratelimit::Limit>>,
    /// The limits of a request for the host's routes (section 4.6).
    pub limits: crate::RequestLimits,
    /// The compression policy for the host's routes (section 4.17), when
    /// the host sets any of it: the node's with the host's laid over.
    pub compression: Option<Arc<crate::compression::Compression>>,
    /// The host's rules for request headers (section 4.7).
    pub request_headers: Option<Arc<crate::headers::Rules>>,
    /// The host's rules for response headers.
    pub response_headers: Option<Arc<crate::headers::Rules>>,
    /// The host's maintenance mode (section 4.12), when it is on.
    pub maintenance: Option<Arc<Maintenance>>,
    /// The name requests for the host's other names are redirected to,
    /// when the host redirects them.
    pub canonical: Option<String>,
}

/// Maintenance mode for an application (section 4.12): the edge answers
/// 503 maintenance for it, except for what the exemptions let through.
#[derive(Debug)]
pub struct Maintenance {
    exempt_paths: Vec<String>,
    exempt_addresses: Vec<Network>,
    bypass_cookie: Option<(String, String)>,
    /// The Retry-After the page carries, in seconds.
    pub retry_after: u32,
}

impl Maintenance {
    /// Compile the snapshot's message; none when maintenance is off.
    pub fn from_message(message: &pb::Maintenance) -> Result<Option<Self>, String> {
        if !message.on {
            return Ok(None);
        }

        let exempt_addresses = message
            .exempt_addresses
            .iter()
            .map(|text| crate::proxy::parse_network(text))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("maintenance: exempt_addresses: {error}"))?;
        let bypass_cookie = message
            .bypass_cookie
            .split_once('=')
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        Ok(Some(Self {
            exempt_paths: message.exempt_paths.clone(),
            exempt_addresses,
            bypass_cookie,
            retry_after: u32::try_from(message.retry_after_s)
                .ok()
                .filter(|seconds| *seconds > 0)
                .unwrap_or(60),
        }))
    }

    /// Whether a request is served as usual: its path is exempt, or the
    /// client is, by its address or as the peer of a Unix socket
    /// listener, or it carries the bypass cookie.
    pub fn exempts(&self, path: &str, client: &Peer, headers: &HeaderMap) -> bool {
        self.exempt_paths
            .iter()
            .any(|prefix| prefix_matches(prefix, path))
            || self
                .exempt_addresses
                .iter()
                .any(|network| network.admits(client))
            || self
                .bypass_cookie
                .as_ref()
                .is_some_and(|(name, value)| cookie(headers, name).as_deref() == Some(value))
    }
}

struct Route {
    path: String,
    /// The path again, shared with the requests the route takes, whose
    /// listings name it (section 11.7).
    label: Arc<str>,
    /// Section 4.5: the leading part of `path` that becomes the
    /// application's mount point, without a trailing slash; empty when
    /// the route strips nothing.
    strip: String,
    /// The client classes the route takes (section 4.14); every request
    /// when empty.
    classes: Vec<String>,
    app: String,
    /// The upstream that takes the requests (section 4.13), instead of
    /// an application.
    upstream: Option<Arc<Upstream>>,
    /// The directory served, for a static route (section 4.9).
    static_route: Option<Arc<crate::static_files::StaticRoute>>,
    /// The application that takes what no file answers.
    fallback_app: String,
    /// The upstream that takes what no file answers, when one does.
    fallback_upstream: Option<Arc<Upstream>>,
    /// How the application's releases share the requests (section 9.4).
    traffic: Option<Policy>,
    /// Reachable only through internal redirects (section 4.10).
    internal: bool,
    /// Applications other than the route's own whose redirects may
    /// reach it.
    accept_redirects_from: Vec<String>,
    /// The route's error pages and override (section 4.12).
    errors: Arc<ErrorPolicy>,
    /// The decision asked for before the route is served (section 4.16).
    auth: Option<Arc<crate::auth::Auth>>,
    /// How uploads are received before dispatch (section 4.11).
    upload: Option<Arc<crate::uploads::Policy>>,
    /// What the route says of request bodies (section 4.6), in place
    /// of the release's rules.
    bodies: crate::body::Asked,
    /// The limits of the route's requests, over the host's (section
    /// 4.6).
    limits: crate::RequestLimits,
    /// The compression policy for the route's responses (section 4.17),
    /// when the route sets any of it: the host's with the route's laid
    /// over.
    compression: Option<Arc<crate::compression::Compression>>,
    /// The route's own compression settings as it gave them, which are
    /// laid over those of a release's rule (section 4.6).
    compression_choice: Option<pb::CompressionChoice>,
    /// The route's rules for request headers (section 4.7), applied
    /// after the host's.
    request_headers: Option<Arc<crate::headers::Rules>>,
    /// The route's rules for response headers, applied after the host's.
    response_headers: Option<Arc<crate::headers::Rules>>,
    /// The rate limits the route's requests draw from after the host's
    /// (section 4.15).
    rate_limits: Vec<Arc<crate::ratelimit::Limit>>,
    /// The methods the route refuses.
    methods: Option<Arc<crate::ratelimit::Methods>>,
    /// The site mode the application sees.
    mode: Option<Arc<str>>,
    /// The route's rewrite rules (section 4.23), tried against the path
    /// the client sent.
    rewrite: crate::rewrite::Rules,
}

impl Route {
    /// The application the route belongs to: its own, or a static
    /// route's fallback; empty for a static route with none.
    fn owner(&self) -> &str {
        if self.app.is_empty() {
            &self.fallback_app
        } else {
            &self.app
        }
    }

    /// Whether a redirect issued by `app` may reach the route (section
    /// 4.10): its own application's always may, another's when listed.
    fn accepts(&self, app: &str) -> bool {
        self.owner() == app || self.accept_redirects_from.iter().any(|name| name == app)
    }

    /// What serves the route's request, told what the route strips
    /// (section 4.5), and for a detour the route's path as its run
    /// receives it, under which the run puts its toolbar (section 4.21).
    fn stripping(&self, mut selection: Selection) -> Selection {
        selection.stripped.clone_from(&self.strip);
        selection.route = Arc::clone(&self.label);

        if let Some(via) = &mut selection.detour {
            via.base = after_strip(self.path.trim_end_matches('/'), &self.strip).to_owned();
        }

        selection
    }

    /// Whether the route takes a request for `path` from a client of
    /// `class`.
    fn matches(&self, path: &str, class: &str) -> bool {
        prefix_matches(&self.path, path)
            && (self.classes.is_empty() || self.classes.iter().any(|name| name == class))
    }
}

/// The application and release that issued an internal redirect (section
/// 4.10): what the sub-request's routing is judged against, and the
/// release a redirect back into the same application is pinned to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    /// The application that redirected; empty for an error page
    /// sub-request (section 4.12) for a request no application took.
    pub app: String,
    /// The release that redirected.
    pub release: String,
    /// An error page sub-request (section 4.12): internal routes and
    /// mounts open to it without being asked, since the operator named
    /// the path.
    pub privileged: bool,
}

/// Which response forms a mount treats as internal redirects (section
/// 4.10), beyond X-Muru-Redirect, which always is one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RedirectFlags {
    /// X-Accel-Redirect is honored.
    pub accel_redirect: bool,
    /// A 200 with a Location starting with `/` and no body is a redirect.
    pub cgi_local_redirect: bool,
}

/// Section 4.9: the file hints by path a mount's, an upstream's or a
/// managed server's responses may give.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sendfile {
    /// Directories a hinted path must lie in, held open once used, a
    /// hinted file opened beneath its root; with none every path hint is
    /// refused.
    pub roots: Vec<Arc<muru_common::beneath::Root>>,
    /// A second response header honored as X-Muru-Sendfile is, in lower
    /// case: `x-sendfile` for the frameworks that send that one.
    pub header: Option<String>,
}

impl Sendfile {
    /// The policy a snapshot's roots and header name describe. The roots
    /// are absolute: the daemon or muructl resolves a release's relative
    /// ones against its source before they reach the edge.
    pub fn new(roots: &[String], header: &str) -> Arc<Self> {
        Arc::new(Self {
            roots: roots
                .iter()
                .map(|root| Arc::new(muru_common::beneath::Root::new(root)))
                .collect(),
            header: (!header.is_empty()).then(|| header.to_ascii_lowercase()),
        })
    }
}

/// The worker sockets of one group of a release, as a snapshot or a
/// development run names them.
#[derive(Debug, Clone)]
pub struct GroupSockets {
    /// The group's name.
    pub name: String,
    /// The paths it serves: patterns, prefixes in which `*` is one
    /// segment.
    pub paths: Vec<String>,
    /// The client classes it takes (section 4.14), ahead of the groups
    /// that name none; every path of theirs without `paths`.
    pub client_classes: Vec<String>,
    /// The hosts it takes, lower case; every host when empty (ADR 0033).
    pub hosts: Vec<String>,
    /// The methods it takes, upper case; every method when empty (ADR
    /// 0033).
    pub methods: Vec<String>,
    /// Its workers.
    pub sockets: Vec<std::path::PathBuf>,
    /// How long a request may wait for one of the group's workers
    /// (section 4.6), over its release's; the release's when none.
    pub queue_timeout: Option<std::time::Duration>,
    /// How many requests may wait for one of them at once; 0 for no limit.
    pub max_queued_requests: usize,
}

/// A named mount of a release, as a snapshot or a development run names it.
#[derive(Debug, Clone)]
pub struct MountPath {
    /// The mount's name, as the request head carries it.
    pub name: String,
    /// The path prefix it serves.
    pub path: String,
    /// Reachable only through internal redirects (section 4.10).
    pub internal: bool,
    /// Other applications whose redirects may reach the mount when it is
    /// internal; the release's own always may.
    pub accept_redirects_from: Vec<String>,
    /// X-Accel-Redirect from the mount is an internal redirect.
    pub accel_redirect: bool,
    /// A 200 with a local Location and no body is an internal redirect.
    pub cgi_local_redirect: bool,
}

/// A directory of a release's own files (section 4.9), served under a
/// path prefix ahead of the application, which takes what no file
/// answers.
#[derive(Debug, Clone)]
pub struct StaticPath {
    /// The prefix, without a trailing slash unless it is `/`.
    pub prefix: String,
    /// The directory and its settings.
    pub route: Arc<crate::static_files::StaticRoute>,
}

/// Where a request goes within an application: the group's pool and the
/// mount, with the prefix the application sees as SCRIPT_NAME.
pub struct Selection {
    /// The workers.
    pub pool: Arc<LinkPool>,
    /// The application's name, for the access log; empty when unnamed.
    pub app: String,
    /// The release, for the access log; empty when unnamed.
    pub release: String,
    /// The worker group's name: `default`, or a named group's.
    pub group: String,
    /// The mount's name, empty for the default mount.
    pub mount: String,
    /// The mount's path, empty for the default mount.
    pub script_name: String,
    /// Which response forms from the mount are internal redirects.
    pub redirects: RedirectFlags,
    /// The file hints by path the upstream or managed server may give
    /// (section 4.9), which the edge opens; a worker opens its own.
    pub sendfile: Arc<Sendfile>,
    /// Maintenance mode, when the application is in it (section 4.12).
    pub maintenance: Option<Arc<Maintenance>>,
    /// The class one of the application's own rules gave the request
    /// (section 4.14), which the node's rules had left `default`; none
    /// when the class is the node's.
    pub client_class: Option<Arc<str>>,
    /// The upstream that takes the request instead of workers (section
    /// 4.13); `pool` is then empty.
    pub upstream: Option<Arc<Upstream>>,
    /// The release's own directory the path lies under (section 4.9),
    /// tried for a file before the request reaches the workers.
    pub static_path: Option<StaticPath>,
    /// The origins that may call the release through gRPC-Web (section
    /// 6.13).
    pub grpc_web: Arc<crate::grpc::WebOrigins>,
    /// The limits on a request of what serves it (section 4.6): those
    /// of the release's rules that match it, the worker group's
    /// queue_timeout, then the release's.
    pub limits: crate::RequestLimits,
    /// The operator's cap on what the application may ask (section
    /// 4.6): its `limits`, set with its settings.
    pub cap: crate::RequestLimits,
    /// What the release's rules that match the request set for it
    /// beside its limits (section 4.6): how its upload is received, its
    /// compression settings and its response headers.
    pub rules: crate::rules::Applied,
    /// Section 4.21: how the request reached a detour, which its run is
    /// told; none for anything else.
    pub detour: Option<crate::detour::Via>,
    /// Section 4.5: the leading part of the path the route strips, which
    /// becomes the application's mount point; empty when it strips none.
    pub stripped: String,
    /// The path of the route that took the request; empty when no route
    /// did.
    pub route: Arc<str>,
    /// Issue 909: a request carrying a detour's preview that went to the
    /// serving release, this one, since its path is outside the detour's.
    pub scoped_out: bool,
    /// Section 4.22: the request carries the preview of the release that
    /// serves it, its release and secret.
    pub previewed: bool,
    /// Section 4.23: what a rewrite rule of the release makes of the
    /// path, which the rest of the selection is already for; none when
    /// no rule matched.
    pub rewrite: Option<crate::rewrite::Outcome>,
}

impl Selection {
    /// The path the release sees of a request for `path`, which its own
    /// rules were matched against: the one a rewrite rule of the release
    /// gave it, else `path` after what the route strips.
    pub fn path_seen<'a>(&'a self, path: &'a str) -> &'a str {
        match &self.rewrite {
            Some(outcome) if outcome.redirect.is_none() => &outcome.location,
            _ => mount_path_of(path, &self.stripped),
        }
    }
}

/// Section 4.5: what is left of a path once a route's stripped part,
/// `stripped`, is taken off. The request matched the route's path on
/// segment boundaries, so its first segments are the stripped part's
/// and this is a split after them: empty for the stripped part itself.
/// A path that does not begin with it is left whole.
pub fn after_strip<'a>(path: &'a str, stripped: &str) -> &'a str {
    if stripped.is_empty() {
        return path;
    }

    path.strip_prefix(stripped)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
        .unwrap_or(path)
}

/// The path a release's mounts, worker groups and directories are
/// matched against behind a route that strips `stripped`: the rest of
/// the path, `/` when nothing is left.
fn mount_path_of<'a>(path: &'a str, stripped: &str) -> &'a str {
    match after_strip(path, stripped) {
        "" => "/",
        rest => rest,
    }
}

/// What a request brings to the release choice (section 9.4): its
/// headers, for the preview, sticky and id cookies and a header key, and
/// the client's address.
#[derive(Clone, Copy)]
pub struct Client<'a> {
    /// The request headers.
    pub headers: &'a HeaderMap,
    /// The client: its address, the key of last resort, or the peer of
    /// a Unix socket listener, whose key is the address such a peer is
    /// given.
    pub peer: Peer,
    /// Whether the response travels inside TLS, which marks the cookies
    /// the edge issues Secure.
    pub secure: bool,
    /// Issues an anonymous id to a client that has none yet.
    pub ids: &'a crate::errors::RequestIds,
    /// The client's class (section 4.14), which routes, policies and
    /// worker groups may be for.
    pub client_class: &'a str,
    /// The host name the request carries, which a worker group may be
    /// for (ADR 0033).
    pub host: Option<&'a str>,
    /// The configured name of the virtual host the request reached,
    /// which the routing fills in once it has chosen one; none before.
    pub virtual_host: Option<&'a str>,
    /// The declared host that virtual host is like, when it is an
    /// application's automatic host that takes its routes and settings
    /// from one (section 4.3): a worker group or a rule for the
    /// declared host is for its requests too.
    pub like: Option<&'a str>,
    /// The request's method, which a worker group may be for.
    pub method: &'a str,
    /// The JA4 fingerprint of the client's own TLS connection, which an
    /// application's client classes may match (section 4.14).
    pub ja4: Option<&'a str>,
    /// Confirms the names of the addresses an application's client
    /// classes verify; without it the application's rules are not tried.
    pub verifier: Option<&'a Arc<crate::classify::Verifier>>,
}

/// An application's releases that may take requests: the serving one,
/// which takes what no policy assigns, and every release by id.
struct AppReleases {
    serving: Arc<AppPools>,
    releases: HashMap<String, Arc<AppPools>>,
}

/// The number of buckets a route's clients are spread over.
pub const BUCKETS: u32 = 10_000;

/// The anonymous id cookie the edge issues (section 9.4).
pub const ID_COOKIE: &str = "muru_id";

/// The cookie that keeps a client on the release it first got.
pub const STICKY_COOKIE: &str = "muru_release";

/// The value of the preview header on a response when the request
/// carried a preview that was not honored: whatever was wrong with it,
/// the answer is this one (section 4.22).
pub const PREVIEW_IGNORED: &str = "ignored";

/// The cookie that pins a release for previews.
pub const PREVIEW_COOKIE: &str = "muru_preview";

/// The header that pins a release for previews. It is not an X-Muru
/// header, which the edge removes from every request (section 4.6).
pub const PREVIEW_HEADER: &str = "muru-preview";

/// A route's compiled traffic policy (section 9.4).
#[derive(Debug, Clone)]
pub struct Policy {
    /// Each share's target and bucket range, low inclusive, high
    /// exclusive, from the top down.
    shares: Vec<(Target, u32, u32)>,
    key: Key,
    salt: String,
    sticky: bool,
    /// The target that takes every request of a client class.
    classes: HashMap<String, Target>,
}

/// What a request is bucketed by.
#[derive(Debug, Clone)]
enum Key {
    /// The anonymous id cookie, issued when missing.
    Anonymous,
    /// A request header, lower-cased; the client address when missing.
    Header(String),
    /// A cookie; the client address when missing.
    Cookie(String),
    /// The client address.
    Client,
}

impl Policy {
    /// Compile a snapshot's policy, laying the shares out from the top
    /// bucket down in the order given.
    pub fn from_message(message: &pb::Traffic) -> Result<Self, String> {
        let key = match message.hash_key.as_str() {
            "" | "cookie" => Key::Anonymous,
            "client" => Key::Client,
            other => match other.split_once(':') {
                Some(("header", name)) if !name.is_empty() => {
                    Key::Header(name.to_ascii_lowercase())
                }
                Some(("cookie", name)) if !name.is_empty() => Key::Cookie(name.to_owned()),
                _ => {
                    return Err(format!(
                        "hash_key {other:?} is not cookie, header:NAME, cookie:NAME or client"
                    ));
                }
            },
        };

        let mut top = BUCKETS;
        let mut shares = Vec::new();

        for share in &message.shares {
            let low = top
                .checked_sub(share.weight)
                .ok_or_else(|| "the shares add up to more than the whole".to_owned())?;

            let target = if share.upstream.is_empty() {
                Target::Release(share.release.clone())
            } else {
                Target::Upstream(share.upstream.clone())
            };
            shares.push((target, low, top));
            top = low;
        }

        let classes = message
            .classes
            .iter()
            .map(|(class, name)| {
                let target = match name.strip_prefix(UPSTREAM_PREFIX) {
                    Some(upstream) => Target::Upstream(upstream.to_owned()),
                    None => Target::Release(name.clone()),
                };

                (class.clone(), target)
            })
            .collect();

        Ok(Self {
            shares,
            key,
            salt: message.salt.clone(),
            sticky: message.sticky,
            classes,
        })
    }

    /// The bucket a key falls in: FNV-1a over the salt and the key, so
    /// the same client lands in the same bucket in every edge process
    /// and across upgrades.
    pub fn bucket(salt: &str, key: &str) -> u32 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;

        for byte in salt.bytes().chain(std::iter::once(0)).chain(key.bytes()) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }

        (hash % u64::from(BUCKETS)) as u32
    }

    /// Whether the policy gives a target traffic, by a share or a client
    /// class. The target is named as a cookie names it: a release id, or
    /// `upstream:NAME`.
    fn names(&self, label: &str) -> bool {
        let wanted = match label.strip_prefix(UPSTREAM_PREFIX) {
            Some(upstream) => Target::Upstream(upstream.to_owned()),
            None => Target::Release(label.to_owned()),
        };

        let named = |target: &Target| *target == wanted;

        self.shares.iter().any(|(target, _, _)| named(target)) || self.classes.values().any(named)
    }

    /// The target whose share a bucket falls in, if any.
    fn share_for(&self, bucket: u32) -> Option<&Target> {
        self.shares
            .iter()
            .find(|(_, low, high)| (*low..*high).contains(&bucket))
            .map(|(target, _, _)| target)
    }
}

/// What takes a share of a route's requests: a release of the route's
/// application, or an upstream (section 4.13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A release, by id.
    Release(String),
    /// An upstream, by name.
    Upstream(String),
}

impl Target {
    /// The release id or the upstream's name.
    pub fn name(&self) -> &str {
        match self {
            Self::Release(name) | Self::Upstream(name) => name,
        }
    }

    /// The target as a preview or sticky cookie names it: the release
    /// id, or `upstream:NAME`.
    fn label(&self) -> String {
        match self {
            Self::Release(name) => name.clone(),
            Self::Upstream(name) => format!("{UPSTREAM_PREFIX}{name}"),
        }
    }
}

/// How a preview or sticky cookie names an upstream rather than a
/// release.
pub const UPSTREAM_PREFIX: &str = "upstream:";

/// What the release choice picked.
enum Chosen<'a> {
    Pools(&'a Arc<AppPools>),
    Upstream(Arc<Upstream>),
}

impl Chosen<'_> {
    /// The target by its cookie label.
    fn named<'a>(
        name: &str,
        app: &'a AppReleases,
        upstreams: &HashMap<String, Arc<Upstream>>,
    ) -> Option<Chosen<'a>> {
        match name.strip_prefix(UPSTREAM_PREFIX) {
            Some(upstream) => upstreams.get(upstream).cloned().map(Chosen::Upstream),
            None => app.releases.get(name).map(Chosen::Pools),
        }
    }

    /// Whether a sticky cookie reaches what was chosen though the route's
    /// policy does not name it: the application's serving release, or a
    /// release kept for its sticky clients (section 9.4).
    fn holds_sticky(&self, app: &AppReleases) -> bool {
        matches!(self, Self::Pools(pools) if pools.sticky || Arc::ptr_eq(pools, &app.serving))
    }

    fn label(&self) -> String {
        match self {
            Self::Pools(pools) => pools.labels().1.to_owned(),
            Self::Upstream(upstream) => format!("{UPSTREAM_PREFIX}{}", upstream.name()),
        }
    }

    fn select(self, path: &str, client: &Client<'_>, origin: Option<&Origin>) -> Option<Selection> {
        match self {
            Self::Pools(pools) => pools.select(path, client, origin),
            Self::Upstream(upstream) => Some(upstream_selection(&upstream)),
        }
    }
}

/// Where a request to an upstream goes: no workers, the upstream's name
/// as the application's for the access log, and `upstream` as its group.
fn upstream_selection(upstream: &Arc<Upstream>) -> Selection {
    Selection {
        pool: Arc::new(LinkPool::empty()),
        app: upstream.name().to_owned(),
        release: String::new(),
        group: crate::upstream::GROUP.to_owned(),
        mount: String::new(),
        script_name: String::new(),
        redirects: RedirectFlags::default(),
        sendfile: upstream.sendfile(),
        maintenance: None,
        client_class: None,
        upstream: Some(Arc::clone(upstream)),
        grpc_web: Arc::default(),
        static_path: None,
        limits: crate::RequestLimits::default(),
        cap: crate::RequestLimits::default(),
        rules: crate::rules::Applied::default(),
        detour: None,
        stripped: String::new(),
        route: Arc::default(),
        scoped_out: false,
        previewed: false,
        rewrite: None,
    }
}

/// The preview a request carries, in its preview header or else its
/// preview cookie: `RELEASE.SECRET` when it is one the edge may honor.
fn named_preview(headers: &HeaderMap) -> Option<String> {
    headers
        .get(PREVIEW_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| cookie(headers, PREVIEW_COOKIE))
}

/// Whether a request carried a preview that did not choose what serves
/// it (section 4.22): the release is unknown to the route, the secret is
/// wrong or missing, or the value names something that is no release.
/// The request was routed as usual, and the response says the same
/// thing for each, so it tells nothing of which releases exist.
pub fn preview_ignored(headers: &HeaderMap, selection: &Selection) -> bool {
    !selection.previewed && named_preview(headers).is_some()
}

/// A preview value's release and secret, `RELEASE.SECRET`. The secret is
/// hexadecimal and has no dot, so the split is at the last one.
fn preview_parts(value: &str) -> Option<(&str, &str)> {
    value.rsplit_once('.')
}

/// Whether two secrets are the same, compared in constant time for
/// their length.
pub(crate) fn same_secret(own: &str, given: &str) -> bool {
    own.len() == given.len()
        && own
            .bytes()
            .zip(given.bytes())
            .fold(0u8, |differs, (left, right)| differs | (left ^ right))
            == 0
}

/// What a release's secret is compared with when the route has no such
/// release, so that a miss costs what a wrong secret does.
const NO_SECRET: &str = "00000000000000000000000000000000";

/// The release a preview names, as section 4.22 has it: only by its
/// release and its secret together. A bare release, a wrong secret, a
/// release the route does not have and `upstream:NAME` are all nothing.
fn previewed<'a>(value: &str, app: &'a AppReleases) -> Option<Chosen<'a>> {
    let (release, secret) = preview_parts(value)?;

    match app.releases.get(release) {
        Some(pools) => pools.previewed_by(secret).then_some(Chosen::Pools(pools)),
        None => {
            let _ = same_secret(NO_SECRET, secret);
            None
        }
    }
}

/// What a detour's scope is judged against (issue 909): the client URL
/// path, before any route strips it, and the path of the route it
/// matched, under which a detour's toolbar lives.
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    /// The request's path as the client sent it.
    pub path: &'a str,
    /// The matched route's path; empty when no route matched.
    pub route: &'a str,
}

/// The release choice with detours' scopes applied (issue 909): a detour
/// chosen for a path outside its scope gives way to another detour of the
/// application the route's policy names whose scope takes the path, as
/// when two take all of it under paths of their own, and else to the
/// serving release. The flag says a request carrying the detour's preview
/// was sent to the serving release so.
fn within_scope<'a>(
    chosen: Chosen<'a>,
    app: &'a AppReleases,
    policy: Option<&Policy>,
    scope: Scope<'_>,
    client: &Client<'_>,
) -> (Chosen<'a>, bool) {
    let Chosen::Pools(pools) = &chosen else {
        return (chosen, false);
    };

    if !pools.is_detour() || pools.scope_takes(scope.path, scope.route, client) {
        return (chosen, false);
    }

    let previewed = pools.previewed_in(client.headers);

    if !previewed
        && let Some(policy) = policy
        && let Some(other) = app.releases.values().find(|other| {
            other.is_detour()
                && !Arc::ptr_eq(other, pools)
                && policy.names(other.labels().1)
                && other.scope_takes(scope.path, scope.route, client)
        })
    {
        return (Chosen::Pools(other), false);
    }

    (Chosen::Pools(&app.serving), previewed)
}

/// Section 4.5: which of an application's releases takes a request. The
/// release a preview header or cookie names with its secret comes first, then the one the
/// policy gives the client's class (section 4.14), then the one a sticky
/// cookie records, then the policy's bucket for the client's key, else
/// the serving release. Cookies the edge issues on the way go into
/// `cookies` as Set-Cookie values.
fn choose<'a>(
    app: &'a AppReleases,
    policy: Option<&Policy>,
    client: &Client<'_>,
    cookies: &mut Vec<String>,
    upstreams: &HashMap<String, Arc<Upstream>>,
    previews: &HashSet<String>,
) -> Chosen<'a> {
    let preview = named_preview(client.headers);

    if let Some(chosen) = preview.as_deref().and_then(|value| previewed(value, app)) {
        return chosen;
    }

    // Section 4.22: a preview cookie that is no release's on this node,
    // because the release was removed, its secret was changed, its
    // detour ended or the value never was one, is let go.

    if let Some(value) = cookie(client.headers, PREVIEW_COOKIE)
        && !previews.contains(&value)
    {
        cookies.push(crate::preview::expire_cookie(client.secure));
    }

    let Some(policy) = policy else {
        return Chosen::Pools(&app.serving);
    };

    if let Some(chosen) = policy
        .classes
        .get(client.client_class)
        .and_then(|target| Chosen::named(&target.label(), app, upstreams))
    {
        return chosen;
    }

    // A sticky cookie holds only for what the route sends to (issue 955):
    // a target its policy names, the serving release, and a release kept
    // for its sticky clients. A held release, a detour the policy gives
    // nothing and another route's upstream cannot be reached by naming
    // them in it.

    if policy.sticky
        && let Some(chosen) = cookie(client.headers, STICKY_COOKIE).and_then(|name| {
            Chosen::named(&name, app, upstreams)
                .filter(|chosen| policy.names(&name) || chosen.holds_sticky(app))
        })
    {
        return chosen;
    }

    let secure = if client.secure { "; Secure" } else { "" };

    let key = match &policy.key {
        Key::Anonymous => match cookie(client.headers, ID_COOKIE) {
            Some(id) => id,
            None => {
                let id = client.ids.next();
                cookies.push(format!(
                    "{ID_COOKIE}={id}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Lax{secure}"
                ));
                id
            }
        },
        Key::Header(name) => client
            .headers
            .get(name.as_str())
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .unwrap_or_else(|| client.peer.address().ip().to_string()),
        Key::Cookie(name) => {
            cookie(client.headers, name).unwrap_or_else(|| client.peer.address().ip().to_string())
        }
        Key::Client => client.peer.address().ip().to_string(),
    };

    let bucket = Policy::bucket(&policy.salt, &key);
    let chosen = policy
        .share_for(bucket)
        .and_then(|target| Chosen::named(&target.label(), app, upstreams))
        .unwrap_or(Chosen::Pools(&app.serving));

    if policy.sticky {
        cookies.push(format!(
            "{STICKY_COOKIE}={}; Path=/; HttpOnly; SameSite=Lax{secure}",
            chosen.label()
        ));
    }

    chosen
}

/// The value of a cookie among the request's Cookie headers.
pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(http::header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.trim().to_owned())
}

/// An application's connected workers: the default group and the named
/// groups, each with the paths that select it, most specific first, and
/// the mounts, longest prefix first.
pub struct AppPools {
    app: String,
    release: String,
    default: Arc<LinkPool>,
    /// The groups by path, most specific first, those for client classes
    /// ahead of the rest.
    groups: Vec<GroupPath>,
    mounts: Vec<MountPath>,
    /// The release's own directories of files (section 4.9), the longest
    /// prefix first.
    statics: Vec<StaticPath>,
    /// The default mount's redirect forms (section 4.10).
    redirects: RedirectFlags,
    /// The release's error pages and override (section 4.12).
    errors: Arc<ErrorPolicy>,
    /// Maintenance mode, when the application is in it.
    maintenance: Option<Arc<Maintenance>>,
    /// Section 9.9: the instances of a managed HTTP release, which take
    /// every request in place of workers.
    server: Option<Arc<Upstream>>,
    /// Section 6.13: the origins that may call it through gRPC-Web.
    grpc_web: Arc<crate::grpc::WebOrigins>,
    /// The release's own limits on a request (section 4.6), which its
    /// rules' and a named group's queue_timeout are laid over.
    limits: crate::RequestLimits,
    /// The operator's cap on what the application may ask (section
    /// 4.6).
    cap: crate::RequestLimits,
    /// The release's rules for some of its requests (section 4.6).
    rules: Arc<crate::rules::Rules>,
    /// The release's rewrite rules (section 4.23), tried against the
    /// path it sees.
    rewrite: Arc<crate::rewrite::Rules>,
    /// The application's own client classes (section 4.14).
    classes: Arc<crate::classify::Scoped>,
    /// Section 4.22: the release's secret, which a preview of it must
    /// carry; none on an edge that takes no previews.
    preview_secret: Option<Arc<str>>,
    /// Section 4.21 (issue 909): the client URL paths a detour takes
    /// requests under; every path when empty.
    detour_paths: Arc<[String]>,
    /// Section 9.4: replaced, and kept for the clients whose sticky
    /// cookie names it.
    sticky: bool,
}

/// A path that selects a worker group (section 7.1).
struct GroupPath {
    /// The path pattern: a prefix in which `*` is one segment.
    pattern: muru_common::patterns::Pattern,
    /// What the group asks of a request beside its path.
    asks: crate::rules::Asks,
    /// The group's name.
    name: String,
    /// Its workers.
    pool: Arc<LinkPool>,
    /// How long a request may wait for one of its workers (section
    /// 4.6), when the group says.
    queue_timeout: Option<std::time::Duration>,
}

/// The group name a managed HTTP release's requests are logged under
/// (section 9.9).
pub const SERVER_GROUP: &str = "http";

/// The group a detour's requests are logged and counted under (section
/// 9.13), which conditions, rollout gates and the autoscaler leave out.
pub const DETOUR_GROUP: &str = crate::metrics::DETOUR_GROUP;

impl AppPools {
    /// The workers of any of this release's pools that could not be
    /// connected to, each once.
    pub fn unreachable(&self) -> Vec<crate::link::Unreachable> {
        let mut pools: Vec<&Arc<LinkPool>> = vec![&self.default];

        for group in &self.groups {
            if !pools.iter().any(|pool| Arc::ptr_eq(pool, &group.pool)) {
                pools.push(&group.pool);
            }
        }

        pools
            .into_iter()
            .flat_map(|pool| pool.unreachable().iter().cloned())
            .collect()
    }

    /// Connect the default workers and each group's, keeping the workers
    /// of `kept` as they are (section 5.1). `app` and `release` label the
    /// requests served in the access log; `redirects` says which response
    /// forms from the default mount are internal redirects.
    pub async fn connect(
        app: &str,
        release: &str,
        default: &[std::path::PathBuf],
        groups: &[GroupSockets],
        mounts: &[MountPath],
        redirects: RedirectFlags,
        kept: &crate::link::Kept,
    ) -> anyhow::Result<Self> {
        // Section 11.1: the connections each group's pool opens are
        // counted under the group, and so are the waits for its slots.

        let counted = |group: &str| crate::metrics::GroupTallies::of(app, release, group);
        let default =
            Arc::new(LinkPool::connect_counted(default, kept, counted(DEFAULT_GROUP)).await?);
        let mut connected = Vec::new();

        for group in groups {
            crate::queue::group_room(app, release, &group.name)
                .set_limit(group.max_queued_requests);
            let pool = Arc::new(
                LinkPool::connect_counted(&group.sockets, kept, counted(&group.name)).await?,
            );

            // Section 4.14 and ADR 0033: a group with match lists and no
            // paths of its own takes the requests they name for every path.

            let root = ["/".to_owned()];
            let asks = !group.client_classes.is_empty()
                || !group.hosts.is_empty()
                || !group.methods.is_empty();

            let paths = if group.paths.is_empty() && asks {
                &root[..]
            } else {
                &group.paths[..]
            };

            for path in paths {
                connected.push(GroupPath {
                    pattern: muru_common::patterns::Pattern::parse(path).map_err(|error| {
                        anyhow::anyhow!("worker group {}: paths: {error}", group.name)
                    })?,
                    asks: crate::rules::Asks {
                        classes: group.client_classes.clone(),
                        hosts: group.hosts.clone(),
                        methods: group.methods.clone(),
                    },
                    name: group.name.clone(),
                    pool: Arc::clone(&pool),
                    queue_timeout: group.queue_timeout,
                });
            }
        }

        // ADR 0033 and ADR 0109: a group asking more of a request comes
        // before one asking less, and among groups asking as much the
        // path with more segments wins, a literal segment ahead of a `*`
        // between paths of a length.

        connected.sort_by(|one, other| {
            other
                .asks
                .lists()
                .cmp(&one.asks.lists())
                .then_with(|| one.pattern.rank(&other.pattern))
        });

        // Section 6.13: a gRPC mount has no path; its calls are matched by
        // the services its workers registered.

        let mut mounts: Vec<MountPath> = mounts
            .iter()
            .filter(|mount| !mount.path.is_empty())
            .map(|mount| MountPath {
                name: mount.name.clone(),
                path: group_prefix(&mount.path),
                internal: mount.internal,
                accept_redirects_from: mount.accept_redirects_from.clone(),
                accel_redirect: mount.accel_redirect,
                cgi_local_redirect: mount.cgi_local_redirect,
            })
            .collect();
        mounts.sort_by_key(|mount| std::cmp::Reverse(mount.path.len()));

        Ok(Self {
            app: app.to_owned(),
            release: release.to_owned(),
            default,
            groups: connected,
            mounts,
            statics: Vec::new(),
            redirects,
            errors: Arc::new(ErrorPolicy::default()),
            maintenance: None,
            server: None,
            grpc_web: Arc::default(),
            limits: crate::RequestLimits::default(),
            cap: crate::RequestLimits::default(),
            rules: Arc::default(),
            rewrite: Arc::default(),
            classes: Arc::default(),
            preview_secret: None,
            detour_paths: Arc::default(),
            sticky: false,
        })
    }

    /// A single pool with no groups or mounts, and no labels.
    pub fn single(pool: LinkPool) -> Self {
        Self {
            app: String::new(),
            release: String::new(),
            default: Arc::new(pool),
            groups: Vec::new(),
            mounts: Vec::new(),
            statics: Vec::new(),
            redirects: RedirectFlags::default(),
            errors: Arc::new(ErrorPolicy::default()),
            maintenance: None,
            server: None,
            grpc_web: Arc::default(),
            limits: crate::RequestLimits::default(),
            cap: crate::RequestLimits::default(),
            rules: Arc::default(),
            rewrite: Arc::default(),
            classes: Arc::default(),
            preview_secret: None,
            detour_paths: Arc::default(),
            sticky: false,
        }
    }

    /// The release's own directories of files (section 4.9).
    pub fn with_static_dirs(mut self, statics: Vec<StaticPath>) -> Self {
        self.statics = statics;
        self.statics
            .sort_by_key(|entry| std::cmp::Reverse(entry.prefix.len()));
        self
    }

    /// The same pools, answering gRPC-Web from these origins' pages with
    /// CORS (section 6.13).
    pub fn with_grpc_web(mut self, origins: &[String]) -> Self {
        self.grpc_web = Arc::new(crate::grpc::WebOrigins::new(origins));
        self
    }

    /// The same release served by the instances of a managed HTTP server
    /// (section 9.9) instead of workers.
    pub fn with_server(mut self, server: Arc<Upstream>) -> Self {
        self.server = Some(server);
        self
    }

    /// The instances of a managed HTTP release, when the release is one.
    pub fn server(&self) -> Option<&Arc<Upstream>> {
        self.server.as_ref()
    }

    /// The same release, previewed with this secret (section 4.22); not
    /// previewed at all when it is empty.
    pub fn with_preview_secret(mut self, secret: &str) -> Self {
        self.preview_secret = (!secret.is_empty()).then(|| Arc::from(secret));
        self
    }

    /// The same release, replaced and kept for the clients whose sticky
    /// cookie names it (section 9.4).
    pub fn with_sticky(mut self, sticky: bool) -> Self {
        self.sticky = sticky;
        self
    }

    /// Whether the release is a detour (section 4.21).
    fn is_detour(&self) -> bool {
        self.server
            .as_ref()
            .is_some_and(|server| server.is_detour())
    }

    /// The same detour, taking requests under these client URL paths
    /// alone (issue 909); every path when there are none.
    pub fn with_detour_paths(mut self, paths: &[String]) -> Self {
        self.detour_paths = paths
            .iter()
            .map(|path| path.trim_end_matches('/').to_owned())
            .filter(|path| !path.is_empty())
            .collect();
        self
    }

    /// Whether a detour takes a request for the client URL path `path`,
    /// matched before any route strips it (issue 909): every path with no
    /// scope, otherwise one under its paths on segment boundaries, and for
    /// a request carrying its preview its toolbar's, under `route_path`,
    /// the path of the route the request matched.
    fn scope_takes(&self, path: &str, route_path: &str, client: &Client<'_>) -> bool {
        if self.detour_paths.is_empty() {
            return true;
        }

        let under = |prefix: &str| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        };

        if self.detour_paths.iter().any(|prefix| under(prefix)) {
            return true;
        }

        let toolbar = format!(
            "{}{}",
            route_path.trim_end_matches('/'),
            crate::toolbar::TOOLBAR
        );

        path.starts_with(&toolbar) && self.previewed_in(client.headers)
    }

    /// Whether a request carries this release's preview, its release and
    /// secret, by header or cookie, whatever chose the release for it.
    fn previewed_in(&self, headers: &HeaderMap) -> bool {
        named_preview(headers)
            .as_deref()
            .and_then(preview_parts)
            .is_some_and(|(release, secret)| release == self.release && self.previewed_by(secret))
    }

    /// Whether a preview's secret is the release's, compared in constant
    /// time.
    fn previewed_by(&self, secret: &str) -> bool {
        self.preview_secret
            .as_deref()
            .is_some_and(|own| same_secret(own, secret))
    }

    /// The same pools with the release's error pages and override
    /// (section 4.12).
    pub fn with_errors(mut self, errors: Arc<ErrorPolicy>) -> Self {
        self.errors = errors;
        self
    }

    /// The same pools with the release's own limits on a request
    /// (section 4.6).
    pub fn with_limits(mut self, limits: crate::RequestLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The same pools under the operator's cap on what the application
    /// may ask (section 4.6).
    pub fn with_cap(mut self, cap: crate::RequestLimits) -> Self {
        self.cap = cap;
        self
    }

    /// The same pools with the application's own client classes
    /// (section 4.14).
    pub fn with_classes(mut self, classes: Arc<crate::classify::Scoped>) -> Self {
        self.classes = classes;
        self
    }

    /// The class the application's own rules give a request the node's
    /// rules left `default`; none when the node classed it, the
    /// application has no rules, or none of them matches.
    fn own_class(&self, client: &Client<'_>) -> Option<Arc<str>> {
        if client.client_class != "default" {
            return None;
        }

        let rules = self.classes.current()?;
        let class = rules.classify(client.peer, client.headers, client.ja4, client.verifier?);
        (&*class != "default").then_some(class)
    }

    /// The same pools with the release's rules for some of its
    /// requests (section 4.6), which a rule the edge cannot read
    /// refuses.
    pub fn with_requests(mut self, rules: &[pb::RequestRule]) -> Result<Self, String> {
        self.rules = Arc::new(crate::rules::Rules::compile(rules)?);
        Ok(self)
    }

    /// The same pools with the release's rewrite rules (section 4.23),
    /// which a rule the edge cannot read refuses.
    pub fn with_rewrite(mut self, rules: &[pb::RewriteRule]) -> Result<Self, String> {
        self.rewrite = Arc::new(crate::rewrite::Rules::compile(rules)?);
        Ok(self)
    }

    /// What the release's rewrite rules make of a client's own request
    /// for `path`, the path the release sees; none when no rule matches
    /// or the release is a detour, whose run applies its own.
    fn rewritten(&self, path: &str) -> Option<crate::rewrite::Outcome> {
        if self.is_detour() {
            return None;
        }

        self.rewrite.apply(path)
    }

    /// The request deadlines the release and its rules set, for the
    /// longest in force.
    fn deadlines(&self) -> impl Iterator<Item = std::time::Duration> + '_ {
        self.limits
            .request_deadline
            .into_iter()
            .chain(self.rules.deadlines())
    }

    /// The same pools in maintenance mode, or out of it.
    pub fn with_maintenance(mut self, maintenance: Option<Arc<Maintenance>>) -> Self {
        self.maintenance = maintenance;
        self
    }

    /// Where a path goes: the group asking the most of the request that
    /// it satisfies, by class, host and method (section 4.14 and ADR
    /// 0033), with the most specific path among those, else the default
    /// group, and the longest mount prefix, else the default mount
    /// (section 6.7). The release's rules that match the request say
    /// what it may do (section 4.6). An internal mount (section 4.10) is reached only
    /// by a redirect from the release's own application, or from one it
    /// accepts: a client's request for it, or an unaccepted redirect,
    /// gets nothing. A client's own request is first tried against the
    /// release's rewrite rules (section 4.23): the selection is then for
    /// the path the rule gives, any mount of the release open to it, and
    /// carries what the rule made of the request.
    pub fn select(
        &self,
        path: &str,
        client: &Client<'_>,
        origin: Option<&Origin>,
    ) -> Option<Selection> {
        let Some(outcome) = origin.is_none().then(|| self.rewritten(path)).flatten() else {
            return self.select_as(path, client, origin);
        };

        // A redirect is the answer whatever would have served the path;
        // a rewrite goes on as the release's own request for the target,
        // as a redirect of its own would (section 4.10).

        let mut selection = if outcome.redirect.is_some() {
            self.select_as(path, client, origin)
                .or_else(|| self.select_as("/", client, origin))
        } else {
            let own = Origin {
                app: self.app.clone(),
                release: self.release.clone(),
                privileged: false,
            };
            self.select_as(&outcome.location, client, Some(&own))
        }?;

        selection.rewrite = Some(outcome);
        Some(selection)
    }

    /// The selection for `path` as it stands, with no rule tried.
    fn select_as(
        &self,
        path: &str,
        client: &Client<'_>,
        origin: Option<&Origin>,
    ) -> Option<Selection> {
        // Section 4.14: a request the node's rules left default is tried
        // against the application's own, and its groups and rules then
        // see the class those gave it.

        let own = self.own_class(client);
        let classed = Client {
            client_class: own.as_deref().unwrap_or(client.client_class),
            ..*client
        };
        let client = &classed;
        let carried = client.host.map(normalize);
        let rules = self.rules.apply(path, client, carried.as_deref());

        if let Some(server) = &self.server {
            return Some(Selection {
                pool: Arc::new(LinkPool::empty()),
                app: self.app.clone(),
                release: self.release.clone(),
                group: if self.is_detour() {
                    DETOUR_GROUP
                } else {
                    SERVER_GROUP
                }
                .to_owned(),
                mount: String::new(),
                script_name: String::new(),
                redirects: RedirectFlags::default(),
                sendfile: server.sendfile(),
                maintenance: self.maintenance.clone(),
                client_class: own.clone(),
                upstream: Some(Arc::clone(server)),
                grpc_web: Arc::default(),
                static_path: None,
                limits: rules.limits.or(self.limits),
                cap: self.cap,
                rules,
                detour: self.is_detour().then(|| crate::detour::Via {
                    previewed: self.previewed_in(client.headers),
                    base: String::new(),
                }),
                stripped: String::new(),
                route: Arc::default(),
                scoped_out: false,
                previewed: self.previewed_in(client.headers),
                rewrite: None,
            });
        }

        let (group, pool, queue_timeout) = self
            .groups
            .iter()
            .find(|group| {
                group.pattern.matches(path, false) && group.asks.takes(client, carried.as_deref())
            })
            .map(|group| {
                (
                    group.name.clone(),
                    Arc::clone(&group.pool),
                    group.queue_timeout,
                )
            })
            .unwrap_or_else(|| (DEFAULT_GROUP.to_owned(), Arc::clone(&self.default), None));
        let mount = self
            .mounts
            .iter()
            .find(|mount| prefix_matches(&mount.path, path));

        if let Some(mount) = mount
            && mount.internal
        {
            let accepted = origin.is_some_and(|origin| {
                origin.app == self.app
                    || mount
                        .accept_redirects_from
                        .iter()
                        .any(|name| name == &origin.app)
            });

            if !accepted {
                return None;
            }
        }

        // Section 4.9: a path under one of the release's own directories
        // is tried as a file first, the workers taking what none answers.

        let static_path = self
            .statics
            .iter()
            .find(|entry| prefix_matches(&entry.prefix, path))
            .cloned();

        // Section 4.6: the rules' limits, then the queue_timeout of the
        // group, whose queue it is, then the release's.

        let limits = rules
            .limits
            .or(crate::RequestLimits {
                queue_timeout,
                ..Default::default()
            })
            .or(self.limits);

        Some(Selection {
            pool,
            app: self.app.clone(),
            release: self.release.clone(),
            group,
            mount: mount.map(|mount| mount.name.clone()).unwrap_or_default(),
            script_name: mount.map(|mount| mount.path.clone()).unwrap_or_default(),
            redirects: mount.map_or(self.redirects, |mount| RedirectFlags {
                accel_redirect: mount.accel_redirect,
                cgi_local_redirect: mount.cgi_local_redirect,
            }),
            sendfile: Arc::default(),
            maintenance: self.maintenance.clone(),
            client_class: own.clone(),
            upstream: None,
            grpc_web: Arc::clone(&self.grpc_web),
            static_path,
            limits,
            cap: self.cap,
            rules,
            detour: None,
            stripped: String::new(),
            route: Arc::default(),
            scoped_out: false,
            previewed: self.previewed_in(client.headers),
            rewrite: None,
        })
    }

    /// The default group's pool.
    pub fn default_pool(&self) -> Arc<LinkPool> {
        Arc::clone(&self.default)
    }

    /// The application and release the pools serve, empty when nothing
    /// names them.
    pub fn labels(&self) -> (&str, &str) {
        (&self.app, &self.release)
    }

    /// Issue 1509: the same pools, with how many requests may wait for a
    /// worker of the default group, and of all the application's groups
    /// together; 0 for no limit.
    pub fn with_queue_limits(self, default: usize, app: usize) -> Self {
        crate::queue::group_room(&self.app, &self.release, DEFAULT_GROUP).set_limit(default);
        crate::queue::app_room(&self.app).set_limit(app);
        self
    }

    /// Section 7.4: the same pools, with each named group that has no
    /// workers waiting to be woken instead of refusing requests.
    pub fn with_waking(mut self, groups: &[String]) -> Self {
        let key = |group: &str| (self.app.clone(), self.release.clone(), group.to_owned());

        if self.default.is_empty() && groups.iter().any(|name| name == DEFAULT_GROUP) {
            self.default = Arc::new(LinkPool::waking(key(DEFAULT_GROUP)));
        }

        let mut waking: Vec<(String, Arc<LinkPool>)> = Vec::new();

        for group in &mut self.groups {
            if !group.pool.is_empty() || !groups.contains(&group.name) {
                continue;
            }

            let pool = match waking.iter().find(|(name, _)| name == &group.name) {
                Some((_, pool)) => Arc::clone(pool),
                None => {
                    let pool = Arc::new(LinkPool::waking(key(&group.name)));
                    waking.push((group.name.clone(), Arc::clone(&pool)));
                    pool
                }
            };

            group.pool = pool;
        }

        self
    }

    /// Every group's pool once, by group name, the default group first.
    pub fn pools(&self) -> Vec<(String, Arc<LinkPool>)> {
        let mut pools = vec![(DEFAULT_GROUP.to_owned(), Arc::clone(&self.default))];

        for group in &self.groups {
            if !pools.iter().any(|(seen, _)| seen == &group.name) {
                pools.push((group.name.clone(), Arc::clone(&group.pool)));
            }
        }

        pools
    }

    /// The workers of every pool, for the routing that replaces this one
    /// to keep (section 5.1).
    pub fn kept(&self) -> crate::link::Kept {
        let mut kept = crate::link::Kept::default();

        for (_, pool) in self.pools() {
            kept.add(&pool);
        }

        kept
    }
}

/// The name of the group a release's own settings size (section 7.1).
pub const DEFAULT_GROUP: &str = "default";

/// A mount's or a static entry's path as a route-style prefix, without
/// a trailing slash or `*`.
pub fn group_prefix(path: &str) -> String {
    let trimmed = path.trim_end_matches('*');

    let trimmed = if trimmed.len() > 1 {
        trimmed.trim_end_matches('/')
    } else {
        trimmed
    };

    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The compiled routing tables of one snapshot.
/// A worker a snapshot named that the edge could not connect to, so the
/// snapshot was applied without it (section 5.1).
#[derive(Debug, Clone)]
pub struct UnreachableWorker {
    /// The application the worker serves.
    pub app: String,
    /// Its release.
    pub release: String,
    /// The worker's link socket.
    pub socket: std::path::PathBuf,
    /// Why it could not be connected to.
    pub reason: String,
}

/// Everything a snapshot gives the edge to route by: the hosts and
/// routes, the applications' pools, the upstreams and the policies.
pub struct Routing {
    version: u64,
    trust: Trust,
    /// The workers left out of the pools, for the daemon to act on.
    unreachable: Vec<UnreachableWorker>,
    compression: crate::compression::Compression,
    default: Arc<AppPools>,
    apps: HashMap<String, AppReleases>,
    hosts: Vec<Host>,
    exact: HashMap<String, usize>,
    wildcards: Vec<(String, usize)>,
    default_host: Option<usize>,
    routes: Vec<Vec<Route>>,
    /// The node's error pages and override (section 4.12).
    errors: Arc<ErrorPolicy>,
    /// The HTTP upstreams by name (section 4.13).
    upstreams: HashMap<String, Arc<Upstream>>,
    /// The client classification rules (section 4.14).
    classifier: crate::classify::Classifier,
    /// With no host declared, the default application and the policy
    /// that chooses among its releases, when it has one (section 9.3).
    default_policy: Option<(String, Policy)>,
    /// The application the default workers belong to, when a snapshot
    /// names it, so a preview can reach its other releases (a held one,
    /// section 9.2) without a host declared.
    default_app: Option<String>,
    /// Several applications serve and no host chooses between them.
    no_host: bool,
    /// Section 4.3: the applications a user daemon answers at their
    /// automatic names with no host declared.
    local_apps: Vec<String>,
    /// Section 6.13: the listeners that limit cleartext HTTP/2 to some
    /// clients.
    h2c: HashMap<Address, crate::proxy::Networks>,
    /// Section 4.7: the listeners with proxy settings of their own, in
    /// place of the node's for their connections.
    listener_trust: HashMap<Address, Trust>,
    /// Whether any host or route has compression settings or header
    /// rules of its own.
    sites_vary: bool,
    /// Section 4.22: the edge is a daemon's, so the preview paths are
    /// its own.
    previews: bool,
    /// Every release's preview value, `RELEASE.SECRET`, so a cookie that
    /// is none of them is known to be stale.
    preview_values: HashSet<String>,
}

/// What the virtual host and the route a client's request names set for
/// it besides where it goes.
#[derive(Debug, Clone, Copy)]
pub struct Site<'a> {
    /// The compression policy (section 4.17): the route's own over its
    /// host's over the node's.
    pub compression: &'a crate::compression::Compression,
    /// The policy beneath the route's own settings: its host's over the
    /// node's.
    pub beneath: &'a crate::compression::Compression,
    /// The route's own compression settings, when it gives any.
    pub route_compression: Option<&'a pb::CompressionChoice>,
    /// The rules for request headers (section 4.7): the host's, then
    /// the route's.
    pub request_headers: [Option<&'a crate::headers::Rules>; 2],
    /// The rules for response headers: the host's, then the route's.
    pub response_headers: [Option<&'a crate::headers::Rules>; 2],
}

/// Where a request goes.
pub enum Decision {
    /// Section 4.23: a rule of the route rewrote the path, and the
    /// request is to be routed again as one for the path it gives.
    Rewrite {
        /// What the rule made of the request.
        outcome: crate::rewrite::Outcome,
    },
    /// Section 4.23: a rule answers the request with a redirect.
    Answer {
        /// What the rule made of the request.
        outcome: crate::rewrite::Outcome,
        /// Whose rule it was.
        level: crate::rewrite::Level,
        /// What goes in front of a path in Location: for a release's
        /// rule the part the route strips, which is the application's
        /// mount point, and nothing for a route's.
        prefix: String,
    },
    /// To this pool and mount, with the name the application sees as
    /// SERVER_NAME.
    Serve {
        /// The group's workers and the mount.
        selection: Selection,
        /// The matched or canonical host name, when a host matched.
        server_name: Option<String>,
        /// Set-Cookie values the edge issues with the response: the
        /// anonymous id and the sticky release (section 9.4).
        cookies: Vec<String>,
        /// The check the route asks for first (section 4.16).
        auth: Option<Arc<crate::auth::Auth>>,
        /// How the route's uploads are received (section 4.11).
        upload: Option<Arc<crate::uploads::Policy>>,
        /// What becomes of the request's body (section 4.6): the
        /// route's keys, then the release's rules'.
        bodies: crate::body::Asked,
        /// What bounds the request's limits (section 4.6): what its
        /// application asks, under the route's, the application's and
        /// the host's caps.
        request_limits: crate::Bounds,
        /// The host's and the route's rate limits (section 4.15).
        limits: Vec<Arc<crate::ratelimit::Limit>>,
        /// The methods the route refuses.
        methods: Option<Arc<crate::ratelimit::Methods>>,
        /// The route's site mode.
        mode: Option<Arc<str>>,
    },
    /// Redirected: to HTTPS when the host insists on it, to the host's
    /// canonical name when the request named another, or both at once.
    Redirect {
        /// To HTTPS.
        https: bool,
        /// To this name.
        canonical: Option<String>,
        /// With 308, which a client remembers, where it is otherwise
        /// 307.
        permanent: bool,
    },
    /// The host is in maintenance mode (section 4.12) and the request is
    /// not one its exemptions let through (503).
    Maintenance {
        /// The Retry-After the page carries, in seconds.
        retry_after: u32,
    },
    /// No virtual host answers to that name on this listener (421).
    Misdirected,
    /// Several applications serve and no host is declared to choose
    /// between them (421, section 4.3).
    NoHost,
    /// The host has no route for the path (404).
    NoRoute,
    /// The route or mount is internal (section 4.10) and the request
    /// did not arrive by a redirect that may reach it (404).
    InternalOnly,
    /// A redirect from another application that the route does not
    /// accept (section 4.10), treated as no route; `app` is the one that
    /// redirected, for the log.
    NotAccepted {
        /// The application that redirected.
        app: String,
    },
    /// To a directory of files (section 4.9), with the application that
    /// takes what no file answers, when the route names one.
    Static {
        /// The route's directory and settings.
        route: Arc<crate::static_files::StaticRoute>,
        /// The route's path prefix.
        prefix: String,
        /// The fallback application's workers, when there is one.
        fallback: Option<Selection>,
        /// The matched or canonical host name.
        server_name: Option<String>,
        /// Set-Cookie values the edge issues with the response.
        cookies: Vec<String>,
        /// The check the route asks for first (section 4.16).
        auth: Option<Arc<crate::auth::Auth>>,
        /// What bounds the request's limits (section 4.6): the route's
        /// own under the host's cap, or what a fallback application
        /// asks under the route's, its own and the host's caps.
        request_limits: crate::Bounds,
        /// The host's and the route's rate limits (section 4.15).
        limits: Vec<Arc<crate::ratelimit::Limit>>,
    },
}

impl Site<'_> {
    /// The compression policy with a release's rule's settings in it
    /// (section 4.6): the rule's keys over the host's and the node's,
    /// and the route's own over the rule's. The choices were checked
    /// when they were compiled, so one that fails here leaves the level
    /// beneath's.
    pub fn compression_with(
        &self,
        rule: &pb::CompressionChoice,
    ) -> crate::compression::Compression {
        let ruled = self
            .beneath
            .with(rule)
            .unwrap_or_else(|_| self.beneath.clone());

        match self.route_compression {
            Some(route) => ruled.with(route).unwrap_or(ruled),
            None => ruled,
        }
    }
}

impl Decision {
    /// The rate limits the request draws from: the host's, then the
    /// route's.
    pub fn limits(&self) -> &[Arc<crate::ratelimit::Limit>] {
        match self {
            Self::Serve { limits, .. } | Self::Static { limits, .. } => limits,
            _ => &[],
        }
    }

    /// What bounds the request's limits (section 4.6); nothing where
    /// no route serves it.
    pub fn request_limits(&self) -> crate::Bounds {
        match self {
            Self::Serve { request_limits, .. } | Self::Static { request_limits, .. } => {
                *request_limits
            }
            _ => crate::Bounds::default(),
        }
    }
}

impl Routing {
    /// The workers the snapshot named that could not be connected to.
    pub fn unreachable(&self) -> &[UnreachableWorker] {
        &self.unreachable
    }

    /// One application and nothing else: development mode, or a daemon
    /// with no host declared.
    pub fn single(pools: AppPools) -> Self {
        Self {
            version: 0,
            trust: Trust::default(),
            unreachable: Vec::new(),
            compression: crate::compression::Compression::default(),
            default: Arc::new(pools),
            apps: HashMap::new(),
            hosts: Vec::new(),
            exact: HashMap::new(),
            wildcards: Vec::new(),
            default_host: None,
            routes: Vec::new(),
            errors: Arc::new(ErrorPolicy::default()),
            upstreams: HashMap::new(),
            classifier: crate::classify::Classifier::default(),
            default_policy: None,
            default_app: None,
            no_host: false,
            local_apps: Vec::new(),
            h2c: HashMap::new(),
            listener_trust: HashMap::new(),
            sites_vary: false,
            previews: false,
            preview_values: HashSet::new(),
        }
    }

    /// Compile a snapshot, connecting to every worker it names first, so
    /// a snapshot that cannot be reached is refused whole.
    pub async fn from_snapshot(
        snapshot: &pb::Snapshot,
        previous: Option<&Routing>,
    ) -> anyhow::Result<Self> {
        // Section 4.5: paths are compared decoded, so the snapshot's are
        // brought to the spelling a request's path is given on arrival.

        let snapshot = &crate::paths::compared(snapshot);
        let mut apps: HashMap<String, AppReleases> = HashMap::new();
        let mut upstreams: HashMap<String, Arc<Upstream>> = HashMap::new();
        let mut carried: HashSet<String> = HashSet::new();

        for message in &snapshot.upstreams {
            let upstream = Upstream::from_message(message)
                .map_err(|error| anyhow::anyhow!("upstream {}: {error}", message.name))?;
            upstreams.insert(message.name.clone(), Arc::new(upstream));
        }

        let upstream_named =
            |name: &str, route: &pb::Route| -> anyhow::Result<Option<Arc<Upstream>>> {
                if name.is_empty() {
                    return Ok(None);
                }

                upstreams.get(name).cloned().map(Some).ok_or_else(|| {
                    anyhow::anyhow!(
                        "route {} {}: no upstream named {name}",
                        route.host,
                        route.path
                    )
                })
            };

        for app in &snapshot.apps {
            let errors = ErrorPolicy::load(
                &format!("{}@{}", app.app, app.release),
                &app.error_pages,
                app.error_override.as_ref(),
            )
            .await
            .map_err(|error| anyhow::anyhow!("{}@{}: {error}", app.app, app.release))?;
            let maintenance = app
                .maintenance
                .as_ref()
                .map(Maintenance::from_message)
                .transpose()
                .map_err(|error| anyhow::anyhow!("{}@{}: {error}", app.app, app.release))?
                .flatten()
                .map(Arc::new);

            // Section 5.1: the release's workers the last routing had
            // keep their connections; only the ones new to it are
            // connected to.

            let kept = previous.map_or_else(Default::default, |previous| {
                previous.kept(&app.app, &app.release)
            });
            let mut pools = AppPools::connect(
                &app.app,
                &app.release,
                &paths(&app.sockets),
                &groups_of(app),
                &mounts_of(app),
                RedirectFlags {
                    accel_redirect: app.accel_redirect,
                    cgi_local_redirect: app.cgi_local_redirect,
                },
                &kept,
            )
            .await?
            .with_errors(Arc::new(errors))
            .with_maintenance(maintenance)
            .with_limits(crate::RequestLimits::from_message(app.limits.as_ref()))
            .with_cap(crate::RequestLimits::from_message(app.cap.as_ref()))
            .with_queue_limits(
                usize::try_from(app.max_queued_requests).unwrap_or(usize::MAX),
                usize::try_from(app.max_queued_requests_app).unwrap_or(usize::MAX),
            )
            .with_waking(&app.waking_groups)
            .with_grpc_web(&app.grpc_web_origins)
            .with_sticky(app.sticky)
            .with_static_dirs(static_paths_of(app)?)
            .with_requests(&app.requests)
            .map_err(|error| anyhow::anyhow!("{}@{}: {error}", app.app, app.release))?
            .with_rewrite(&app.rewrite)
            .map_err(|error| anyhow::anyhow!("{}@{}: {error}", app.app, app.release))?
            .with_classes(
                crate::classify::Scoped::new(&app.client_classes)
                    .map_err(|error| anyhow::anyhow!("{}@{}: {error}", app.app, app.release))?,
            );

            // Section 9.9: a managed HTTP release's instances stand in
            // for its workers, as an upstream named after the release.

            if let Some(server) = &app.server {
                // Section 9.9: the upstream takes over the starting marks,
                // and the requests held on them, of the one the last
                // routing had for the release (issue 919).

                let earlier = previous.and_then(|previous| previous.server_named(&server.name));
                let mut server = Upstream::from_message_after(server, earlier.as_deref())
                    .map_err(|error| anyhow::anyhow!("{}@{}: {error}", app.app, app.release))?;
                carried.insert(server.name().to_owned());

                // Section 4.21: a detour's WebSockets outlast the snapshot.

                if server.is_detour()
                    && let Some(earlier) = &earlier
                {
                    server.carry_relays(earlier);
                }

                pools = pools
                    .with_server(Arc::new(server))
                    .with_detour_paths(&app.detour_paths);
            }

            // Section 4.22: every release of a daemon has a secret its
            // previews carry.

            pools = pools.with_preview_secret(&app.preview_secret);

            let pools = Arc::new(pools);
            let releases = apps.entry(app.app.clone()).or_insert_with(|| AppReleases {
                serving: Arc::clone(&pools),
                releases: HashMap::new(),
            });

            if app.serving {
                releases.serving = Arc::clone(&pools);
            }

            releases.releases.insert(app.release.clone(), pools);
        }

        // The default workers are one application's, found by its sockets
        // so its groups come along and its pools are shared; without one,
        // a plain pool.

        let default_name = if snapshot.default_app.is_empty() {
            snapshot
                .apps
                .iter()
                .find(|app| app.sockets == snapshot.worker_sockets)
                .map(|app| app.app.clone())
        } else {
            Some(snapshot.default_app.clone())
        }
        .filter(|name| apps.contains_key(name));

        let default_app = if snapshot.default_app.is_empty() {
            snapshot
                .apps
                .iter()
                .find(|app| app.sockets == snapshot.worker_sockets)
                .and_then(|app| apps.get(&app.app)?.releases.get(&app.release))
        } else {
            apps.get(&snapshot.default_app)
                .and_then(|releases| releases.releases.get(&snapshot.default_release))
        };

        let default = match default_app {
            Some(pools) => Arc::clone(pools),
            None => {
                let kept =
                    previous.map_or_else(Default::default, |previous| previous.default.kept());
                Arc::new(AppPools::single(
                    LinkPool::connect(&paths(&snapshot.worker_sockets), &kept).await?,
                ))
            }
        };

        let default_policy = match &snapshot.default_traffic {
            Some(traffic) if apps.contains_key(&snapshot.default_app) => Some((
                snapshot.default_app.clone(),
                Policy::from_message(traffic)
                    .map_err(|error| anyhow::anyhow!("the default application: {error}"))?,
            )),
            _ => None,
        };

        // Exact names go in a map; wildcards keep their suffix, longest
        // first, so *.shop.example.com beats *.example.com.

        let trust = match &snapshot.proxy {
            Some(proxy) => Trust::from_snapshot(proxy).map_err(|error| anyhow::anyhow!(error))?,
            None => Trust::default(),
        };

        let compression = match &snapshot.compression {
            Some(message) => crate::compression::Compression::from_snapshot(message)
                .map_err(|error| anyhow::anyhow!("compression: {error}"))?,
            None => crate::compression::Compression::default(),
        };

        let errors = ErrorPolicy::load(
            "the node",
            &snapshot.error_pages,
            snapshot.error_override.as_ref(),
        )
        .await
        .map_err(|error| anyhow::anyhow!(error))?;

        // Sections 4.14 and 4.15: the classes and the rate limits hosts
        // and routes name. A name with no limit is left out, with a
        // warning, rather than refusing the snapshot.

        let classifier = crate::classify::Classifier::from_messages(&snapshot.client_classes)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut limits: HashMap<String, Arc<crate::ratelimit::Limit>> = HashMap::new();

        for message in &snapshot.rate_limits {
            let limit = crate::ratelimit::Limit::from_message(message)
                .map_err(|error| anyhow::anyhow!(error))?;
            limits.insert(message.name.clone(), limit);
        }

        let named_limits = |names: &[String], owner: &str| -> Vec<Arc<crate::ratelimit::Limit>> {
            names
                .iter()
                .filter_map(|name| {
                    let found = limits.get(name).cloned();

                    if found.is_none() {
                        tracing::warn!(%owner, limit = %name, "no rate limit by that name; it is not applied");
                    }

                    found
                })
                .collect()
        };

        let mut h2c = HashMap::new();

        for policy in &snapshot.h2c {
            let listener: Address = policy
                .listener
                .parse()
                .map_err(|_| anyhow::anyhow!("h2c: {:?} is not a listener", policy.listener))?;
            let networks = crate::proxy::Networks::parse(&policy.allowed)
                .map_err(|error| anyhow::anyhow!("listener {listener}: h2c: {error}"))?;
            h2c.insert(listener, networks);
        }

        let mut listener_trust = HashMap::new();

        for own in &snapshot.listener_proxies {
            let listener: Address = own
                .listener
                .parse()
                .map_err(|_| anyhow::anyhow!("proxy: {:?} is not a listener", own.listener))?;
            let trust = Trust::from_snapshot(&own.proxy.clone().unwrap_or_default())
                .map_err(|error| anyhow::anyhow!("listener {listener}: proxy: {error}"))?;
            listener_trust.insert(listener, trust);
        }

        // Section 5.1: a worker that could not be connected to is reported
        // rather than refusing the snapshot.

        let mut unreachable = Vec::new();

        for (name, releases) in &apps {
            for (release, pools) in &releases.releases {
                for worker in pools.unreachable() {
                    unreachable.push(UnreachableWorker {
                        app: name.clone(),
                        release: release.clone(),
                        socket: worker.path.clone(),
                        reason: worker.reason.clone(),
                    });
                }
            }
        }

        if default_app.is_none() {
            for worker in default.unreachable() {
                unreachable.push(UnreachableWorker {
                    app: snapshot.default_app.clone(),
                    release: snapshot.default_release.clone(),
                    socket: worker.path.clone(),
                    reason: worker.reason.clone(),
                });
            }
        }

        let mut routing = Self {
            version: snapshot.version,
            trust,
            unreachable,
            compression,
            default,
            apps,
            hosts: Vec::new(),
            exact: HashMap::new(),
            wildcards: Vec::new(),
            default_host: None,
            routes: Vec::new(),
            errors: Arc::new(errors),
            upstreams: upstreams.clone(),
            classifier,
            default_policy,
            default_app: default_name,
            no_host: snapshot.no_host,
            local_apps: snapshot.local_apps.clone(),
            h2c,
            listener_trust,
            sites_vary: false,
            previews: snapshot.previews,
            preview_values: snapshot
                .apps
                .iter()
                .filter(|app| !app.preview_secret.is_empty())
                .map(|app| crate::preview::value(&app.release, &app.preview_secret))
                .collect(),
        };

        for host in &snapshot.hosts {
            let index = routing.hosts.len();
            let errors = ErrorPolicy::load(
                &format!("host {}", host.name),
                &host.error_pages,
                host.error_override.as_ref(),
            )
            .await
            .map_err(|error| anyhow::anyhow!("host {}: {error}", host.name))?;

            for name in &host.names {
                let name = normalize(name);

                match name.strip_prefix("*.") {
                    Some(suffix) => routing.wildcards.push((format!(".{suffix}"), index)),
                    None => {
                        routing.exact.insert(name.into_owned(), index);
                    }
                }
            }

            if host.default && routing.default_host.is_none() {
                routing.default_host = Some(index);
            }

            let server_name = if host.use_canonical_name && !host.canonical.is_empty() {
                host.canonical.clone()
            } else {
                String::new()
            };
            routing.hosts.push(Host {
                name: host.name.clone(),
                label: Arc::from(host.name.as_str()),
                like: (!host.like.is_empty()).then(|| host.like.clone()),
                listeners: host.listeners.clone(),
                https_redirect: host.https_redirect,
                https_permanent: host.https_redirect_permanent,
                canonical_permanent: host.canonical_redirect_permanent,
                server_name,
                errors: Arc::new(errors),
                rate_limits: named_limits(&host.rate_limits, &format!("host {}", host.name)),
                limits: crate::RequestLimits::from_message(host.limits.as_ref()),
                compression: host
                    .compression
                    .as_ref()
                    .map(|choice| routing.compression.with(choice))
                    .transpose()
                    .map_err(|error| anyhow::anyhow!("host {}: compression: {error}", host.name))?
                    .map(Arc::new),
                canonical: (host.canonical_redirect && !host.canonical.is_empty())
                    .then(|| normalize(&host.canonical).into_owned()),
                maintenance: host
                    .maintenance
                    .as_ref()
                    .map(Maintenance::from_message)
                    .transpose()
                    .map_err(|error| anyhow::anyhow!("host {}: {error}", host.name))?
                    .flatten()
                    .map(Arc::new),
                request_headers: crate::headers::rules_of(host.request_headers.as_ref()).map_err(
                    |error| anyhow::anyhow!("host {}: request_headers: {error}", host.name),
                )?,
                response_headers: crate::headers::rules_of(host.response_headers.as_ref())
                    .map_err(|error| {
                        anyhow::anyhow!("host {}: response_headers: {error}", host.name)
                    })?,
            });
            routing.routes.push(Vec::new());
        }

        routing
            .wildcards
            .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));

        // Routes are kept per host, longest prefix first.

        let by_name: HashMap<&str, usize> = routing
            .hosts
            .iter()
            .enumerate()
            .map(|(index, host)| (host.name.as_str(), index))
            .collect();

        for route in &snapshot.routes {
            if let Some(&index) = by_name.get(route.host.as_str()) {
                let static_route = crate::static_files::StaticRoute::from_message(route)
                    .map_err(|error| {
                        anyhow::anyhow!("route {} {}: {error}", route.host, route.path)
                    })?
                    .map(Arc::new);
                let traffic = route
                    .traffic
                    .as_ref()
                    .map(Policy::from_message)
                    .transpose()
                    .map_err(|error| {
                        anyhow::anyhow!("route {} {}: traffic: {error}", route.host, route.path)
                    })?;
                let errors = ErrorPolicy::load(
                    &format!("route {} {}", route.host, route.path),
                    &route.error_pages,
                    route.error_override.as_ref(),
                )
                .await
                .map_err(|error| anyhow::anyhow!("route {} {}: {error}", route.host, route.path))?;
                let auth = route
                    .auth
                    .as_ref()
                    .map(crate::auth::Auth::from_message)
                    .transpose()
                    .map_err(|error| {
                        anyhow::anyhow!("route {} {}: {error}", route.host, route.path)
                    })?
                    .map(Arc::new);
                let compression = route
                    .compression
                    .as_ref()
                    .map(|choice| {
                        routing.hosts[index]
                            .compression
                            .as_deref()
                            .unwrap_or(&routing.compression)
                            .with(choice)
                    })
                    .transpose()
                    .map_err(|error| {
                        anyhow::anyhow!("route {} {}: compression: {error}", route.host, route.path)
                    })?
                    .map(Arc::new);
                let request_headers = crate::headers::rules_of(route.request_headers.as_ref())
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "route {} {}: request_headers: {error}",
                            route.host,
                            route.path
                        )
                    })?;
                let response_headers = crate::headers::rules_of(route.response_headers.as_ref())
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "route {} {}: response_headers: {error}",
                            route.host,
                            route.path
                        )
                    })?;
                routing.routes[index].push(Route {
                    compression,
                    compression_choice: route.compression.clone(),
                    request_headers,
                    response_headers,
                    strip: route.strip_prefix.trim_end_matches('/').to_owned(),
                    path: route.path.clone(),
                    label: Arc::from(route.path.as_str()),
                    classes: route.client_classes.clone(),
                    app: route.app.clone(),
                    upstream: upstream_named(&route.upstream, route)?,
                    static_route,
                    fallback_app: route.fallback_app.clone(),
                    fallback_upstream: upstream_named(&route.fallback_upstream, route)?,
                    traffic,
                    internal: route.internal,
                    accept_redirects_from: route.accept_redirects_from.clone(),
                    rewrite: crate::rewrite::Rules::compile(&route.rewrite).map_err(|error| {
                        anyhow::anyhow!("route {}{}: {error}", route.host, route.path)
                    })?,
                    errors: Arc::new(errors),
                    auth,
                    upload: route
                        .upload
                        .as_ref()
                        .and_then(crate::uploads::Policy::from_message),
                    bodies: crate::body::Asked::from_keys(
                        &route.chunked_body,
                        &route.request_encoding,
                    )
                    .unwrap_or_default(),
                    limits: crate::RequestLimits::from_message(route.limits.as_ref()),
                    rate_limits: named_limits(
                        &route.rate_limits,
                        &format!("route {} {}", route.host, route.path),
                    ),
                    methods: route
                        .methods
                        .as_ref()
                        .and_then(crate::ratelimit::Methods::from_message),
                    mode: (!route.mode.is_empty()).then(|| Arc::from(route.mode.as_str())),
                });
            }
        }

        routing.sites_vary = routing.hosts.iter().any(|host| {
            host.compression.is_some()
                || host.request_headers.is_some()
                || host.response_headers.is_some()
        }) || routing.routes.iter().flatten().any(|route| {
            route.compression.is_some()
                || route.request_headers.is_some()
                || route.response_headers.is_some()
        });

        // Section 4.14: of routes with the same path, those for client
        // classes come before the one for every request.

        for routes in &mut routing.routes {
            routes.sort_by_key(|route| {
                (
                    std::cmp::Reverse(route.path.len()),
                    route.classes.is_empty(),
                )
            });
        }

        // Section 9.9 (issue 919): a managed server the snapshot leaves
        // out lets go of the requests held for its instances, which are
        // tried as they are rather than waiting out their bound.

        if let Some(previous) = previous {
            for pools in previous.app_pools() {
                if let Some(server) = pools.server()
                    && !carried.contains(server.name())
                {
                    server.release_held();
                }
            }
        }

        Ok(routing)
    }

    /// The class of a request (section 4.14).
    pub fn classify(
        &self,
        client: Peer,
        headers: &HeaderMap,
        ja4: Option<&str>,
        verifier: &Arc<crate::classify::Verifier>,
    ) -> Arc<str> {
        self.classifier.classify(client, headers, ja4, verifier)
    }

    /// The snapshot's version.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The upstreams, for their health gauges.
    pub fn upstreams(&self) -> Vec<Arc<Upstream>> {
        self.upstreams.values().cloned().collect()
    }

    /// The instances of every managed HTTP release (section 9.9), each
    /// as the upstream that stands in for the release's workers.
    pub fn servers(&self) -> Vec<Arc<Upstream>> {
        let mut servers: Vec<Arc<Upstream>> = self
            .app_pools()
            .iter()
            .filter_map(|pools| pools.server().cloned())
            .collect();
        servers.sort_by(|left, right| left.name().cmp(right.name()));
        servers
    }

    /// Section 4.3: what a request no host answers is told when it came
    /// to a loopback listener under a loopback name (`localhost`, a name
    /// under it, or a loopback address) and the applications here each
    /// have an automatic name: their addresses, under the scheme and
    /// port the request used.
    pub fn local_listing(
        &self,
        listener: SocketAddr,
        name: Option<&str>,
        scheme: &str,
        port: Option<u16>,
    ) -> Option<Problem> {
        let name = name?
            .parse::<http::uri::Authority>()
            .ok()?
            .host()
            .trim_end_matches('.')
            .to_ascii_lowercase();

        let loopback = name == "localhost"
            || name.ends_with(".localhost")
            || name
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.to_canonical().is_loopback());

        if self.local_apps.is_empty() || !listener.ip().to_canonical().is_loopback() || !loopback {
            return None;
        }

        let port = port.map(|port| format!(":{port}")).unwrap_or_default();
        let mut problem = Problem::new(
            http::StatusCode::NOT_FOUND,
            "no_application",
            "No application is at this name. Each application here is at its own:",
        );
        problem.links = self
            .local_apps
            .iter()
            .map(|app| (app.clone(), format!("{scheme}://{app}.localhost{port}/")))
            .collect();
        Some(problem)
    }

    /// Whether the edge is a daemon's, which makes the preview paths its
    /// own (section 4.22).
    pub fn takes_previews(&self) -> bool {
        self.previews
    }

    /// A release's preview secret, by its application and release, while
    /// the edge routes to it.
    pub fn preview_secret(&self, app: &str, release: &str) -> Option<String> {
        self.apps
            .get(app)?
            .releases
            .get(release)?
            .preview_secret
            .as_deref()
            .map(str::to_owned)
    }

    /// The managed server or detour named `name`, as `app@release`.
    pub fn server_named(&self, name: &str) -> Option<Arc<Upstream>> {
        self.app_pools()
            .iter()
            .filter_map(|pools| pools.server())
            .find(|server| server.name() == name)
            .cloned()
    }

    /// The error pages and override in force for a request (section
    /// 4.12), most specific first: the route's, the release's (the
    /// application the request was routed to, as `located` names it),
    /// the host's and the node's.
    pub fn errors_for(
        &self,
        name: Option<&str>,
        path: &str,
        class: &str,
        listener: &str,
        located: Option<(&str, &str)>,
    ) -> Chain {
        let mut levels = Vec::with_capacity(4);

        if self.hosts.is_empty() {
            levels.push(Arc::clone(&self.default.errors));
            levels.push(Arc::clone(&self.errors));
            return Chain::new(levels);
        }

        let host = self
            .host_for(name, listener)
            .or_else(|| name.and_then(|name| self.hosts.iter().position(|host| host.name == name)));

        if let Some(index) = host
            && let Some(route) = self.routes[index]
                .iter()
                .find(|route| route.matches(path, class))
        {
            levels.push(Arc::clone(&route.errors));
        }

        if let Some((app, release)) = located
            && let Some(releases) = self.apps.get(app)
            && let Some(pools) = releases.releases.get(release)
        {
            levels.push(Arc::clone(&pools.errors));
        }

        if let Some(index) = host {
            levels.push(Arc::clone(&self.hosts[index].errors));
        }

        levels.push(Arc::clone(&self.errors));
        Chain::new(levels)
    }

    /// Which peers may speak for the client (section 4.7) on the
    /// listener at `local`: the listener's own settings when it has
    /// them, else the node's.
    pub fn trust_on(&self, local: &Address) -> &Trust {
        self.listener_trust.get(local).unwrap_or(&self.trust)
    }

    /// Section 6.13: whether a client may speak HTTP/2 in cleartext on
    /// the listener at `local`.
    pub fn allows_h2c(&self, local: &Address, peer: &Peer) -> bool {
        self.h2c
            .get(local)
            .is_none_or(|networks| networks.contains(peer))
    }

    /// How responses are compressed (section 4.17).
    pub fn compression(&self) -> &crate::compression::Compression {
        &self.compression
    }

    /// The longest request deadline in force (section 4.6): the
    /// longest a release or one of its rules asks, or a route with no
    /// application behind it states, never less than what a request
    /// asking nothing has and never more than the node's cap, which is
    /// how long an edge that stops gives its requests to finish.
    pub fn longest_deadline(&self, node: &crate::Limits) -> std::time::Duration {
        self.routes
            .iter()
            .flatten()
            .filter_map(|route| route.limits.request_deadline)
            .chain(
                self.app_pools()
                    .iter()
                    .flat_map(|pools| pools.deadlines().collect::<Vec<_>>()),
            )
            .fold(node.request_deadline, std::time::Duration::max)
            .min(node.caps.request_deadline)
    }

    /// What the host and the route a client's request names set for it
    /// (sections 4.7 and 4.17), by the host the request named and its
    /// path: the node's alone where no host takes it, and the host's
    /// where no route does.
    pub fn site(&self, name: Option<&str>, path: &str, class: &str, listener: &str) -> Site<'_> {
        let node = Site {
            compression: &self.compression,
            beneath: &self.compression,
            route_compression: None,
            request_headers: [None, None],
            response_headers: [None, None],
        };

        // Most nodes set none of it, so no host or route is looked for.

        if !self.sites_vary {
            return node;
        }

        let Some(index) = self.host_for(name, listener) else {
            return node;
        };

        let host = &self.hosts[index];
        let route = self.routes[index]
            .iter()
            .find(|route| route.matches(path, class));

        Site {
            compression: route
                .and_then(|route| route.compression.as_deref())
                .or(host.compression.as_deref())
                .unwrap_or(&self.compression),
            beneath: host.compression.as_deref().unwrap_or(&self.compression),
            route_compression: route.and_then(|route| route.compression_choice.as_ref()),
            request_headers: [
                host.request_headers.as_deref(),
                route.and_then(|route| route.request_headers.as_deref()),
            ],
            response_headers: [
                host.response_headers.as_deref(),
                route.and_then(|route| route.response_headers.as_deref()),
            ],
        }
    }

    /// The same tables with this compression policy, for a development
    /// run, which has no snapshot to carry it.
    pub fn with_compression(mut self, compression: crate::compression::Compression) -> Self {
        self.compression = compression;
        self
    }

    /// The same tables trusting these proxies, for a development run,
    /// which has no snapshot to carry them.
    pub fn with_trust(mut self, trust: Trust) -> Self {
        self.trust = trust;
        self
    }

    /// Whether any virtual host is declared.
    pub fn has_hosts(&self) -> bool {
        !self.hosts.is_empty()
    }

    /// The default application's default pool, which is what the
    /// dashboard counts.
    pub fn default_pool(&self) -> Arc<LinkPool> {
        self.default.default_pool()
    }

    /// The default application's pools, by group name, the default group
    /// first: what a development run reports when it starts.
    pub fn default_pools(&self) -> Vec<(String, Arc<LinkPool>)> {
        self.default.pools()
    }

    /// Section 7.4: every named release's groups with their pools, for
    /// handing woken groups to the requests waiting for them.
    pub fn group_pools(&self) -> Vec<(crate::wake::Key, Arc<LinkPool>)> {
        self.app_pools()
            .iter()
            .filter(|pools| !pools.labels().0.is_empty())
            .flat_map(|pools| {
                let (app, release) = pools.labels();
                pools
                    .pools()
                    .into_iter()
                    .map(|(group, pool)| ((app.to_owned(), release.to_owned(), group), pool))
            })
            .collect()
    }

    /// The workers of a release's pools, for the routing that replaces
    /// this one to keep (section 5.1); none when the release is not here.
    /// A development run's pools, which have no application table, are
    /// found by their labels.
    pub fn kept(&self, app: &str, release: &str) -> crate::link::Kept {
        self.apps
            .get(app)
            .and_then(|releases| releases.releases.get(release))
            .or_else(|| (self.default.labels() == (app, release)).then_some(&self.default))
            .map_or_else(Default::default, |pools| pools.kept())
    }

    /// Every application's pools once: the named applications, and the
    /// default pools when they are nobody's.
    pub fn app_pools(&self) -> Vec<Arc<AppPools>> {
        let mut pools: Vec<Arc<AppPools>> = self
            .apps
            .values()
            .flat_map(|releases| releases.releases.values().cloned())
            .collect();
        pools.sort_by(|left, right| left.labels().cmp(&right.labels()));

        if !pools.iter().any(|seen| Arc::ptr_eq(seen, &self.default)) {
            pools.insert(0, Arc::clone(&self.default));
        }

        pools
    }

    /// Where a request goes, from the host the client asked for, the
    /// path, the listener it arrived on, whether that was over TLS, and
    /// what the request brings to the release choice. With an `origin`
    /// the request is an internal redirect (section 4.10): internal
    /// routes and mounts open to it, a route of another application only
    /// when it accepts the origin's, and a route back into the origin's
    /// application is pinned to its release.
    pub fn select(
        &self,
        name: Option<&str>,
        path: &str,
        listener: &str,
        tls: bool,
        client: &Client<'_>,
        origin: Option<&Origin>,
    ) -> Decision {
        self.decide(name, path, listener, tls, client, origin, false)
    }

    /// The same for a client's request that a route's rule has
    /// rewritten to `path` (section 4.23): no route's rules are tried
    /// again, and an internal route is open to it, since the operator
    /// sent it there.
    pub fn select_rewritten(
        &self,
        name: Option<&str>,
        path: &str,
        listener: &str,
        tls: bool,
        client: &Client<'_>,
    ) -> Decision {
        self.decide(name, path, listener, tls, client, None, true)
    }

    #[allow(clippy::too_many_arguments)] // each is a distinct fact of the request
    fn decide(
        &self,
        name: Option<&str>,
        path: &str,
        listener: &str,
        tls: bool,
        client: &Client<'_>,
        origin: Option<&Origin>,
        rewritten: bool,
    ) -> Decision {
        if self.no_host {
            return Decision::NoHost;
        }

        if self.hosts.is_empty() {
            // A rollout of the default application chooses among its
            // releases as a route's policy does, and without one a
            // preview still reaches a held release of it.

            let mut cookies = Vec::new();

            let selection = match (&self.default_policy, &self.default_app) {
                (Some((app, policy)), _) => self.selection_for(
                    app,
                    Some(policy),
                    path,
                    Scope { path, route: "/" },
                    client,
                    &mut cookies,
                    origin,
                ),
                (None, Some(app)) => self.selection_for(
                    app,
                    None,
                    path,
                    Scope { path, route: "/" },
                    client,
                    &mut cookies,
                    origin,
                ),
                (None, None) => self.default.select(path, client, origin),
            };

            return match selection {
                Some(mut selection) => {
                    if let Some(outcome) = selection
                        .rewrite
                        .take_if(|outcome| outcome.redirect.is_some())
                    {
                        return Decision::Answer {
                            outcome,
                            level: crate::rewrite::Level::Project,
                            prefix: String::new(),
                        };
                    }

                    Decision::Serve {
                        request_limits: crate::Bounds {
                            asked: selection.limits,
                            app: selection.cap,
                            ..Default::default()
                        },
                        upload: selection.rules.upload.clone(),
                        bodies: selection.rules.bodies,
                        selection,
                        server_name: None,
                        cookies,
                        auth: None,
                        limits: Vec::new(),
                        methods: None,
                        mode: None,
                    }
                }
                None => Decision::InternalOnly,
            };
        }

        // A redirect may name a host by its configured name as well as
        // by one of the names clients use.

        let Some(index) = self.host_for(name, listener).or_else(|| {
            origin.and_then(|_| {
                name.and_then(|name| self.hosts.iter().position(|host| host.name == name))
            })
        }) else {
            return Decision::Misdirected;
        };
        let host = &self.hosts[index];

        // ADR 0033: a worker group may be for the host by its configured
        // name as well as by the name the request carries. Issue 1281:
        // and by the name of the declared host an automatic host is
        // like.

        let client = &Client {
            virtual_host: Some(&host.name),
            like: host.like.as_deref(),
            ..*client
        };

        // Section 4.3: a client's own request is redirected to HTTPS
        // when the host insists on it, and to the canonical name when
        // the host redirects its other names there, in one redirect.

        if origin.is_none() {
            let https = host.https_redirect && !tls;
            let canonical = host
                .canonical
                .as_ref()
                .filter(|canonical| name.map(normalize).as_deref() != Some(canonical.as_str()))
                .cloned();

            if https || canonical.is_some() {
                // One redirect may do both, and is permanent only when
                // each part it does is (issue 1239).

                let permanent = (!https || host.https_permanent)
                    && (canonical.is_none() || host.canonical_permanent);

                return Decision::Redirect {
                    https,
                    canonical,
                    permanent,
                };
            }

            // Section 4.12: a host in maintenance answers 503 for every
            // route it has, whatever serves it, except for what its
            // exemptions let through.

            if let Some(maintenance) = &host.maintenance
                && !maintenance.exempts(path, &client.peer, client.headers)
            {
                return Decision::Maintenance {
                    retry_after: maintenance.retry_after,
                };
            }
        }

        let Some(route) = self.routes[index]
            .iter()
            .find(|route| route.matches(path, client.client_class))
        else {
            return Decision::NoRoute;
        };

        match origin {
            None if route.internal && !rewritten => return Decision::InternalOnly,
            Some(origin) if !origin.privileged && !route.accepts(&origin.app) => {
                return Decision::NotAccepted {
                    app: origin.app.clone(),
                };
            }
            _ => {}
        }

        // Section 4.23: the route's rules are tried once, against the
        // path the client sent.

        if origin.is_none()
            && !rewritten
            && let Some(outcome) = route.rewrite.apply(path)
        {
            return if outcome.redirect.is_some() {
                Decision::Answer {
                    outcome,
                    level: crate::rewrite::Level::Route,
                    prefix: String::new(),
                }
            } else {
                Decision::Rewrite { outcome }
            };
        }

        let mut cookies = Vec::new();

        // Section 4.5: the release's mounts and groups are matched against
        // what is left of the path once the route's stripped part is off.

        let rest = mount_path_of(path, &route.strip);

        if let Some(static_route) = &route.static_route {
            let fallback = if let Some(upstream) = &route.fallback_upstream {
                Some(upstream_selection(upstream))
            } else if route.fallback_app.is_empty() {
                None
            } else {
                self.selection_for(
                    &route.fallback_app,
                    route.traffic.as_ref(),
                    rest,
                    Scope {
                        path,
                        route: &route.path,
                    },
                    client,
                    &mut cookies,
                    origin,
                )
            }
            .map(|selection| route.stripping(selection));

            // Section 4.6: a fallback application asks, and the route
            // caps it; a directory alone has the route's own values.

            let request_limits = match &fallback {
                Some(selection) => crate::Bounds {
                    asked: selection.limits,
                    route: route.limits,
                    app: selection.cap,
                    host: host.limits,
                },
                None => crate::Bounds {
                    asked: route.limits,
                    host: host.limits,
                    ..Default::default()
                },
            };

            return Decision::Static {
                route: Arc::clone(static_route),
                prefix: route.path.clone(),
                fallback,
                server_name: Some(if host.server_name.is_empty() {
                    name.map(|name| normalize(name).into_owned())
                        .unwrap_or_default()
                } else {
                    host.server_name.clone()
                }),
                cookies,
                auth: route.auth.clone(),
                request_limits,
                limits: host
                    .rate_limits
                    .iter()
                    .chain(&route.rate_limits)
                    .cloned()
                    .collect(),
            };
        }

        let selection = match &route.upstream {
            Some(upstream) => upstream_selection(upstream),
            None => {
                let Some(selection) = self.selection_for(
                    &route.app,
                    route.traffic.as_ref(),
                    rest,
                    Scope {
                        path,
                        route: &route.path,
                    },
                    client,
                    &mut cookies,
                    origin,
                ) else {
                    return Decision::InternalOnly;
                };
                selection
            }
        };

        let mut selection = route.stripping(selection);

        // Section 4.23: a rule of the release that redirects is the
        // answer, to a path under the application's mount point.

        if let Some(outcome) = selection
            .rewrite
            .take_if(|outcome| outcome.redirect.is_some())
        {
            return Decision::Answer {
                outcome,
                level: crate::rewrite::Level::Project,
                prefix: route.strip.clone(),
            };
        }

        // SERVER_NAME is the name the request matched with, or the
        // canonical name when the host says so (section 4.3).

        let server_name = if host.server_name.is_empty() {
            name.map(|name| normalize(name).into_owned())
        } else {
            Some(host.server_name.clone())
        };

        // Section 4.11: the route's upload keys in place of the release's
        // rule's, whole.

        let upload = route
            .upload
            .clone()
            .or_else(|| selection.rules.upload.clone());
        let bodies = route.bodies.or(selection.rules.bodies);

        // Section 4.6: an application asks and the route's limits cap
        // it; nothing behind an upstream can ask, so there the route's
        // limits are the values.

        let request_limits = if route.upstream.is_some() {
            crate::Bounds {
                asked: route.limits,
                host: host.limits,
                ..Default::default()
            }
        } else {
            crate::Bounds {
                asked: selection.limits,
                route: route.limits,
                app: selection.cap,
                host: host.limits,
            }
        };

        Decision::Serve {
            server_name,
            cookies,
            auth: route.auth.clone(),
            upload,
            bodies,
            request_limits,
            selection,
            limits: host
                .rate_limits
                .iter()
                .chain(&route.rate_limits)
                .cloned()
                .collect(),
            methods: route.methods.clone(),
            mode: route.mode.clone(),
        }
    }

    /// The workers of an application for a sub-request the edge makes
    /// for itself (section 4.16): the application's serving release, or
    /// the one a preview or sticky cookie picks, and within it the mount
    /// for the path, internal ones included, since the operator named
    /// the path. None when the application has no mount for it.
    pub fn select_app(&self, app: &str, path: &str, client: &Client<'_>) -> Option<Selection> {
        let origin = Origin {
            app: String::new(),
            release: String::new(),
            privileged: true,
        };

        if self.hosts.is_empty() {
            return self.default.select(path, client, Some(&origin));
        }

        let mut cookies = Vec::new();
        self.selection_for(
            app,
            None,
            path,
            Scope { path, route: "/" },
            client,
            &mut cookies,
            Some(&origin),
        )
    }

    /// An upstream for a sub-request the edge makes for itself (section
    /// 4.16), by name.
    pub fn select_upstream(&self, name: &str) -> Option<Selection> {
        self.upstreams.get(name).map(upstream_selection)
    }

    /// The workers of an application for a request: the release the
    /// route's policy and the request choose, or the origin's own release
    /// for a redirect back into its application (section 4.10), and
    /// within it the group and mount for the path. An application the
    /// snapshot does not name has no workers, and the request fails as
    /// unavailable. None when the path's mount is internal and the
    /// request may not reach it.
    #[allow(clippy::too_many_arguments)] // each is a distinct fact of the request
    fn selection_for(
        &self,
        app: &str,
        policy: Option<&Policy>,
        path: &str,
        scope: Scope<'_>,
        client: &Client<'_>,
        cookies: &mut Vec<String>,
        origin: Option<&Origin>,
    ) -> Option<Selection> {
        match self.apps.get(app) {
            Some(releases) => {
                let pinned = origin
                    .filter(|origin| origin.app == app)
                    .and_then(|origin| releases.releases.get(&origin.release));

                match pinned {
                    Some(pools) => pools.select(path, client, origin),
                    None => {
                        let chosen = choose(
                            releases,
                            policy,
                            client,
                            cookies,
                            &self.upstreams,
                            &self.preview_values,
                        );

                        // Section 4.23: a detour's paths are matched
                        // against the path as the serving release's
                        // rules rewrite it, since which release serves
                        // is what is being decided.

                        let rewritten = origin
                            .is_none()
                            .then(|| releases.serving.rewritten(path))
                            .flatten()
                            .filter(|outcome| outcome.redirect.is_none())
                            .map(|outcome| {
                                let stripped = scope.path.strip_suffix(path).unwrap_or(scope.path);
                                format!("{stripped}{}", outcome.location)
                            });

                        let scope = Scope {
                            path: rewritten.as_deref().unwrap_or(scope.path),
                            route: scope.route,
                        };
                        let (chosen, scoped_out) =
                            within_scope(chosen, releases, policy, scope, client);

                        chosen.select(path, client, origin).map(|mut selection| {
                            selection.scoped_out = scoped_out;
                            selection
                        })
                    }
                }
            }
            None => Some(Selection {
                pool: Arc::new(LinkPool::empty()),
                app: app.to_owned(),
                release: String::new(),
                group: DEFAULT_GROUP.to_owned(),
                mount: String::new(),
                script_name: String::new(),
                redirects: RedirectFlags::default(),
                sendfile: Arc::default(),
                maintenance: None,
                client_class: None,
                upstream: None,
                grpc_web: Arc::default(),
                static_path: None,
                limits: crate::RequestLimits::default(),
                cap: crate::RequestLimits::default(),
                rules: crate::rules::Applied::default(),
                detour: None,
                stripped: String::new(),
                route: Arc::default(),
                scoped_out: false,
                previewed: false,
                rewrite: None,
            }),
        }
    }

    /// The configured name of the virtual host a request's host selects
    /// on a listener, as a redirect may name it too; none without one.
    pub fn host_name(&self, name: Option<&str>, listener: &str) -> Option<Arc<str>> {
        self.host_named(name, listener)
            .map(|host| Arc::clone(&host.label))
    }

    /// The names a list of hosts may give a request by beside its virtual
    /// host's own (ADR 0033): the one it carried, and that of the
    /// declared host an automatic host is like.
    pub fn names_of(&self, name: Option<&str>, listener: &str) -> [Option<String>; 2] {
        [
            name.map(|name| normalize(name).into_owned()),
            self.host_named(name, listener)
                .and_then(|host| host.like.clone()),
        ]
    }

    /// The virtual host that takes a request that carried `name`.
    fn host_named(&self, name: Option<&str>, listener: &str) -> Option<&Host> {
        if self.hosts.is_empty() {
            return None;
        }

        self.host_for(name, listener)
            .or_else(|| name.and_then(|name| self.hosts.iter().position(|host| host.name == name)))
            .map(|index| &self.hosts[index])
    }

    /// The host a name selects on a listener: exact, wildcard, default.
    fn host_for(&self, host: Option<&str>, listener: &str) -> Option<usize> {
        let answers = |index: &usize| {
            let host = &self.hosts[*index];
            host.listeners.is_empty() || host.listeners.iter().any(|address| address == listener)
        };
        let name = host.map(normalize);

        if let Some(name) = &name {
            if let Some(index) = self.exact.get(name.as_ref()).filter(|index| answers(index)) {
                return Some(*index);
            }

            for (suffix, index) in &self.wildcards {
                if wildcard_matches(suffix, name) && answers(index) {
                    return Some(*index);
                }
            }
        }

        self.default_host.filter(answers)
    }
}

fn paths(sockets: &[String]) -> Vec<std::path::PathBuf> {
    sockets.iter().map(std::path::PathBuf::from).collect()
}

/// A release's own directories of files, from its snapshot entry.
fn static_paths_of(app: &pb::AppWorkers) -> anyhow::Result<Vec<StaticPath>> {
    app.static_dirs
        .iter()
        .map(|entry| {
            Ok(StaticPath {
                prefix: group_prefix(&entry.path),
                route: Arc::new(
                    crate::static_files::StaticRoute::from_static_dir(entry).map_err(|error| {
                        anyhow::anyhow!(
                            "{}@{}: static {}: {error}",
                            app.app,
                            app.release,
                            entry.path
                        )
                    })?,
                ),
            })
        })
        .collect()
}

fn mounts_of(app: &pb::AppWorkers) -> Vec<MountPath> {
    app.mounts
        .iter()
        .map(|mount| MountPath {
            name: mount.name.clone(),
            path: mount.path.clone(),
            internal: mount.internal,
            accept_redirects_from: mount.accept_redirects_from.clone(),
            accel_redirect: mount.accel_redirect,
            cgi_local_redirect: mount.cgi_local_redirect,
        })
        .collect()
}

fn groups_of(app: &pb::AppWorkers) -> Vec<GroupSockets> {
    app.groups
        .iter()
        .map(|group| GroupSockets {
            name: group.name.clone(),
            paths: group.paths.clone(),
            client_classes: group.client_classes.clone(),
            hosts: group.hosts.clone(),
            methods: group.methods.clone(),
            sockets: paths(&group.sockets),
            queue_timeout: crate::RequestLimits::from_message(group.limits.as_ref()).queue_timeout,
            max_queued_requests: usize::try_from(group.max_queued_requests).unwrap_or(usize::MAX),
        })
        .collect()
}

/// A host name as the tables hold it: lower case, no port, no trailing
/// dot. Clients send names that way already, so that few are copied.
pub fn normalize(host: &str) -> Cow<'_, str> {
    let name = host_only(host).trim_end_matches('.');

    if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(name)
    }
}

/// The host part of a Host header: the port is removed, brackets around
/// an IPv6 address are kept.
pub(crate) fn host_only(host: &str) -> &str {
    let host = host.trim();

    if host.starts_with('[') {
        return match host.find(']') {
            Some(end) => &host[..=end],
            None => host,
        };
    }

    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => {
            name
        }
        _ => host,
    }
}

/// Whether `*.suffix` matches a name: one label before the suffix.
pub(crate) fn wildcard_matches(suffix: &str, name: &str) -> bool {
    match name.strip_suffix(suffix) {
        Some(label) => !label.is_empty() && !label.contains('.'),
        None => false,
    }
}

/// Whether a route's path prefix covers a request path, on a segment
/// boundary: /api covers /api and /api/users but not /apiary.
pub(crate) fn prefix_matches(prefix: &str, path: &str) -> bool {
    if prefix == "/" || prefix == path {
        return true;
    }

    let prefix = prefix.trim_end_matches('/');

    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> pb::Snapshot {
        pb::Snapshot {
            request_filters: Vec::new(),
            version: 7,
            h2c: vec![pb::H2cPolicy {
                listener: "0.0.0.0:8080".to_owned(),
                allowed: vec!["10.0.0.0/8".to_owned(), "loopback".to_owned()],
            }],
            client_classes: Vec::new(),
            rate_limits: Vec::new(),
            default_traffic: None,
            compression: None,
            limits: None,
            access_log: None,
            listener_limits: Vec::new(),
            listener_proxies: Vec::new(),
            worker_sockets: Vec::new(),
            no_host: false,
            local_apps: Vec::new(),
            listener_certificates: Vec::new(),
            previews: false,
            default_app: String::new(),
            default_release: String::new(),
            hosts: vec![
                pb::Host {
                    name: "shop".to_owned(),
                    names: vec![
                        "Shop.example.com.".to_owned(),
                        "*.shop.example.com".to_owned(),
                    ],
                    https_redirect: true,
                    canonical: "shop.example.com".to_owned(),
                    use_canonical_name: true,
                    ..Default::default()
                },
                pb::Host {
                    name: "any".to_owned(),
                    names: vec!["*.example.com".to_owned()],
                    listeners: vec!["127.0.0.1:8080".to_owned()],
                    default: true,
                    ..Default::default()
                },
            ],
            routes: vec![
                pb::Route {
                    host: "shop".to_owned(),
                    path: "/".to_owned(),
                    app: "shop".to_owned(),
                    ..Default::default()
                },
                pb::Route {
                    host: "shop".to_owned(),
                    path: "/api".to_owned(),
                    app: "api".to_owned(),
                    ..Default::default()
                },
                pb::Route {
                    host: "any".to_owned(),
                    path: "/".to_owned(),
                    app: "shop".to_owned(),
                    ..Default::default()
                },
            ],
            apps: Vec::new(),
            proxy: None,
            error_pages: Vec::new(),
            error_override: None,
            upstreams: Vec::new(),
        }
    }

    fn routing() -> Routing {
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot(), None))
            .unwrap()
    }

    #[test]
    fn a_route_strips_a_leading_part_and_mounts_match_the_rest() {
        let mut snapshot = snapshot();
        snapshot.routes = vec![
            pb::Route {
                host: "shop".to_owned(),
                path: "/sub/path/api".to_owned(),
                app: "shop".to_owned(),
                strip_prefix: "/sub/path".to_owned(),
                ..Default::default()
            },
            pb::Route {
                host: "shop".to_owned(),
                path: "/whole/".to_owned(),
                app: "shop".to_owned(),
                strip_prefix: "/whole".to_owned(),
                ..Default::default()
            },
            pb::Route {
                host: "shop".to_owned(),
                path: "/legacy/v1".to_owned(),
                upstream: "legacy".to_owned(),
                strip_prefix: "/legacy".to_owned(),
                ..Default::default()
            },
            pb::Route {
                host: "shop".to_owned(),
                path: "/".to_owned(),
                app: "shop".to_owned(),
                ..Default::default()
            },
        ];
        snapshot.upstreams.push(pb::Upstream {
            name: "legacy".to_owned(),
            addresses: vec!["127.0.0.1:9000".to_owned()],
            ..Default::default()
        });
        snapshot.apps.push(pb::AppWorkers {
            app: "shop".to_owned(),
            release: "r1".to_owned(),
            serving: true,
            mounts: vec![pb::Mount {
                name: "api".to_owned(),
                path: "/api".to_owned(),
                ..Default::default()
            }],
            rewrite: vec![pb::RewriteRule {
                from: "/old/{rest...}".to_owned(),
                to: "/new/{rest...}".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        });
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let headers = HeaderMap::new();
        let served = |path: &str| match routing.select(
            Some("shop.example.com"),
            path,
            "127.0.0.1:8080",
            true,
            &client(&headers, &ids),
            None,
        ) {
            Decision::Serve { selection, .. } => {
                (selection.stripped, selection.mount, selection.script_name)
            }
            _ => panic!("{path} not served"),
        };
        let owned = |stripped: &str, mount: &str, script: &str| {
            (stripped.to_owned(), mount.to_owned(), script.to_owned())
        };

        // The mount is matched against what is left once the route's
        // part is off, so a mount's path is relative to it.

        assert_eq!(
            served("/sub/path/api/users"),
            owned("/sub/path", "api", "/api")
        );
        assert_eq!(served("/sub/path/api"), owned("/sub/path", "api", "/api"));

        // A route with a trailing slash strips the same, and the part
        // itself leaves nothing; a route that strips nothing is as before.

        assert_eq!(served("/whole/x"), owned("/whole", "", ""));
        assert_eq!(served("/api/x"), owned("", "api", "/api"));
        assert_eq!(served("/wholesale"), owned("", "", ""));

        // An upstream's route strips the same.

        assert_eq!(served("/legacy/v1/orders").0, "/legacy");

        // What the release sees, which its own rules and the filters of
        // its requests compare, is after the strip and its rewrites.

        let seen = |path: &str| match routing.select(
            Some("shop.example.com"),
            path,
            "127.0.0.1:8080",
            true,
            &client(&headers, &ids),
            None,
        ) {
            Decision::Serve { selection, .. } => selection.path_seen(path).to_owned(),
            _ => panic!("{path} not served"),
        };

        assert_eq!(seen("/sub/path/api/users"), "/api/users");
        assert_eq!(seen("/whole/"), "/");
        assert_eq!(seen("/api/x"), "/api/x");
        assert_eq!(seen("/whole/old/x"), "/new/x");

        // The split is after the part's segments: what is left keeps the
        // client's spelling, dot segments and encoded slashes included.

        assert_eq!(after_strip("/sub/path/x", "/sub/path"), "/x");
        assert_eq!(after_strip("/sub/path", "/sub/path"), "");
        assert_eq!(after_strip("/sub/path/", "/sub/path"), "/");
        assert_eq!(after_strip("/sub/path/..%2Fx", "/sub/path"), "/..%2Fx");
        assert_eq!(after_strip("/sub/pathway", "/sub/path"), "/sub/pathway");
        assert_eq!(after_strip("/x", ""), "/x");
    }

    #[test]
    fn a_listener_may_keep_cleartext_http2_to_some_clients() {
        let routing = routing();
        let limited: Address = "0.0.0.0:8080".parse().unwrap();
        let open: Address = "0.0.0.0:8081".parse().unwrap();
        let socket: Address = "unix:/run/muru/l/http.sock".parse().unwrap();
        let peer = |text: &str| Peer::Tcp(text.parse().unwrap());
        let inside = peer("10.1.2.3:50000");
        let outside = peer("203.0.113.9:50000");
        assert!(routing.allows_h2c(&limited, &inside));
        assert!(routing.allows_h2c(&limited, &peer("127.0.0.1:1")));
        assert!(!routing.allows_h2c(&limited, &outside));
        assert!(routing.allows_h2c(&open, &outside));

        // A Unix socket's peer is no loopback client, and a listener
        // that says nothing lets every peer.

        assert!(!routing.allows_h2c(&limited, &Peer::Unix));
        assert!(routing.allows_h2c(&socket, &Peer::Unix));
    }

    #[test]
    fn a_maintenance_window_exempts_a_unix_sockets_peer_by_unix_alone() {
        // Issue 1337: the untrusted peer of a Unix socket listener is no
        // loopback client to `exempt_addresses`.

        let window = |addresses: &[&str]| {
            Maintenance::from_message(&pb::Maintenance {
                on: true,
                exempt_addresses: addresses.iter().map(|entry| (*entry).to_owned()).collect(),
                ..Default::default()
            })
        };
        let headers = HeaderMap::new();
        let loopback = Peer::Tcp("127.0.0.1:0".parse().unwrap());

        let addressed = window(&["127.0.0.1", "127.0.0.0/8", "loopback", "0.0.0.0/0"])
            .unwrap()
            .unwrap();
        assert!(addressed.exempts("/", &loopback, &headers));
        assert!(!addressed.exempts("/", &Peer::Unix, &headers));

        let socket = window(&["unix"]).unwrap().unwrap();
        assert!(socket.exempts("/", &Peer::Unix, &headers));
        assert!(!socket.exempts("/", &loopback, &headers));

        let error = window(&["unix:/run/app.sock"]).unwrap_err();
        assert!(
            error.starts_with("maintenance: exempt_addresses: "),
            "{error}"
        );
        assert!(error.contains("write \"unix\", with no colon"), "{error}");
    }

    /// A request with these headers, from a fixed client.
    fn client<'a>(headers: &'a HeaderMap, ids: &'a crate::errors::RequestIds) -> Client<'a> {
        Client {
            headers,
            peer: Peer::Tcp("10.0.0.1:0".parse().unwrap()),
            secure: false,
            ids,
            client_class: "default",
            host: None,
            virtual_host: None,
            like: None,
            method: "GET",
            ja4: None,
            verifier: None,
        }
    }

    /// Select with no headers of note.
    fn select(
        routing: &Routing,
        name: Option<&str>,
        path: &str,
        listener: &str,
        tls: bool,
    ) -> Decision {
        let headers = HeaderMap::new();
        let ids = crate::errors::RequestIds::new();
        routing.select(name, path, listener, tls, &client(&headers, &ids), None)
    }

    fn serves(decision: Decision) -> Option<String> {
        match decision {
            Decision::Serve { server_name, .. } => server_name,
            Decision::Redirect { .. } => Some("redirect".to_owned()),
            Decision::Rewrite { .. } => Some("rewrite".to_owned()),
            Decision::Answer { .. } => Some("rule redirect".to_owned()),
            Decision::Maintenance { .. } => Some("maintenance".to_owned()),
            Decision::Misdirected | Decision::NoHost => Some("421".to_owned()),
            Decision::NoRoute => Some("404".to_owned()),
            Decision::InternalOnly => Some("internal".to_owned()),
            Decision::NotAccepted { .. } => Some("not accepted".to_owned()),
            Decision::Static { server_name, .. } => server_name,
        }
    }

    #[test]
    fn names_select_hosts_in_the_order_of_section_4_3() {
        let routing = routing();
        let plain = "127.0.0.1:8080";

        assert_eq!(
            serves(select(
                &routing,
                Some("shop.example.com:8443"),
                "/",
                plain,
                true
            )),
            Some("shop.example.com".to_owned()),
            "exact, case and port aside, with the canonical name"
        );
        assert_eq!(
            serves(select(
                &routing,
                Some("eu.shop.example.com"),
                "/",
                plain,
                true
            )),
            Some("shop.example.com".to_owned()),
            "the longest wildcard suffix wins"
        );
        assert_eq!(
            serves(select(
                &routing,
                Some("Blog.example.com"),
                "/",
                plain,
                false
            )),
            Some("blog.example.com".to_owned()),
            "a wildcard match gives the name asked for"
        );
        assert_eq!(
            serves(select(&routing, Some("a.b.example.com"), "/", plain, false)),
            Some("a.b.example.com".to_owned()),
            "two labels do not match a single-label wildcard, so the default host answers"
        );
        assert_eq!(
            serves(select(
                &routing,
                Some("a.b.example.com"),
                "/",
                "127.0.0.1:8443",
                true
            )),
            Some("421".to_owned()),
            "the default host answers only on its listener"
        );
        assert_eq!(
            serves(select(&routing, None, "/", plain, false)),
            None,
            "no host header falls to the default host"
        );
    }

    #[test]
    fn a_hosts_limits_and_canonical_name_reach_its_routes() {
        let mut snapshot = snapshot();
        snapshot.hosts[1].limits = Some(pb::RequestLimits {
            max_body_size: 1024,
            request_deadline_ms: 30_000,
            ..Default::default()
        });
        snapshot.hosts[1].canonical = "WWW.example.com".to_owned();
        snapshot.hosts[1].canonical_redirect = true;
        snapshot.routes[2].limits = Some(pb::RequestLimits {
            max_body_size: 4096,
            queue_timeout_ms: 2000,
            ..Default::default()
        });
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let plain = "127.0.0.1:8080";

        // The route's and the host's limits are caps on what the
        // application asks, the route's the more specific, and what is
        // not asked is the built-in default under them.

        let bounds = select(&routing, Some("www.example.com"), "/", plain, false).request_limits();
        assert_eq!(bounds.route.max_body_size, Some(4096));
        assert_eq!(bounds.host.max_body_size, Some(1024));
        assert!(bounds.asked.is_empty());
        let node = crate::Limits::default();
        let in_force = bounds.resolve(&node);
        assert_eq!(in_force.max_body_size, 4096);
        assert_eq!(in_force.capped.max_body_size, Some(crate::CapLevel::Route));
        assert_eq!(
            in_force.request_deadline,
            std::time::Duration::from_secs(30)
        );
        assert_eq!(
            in_force.capped.request_deadline,
            Some(crate::CapLevel::Host)
        );
        assert_eq!(in_force.queue_timeout, std::time::Duration::from_secs(2));
        assert_eq!(in_force.body_idle_timeout, node.body_idle_timeout);
        assert_eq!(in_force.max_headers, node.max_headers);
        assert!(
            select(&routing, None, "/missing", "127.0.0.1:9", false)
                .request_limits()
                .is_empty()
        );

        // Another of the host's names is redirected to the canonical one;
        // a host that only insists on HTTPS redirects to nothing else.

        match select(&routing, Some("blog.example.com:8080"), "/", plain, false) {
            Decision::Redirect {
                https, canonical, ..
            } => {
                assert!(!https);
                assert_eq!(canonical.as_deref(), Some("www.example.com"));
            }
            _ => panic!("not redirected"),
        }

        match select(&routing, Some("shop.example.com"), "/", plain, false) {
            Decision::Redirect {
                https, canonical, ..
            } => {
                assert!(https);
                assert_eq!(canonical, None);
            }
            _ => panic!("not redirected"),
        }

        // One redirect that does both is permanent only when both are
        // (issue 1239).

        for (https, canonical, expected) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            let mut snapshot = snapshot.clone();
            snapshot.hosts[1].https_redirect = true;
            snapshot.hosts[1].https_redirect_permanent = https;
            snapshot.hosts[1].canonical_redirect_permanent = canonical;
            let routing = tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(Routing::from_snapshot(&snapshot, None))
                .unwrap();

            match select(&routing, Some("blog.example.com:8080"), "/", plain, false) {
                Decision::Redirect { permanent, .. } => {
                    assert_eq!(permanent, expected, "{https} {canonical}");
                }
                _ => panic!("not redirected"),
            }
        }

        // An edge that stops waits for the longest deadline a request
        // may have: what one asking nothing has, since no release here
        // asks for more.

        let second = std::time::Duration::from_secs(1);
        assert_eq!(routing.longest_deadline(&node), 60 * second);

        // A request's host is known by its configured name.

        assert_eq!(
            routing
                .host_name(Some("blog.example.com"), plain)
                .as_deref(),
            Some("any")
        );
        assert_eq!(
            routing.host_name(Some("other.test"), "127.0.0.1:8443"),
            None
        );
    }

    #[test]
    fn redirects_and_routes() {
        let routing = routing();
        let plain = "127.0.0.1:8080";

        assert_eq!(
            serves(select(
                &routing,
                Some("shop.example.com"),
                "/",
                plain,
                false
            )),
            Some("redirect".to_owned())
        );

        match select(
            &routing,
            Some("shop.example.com"),
            "/api/users",
            plain,
            true,
        ) {
            Decision::Serve { selection, .. } => {
                assert!(selection.pool.is_empty(), "the api app has no workers");
            }
            _ => panic!("not served"),
        }

        assert!(prefix_matches("/api", "/api"));
        assert!(prefix_matches("/api", "/api/users"));
        assert!(!prefix_matches("/api", "/apiary"));
        assert!(prefix_matches("/api/", "/api/users"));
        assert!(prefix_matches("/", "/anything"));
    }

    /// A snapshot whose shop application has two releases, r1 serving
    /// and r2 with a share of the root route, sticky and keyed by the
    /// anonymous cookie.
    fn split_snapshot(sticky: bool, hash_key: &str) -> pb::Snapshot {
        let mut snapshot = snapshot();
        snapshot.apps = vec![
            pb::AppWorkers {
                app: "shop".to_owned(),
                release: "r1".to_owned(),
                serving: true,
                preview_secret: "aa11".to_owned(),
                ..Default::default()
            },
            pb::AppWorkers {
                app: "shop".to_owned(),
                release: "r2".to_owned(),
                preview_secret: "bb22".to_owned(),
                ..Default::default()
            },
        ];
        snapshot.routes[0].traffic = Some(pb::Traffic {
            shares: vec![pb::Share {
                release: "r2".to_owned(),
                weight: 2500,
                upstream: String::new(),
            }],
            hash_key: hash_key.to_owned(),
            salt: "shop /".to_owned(),
            sticky,
            sticky_grace_s: 600,
            classes: Default::default(),
        });
        snapshot
    }

    fn release_of(decision: Decision) -> (String, Vec<String>) {
        match decision {
            Decision::Serve {
                selection, cookies, ..
            } => (selection.release, cookies),
            _ => panic!("not served"),
        }
    }

    #[test]
    fn buckets_are_laid_out_from_the_top_and_are_stable() {
        let policy = Policy::from_message(&pb::Traffic {
            shares: vec![
                pb::Share {
                    release: "r3".to_owned(),
                    weight: 1000,
                    upstream: String::new(),
                },
                pb::Share {
                    release: "r2".to_owned(),
                    weight: 2500,
                    upstream: String::new(),
                },
            ],
            ..Default::default()
        })
        .unwrap();
        let share_for = |bucket: u32| policy.share_for(bucket).map(Target::name);
        assert_eq!(share_for(9999), Some("r3"));
        assert_eq!(share_for(9000), Some("r3"));
        assert_eq!(share_for(8999), Some("r2"));
        assert_eq!(share_for(6500), Some("r2"));
        assert_eq!(share_for(6499), None, "the rest is the serving release's");
        assert_eq!(
            Policy::bucket("shop /", "user-42"),
            Policy::bucket("shop /", "user-42"),
            "the same key lands in the same bucket"
        );
        assert_ne!(
            Policy::bucket("shop /", "user-42"),
            Policy::bucket("shop /api", "user-42"),
            "the salt moves it"
        );
        assert!(
            Policy::from_message(&pb::Traffic {
                shares: vec![pb::Share {
                    release: "r2".to_owned(),
                    weight: 10_001,
                    upstream: String::new(),
                }],
                ..Default::default()
            })
            .is_err(),
            "shares beyond the whole are refused"
        );
        assert!(
            Policy::from_message(&pb::Traffic {
                hash_key: "header:".to_owned(),
                ..Default::default()
            })
            .is_err()
        );
    }

    #[test]
    fn the_policy_spreads_clients_and_issues_an_id_cookie() {
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&split_snapshot(false, ""), None))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let mut seen = std::collections::HashSet::new();

        for n in 0..200 {
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::COOKIE,
                format!("{ID_COOKIE}=client-{n}").parse().unwrap(),
            );
            let (release, cookies) = release_of(routing.select(
                Some("shop.example.com"),
                "/",
                "127.0.0.1:8080",
                true,
                &client(&headers, &ids),
                None,
            ));
            assert!(cookies.is_empty(), "a client with an id gets no cookie");
            seen.insert(release);
        }

        assert_eq!(seen.len(), 2, "both releases take clients: {seen:?}");

        let headers = HeaderMap::new();
        let (_, cookies) = release_of(routing.select(
            Some("shop.example.com"),
            "/",
            "127.0.0.1:8080",
            true,
            &client(&headers, &ids),
            None,
        ));
        assert_eq!(cookies.len(), 1);
        assert!(
            cookies[0].starts_with(&format!("{ID_COOKIE}=")) && cookies[0].contains("HttpOnly"),
            "{cookies:?}"
        );
    }

    #[test]
    fn several_applications_with_no_host_are_answered_421() {
        let mut no_host = snapshot();
        no_host.no_host = true;
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&no_host, None))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let headers = HeaderMap::new();

        assert!(matches!(
            routing.select(
                Some("shop.test"),
                "/",
                "127.0.0.1:8080",
                false,
                &client(&headers, &ids),
                None
            ),
            Decision::NoHost
        ));
    }

    #[test]
    fn a_detour_is_previewed_only_with_its_secret_and_a_stale_cookie_is_let_go() {
        let mut snapshot = split_snapshot(true, "header:x-user");
        snapshot.previews = true;
        snapshot.apps.push(pb::AppWorkers {
            app: "shop".to_owned(),
            release: "dev-7f3a".to_owned(),
            preview_secret: "0f1e".to_owned(),
            server: Some(pb::Upstream {
                name: "shop@dev-7f3a".to_owned(),
                addresses: vec!["unix:/run/user/1000/muru/run-1/detour.sock".to_owned()],
                detour: true,
                ..Default::default()
            }),
            ..Default::default()
        });
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let chosen = |headers: &HeaderMap| {
            release_of(routing.select(
                Some("shop.example.com"),
                "/",
                "127.0.0.1:8080",
                true,
                &client(headers, &ids),
                None,
            ))
        };
        let header = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(PREVIEW_HEADER, value.parse().unwrap());
            headers
        };
        let cookie = |value: String| {
            let mut headers = HeaderMap::new();
            headers.insert(http::header::COOKIE, value.parse().unwrap());
            headers
        };

        assert!(routing.takes_previews());
        assert_eq!(
            routing.preview_secret("shop", "dev-7f3a").as_deref(),
            Some("0f1e")
        );
        assert_eq!(chosen(&header("dev-7f3a.0f1e")).0, "dev-7f3a");
        assert_ne!(chosen(&header("dev-7f3a")).0, "dev-7f3a", "a bare name");
        assert_ne!(
            chosen(&header("dev-7f3a.0f1f")).0,
            "dev-7f3a",
            "a wrong secret"
        );
        assert_eq!(chosen(&header("r2.bb22")).0, "r2", "any release so");

        let (release, cookies) = chosen(&cookie(format!("{PREVIEW_COOKIE}=dev-7f3a.0f1e")));
        assert_eq!(release, "dev-7f3a");
        assert!(cookies.iter().all(|cookie| !cookie.contains("Max-Age=0")));

        let (release, cookies) = chosen(&cookie(format!("{PREVIEW_COOKIE}=dev-0000.abcd")));
        assert_ne!(release, "dev-0000");
        assert!(
            cookies
                .iter()
                .any(|cookie| cookie.starts_with("muru_preview=; ") && cookie.contains("Max-Age=0")),
            "{cookies:?}"
        );

        // A sticky cookie cannot reach a detour the policy gives nothing.

        let (release, _) = chosen(&cookie(format!("{STICKY_COOKIE}=dev-7f3a")));
        assert_ne!(release, "dev-7f3a");

        let decision = routing.select(
            Some("shop.example.com"),
            "/",
            "127.0.0.1:8080",
            true,
            &client(&header("dev-7f3a.0f1e"), &ids),
            None,
        );
        let Decision::Serve { selection, .. } = decision else {
            panic!("not served");
        };
        assert!(!preview_ignored(&header("dev-7f3a.0f1e"), &selection));

        // The run is told the request carries its preview; one a traffic
        // choice sends it carries none, and a release that is no detour
        // tells nothing.

        assert_eq!(
            selection.detour,
            Some(crate::detour::Via {
                previewed: true,
                base: String::new(),
            })
        );
        let detour = &routing.apps["shop"].releases["dev-7f3a"];
        let unpreviewed = HeaderMap::new();
        let sent = detour
            .select("/", &client(&unpreviewed, &ids), None)
            .unwrap();
        assert_eq!(sent.detour.map(|via| via.previewed), Some(false));
        let wrong = header("dev-7f3a.0f1f");
        let sent = detour.select("/", &client(&wrong, &ids), None).unwrap();
        assert_eq!(sent.detour.map(|via| via.previewed), Some(false));

        let decision = routing.select(
            Some("shop.example.com"),
            "/",
            "127.0.0.1:8080",
            true,
            &client(&header("r2.bb22"), &ids),
            None,
        );
        let Decision::Serve { selection, .. } = decision else {
            panic!("not served");
        };
        assert_eq!(selection.detour, None);
    }

    #[test]
    fn a_detour_takes_its_paths_alone_and_its_toolbar_for_its_preview() {
        let mut snapshot = snapshot();
        snapshot.previews = true;
        let detour = |release: &str, secret: &str, path: &str| pb::AppWorkers {
            app: "shop".to_owned(),
            release: release.to_owned(),
            preview_secret: secret.to_owned(),
            detour_paths: vec![path.to_owned()],
            server: Some(pb::Upstream {
                name: format!("shop@{release}"),
                addresses: vec![format!("unix:/run/user/1000/muru/{release}.sock")],
                detour: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        snapshot.apps = vec![
            pb::AppWorkers {
                app: "shop".to_owned(),
                release: "r1".to_owned(),
                serving: true,
                rewrite: vec![pb::RewriteRule {
                    from: "/app/a/{rest...}".to_owned(),
                    to: "/app/api/{rest...}".to_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            detour("dev-a", "aa", "/app/api"),
            detour("dev-b", "bb", "/app/admin/"),
        ];
        let share = |release: &str, weight: u32| pb::Share {
            release: release.to_owned(),
            weight,
            upstream: String::new(),
        };
        snapshot.routes[0].traffic = Some(pb::Traffic {
            shares: vec![share("dev-a", 10_000), share("dev-b", 0)],
            ..Default::default()
        });
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let served = |path: &str, preview: Option<&str>| {
            let mut headers = HeaderMap::new();

            if let Some(value) = preview {
                headers.insert(PREVIEW_HEADER, value.parse().unwrap());
            }

            match routing.select(
                Some("shop.example.com"),
                path,
                "127.0.0.1:8080",
                true,
                &client(&headers, &ids),
                None,
            ) {
                Decision::Serve { selection, .. } => (selection.release, selection.scoped_out),
                _ => panic!("{path} not served"),
            }
        };
        let to = |release: &str, scoped_out: bool| (release.to_owned(), scoped_out);

        // Both take all under their own paths, and the rest goes to the
        // serving release.

        assert_eq!(served("/app/api/users", None), to("dev-a", false));
        assert_eq!(served("/app/admin", None), to("dev-b", false));
        assert_eq!(served("/app/apiary", None), to("r1", false));
        assert_eq!(served("/_muru/toolbar/toolbar.js", None), to("r1", false));

        // Section 4.23: its paths are matched against what the serving
        // release's rewrite rules make of the request.

        assert_eq!(served("/app/a/users", None), to("dev-a", false));

        // A preview reaches its detour only under its paths, and its
        // toolbar's; elsewhere the serving release serves, and says so.

        assert_eq!(served("/app/api", Some("dev-a.aa")), to("dev-a", false));
        assert_eq!(served("/about", Some("dev-a.aa")), to("r1", true));
        assert_eq!(served("/app/admin/x", Some("dev-a.aa")), to("r1", true));
        assert_eq!(
            served("/_muru/toolbar/toolbar.js", Some("dev-a.aa")),
            to("dev-a", false)
        );
    }

    #[test]
    fn every_preview_that_misses_is_answered_alike() {
        // Section 4.22: r2 is held, and the route has no policy, so r1
        // serves whatever is not a preview of r2 with its secret.

        let mut snapshot = split_snapshot(false, "");
        snapshot.routes[0].traffic = None;
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let answered = |headers: &HeaderMap| match routing.select(
            Some("shop.example.com"),
            "/",
            "127.0.0.1:8080",
            true,
            &client(headers, &ids),
            None,
        ) {
            Decision::Serve {
                selection, cookies, ..
            } => (
                selection.release.clone(),
                preview_ignored(headers, &selection),
                cookies,
            ),
            _ => panic!("not served"),
        };
        let by_header = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(PREVIEW_HEADER, value.parse().unwrap());
            answered(&headers)
        };
        let by_cookie = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::COOKIE,
                format!("{PREVIEW_COOKIE}={value}").parse().unwrap(),
            );
            answered(&headers)
        };

        // The release and its secret together preview it, the serving
        // release too, and nothing is said or set.

        assert_eq!(by_header("r2.bb22"), ("r2".to_owned(), false, vec![]));
        assert_eq!(by_cookie("r2.bb22"), ("r2".to_owned(), false, vec![]));
        assert_eq!(by_header("r1.aa11"), ("r1".to_owned(), false, vec![]));

        // A bare release, a wrong secret, another release's secret, a
        // release that does not exist, an upstream and nonsense are one
        // answer: routed as usual, marked ignored, and the cookie let go.

        let expired = vec![crate::preview::expire_cookie(false)];
        let misses = [
            "r2",
            "r1",
            "r2.bb23",
            "r2.aa11",
            "r2.",
            "r9",
            "r9.bb22",
            "upstream:legacy",
            ".bb22",
            "",
        ];

        for miss in misses {
            assert_eq!(by_header(miss), ("r1".to_owned(), true, vec![]), "{miss:?}");
            assert_eq!(
                by_cookie(miss),
                ("r1".to_owned(), true, expired.clone()),
                "{miss:?}"
            );
        }
    }

    #[test]
    fn preview_and_sticky_cookies_pin_the_release() {
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(
                &split_snapshot(true, "header:x-user"),
                None,
            ))
            .unwrap();
        let ids = crate::errors::RequestIds::new();
        let plain = "127.0.0.1:8080";

        let mut headers = HeaderMap::new();
        headers.insert(PREVIEW_HEADER, "r2.bb22".parse().unwrap());
        let (release, cookies) = release_of(routing.select(
            Some("shop.example.com"),
            "/",
            plain,
            true,
            &client(&headers, &ids),
            None,
        ));
        assert_eq!(
            (release.as_str(), cookies.len()),
            ("r2", 0),
            "the preview header pins"
        );

        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            format!("{PREVIEW_COOKIE}=r9").parse().unwrap(),
        );
        headers.insert(PREVIEW_HEADER, "r9".parse().unwrap());
        let (release, _) = release_of(routing.select(
            Some("shop.example.com"),
            "/",
            plain,
            true,
            &client(&headers, &ids),
            None,
        ));
        assert_ne!(release, "r9", "an unknown release is ignored");

        let decision = routing.select(
            Some("shop.example.com"),
            "/",
            plain,
            true,
            &client(&headers, &ids),
            None,
        );
        let Decision::Serve { selection, .. } = decision else {
            panic!("not served");
        };
        assert!(preview_ignored(&headers, &selection), "and says so");

        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::COOKIE,
            format!("a=b; {STICKY_COOKIE}=r2; c=d").parse().unwrap(),
        );
        let (release, cookies) = release_of(routing.select(
            Some("shop.example.com"),
            "/",
            plain,
            true,
            &client(&headers, &ids),
            None,
        ));
        assert_eq!(
            (release.as_str(), cookies.len()),
            ("r2", 0),
            "a sticky cookie holds"
        );

        // Keyed by a header: the same user gets the same release and a
        // sticky cookie naming it; no id cookie is issued.

        let mut headers = HeaderMap::new();
        headers.insert("x-user", "alice".parse().unwrap());
        let (first, cookies) = release_of(routing.select(
            Some("shop.example.com"),
            "/",
            plain,
            true,
            &client(&headers, &ids),
            None,
        ));
        assert_eq!(cookies.len(), 1, "{cookies:?}");
        assert!(
            cookies[0].starts_with(&format!("{STICKY_COOKIE}={first};")),
            "{cookies:?}"
        );
        let (again, _) = release_of(routing.select(
            Some("shop.example.com"),
            "/",
            plain,
            true,
            &client(&headers, &ids),
            None,
        ));
        assert_eq!(first, again);
    }

    #[test]
    fn cookies_reach_only_what_the_routes_policy_names() {
        // Issue 955: r3 is held, r4 was replaced and is kept for its
        // sticky clients, and the node has an upstream the route's
        // policy does not name beside one it does.

        let mut snapshot = split_snapshot(true, "header:x-user");
        let release = |release: &str, sticky: bool| pb::AppWorkers {
            app: "shop".to_owned(),
            release: release.to_owned(),
            sticky,
            ..Default::default()
        };
        snapshot.apps.push(release("r3", false));
        snapshot.apps.push(release("r4", true));
        let upstream = |name: &str| pb::Upstream {
            name: name.to_owned(),
            addresses: vec!["127.0.0.1:9".to_owned()],
            ..Default::default()
        };
        snapshot.upstreams = vec![upstream("legacy"), upstream("internal")];
        snapshot.routes[0]
            .traffic
            .as_mut()
            .unwrap()
            .shares
            .push(pb::Share {
                release: String::new(),
                weight: 0,
                upstream: "legacy".to_owned(),
            });
        let ids = crate::errors::RequestIds::new();
        let served = |snapshot: &pb::Snapshot, name: &str, value: &str| {
            let routing = tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(Routing::from_snapshot(snapshot, None))
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert("x-user", "alice".parse().unwrap());
            headers.insert(
                http::header::COOKIE,
                format!("{name}={value}").parse().unwrap(),
            );

            match routing.select(
                Some("shop.example.com"),
                "/",
                "127.0.0.1:8080",
                true,
                &client(&headers, &ids),
                None,
            ) {
                Decision::Serve { selection, .. } => match &selection.upstream {
                    Some(upstream) => format!("{UPSTREAM_PREFIX}{}", upstream.name()),
                    None => selection.release,
                },
                _ => panic!("not served"),
            }
        };
        let usual = served(&snapshot, "other", "x");

        // The sticky cookie holds for what the policy shares to, the
        // serving release and a release kept for its sticky clients.

        for name in ["r1", "r2", "r4", "upstream:legacy"] {
            assert_eq!(served(&snapshot, STICKY_COOKIE, name), name);
        }

        // It does not reach a held release, or an upstream of another
        // route, and a preview reaches no upstream at all (section 4.22).

        assert_eq!(served(&snapshot, STICKY_COOKIE, "r3"), usual);
        assert_eq!(served(&snapshot, STICKY_COOKIE, "upstream:internal"), usual);

        for upstream in ["upstream:internal", "upstream:legacy"] {
            assert_eq!(served(&snapshot, PREVIEW_COOKIE, upstream), usual);
        }

        snapshot.routes[0].traffic = None;
        assert_eq!(served(&snapshot, PREVIEW_COOKIE, "upstream:legacy"), "r1");
    }

    #[test]
    fn without_hosts_everything_is_served() {
        let routing = Routing::single(AppPools::single(LinkPool::empty()));
        assert!(!routing.has_hosts());
        assert!(matches!(
            select(&routing, Some("whatever"), "/", "127.0.0.1:1", false),
            Decision::Serve { .. }
        ));
    }

    /// The application, release and group a request of a class to a
    /// path of shop.example.com goes to.
    fn placed(routing: &Routing, path: &str, class: &str) -> (String, String, String) {
        let headers = HeaderMap::new();
        let ids = crate::errors::RequestIds::new();
        let client = Client {
            client_class: class,
            ..client(&headers, &ids)
        };

        match routing.select(
            Some("shop.example.com"),
            path,
            "127.0.0.1:1",
            true,
            &client,
            None,
        ) {
            Decision::Serve { selection, .. } => {
                (selection.app, selection.release, selection.group)
            }
            _ => panic!("{path} as {class} is not served"),
        }
    }

    /// The group a request of the method, carrying the host, lands in.
    fn grouped(routing: &Routing, path: &str, host: &str, method: &str) -> String {
        let headers = HeaderMap::new();
        let ids = crate::errors::RequestIds::new();
        let client = Client {
            host: Some(host),
            method,
            ..client(&headers, &ids)
        };

        match routing.select(Some(host), path, "127.0.0.1:1", true, &client, None) {
            Decision::Serve { selection, .. } => selection.group,
            _ => panic!("{method} {path} on {host} is not served"),
        }
    }

    #[test]
    fn hosts_and_methods_pick_groups() {
        // ADR 0033: a group asking more of a request comes first, a host
        // is matched by the virtual host's name or the name carried, and
        // a method in upper case.

        let mut snapshot = split_snapshot(true, "");
        let groups = vec![
            pb::Group {
                name: "files".to_owned(),
                paths: vec!["/files".to_owned()],
                ..Default::default()
            },
            pb::Group {
                name: "uploads".to_owned(),
                paths: vec!["/files".to_owned()],
                methods: vec!["POST".to_owned(), "PUT".to_owned()],
                ..Default::default()
            },
            pb::Group {
                name: "both".to_owned(),
                paths: vec!["/files/big".to_owned()],
                hosts: vec!["shop".to_owned()],
                methods: vec!["POST".to_owned()],
                ..Default::default()
            },
            pb::Group {
                name: "byname".to_owned(),
                paths: vec!["/reports".to_owned()],
                hosts: vec!["shop".to_owned()],
                ..Default::default()
            },
            pb::Group {
                name: "carried".to_owned(),
                paths: vec!["/carried".to_owned()],
                hosts: vec!["shop.example.com".to_owned()],
                ..Default::default()
            },
        ];

        // The split sends a request to either release, so both carry
        // the groups.

        for app in &mut snapshot.apps {
            app.groups = groups.clone();
        }

        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let at = |path: &str, host: &str, method: &str| grouped(&routing, path, host, method);

        assert_eq!(at("/files/x", "shop.example.com", "GET"), "files");
        assert_eq!(at("/files/x", "shop.example.com", "POST"), "uploads");
        assert_eq!(at("/files/x", "shop.example.com", "put"), "uploads");
        assert_eq!(at("/files/big/x", "shop.example.com", "POST"), "both");
        assert_eq!(at("/files/big/x", "shop.example.com", "GET"), "files");
        assert_eq!(at("/reports/x", "shop.example.com", "GET"), "byname");
        assert_eq!(at("/carried/x", "shop.example.com", "GET"), "carried");
        assert_eq!(at("/carried/x", "Shop.Example.com:443", "GET"), "carried");
        assert_eq!(at("/", "shop.example.com", "GET"), "default");
    }

    #[test]
    fn client_classes_pick_routes_releases_and_groups() {
        let mut snapshot = split_snapshot(true, "");
        snapshot.routes[0].traffic.as_mut().unwrap().classes =
            [("ai-crawler".to_owned(), "r2".to_owned())]
                .into_iter()
                .collect();
        snapshot.routes[0].traffic.as_mut().unwrap().shares[0].weight = 0;
        snapshot.routes.push(pb::Route {
            host: "shop".to_owned(),
            path: "/".to_owned(),
            app: "archive".to_owned(),
            client_classes: vec!["partner".to_owned()],
            ..Default::default()
        });
        snapshot.apps[0].groups = vec![
            pb::Group {
                name: "hot".to_owned(),
                paths: vec!["/status".to_owned()],
                ..Default::default()
            },
            pb::Group {
                name: "crawlers".to_owned(),
                client_classes: vec!["ai-crawler".to_owned()],
                ..Default::default()
            },
        ];
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        let at = |path: &str, class: &str| placed(&routing, path, class);

        // A route for a class comes before the one for every request at
        // the same path, and a longer path still wins.

        assert_eq!(at("/", "partner").0, "archive");
        assert_eq!(at("/", "default").0, "shop");
        assert_eq!(at("/api/x", "partner").0, "api");

        // The policy gives a class its release, ahead of the split, which
        // gives r2 nothing.

        assert_eq!(at("/", "default").1, "r1");
        assert_eq!(at("/", "ai-crawler").1, "r2");

        // A group for a class takes its requests on every path, ahead of
        // a group for the path; others keep to the path's group.

        assert_eq!(at("/status", "default").2, "hot");
        assert_eq!(at("/", "default").2, "default");

        // Without the policy, which sends the class to r2, its requests
        // reach r1's group for it.

        snapshot.routes[0].traffic = None;
        let routing = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(Routing::from_snapshot(&snapshot, None))
            .unwrap();
        assert_eq!(placed(&routing, "/status", "ai-crawler").2, "crawlers");
        assert_eq!(placed(&routing, "/", "ai-crawler").2, "crawlers");
    }

    #[test]
    fn group_paths_become_prefixes() {
        assert_eq!(group_prefix("/reports/*"), "/reports");
        assert_eq!(group_prefix("/api/status"), "/api/status");
        assert_eq!(group_prefix("/*"), "/");
        assert_eq!(group_prefix("*"), "/");
    }

    #[test]
    fn host_only_strips_ports_and_keeps_ipv6_brackets() {
        assert_eq!(host_only("shop.localhost:8080"), "shop.localhost");
        assert_eq!(host_only("localhost"), "localhost");
        assert_eq!(host_only("[::1]:8080"), "[::1]");
        assert_eq!(host_only("[::1]"), "[::1]");
        assert_eq!(host_only("127.0.0.1:8080 "), "127.0.0.1");
        assert_eq!(normalize("Shop.Example.COM."), "shop.example.com");
        assert_eq!(normalize(" shop.example.com..:80"), "shop.example.com");
        assert_eq!(normalize("."), "");
    }
}
