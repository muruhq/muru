//! The Muru edge: listeners, TLS, virtual hosts, routing, the request pipeline, upstreams, static files and uploads.
//!
//! Each listener speaks HTTP/1.1 and HTTP/2 (h2c by prior knowledge, h2
//! by ALPN over TLS). A request is routed by virtual host and path to a
//! pool of workers over the worker link (design specification section 5),
//! to an upstream, or to static files. To a worker the request head is
//! sent as a typed frame, the body streams behind it, and the response
//! streams back; no HTTP is re-serialized between the edge and the
//! application.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::os::fd::AsRawFd as _;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use http::header::{
    CONNECTION, CONTENT_LENGTH, EXPECT, HOST, HeaderMap, HeaderName, HeaderValue, SERVER,
};
use http::{Method, Response, StatusCode, Uri, Version};
use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use muru_proto::worker::v1 as pb;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_rustls::{LazyConfigAcceptor, TlsAcceptor};

pub mod access;
pub mod activity;
pub mod auth;
pub mod body;
pub mod buckets;
pub mod classify;
pub mod compression;
pub mod connections;
pub mod detour;
pub mod development;
pub mod endpoints;
pub mod errors;
pub mod filters;
pub mod finished;
pub mod grpc;
pub mod headers;
pub mod health;
mod heap;
pub mod hints;
pub mod ja4;
pub mod link;
pub mod metrics;
pub mod occasions;
pub mod panels;
pub mod paths;
pub mod preview;
pub mod proxy;
pub mod queue;
pub mod ratelimit;
pub mod reading;
pub mod recorder;
pub mod requests;
pub mod rewrite;
pub mod routing;
pub mod rules;
pub mod static_files;
pub mod tls;
mod told;
pub mod toolbar;
pub mod tunnel;
pub mod uploads;
pub mod upstream;
pub mod wake;
pub mod websocket;

pub use muru_common::listen::Address;
pub use proxy::{Peer, UNIX_ADDRESS};

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub(crate) type ResponseBody = UnsyncBoxBody<Bytes, BoxError>;

/// What the edge listens on and which workers it forwards to.
#[derive(Debug, Clone)]
pub struct Config {
    /// Address for the HTTP listener. Port 0 picks a free port.
    pub listen: SocketAddr,
    /// The application's name, as the access log labels its requests;
    /// empty when a snapshot will name it.
    pub app: String,
    /// The release the workers serve, for the access log; empty when a
    /// snapshot will name it.
    pub release: String,
    /// Unix socket paths of the default group's workers. Each worker's
    /// HELLO says how many requests it takes at once.
    pub sockets: Vec<PathBuf>,
    /// The named worker groups, with the paths that select them.
    pub groups: Vec<routing::GroupSockets>,
    /// The named mounts, with the paths that select them.
    pub mounts: Vec<routing::MountPath>,
    /// The release's own directories of files (section 4.9).
    pub static_dirs: Vec<routing::StaticPath>,
    /// The release's rules for some of its requests (section 4.6).
    pub requests: Vec<muru_proto::edge::v1::RequestRule>,
    /// The release's rewrite rules (section 4.23).
    pub rewrite: Vec<muru_proto::edge::v1::RewriteRule>,
    /// The application's client classes (section 4.14): every rule that
    /// applies to it, in order, which the run replaces when a list file
    /// changes.
    pub client_classes: Arc<classify::Scoped>,
    /// What the release asks for a request of its own (section 4.6):
    /// its table's `max_body_size` and request timeouts.
    pub asked: RequestLimits,
    /// How many requests may wait for a worker of the default group at
    /// once (issue 1509); 0 for no limit but the edge's.
    pub max_queued_requests: usize,
    /// The default mount honors X-Accel-Redirect (section 4.10).
    pub accel_redirect: bool,
    /// The default mount treats a 200 with a local Location and no body
    /// as an internal redirect (section 4.10).
    pub cgi_local_redirect: bool,
    /// The origins whose pages may call it through gRPC-Web (section
    /// 6.13).
    pub grpc_web_origins: Vec<String>,
    /// The application's error pages and override (section 4.12).
    pub errors: Arc<errors::ErrorPolicy>,
    /// Development mode: error pages show tracebacks (section 4.12).
    pub development: bool,
    /// What the run was told about the traceback page's seasonal themes.
    pub occasions: occasions::Setting,
    /// Where the access log goes and what it leaves out.
    pub access_log: access::Config,
    /// Timeouts and header limits.
    pub limits: Limits,
    /// How responses are compressed (section 4.17).
    pub compression: compression::Compression,
    /// Which peers are trusted to speak for the client, until a snapshot
    /// says otherwise (section 4.7).
    pub trust: proxy::Trust,
    /// The HTTPS listener, when TLS is on.
    pub https: Option<Https>,
    /// Where upload routes store files (section 4.11); a route that
    /// takes uploads without one passes its bodies through.
    pub spool: Option<Arc<uploads::Spool>>,
    /// The table of the rate limits' buckets, shared with the node's
    /// other edge processes (section 4.15); the process's own buckets
    /// when absent, or when the table cannot be mapped.
    pub rate_buckets: Option<PathBuf>,
    /// Where a development run keeps its request records (section 11.7);
    /// none outside development mode.
    pub recorder: Option<Arc<recorder::Recorder>>,
    /// The listener of a tunnel this process binds itself: a
    /// development run's, with its gate (section 13.17), or a `muructl
    /// serve` process's (section 13.18); none without a tunnel. A
    /// daemon's edge is handed its tunnel listeners with the others.
    pub tunnel: Option<TunnelListener>,
}

/// A listener opened for a tunnel's agent (sections 13.17 and 13.18): a
/// loopback port or a Unix socket bound before the agent starts, which
/// the agent sends its requests to. The trust in the agent's forwarding
/// headers, the longer idle wait and the gate, when there is one, apply
/// to this listener alone.
#[derive(Debug, Clone)]
pub struct TunnelListener {
    /// What the listener is called wherever a listener is named.
    pub name: String,
    /// The bound, listening socket.
    pub listener: Arc<Socket>,
    /// What decides who is let through: a run's tunnel has a gate, and a
    /// named tunnel, which serves production traffic, has none.
    pub gate: Option<Arc<tunnel::Gate>>,
}

/// How long a tunnel's listener keeps an idle connection of the agent
/// open, at least: longer than the 90 seconds after which cloudflared
/// closes one itself, so the agent never sends a request on a connection
/// the edge is closing.
pub const TUNNEL_KEEP_ALIVE: Duration = Duration::from_secs(120);

/// A tunnel's listener as the connections it accepts see it.
struct TunnelServed {
    address: Address,
    name: String,
    gate: Option<Arc<tunnel::Gate>>,
    trust: proxy::Trust,
}

/// The limits in force on a tunnel's listener: the limits it would have
/// as any listener, with the longer idle wait for the agent as a floor.
fn tunnel_limits(own: &Limits) -> Limits {
    let mut limits = own.clone();
    limits.keep_alive_timeout_proxy = limits.keep_alive_timeout_proxy.max(TUNNEL_KEEP_ALIVE);
    limits
}

/// An HTTPS listener next to the HTTP one (section 13.1 in development).
#[derive(Debug, Clone)]
pub struct Https {
    /// Address for the HTTPS listener. Port 0 picks a free port.
    pub listen: SocketAddr,
    /// The TLS configuration, from [`tls::server_config`].
    pub config: Arc<rustls::ServerConfig>,
    /// Redirect plain HTTP requests here instead of serving them.
    pub only: bool,
}

/// The limits on one request that an application may ask for and an
/// operator caps (section 4.6, ADR 0110), as values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestValues {
    /// The largest request body.
    pub max_body_size: u64,
    /// How long a request may wait for a worker.
    pub queue_timeout: Duration,
    /// How long a request may take to produce its response head.
    pub request_deadline: Duration,
    /// How long a client may pause while sending a body.
    pub body_idle_timeout: Duration,
    /// How long a worker may pause mid-response.
    pub response_idle_timeout: Duration,
    /// The largest WebSocket message a client may send (section 4.18).
    pub websocket_max_message_size: u64,
}

impl RequestValues {
    /// What a request has where its application asks for nothing: the
    /// same under a development run, `muructl serve` and the daemon,
    /// and not an operator's to change.
    pub const DEFAULTS: Self = Self {
        max_body_size: 10 * 1024 * 1024,
        queue_timeout: Duration::from_secs(5),
        request_deadline: Duration::from_secs(60),
        body_idle_timeout: Duration::from_secs(60),
        response_idle_timeout: Duration::from_secs(60),
        websocket_max_message_size: 1024 * 1024,
    };

    /// The most an application may have where the operator states no
    /// cap of their own.
    pub const CAPS: Self = Self {
        max_body_size: 100 * 1024 * 1024,
        queue_timeout: Duration::from_secs(30),
        request_deadline: Duration::from_secs(600),
        body_idle_timeout: Duration::from_secs(300),
        response_idle_timeout: Duration::from_secs(300),
        websocket_max_message_size: 64 * 1024 * 1024,
    };
}

/// Whose cap bounds a request's limit (section 4.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapLevel {
    /// The route's `limits`.
    Route,
    /// The application's `limits`.
    Application,
    /// The virtual host's `limits`.
    Host,
    /// The node's: the daemon's `[limits]`, or a run's or serve's
    /// options.
    Node,
}

impl CapLevel {
    /// The level as an answer names it. `option` is how a run or a
    /// serve raises the node's cap, and none under the daemon.
    pub fn named(self, option: Option<&str>) -> String {
        match (self, option) {
            (Self::Route, _) => "the route's limits".to_owned(),
            (Self::Application, _) => "the application's limits".to_owned(),
            (Self::Host, _) => "the virtual host's limits".to_owned(),
            (Self::Node, None) => "the daemon's [limits]".to_owned(),
            (Self::Node, Some(option)) => option.to_owned(),
        }
    }
}

/// Which of a request's limits a cap lowered, and whose (section 4.6):
/// what the 413 and the 504 name, so that nobody is sent to change a
/// setting that would not help.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capped {
    /// The cap that lowered `max_body_size`.
    pub max_body_size: Option<CapLevel>,
    /// The cap that lowered `request_deadline`.
    pub request_deadline: Option<CapLevel>,
}

/// The limits and timeouts of sections 4.6 and 7.6, with their defaults.
///
/// The five limits on one request are those in force for a request
/// whose application asks for nothing: the built-in default, lowered to
/// the node's cap. `caps` holds the node's caps, and
/// [`Bounds::resolve`] gives the limits of one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The node's caps on the five limits an application may ask for
    /// (section 4.6, ADR 0110).
    pub caps: RequestValues,
    /// Which of the limits here a cap lowered.
    pub capped: Capped,
    /// Whether the node's caps are a run's or a serve's options, which
    /// an answer then names in place of the daemon's table.
    pub caps_are_options: bool,
    /// Largest request body accepted, else 413 (max_body_size in section
    /// 4.6).
    pub max_body_size: u64,
    /// Largest request head accepted, else 431.
    pub max_header_bytes: usize,
    /// Most headers accepted in a request, else 431.
    pub max_headers: usize,
    /// How long a client may take to send a complete request head.
    pub header_read_timeout: Duration,
    /// How long a request may wait for a worker, else 503 queue_timeout.
    pub queue_timeout: Duration,
    /// How many requests may wait for a worker at once, else 503
    /// queue_full (issue 1509); 0 for no limit.
    pub max_queued_requests: usize,
    /// How long a request may take to produce its response head, else 504.
    pub request_deadline: Duration,
    /// How long a client may pause while sending a streamed body before the
    /// request is abandoned (408 if no response has started).
    pub body_idle_timeout: Duration,
    /// How long a response may make no progress before it is cut off: its
    /// worker sends nothing of it, or its client takes nothing.
    pub response_idle_timeout: Duration,
    /// Largest WebSocket message accepted from a client, else close 1009
    /// (websocket.max_message_size in section 4.18).
    pub websocket_max_message_size: usize,
    /// How often an idle WebSocket client is pinged.
    pub websocket_ping_interval: Duration,
    /// How long a WebSocket may stay silent before it is closed with 1001.
    pub websocket_idle_timeout: Duration,
    /// Open connections per listener (section 4.18), else 503
    /// edge_overloaded within the reserve and closed beyond it.
    pub max_connections: usize,
    /// Open connections per client address (IPv6 by /64), else closed; 0
    /// disables it. Trusted proxies are exempt.
    pub max_connections_per_client: usize,
    /// How long an idle HTTP/1.1 connection waits for its next request
    /// before it is closed; it also bounds reading a request head on
    /// that connection.
    pub keep_alive_timeout: Duration,
    /// The same, for connections from trusted proxies, which sit behind
    /// longer load balancer idle timeouts.
    pub keep_alive_timeout_proxy: Duration,
    /// Requests served on one HTTP/1.1 connection before it is closed; 0
    /// leaves it open.
    pub max_requests_per_connection: u64,
    /// Concurrent streams per HTTP/2 connection.
    pub http2_max_concurrent_streams: u32,
    /// What stored uploads may hold at once across every application
    /// (section 4.11), else 507 upload_spool_full; 0 for no limit.
    pub spool_quota: u64,
}

impl Default for Limits {
    fn default() -> Self {
        let defaults = RequestValues::DEFAULTS;

        Self {
            caps: RequestValues::CAPS,
            capped: Capped::default(),
            caps_are_options: false,
            max_body_size: defaults.max_body_size,
            max_header_bytes: 64 * 1024,
            max_headers: 100,
            header_read_timeout: Duration::from_secs(30),
            queue_timeout: defaults.queue_timeout,
            max_queued_requests: queue::MAX_QUEUED_REQUESTS,
            request_deadline: defaults.request_deadline,
            body_idle_timeout: defaults.body_idle_timeout,
            response_idle_timeout: defaults.response_idle_timeout,
            max_connections: 65_536,
            max_connections_per_client: 256,
            keep_alive_timeout: Duration::from_secs(20),
            keep_alive_timeout_proxy: Duration::from_secs(75),
            max_requests_per_connection: 0,
            http2_max_concurrent_streams: 128,
            websocket_max_message_size: usize::try_from(defaults.websocket_max_message_size)
                .unwrap_or(usize::MAX),
            websocket_ping_interval: Duration::from_secs(30),
            websocket_idle_timeout: Duration::from_secs(300),
            spool_quota: 0,
        }
    }
}

impl Limits {
    /// These limits under the node's caps given: each of the five
    /// limits on a request becomes the built-in default, lowered to its
    /// cap.
    #[must_use]
    pub fn with_caps(mut self, caps: RequestValues) -> Self {
        let defaults = RequestValues::DEFAULTS;
        self.caps = caps;
        self.capped = Capped {
            max_body_size: (caps.max_body_size < defaults.max_body_size).then_some(CapLevel::Node),
            request_deadline: (caps.request_deadline < defaults.request_deadline)
                .then_some(CapLevel::Node),
        };
        self.max_body_size = defaults.max_body_size.min(caps.max_body_size);
        self.queue_timeout = defaults.queue_timeout.min(caps.queue_timeout);
        self.request_deadline = defaults.request_deadline.min(caps.request_deadline);
        self.body_idle_timeout = defaults.body_idle_timeout.min(caps.body_idle_timeout);
        self.response_idle_timeout = defaults
            .response_idle_timeout
            .min(caps.response_idle_timeout);
        self.websocket_max_message_size = usize::try_from(
            defaults
                .websocket_max_message_size
                .min(caps.websocket_max_message_size),
        )
        .unwrap_or(usize::MAX);
        self
    }

    /// How a run or a serve raises the node's cap on a limit, where the
    /// caps are its options.
    pub fn option_for(&self, option: &'static str) -> Option<&'static str> {
        self.caps_are_options.then_some(option)
    }

    /// What a 413 adds when a cap lowered the body size: whose cap it
    /// is, so the application's developer knows which setting to change.
    pub fn body_cap_note(&self) -> String {
        self.capped.max_body_size.map_or_else(String::new, |level| {
            format!(
                " The limit is the cap of {}.",
                level.named(self.option_for("--max-body-size"))
            )
        })
    }

    /// What a 504 adds when a cap lowered the deadline.
    pub fn deadline_cap_note(&self) -> String {
        self.capped
            .request_deadline
            .map_or_else(String::new, |level| {
                format!(
                    " The deadline is the cap of {}.",
                    level.named(self.option_for("--timeout deadline="))
                )
            })
    }

    /// The limits a snapshot carries (section 4.6): the five limits on
    /// a request are the node's caps.
    pub fn from_message(message: &muru_proto::edge::v1::Limits) -> Self {
        let millis = Duration::from_millis;
        let defaults = Self::default();

        Self {
            max_header_bytes: usize::try_from(message.max_header_bytes).unwrap_or(usize::MAX),
            max_headers: message.max_headers as usize,
            header_read_timeout: millis(message.header_read_timeout_ms),
            websocket_ping_interval: millis(message.websocket_ping_interval_ms),
            websocket_idle_timeout: millis(message.websocket_idle_timeout_ms),
            max_connections: usize::try_from(message.max_connections).unwrap_or(usize::MAX),
            max_connections_per_client: usize::try_from(message.max_connections_per_client)
                .unwrap_or(usize::MAX),
            keep_alive_timeout: millis(message.keep_alive_timeout_ms),
            keep_alive_timeout_proxy: millis(message.keep_alive_timeout_proxy_ms),
            max_requests_per_connection: message.max_requests_per_connection,
            max_queued_requests: usize::try_from(message.max_queued_requests).unwrap_or(usize::MAX),
            http2_max_concurrent_streams: message.http2_max_concurrent_streams,
            spool_quota: message.spool_quota,
            ..defaults
        }
        .with_caps(RequestValues {
            max_body_size: message.max_body_size,
            queue_timeout: millis(message.queue_timeout_ms),
            request_deadline: millis(message.request_deadline_ms),
            body_idle_timeout: millis(message.body_idle_timeout_ms),
            response_idle_timeout: millis(message.response_idle_timeout_ms),
            websocket_max_message_size: message.websocket_max_message_size,
        })
    }

    /// These limits as a snapshot carries them.
    pub fn to_message(&self) -> muru_proto::edge::v1::Limits {
        let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        muru_proto::edge::v1::Limits {
            max_body_size: self.caps.max_body_size,
            max_header_bytes: self.max_header_bytes as u64,
            max_headers: u32::try_from(self.max_headers).unwrap_or(u32::MAX),
            header_read_timeout_ms: millis(self.header_read_timeout),
            queue_timeout_ms: millis(self.caps.queue_timeout),
            request_deadline_ms: millis(self.caps.request_deadline),
            body_idle_timeout_ms: millis(self.caps.body_idle_timeout),
            response_idle_timeout_ms: millis(self.caps.response_idle_timeout),
            max_connections: self.max_connections as u64,
            max_connections_per_client: self.max_connections_per_client as u64,
            keep_alive_timeout_ms: millis(self.keep_alive_timeout),
            keep_alive_timeout_proxy_ms: millis(self.keep_alive_timeout_proxy),
            max_requests_per_connection: self.max_requests_per_connection,
            max_queued_requests: self.max_queued_requests as u64,
            http2_max_concurrent_streams: self.http2_max_concurrent_streams,
            spool_quota: self.spool_quota,
            websocket_max_message_size: self.caps.websocket_max_message_size,
            websocket_ping_interval_ms: millis(self.websocket_ping_interval),
            websocket_idle_timeout_ms: millis(self.websocket_idle_timeout),
        }
    }
}

/// The limits one level sets on a request (section 4.6): a virtual
/// host's, or a route's. Each is none where the level says nothing, and
/// the level beneath's is in force.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestLimits {
    /// The largest request body accepted.
    pub max_body_size: Option<u64>,
    /// How long a request may wait for a worker.
    pub queue_timeout: Option<Duration>,
    /// How long a request may take to produce its response head.
    pub request_deadline: Option<Duration>,
    /// How long a client may pause while sending a body.
    pub body_idle_timeout: Option<Duration>,
    /// How long a worker may pause mid-response.
    pub response_idle_timeout: Option<Duration>,
    /// The largest WebSocket message a client may send.
    pub websocket_max_message_size: Option<u64>,
}

impl RequestLimits {
    /// The limits a snapshot carries for a level; a field at 0 says
    /// nothing.
    pub fn from_message(message: Option<&muru_proto::edge::v1::RequestLimits>) -> Self {
        let Some(message) = message else {
            return Self::default();
        };

        let duration = |millis: u64| (millis > 0).then(|| Duration::from_millis(millis));

        Self {
            max_body_size: (message.max_body_size > 0).then_some(message.max_body_size),
            queue_timeout: duration(message.queue_timeout_ms),
            request_deadline: duration(message.request_deadline_ms),
            body_idle_timeout: duration(message.body_idle_timeout_ms),
            response_idle_timeout: duration(message.response_idle_timeout_ms),
            websocket_max_message_size: (message.websocket_max_message_size > 0)
                .then_some(message.websocket_max_message_size),
        }
    }

    /// The limits as a snapshot carries them, or none when the level
    /// says nothing.
    pub fn to_message(&self) -> Option<muru_proto::edge::v1::RequestLimits> {
        if self.is_empty() {
            return None;
        }

        let millis = |duration: Option<Duration>| {
            duration.map_or(0, |duration| {
                u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
            })
        };

        Some(muru_proto::edge::v1::RequestLimits {
            max_body_size: self.max_body_size.unwrap_or(0),
            queue_timeout_ms: millis(self.queue_timeout),
            request_deadline_ms: millis(self.request_deadline),
            body_idle_timeout_ms: millis(self.body_idle_timeout),
            response_idle_timeout_ms: millis(self.response_idle_timeout),
            websocket_max_message_size: self.websocket_max_message_size.unwrap_or(0),
        })
    }

    /// Whether the level says nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// These limits with the wider level's wherever these say nothing.
    #[must_use]
    pub fn or(self, wider: Self) -> Self {
        Self {
            max_body_size: self.max_body_size.or(wider.max_body_size),
            queue_timeout: self.queue_timeout.or(wider.queue_timeout),
            request_deadline: self.request_deadline.or(wider.request_deadline),
            body_idle_timeout: self.body_idle_timeout.or(wider.body_idle_timeout),
            response_idle_timeout: self.response_idle_timeout.or(wider.response_idle_timeout),
            websocket_max_message_size: self
                .websocket_max_message_size
                .or(wider.websocket_max_message_size),
        }
    }
}

/// What bounds one request's limits (section 4.6, ADR 0110): what the
/// application asks for it, and the caps of the route, the application
/// and the virtual host it came by. For a route with no application
/// behind it, an upstream's or a static directory's, `asked` is the
/// route's own `limits`, since nothing behind it can ask.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Bounds {
    /// What the application asks: its rules', its group's
    /// `queue_timeout` and the release's.
    pub asked: RequestLimits,
    /// The route's cap.
    pub route: RequestLimits,
    /// The application's cap.
    pub app: RequestLimits,
    /// The virtual host's cap.
    pub host: RequestLimits,
}

impl Bounds {
    /// Whether nothing is asked and nothing but the node caps.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The limits of the request under the node's: each is what is
    /// asked, or else the built-in default, lowered to the most
    /// specific cap of the route's, the application's and the host's,
    /// and then to the node's, which bounds everything.
    #[must_use]
    pub fn resolve(&self, node: &Limits) -> Limits {
        fn settle<T: Ord + Copy>(
            asked: Option<T>,
            default: T,
            caps: [Option<T>; 3],
            node: T,
        ) -> (T, Option<CapLevel>) {
            let mut value = asked.unwrap_or(default);
            let mut by = None;
            let levels = [CapLevel::Route, CapLevel::Application, CapLevel::Host];

            if let Some((cap, level)) = caps
                .into_iter()
                .zip(levels)
                .find_map(|(cap, level)| cap.map(|cap| (cap, level)))
                && cap < value
            {
                value = cap;
                by = Some(level);
            }

            if node < value {
                value = node;
                by = Some(CapLevel::Node);
            }

            (value, by)
        }

        let defaults = RequestValues::DEFAULTS;
        let mut limits = node.clone();

        macro_rules! lay {
            ($field:ident) => {
                settle(
                    self.asked.$field,
                    defaults.$field,
                    [self.route.$field, self.app.$field, self.host.$field],
                    node.caps.$field,
                )
            };
        }

        (limits.max_body_size, limits.capped.max_body_size) = lay!(max_body_size);
        (limits.request_deadline, limits.capped.request_deadline) = lay!(request_deadline);
        (limits.queue_timeout, _) = lay!(queue_timeout);
        (limits.body_idle_timeout, _) = lay!(body_idle_timeout);
        (limits.response_idle_timeout, _) = lay!(response_idle_timeout);

        let (size, _) = lay!(websocket_max_message_size);
        limits.websocket_max_message_size = usize::try_from(size).unwrap_or(usize::MAX);
        limits
    }
}

/// A listener's own limits on its connections and on reading a request's
/// head (sections 4.6 and 4.18), each in place of the node's for the
/// connections the listener accepts, and none where it says nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListenerLimits {
    /// Bytes of request head accepted.
    pub max_header_bytes: Option<usize>,
    /// Request headers accepted.
    pub max_headers: Option<usize>,
    /// Time allowed for a complete request head.
    pub header_read_timeout: Option<Duration>,
    /// Open connections on the listener.
    pub max_connections: Option<usize>,
    /// Open connections per client address; 0 disables it.
    pub max_connections_per_client: Option<usize>,
    /// Idle time before a keep-alive connection is closed.
    pub keep_alive_timeout: Option<Duration>,
    /// The same, for connections from trusted proxies.
    pub keep_alive_timeout_proxy: Option<Duration>,
    /// Requests served on one connection before it is closed; 0 leaves
    /// it open.
    pub max_requests_per_connection: Option<u64>,
    /// Concurrent streams per HTTP/2 connection.
    pub http2_max_concurrent_streams: Option<u32>,
}

impl ListenerLimits {
    /// The limits a snapshot carries for a listener.
    pub fn from_message(message: &muru_proto::edge::v1::ListenerLimits) -> Self {
        let size =
            |value: Option<u64>| value.map(|value| usize::try_from(value).unwrap_or(usize::MAX));

        Self {
            max_header_bytes: size(message.max_header_bytes),
            max_headers: message.max_headers.map(|count| count as usize),
            header_read_timeout: message.header_read_timeout_ms.map(Duration::from_millis),
            max_connections: size(message.max_connections),
            max_connections_per_client: size(message.max_connections_per_client),
            keep_alive_timeout: message.keep_alive_timeout_ms.map(Duration::from_millis),
            keep_alive_timeout_proxy: message
                .keep_alive_timeout_proxy_ms
                .map(Duration::from_millis),
            max_requests_per_connection: message.max_requests_per_connection,
            http2_max_concurrent_streams: message.http2_max_concurrent_streams,
        }
    }

    /// The limits as a snapshot carries them for the listener at
    /// `address`.
    pub fn to_message(&self, address: &str) -> muru_proto::edge::v1::ListenerLimits {
        let millis = |duration: Option<Duration>| {
            duration.map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        };

        muru_proto::edge::v1::ListenerLimits {
            listener: address.to_owned(),
            max_header_bytes: self.max_header_bytes.map(|bytes| bytes as u64),
            max_headers: self
                .max_headers
                .map(|count| u32::try_from(count).unwrap_or(u32::MAX)),
            header_read_timeout_ms: millis(self.header_read_timeout),
            max_connections: self.max_connections.map(|count| count as u64),
            max_connections_per_client: self.max_connections_per_client.map(|count| count as u64),
            keep_alive_timeout_ms: millis(self.keep_alive_timeout),
            keep_alive_timeout_proxy_ms: millis(self.keep_alive_timeout_proxy),
            max_requests_per_connection: self.max_requests_per_connection,
            http2_max_concurrent_streams: self.http2_max_concurrent_streams,
        }
    }

    /// Whether the listener says nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The node's limits with the listener's laid over them.
    #[must_use]
    pub fn over(&self, node: &Limits) -> Limits {
        let mut limits = node.clone();

        macro_rules! lay {
            ($($field:ident),*) => {
                $(
                    if let Some(value) = self.$field {
                        limits.$field = value;
                    }
                )*
            };
        }

        lay!(
            max_header_bytes,
            max_headers,
            header_read_timeout,
            max_connections,
            max_connections_per_client,
            keep_alive_timeout,
            keep_alive_timeout_proxy,
            max_requests_per_connection,
            http2_max_concurrent_streams
        );
        limits
    }
}

/// The limits in force with what is derived from them, swapped together
/// when a snapshot changes them (section 4.6); a connection takes those
/// current when it is accepted and keeps them.
struct Tuning {
    limits: Arc<Limits>,
    /// Serves a connection as HTTP/1.1 or, when it opens with the HTTP/2
    /// preface, as HTTP/2, within the header limits.
    protocols: auto::Builder<TokioExecutor>,
}

impl Tuning {
    /// How long a connection may be idle (section 4.18): longer for a
    /// trusted proxy, so that it is the proxy that closes it.
    fn idle(&self, trusted: bool) -> Duration {
        if trusted {
            self.limits.keep_alive_timeout_proxy
        } else {
            self.limits.keep_alive_timeout
        }
    }

    fn new(limits: Limits) -> Self {
        let mut protocols = auto::Builder::new(TokioExecutor::new());
        protocols
            .http1()
            .timer(TokioTimer::new())
            .keep_alive(true)
            .max_headers(limits.max_headers)
            .max_buf_size(limits.max_header_bytes.max(8192))
            // The edge times a head itself (`activity`): hyper's timer
            // runs while a connection waits for its next request too.
            .header_read_timeout(None);
        protocols
            .http2()
            .timer(TokioTimer::new())
            .max_concurrent_streams(limits.http2_max_concurrent_streams)
            .max_header_list_size(u32::try_from(limits.max_header_bytes).unwrap_or(u32::MAX))
            // RFC 8441: WebSockets over HTTP/2 arrive as extended CONNECT.
            .enable_connect_protocol();
        Self {
            limits: Arc::new(limits),
            protocols,
        }
    }
}

/// The routing tables requests go through, replaceable while the edge
/// runs: a reload or a snapshot swaps them (sections 4.4 and 9.8). Each
/// request takes the tables current when it arrives.
pub struct Pools {
    current: RwLock<Arc<routing::Routing>>,
    /// The compression policy a development run keeps across replacements.
    compression: compression::Compression,
    /// The trusted proxies a development run keeps across replacements.
    trust: proxy::Trust,
    /// Section 4.21: the entry tokens to detours' previews, which outlast
    /// any one snapshot.
    previews: preview::Tokens,
}

impl Pools {
    /// The entry tokens to detours' previews, which the daemon adds to.
    pub fn previews(&self) -> &preview::Tokens {
        &self.previews
    }

    /// The tables for a request arriving now.
    pub fn current(&self) -> Arc<routing::Routing> {
        Arc::clone(&self.current.read().expect("pools poisoned"))
    }

    /// Send new requests to another application's workers, with no
    /// hosts. Requests in flight finish on the pool they started with.
    pub fn replace(&self, pools: routing::AppPools) {
        self.apply(
            routing::Routing::single(pools)
                .with_compression(self.compression.clone())
                .with_trust(self.trust.clone()),
        );
    }

    /// Switch to the tables of a new snapshot, handing the pools of woken
    /// groups to the requests waiting for them (section 7.4).
    pub fn apply(&self, routing: routing::Routing) {
        let pools = routing.group_pools();
        let routing = Arc::new(routing);
        let previous = std::mem::replace(
            &mut *self.current.write().expect("pools poisoned"),
            Arc::clone(&routing),
        );

        // Section 4.21: the WebSockets of a detour the new tables no
        // longer have are closed, as a drain closes a release's.

        for server in previous.servers() {
            if server.is_detour() && routing.server_named(server.name()).is_none() {
                server.end_relays();
            }
        }

        wake::wakes().publish(&pools);
    }
}

/// A bound, listening socket handed to the edge: a TCP one, or a Unix
/// socket (section 4.2).
#[derive(Debug)]
pub enum Socket {
    /// A TCP listener.
    Tcp(std::net::TcpListener),
    /// A Unix socket listener.
    Unix(std::os::unix::net::UnixListener),
}

impl Socket {
    /// The address the socket is bound to, as a listener is named.
    pub fn address(&self) -> std::io::Result<Address> {
        match self {
            Self::Tcp(listener) => listener.local_addr().map(Address::from),
            Self::Unix(listener) => unix_address(&listener.local_addr()?),
        }
    }

    /// Another descriptor of the same listening socket.
    pub fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Tcp(listener) => listener.try_clone().map(Self::Tcp),
            Self::Unix(listener) => listener.try_clone().map(Self::Unix),
        }
    }
}

impl std::os::fd::AsRawFd for Socket {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        match self {
            Self::Tcp(listener) => listener.as_raw_fd(),
            Self::Unix(listener) => listener.as_raw_fd(),
        }
    }
}

impl From<std::os::fd::OwnedFd> for Socket {
    /// A listening socket from its descriptor, told apart by the family
    /// of the address it is bound to rather than by where it comes in a
    /// list, so a changed order or a mix of kinds is never misread. A
    /// descriptor whose address cannot be read is taken as TCP, and
    /// fails as one where it is used.
    fn from(fd: std::os::fd::OwnedFd) -> Self {
        let unix = std::os::unix::net::UnixListener::from(fd);

        // getsockname on a socket of another family gives an address
        // that is not a Unix one, which the standard library refuses.

        match unix.local_addr() {
            Ok(_) => Self::Unix(unix),
            Err(_) => Self::Tcp(std::net::TcpListener::from(std::os::fd::OwnedFd::from(
                unix,
            ))),
        }
    }
}

/// The address of a Unix socket listener from what it is bound to: its
/// path, which is absolute since it was bound by one.
fn unix_address(bound: &std::os::unix::net::SocketAddr) -> std::io::Result<Address> {
    bound
        .as_pathname()
        .map(|path| Address::Unix(path.to_path_buf()))
        .ok_or_else(|| std::io::Error::other("the Unix socket listener is bound to no path"))
}

/// A listener handed to the edge by the daemon, with whether it carries TLS.
pub struct Inherited {
    /// The bound, listening socket.
    pub listener: Socket,
    /// Terminate TLS with the certificates of the snapshot's hosts; a
    /// Unix socket never does.
    pub tls: bool,
    /// The listener is a tunnel's (section 13.18), with this name.
    pub tunnel: Option<String>,
}

/// A listener could not be bound, most often because the port is in use.
#[derive(Debug, thiserror::Error)]
#[error("cannot listen on {address}: {source}")]
pub struct BindError {
    /// The address that could not be bound.
    pub address: SocketAddr,
    /// What the operating system said.
    #[source]
    pub source: std::io::Error,
}

/// What every connection shares.
struct Shared {
    pools: Arc<Pools>,
    request_ids: errors::RequestIds,
    development: bool,
    /// Where a development run's responses link to (section 4.20).
    links: Arc<development::Links>,
    /// Where a development run keeps its request records (section 11.7).
    recorder: Option<Arc<recorder::Recorder>>,
    /// Draws the panels the reserved prefix answers (section 4.20),
    /// made when first asked for, once the dashboard's address is known.
    renderer: std::sync::OnceLock<panels::Renderer>,
    /// The pages whose policy kept the toolbar out, each said once.
    warned: toolbar::Warned,
    occasions: occasions::Setting,
    access_log: Arc<access::AccessLog>,
    /// The node's limits in force, which a snapshot may replace.
    limits: RwLock<Arc<Limits>>,
    /// Each listener's limits in force, in listener order: the node's
    /// with the listener's own laid over them (section 4.18).
    tuning: Vec<RwLock<Arc<Tuning>>>,
    /// The listeners' addresses, in listener order, by which a snapshot
    /// names them.
    addresses: Vec<Address>,
    /// Where plain HTTP requests are redirected instead of being served.
    redirect_to: Option<SocketAddr>,
    /// The port of the first TLS listener, for hosts that insist on HTTPS.
    https_port: Option<u16>,
    /// How far the edge is into stopping (section 13.3): closing tells
    /// every connection to finish after its response while the listeners
    /// keep accepting, and draining stops the accept loops too.
    draining: tokio::sync::watch::Sender<Phase>,
    /// Cloned for each connection accepted and dropped when it ends, so
    /// a drain can wait for the count to come back to one.
    connections: Arc<()>,
    /// Each listener's connection counts and limits (section 4.18), in
    /// listener order.
    admission: Vec<Arc<connections::Connections>>,
    /// Where upload routes store files (section 4.11).
    spool: Option<Arc<uploads::Spool>>,
    /// Claimed crawlers' confirmed names (section 4.14), kept across
    /// snapshots.
    verifier: Arc<classify::Verifier>,
    /// The rate limits' buckets (section 4.15), kept across snapshots.
    buckets: ratelimit::Buckets,
    /// The listeners that are tunnels' (sections 13.17 and 13.18).
    tunnels: Vec<TunnelServed>,
}

/// Stops an edge accepting and lets its connections finish (section
/// 13.4): what the daemon asks of an edge it replaces or shuts down.
#[derive(Clone)]
pub struct Drainer {
    shared: Arc<Shared>,
}

/// How far an edge is into stopping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Accepting and serving as usual.
    Serving,
    /// Section 13.3: still accepting, but every connection finishes after
    /// the response in flight (with GOAWAY on HTTP/2), so clients with
    /// keep-alive connections reconnect, to another node when a load
    /// balancer is in front.
    Closing,
    /// No longer accepting; the requests in flight finish.
    Draining,
}

impl Shared {
    /// The limits in force now on a listener, for a connection it is
    /// accepting.
    fn tuning(&self, listener: usize) -> Arc<Tuning> {
        Arc::clone(&self.tuning[listener].read().expect("tuning poisoned"))
    }

    /// The tunnel's listener, when `local` is the address of one.
    fn tunnel_on(&self, local: &Address) -> Option<&TunnelServed> {
        self.tunnels.iter().find(|tunnel| tunnel.address == *local)
    }

    /// What the listener at `local` is called wherever a listener is
    /// named: its address, `unix:` and its path for a Unix socket, or a
    /// tunnel's name.
    fn listener_name(&self, local: &Address) -> String {
        match self.tunnel_on(local) {
            Some(tunnel) => tunnel.name.clone(),
            None => local.to_string(),
        }
    }
}

/// Changes an edge's limits while it runs (section 4.6): what a snapshot
/// that carries them does.
#[derive(Clone)]
pub struct LimitsControl {
    shared: Arc<Shared>,
}

impl LimitsControl {
    /// The node's limits in force now.
    pub fn current(&self) -> Arc<Limits> {
        Arc::clone(&self.shared.limits.read().expect("limits poisoned"))
    }

    /// Put new limits in force: connections accepted from now on take
    /// them, the listeners' connection limits, the limit on the requests
    /// that wait for a worker and the spool's quota change at once, and
    /// connections already open keep what they had.
    ///
    /// A listener named in `listeners` has its own laid over the node's
    /// (section 4.18); the others have the node's.
    pub fn apply(
        &self,
        limits: Limits,
        listeners: &std::collections::HashMap<Address, ListenerLimits>,
    ) {
        let shared = &self.shared;

        for (index, address) in shared.addresses.iter().enumerate() {
            let own = listeners
                .get(address)
                .map_or_else(|| limits.clone(), |own| own.over(&limits));

            // Section 13.18: a tunnel listener's own limits are laid
            // over the node's as any listener's are, and its idle wait
            // for the agent is never below the floor.

            let own = match shared.tunnel_on(address) {
                Some(_) => tunnel_limits(&own),
                None => own,
            };

            shared.admission[index].set_limits(own.max_connections, own.max_connections_per_client);
            *shared.tuning[index].write().expect("tuning poisoned") = Arc::new(Tuning::new(own));
        }

        if let Some(spool) = &shared.spool {
            spool.set_quota((limits.spool_quota > 0).then_some(limits.spool_quota));
        }

        queue::edge().set_limit(limits.max_queued_requests);
        *shared.limits.write().expect("limits poisoned") = Arc::new(limits);
    }
}

impl Drainer {
    /// Section 13.3: keep accepting, but have every connection, those
    /// accepted from now on included, close after the response in flight
    /// (with GOAWAY on HTTP/2) and at once when idle, so clients with
    /// keep-alive connections reconnect before the drain. Nothing is
    /// waited for.
    pub fn announce(&self) {
        self.shared.draining.send_if_modified(|phase| {
            let announced = *phase == Phase::Serving;

            if announced {
                *phase = Phase::Closing;
            }

            announced
        });
    }

    /// How many connections are open, for what a stop reports.
    pub fn open_connections(&self) -> usize {
        Arc::strong_count(&self.shared.connections).saturating_sub(1)
    }

    /// Stop accepting, let the requests in flight finish and close idle
    /// keep-alive connections (with GOAWAY on HTTP/2), waiting at most
    /// `grace` for them. Returns whether every connection finished in
    /// time; connections handed over to WebSockets are not waited for.
    pub async fn drain(&self, grace: Duration) -> bool {
        let _ = self.shared.draining.send_replace(Phase::Draining);
        let deadline = tokio::time::Instant::now() + grace;

        while Arc::strong_count(&self.shared.connections) > 1 {
            if tokio::time::Instant::now() >= deadline {
                self.shared.access_log.cutting();
                return false;
            }

            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        true
    }
}

/// How a TLS listener chooses the certificate it presents.
#[derive(Clone)]
enum Tls {
    /// The one certificate of a development server.
    Single(TlsAcceptor),
    /// The hosts' certificates under the daemon, chosen for each
    /// connection once its ClientHello has been read.
    Hosts(Arc<tls::Resolver>),
}

/// A Unix socket listener as its accept loop has it (section 4.2).
struct UnixBound {
    listener: tokio::net::UnixListener,
    /// What the listener is named by: `unix:` and its path.
    address: Address,
    /// The socket is a detour's run's (section 13.12), reached by the
    /// daemon's edge alone, whose word on how a request reached it is
    /// believed.
    detour: bool,
}

/// The Server-Timing metric that marks a response to a request carrying
/// a detour's preview which the detour's paths sent to the serving
/// release, named in its description (issue 909).
pub const SERVED_ELSEWHERE: &str = "muru-release";

/// A bound edge, ready to run.
pub struct Edge {
    listeners: Vec<(TcpListener, SocketAddr, Option<Tls>)>,
    /// The Unix socket listeners: a daemon's edge's, a `muructl serve`
    /// process's, or the one a detour's run serves on.
    unix: Vec<UnixBound>,
    local: SocketAddr,
    shared: Arc<Shared>,
}

/// Bind a TCP listener as the standard library does, its address
/// reusable at once after a restart, with the system's largest backlog
/// in place of the library's 128 (section 4.2, issue 1355).
pub fn bind_tcp(address: SocketAddr) -> std::io::Result<std::net::TcpListener> {
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(address),
        socket2::Type::STREAM,
        Some(socket2::Protocol::TCP),
    )?;
    socket.set_reuse_address(true)?;
    socket.bind(&address.into())?;
    socket.listen(muru_common::listen::BACKLOG)?;

    Ok(socket.into())
}

/// [`bind_tcp`] for the runtime.
fn bind_tcp_async(address: SocketAddr) -> std::io::Result<TcpListener> {
    let listener = bind_tcp(address)?;
    listener.set_nonblocking(true)?;
    TcpListener::from_std(listener)
}

impl Edge {
    /// Bind the listeners and prepare the worker pools.
    pub async fn bind(config: Config) -> anyhow::Result<Self> {
        let http = bind_tcp_async(config.listen).map_err(|source| BindError {
            address: config.listen,
            source,
        })?;
        Self::with_listener(config, http).await
    }

    /// Prepare the edge on listeners bound elsewhere: the daemon creates
    /// the listening sockets and hands them to the edge process (section
    /// 2.3), so the edge can be replaced without refusing connections. TLS
    /// listeners take their certificates from the resolver, which each
    /// snapshot fills and which chooses one for each connection.
    pub async fn adopt(
        config: Config,
        inherited: Vec<Inherited>,
        resolver: Arc<tls::Resolver>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !inherited.is_empty(),
            "the edge needs at least one listener"
        );
        let mut listeners = Vec::new();
        let mut unix = Vec::new();
        let mut tunnels = Vec::new();

        for inherited in inherited {
            // Section 13.18: a tunnel listener is one of the set, told
            // from the others by the name it was handed over with.

            if let Some(name) = inherited.tunnel {
                tunnels.push(TunnelServed {
                    address: inherited.listener.address()?,
                    name,
                    gate: None,
                    trust: proxy::Trust::tunnel(),
                });
            }

            match inherited.listener {
                Socket::Tcp(listener) => {
                    listener.set_nonblocking(true)?;
                    let listener = TcpListener::from_std(listener)?;
                    let tls = inherited.tls.then(|| Tls::Hosts(Arc::clone(&resolver)));
                    listeners.push((listener, tls));
                }
                Socket::Unix(listener) => unix.push(unix_bound(listener, false)?),
            }
        }

        Self::with_listeners(config, listeners, unix, tunnels).await
    }

    async fn with_listener(config: Config, http: TcpListener) -> anyhow::Result<Self> {
        Self::with_listeners(config, vec![(http, None)], Vec::new(), Vec::new()).await
    }

    /// Prepare the edge on a Unix socket bound elsewhere and no TCP
    /// listener of its own: a `muructl serve` process told to listen on
    /// one (section 13.9), or with `detour` a detour's run, which binds
    /// its socket before its workers start so the daemon can check it
    /// (section 13.12). It takes HTTP/1.1 and HTTP/2 by prior knowledge
    /// alike, told apart by the connection preface, and never TLS.
    pub async fn bind_unix(
        config: Config,
        listener: std::os::unix::net::UnixListener,
        detour: bool,
    ) -> anyhow::Result<Self> {
        let unix = vec![unix_bound(listener, detour)?];
        Self::with_listeners(config, Vec::new(), unix, Vec::new()).await
    }

    async fn with_listeners(
        config: Config,
        mut listeners: Vec<(TcpListener, Option<Tls>)>,
        mut unix: Vec<UnixBound>,
        mut tunnels: Vec<TunnelServed>,
    ) -> anyhow::Result<Self> {
        let local = match listeners.first() {
            Some((listener, _)) => listener.local_addr()?,
            None => UNIX_ADDRESS,
        };

        let mut redirect_to = None;

        // Every listener is bound before the workers are connected, so a
        // client that finds one port open finds them all open.

        if let Some(secure) = config.https {
            let listener = bind_tcp_async(secure.listen).map_err(|source| BindError {
                address: secure.listen,
                source,
            })?;

            if secure.only {
                redirect_to = Some(listener.local_addr()?);
            }

            listeners.push((
                listener,
                Some(Tls::Single(TlsAcceptor::from(secure.config))),
            ));
        }

        // Sections 13.17 and 13.18: the listener of a tunnel this
        // process binds itself was bound before the tunnel's agent
        // started, and comes after the process's own.

        if let Some(tunnel) = config.tunnel {
            let address = tunnel.listener.address()?;

            match tunnel.listener.try_clone()? {
                Socket::Tcp(listener) => {
                    listener.set_nonblocking(true)?;
                    listeners.push((TcpListener::from_std(listener)?, None));
                }
                Socket::Unix(listener) => unix.push(unix_bound(listener, false)?),
            }

            tunnels.push(TunnelServed {
                address,
                name: tunnel.name,
                gate: tunnel.gate,
                trust: proxy::Trust::tunnel(),
            });
        }

        queue::edge().set_limit(config.limits.max_queued_requests);

        let pools = Arc::new(Pools {
            current: RwLock::new(Arc::new(
                routing::Routing::single(
                    routing::AppPools::connect(
                        &config.app,
                        &config.release,
                        &config.sockets,
                        &config.groups,
                        &config.mounts,
                        routing::RedirectFlags {
                            accel_redirect: config.accel_redirect,
                            cgi_local_redirect: config.cgi_local_redirect,
                        },
                        &link::Kept::default(),
                    )
                    .await?
                    .with_errors(Arc::clone(&config.errors))
                    .with_grpc_web(&config.grpc_web_origins)
                    .with_static_dirs(config.static_dirs.clone())
                    .with_limits(config.asked)
                    .with_queue_limits(config.max_queued_requests, 0)
                    .with_requests(&config.requests)
                    .map_err(anyhow::Error::msg)?
                    .with_rewrite(&config.rewrite)
                    .map_err(anyhow::Error::msg)?
                    .with_classes(Arc::clone(&config.client_classes)),
                )
                .with_compression(config.compression.clone())
                .with_trust(config.trust.clone()),
            )),
            compression: config.compression.clone(),
            trust: config.trust.clone(),
            previews: preview::Tokens::default(),
        });
        let access_log = Arc::new(access::AccessLog::new(config.access_log)?);

        let mut bound = Vec::with_capacity(listeners.len());

        for (listener, acceptor) in listeners {
            let address = listener.local_addr()?;
            bound.push((listener, address, acceptor));
        }

        let https_port = bound
            .iter()
            .find(|(_, _, acceptor)| acceptor.is_some())
            .map(|(_, address, _)| address.port());

        // The Unix listeners come after the TCP ones in the listeners'
        // admission and tuning.

        let addresses: Vec<Address> = bound
            .iter()
            .map(|(_, address, _)| Address::Tcp(*address))
            .chain(unix.iter().map(|unix| unix.address.clone()))
            .collect();
        let tunnel_at =
            |address: &Address| tunnels.iter().find(|tunnel| tunnel.address == *address);

        let admission = addresses
            .iter()
            .map(|address| {
                Arc::new(connections::Connections::new(
                    match tunnel_at(address) {
                        Some(tunnel) => tunnel.name.clone(),
                        None => address.to_string(),
                    },
                    config.limits.max_connections,
                    config.limits.max_connections_per_client,
                ))
            })
            .collect();

        let tuning = addresses
            .iter()
            .map(|address| {
                RwLock::new(Arc::new(Tuning::new(match tunnel_at(address) {
                    Some(_) => tunnel_limits(&config.limits),
                    None => config.limits.clone(),
                })))
            })
            .collect();

        Ok(Self {
            listeners: bound,
            unix,
            local,
            shared: Arc::new(Shared {
                pools,
                request_ids: errors::RequestIds::new(),
                development: config.development,
                links: Arc::default(),
                recorder: config.recorder.filter(|_| config.development),
                renderer: std::sync::OnceLock::new(),
                warned: toolbar::Warned::default(),
                occasions: config.occasions,
                access_log,
                tuning,
                addresses,
                limits: RwLock::new(Arc::new(config.limits)),
                redirect_to,
                https_port,
                draining: tokio::sync::watch::channel(Phase::Serving).0,
                connections: Arc::new(()),
                admission,
                spool: config.spool,
                verifier: classify::Verifier::new(),
                buckets: config
                    .rate_buckets
                    .as_deref()
                    .and_then(|path| {
                        ratelimit::Buckets::shared(path)
                            .map_err(|error| {
                                tracing::warn!(
                                    %error,
                                    path = %path.display(),
                                    "the shared rate limit buckets are unusable; this process keeps its own"
                                );
                            })
                            .ok()
                    })
                    .unwrap_or_default(),
                tunnels,
            }),
        })
    }

    /// Every listener's connection samples (section 4.18), for metrics.
    pub fn connection_samples(&self) -> Vec<metrics::Sample> {
        self.shared.connection_samples()
    }

    /// A handle that stops this edge accepting and drains its connections.
    pub fn drainer(&self) -> Drainer {
        Drainer {
            shared: Arc::clone(&self.shared),
        }
    }

    /// A handle that changes the limits while the edge runs.
    pub fn limits(&self) -> LimitsControl {
        LimitsControl {
            shared: Arc::clone(&self.shared),
        }
    }

    /// A handle that reports every listener's connection counts.
    pub fn connections(&self) -> ConnectionCounts {
        ConnectionCounts {
            shared: Arc::clone(&self.shared),
        }
    }
}

/// Reports the connection counts of an edge's listeners, for the edge
/// process's metrics once the edge itself has been consumed by `run`.
#[derive(Clone)]
pub struct ConnectionCounts {
    shared: Arc<Shared>,
}

impl ConnectionCounts {
    /// Every listener's connection samples (section 4.18), with what the
    /// upload spool holds (section 4.11).
    pub fn samples(&self) -> Vec<metrics::Sample> {
        self.shared.connection_samples()
    }
}

impl Shared {
    fn connection_samples(&self) -> Vec<metrics::Sample> {
        let mut samples: Vec<metrics::Sample> = self
            .admission
            .iter()
            .flat_map(|connections| connections.samples())
            .collect();

        if let Some(spool) = &self.spool {
            samples.extend(spool.samples());
        }

        for gate in self
            .tunnels
            .iter()
            .filter_map(|tunnel| tunnel.gate.as_ref())
        {
            samples.extend(gate.samples());
        }

        samples
    }
}

impl Edge {
    /// The address the first listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// The address of the first TLS listener, when there is one.
    pub fn https_addr(&self) -> Option<SocketAddr> {
        self.listeners
            .iter()
            .find(|(_, _, acceptor)| acceptor.is_some())
            .map(|(_, address, _)| *address)
    }

    /// Every listener's address and whether it carries TLS, the Unix
    /// socket listeners after the TCP ones.
    pub fn listeners(&self) -> Vec<(Address, bool)> {
        self.listeners
            .iter()
            .map(|(_, address, acceptor)| (Address::Tcp(*address), acceptor.is_some()))
            .chain(self.unix.iter().map(|unix| (unix.address.clone(), false)))
            .collect()
    }

    /// Where a development run's responses link to: the dashboard, once
    /// it is named (section 4.20).
    pub fn links(&self) -> Arc<development::Links> {
        Arc::clone(&self.shared.links)
    }

    /// The access log, for the dashboard and the CLI.
    pub fn access_log(&self) -> Arc<access::AccessLog> {
        Arc::clone(&self.shared.access_log)
    }

    /// The worker pools, for switching releases while running.
    pub fn pools(&self) -> Arc<Pools> {
        Arc::clone(&self.shared.pools)
    }

    /// Accept connections on every listener until one fails or the edge
    /// is drained.
    pub async fn run(self) -> anyhow::Result<()> {
        // Section 11.1: the pools' utilization is sampled every second, for
        // its average over the last half minute.

        let pools = Arc::clone(&self.shared.pools);
        let sampler = tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(1));

            loop {
                every.tick().await;
                metrics::UTILIZATION.sample(&pools.current());
            }
        });

        // Section 4.18: idle connections close sooner on a listener that is
        // nearly full.

        let admission = self.shared.admission.clone();
        let relief = tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(1));

            loop {
                every.tick().await;

                for connections in &admission {
                    connections.tick();
                }
            }
        });

        // Issue 1292: the edge's own heartbeat, on the runtime that runs
        // the requests.

        let heartbeat = tokio::spawn(health::HEALTH.beat());

        let unix_index = self.listeners.len();
        let mut accepting: Vec<futures::future::BoxFuture<'static, anyhow::Result<()>>> = self
            .listeners
            .into_iter()
            .enumerate()
            .map(|(index, (listener, address, acceptor))| {
                Box::pin(accept(
                    listener,
                    address,
                    acceptor,
                    Arc::clone(&self.shared),
                    index,
                )) as futures::future::BoxFuture<'static, anyhow::Result<()>>
            })
            .collect();

        for (index, unix) in self.unix.into_iter().enumerate() {
            accepting.push(Box::pin(accept_unix(
                unix,
                Arc::clone(&self.shared),
                unix_index + index,
            )));
        }

        let served = futures::future::try_join_all(accepting).await.map(|_| ());
        sampler.abort();
        relief.abort();
        heartbeat.abort();
        served
    }
}

/// A listener's accept loop as a drain sees it: the listener, and a share
/// of the edge's connection count held until the listener is closed.
/// Fields drop in order, so the listener closes first.
struct Accepting<L = TcpListener> {
    listener: L,
    _token: Arc<()>,
}

/// Accept connections on one listener, completing the TLS handshake first
/// when it has an acceptor, and serve each on its own task, until the
/// edge drains: the listener is then dropped, and whatever waits in its
/// backlog is accepted by the process that holds it next.
async fn accept(
    listener: TcpListener,
    local: SocketAddr,
    acceptor: Option<Tls>,
    shared: Arc<Shared>,
    index: usize,
) -> anyhow::Result<()> {
    let mut draining = shared.draining.subscribe();
    let admission = Arc::clone(&shared.admission[index]);
    let on = Arc::new(Local {
        listener: Address::Tcp(local),
        address: local,
        detour: false,
    });

    // The loop counts as a connection while it runs, so a drain waits for
    // it to see the drain: a connection accepted as the drain begins is
    // counted before the loop lets go, and the drain returns only once
    // the listener is closed. The listener is dropped before the token.

    let accepting = Accepting {
        listener,
        _token: Arc::clone(&shared.connections),
    };
    let mut failures = muru_common::accept::Failures::new();

    loop {
        if *draining.borrow() == Phase::Draining {
            return Ok(());
        }

        let accepted = tokio::select! {
            accepted = accepting.listener.accept() => accepted,
            _ = draining.wait_for(|phase| *phase == Phase::Draining) => return Ok(()),
        };

        // Issue 1356: a failed accept is not the end of the listener.

        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                accept_failed(error, &mut failures, &on.listener, &shared, &mut draining).await?;
                continue;
            }
        };

        let _ = stream.set_nodelay(true);
        let accepted = Instant::now();
        let shared = Arc::clone(&shared);

        // A listener on [::] gives an IPv4 client as an IPv4-mapped IPv6
        // address. Everything from here on, trust and limits and what
        // the logs and the application are told, has the IPv4 address.

        let peer = Peer::Tcp(proxy::canonical(peer));
        let on = Arc::clone(&on);

        // Section 4.18: a client over its share is closed at once; a full
        // listener gives the new connection the place of an idle one, and
        // with none idle answers 503 while the reserve lasts and closes
        // beyond it, pausing a moment before the next accept. The limits
        // current now are the connection's for its life.

        let trusted = match shared.tunnel_on(&on.listener) {
            Some(tunnel) => tunnel.trust.trusts(&peer),
            None => shared.pools.current().trust_on(&on.listener).trusts(&peer),
        };

        let tuning = shared.tuning(index);
        let idle = tuning.idle(trusted);

        let guard = match admission.admit(peer.address().ip(), trusted, idle) {
            connections::Admission::Accept(guard) => guard,
            connections::Admission::ClientLimit => {
                tracing::debug!(%peer, "connection closed: the client holds its share");
                drop(stream);
                continue;
            }
            connections::Admission::Overloaded => {
                tokio::spawn(overloaded(
                    stream,
                    Arc::clone(&admission),
                    acceptor.is_none(),
                ));
                continue;
            }
            connections::Admission::Paused => {
                drop(stream);
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };

        // Counted here, before the task starts, so a drain that begins
        // between the two still waits for this connection.

        let token = Arc::clone(&shared.connections);

        match acceptor.clone() {
            None => {
                tokio::spawn(async move {
                    // Section 6.13: a listener may keep cleartext HTTP/2
                    // to some clients.

                    if !shared.pools.current().allows_h2c(&on.listener, &peer) {
                        let opens = opens_http2(&stream, tuning.limits.header_read_timeout);

                        match unless_told(&guard, opens).await {
                            Some(false) => {}
                            Some(true) => return refuse_http2(stream).await,
                            None => return,
                        }
                    }

                    // Section 11.7: the connection's ID, from the request ID
                    // generator.

                    let connection = Arc::new(development::Connection::new(
                        shared.request_ids.next(),
                        accepted,
                        false,
                    ));
                    let socket = stream.as_raw_fd();
                    serve(
                        stream, socket, peer, on, None, shared, tuning, token, guard, trusted,
                        connection,
                    )
                    .await;
                });
            }
            Some(acceptor) => {
                tokio::spawn(async move {
                    // A client that never finishes its handshake is cut off
                    // as one that never finishes its request head would be.

                    // Until then its place is not given away.

                    let head_timeout = tuning.limits.header_read_timeout;
                    let held = guard.activity().hold();
                    let handshake = tokio::time::timeout(head_timeout, async {
                        // Section 4.14: the ClientHello's fingerprint, read
                        // before the handshake takes it.

                        let ja4 = ja4::peek(&stream, head_timeout).await;
                        handshake(acceptor, stream, &local)
                            .await
                            .map(|stream| (stream, ja4))
                    })
                    .await;

                    drop(held);

                    // Section 11.1: every handshake is counted by its result.

                    let listener = local.to_string();
                    let metrics = shared.access_log.metrics();

                    match handshake {
                        Ok(Ok((stream, ja4))) => {
                            metrics.count_tls_handshake(&listener, "completed");
                            let mut info = tls::info(stream.get_ref().1);
                            info.ja4 = ja4.unwrap_or_default();
                            let connection = Arc::new(development::Connection::new(
                                shared.request_ids.next(),
                                accepted,
                                true,
                            ));
                            let socket = stream.get_ref().0.as_raw_fd();
                            serve(
                                stream,
                                socket,
                                peer,
                                on,
                                Some(info),
                                shared,
                                tuning,
                                token,
                                guard,
                                trusted,
                                connection,
                            )
                            .await;
                        }
                        Ok(Err(error)) => {
                            metrics.count_tls_handshake(&listener, "failed");
                            tracing::debug!(%peer, %error, "TLS handshake failed");
                        }
                        Err(_) => {
                            metrics.count_tls_handshake(&listener, "timed_out");
                            tracing::debug!(%peer, "TLS handshake timed out");
                        }
                    }
                });
            }
        }
    }
}

/// Take note of a failed accept on a listener (section 4.18, issue 1356).
/// A failure of the one connection, or a shortage of descriptors or
/// memory, is counted and logged, no more often than every ten seconds
/// for a listener, and the loop goes on, so the connections the edge
/// holds are served: after a shortage it waits a moment first, the
/// connection it could not take being still in the backlog, and a drain
/// ends that wait. Only a failure of the listening socket itself is an
/// error, which ends the loop and the edge.
async fn accept_failed(
    error: std::io::Error,
    failures: &mut muru_common::accept::Failures,
    listener: &Address,
    shared: &Shared,
    draining: &mut tokio::sync::watch::Receiver<Phase>,
) -> anyhow::Result<()> {
    let Some(retry) = failures.failed(&error) else {
        return Err(anyhow::Error::from(error).context(format!("accepting on {listener} failed")));
    };

    shared
        .access_log
        .metrics()
        .count_accept_failure(&listener.to_string(), retry.failure.label());

    if let Some(report) = retry.report {
        tracing::warn!("a connection to {listener} could not be accepted: {report}");
    }

    if let Some(pause) = retry.pause {
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            _ = draining.wait_for(|phase| *phase == Phase::Draining) => {}
        }
    }

    Ok(())
}

/// A listener as the connections it accepts know it.
struct Local {
    /// What names the listener: its address, or `unix:` and its path.
    listener: Address,
    /// The listener as an address, for what has to be one: its own, or
    /// the placeholder a Unix socket is given.
    address: SocketAddr,
    /// A detour's run's socket (section 13.12).
    detour: bool,
}

/// A Unix socket bound elsewhere as a listener of the edge.
fn unix_bound(
    listener: std::os::unix::net::UnixListener,
    detour: bool,
) -> anyhow::Result<UnixBound> {
    let address = unix_address(&listener.local_addr()?)?;
    listener.set_nonblocking(true)?;

    Ok(UnixBound {
        listener: tokio::net::UnixListener::from_std(listener)?,
        address,
        detour,
    })
}

/// Answer a connection a full listener cannot take with 503, when it is
/// cleartext, and close it (section 4.18): the answer is written and the
/// write side closed, then whatever the client sent is read until it
/// closes too, so the client sees the answer rather than a reset.
async fn overloaded<S>(mut stream: S, admission: Arc<connections::Connections>, plain: bool)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    admission.overload_started();

    if plain {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            stream.write_all(connections::OVERLOADED).await?;
            stream.shutdown().await?;
            let mut sink = [0u8; 4096];

            while stream.read(&mut sink).await? > 0 {}

            Ok::<(), std::io::Error>(())
        })
        .await;
    }

    drop(stream);
    admission.overload_finished();
}

/// Accept connections on a Unix socket listener and serve each on its
/// own task, until the edge drains. Every connection comes from the one
/// peer with no address, a front proxy or the daemon's edge, so each is
/// admitted as a proxy's whether or not its headers are trusted (section
/// 4.18): it takes a proxy's share of connections and keep-alive. Its
/// forwarding headers are applied only where `unix` is trusted.
async fn accept_unix(unix: UnixBound, shared: Arc<Shared>, index: usize) -> anyhow::Result<()> {
    let mut draining = shared.draining.subscribe();
    let admission = Arc::clone(&shared.admission[index]);
    let on = Arc::new(Local {
        listener: unix.address,
        address: UNIX_ADDRESS,
        detour: unix.detour,
    });

    // As a TCP listener's loop does, this one counts as a connection
    // while it runs, the listener dropped before the count.

    let accepting = Accepting {
        listener: unix.listener,
        _token: Arc::clone(&shared.connections),
    };
    let mut failures = muru_common::accept::Failures::new();

    loop {
        if *draining.borrow() == Phase::Draining {
            return Ok(());
        }

        let accepted = tokio::select! {
            accepted = accepting.listener.accept() => accepted,
            _ = draining.wait_for(|phase| *phase == Phase::Draining) => return Ok(()),
        };

        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error) => {
                accept_failed(error, &mut failures, &on.listener, &shared, &mut draining).await?;
                continue;
            }
        };

        let accepted = Instant::now();
        let shared = Arc::clone(&shared);
        let on = Arc::clone(&on);

        let tuning = shared.tuning(index);

        let guard = match admission.admit(UNIX_ADDRESS.ip(), true, tuning.idle(true)) {
            connections::Admission::Accept(guard) => guard,
            connections::Admission::Overloaded => {
                tokio::spawn(overloaded(stream, Arc::clone(&admission), true));
                continue;
            }
            _ => {
                drop(stream);
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
        };

        let token = Arc::clone(&shared.connections);

        tokio::spawn(async move {
            // Section 6.13: a listener may keep cleartext HTTP/2 to some
            // peers, or with an empty list to none. A Unix socket cannot
            // be looked at without reading, so what was read to tell is
            // put back in front of the stream.

            let socket = stream.as_raw_fd();
            let mut stream = Prefixed::new(stream);

            if !shared.pools.current().allows_h2c(&on.listener, &Peer::Unix) {
                let opens = stream.opens_http2(tuning.limits.header_read_timeout);

                match unless_told(&guard, opens).await {
                    Some(false) => {}
                    Some(true) => return refuse_http2(stream).await,
                    None => return,
                }
            }

            let connection = Arc::new(development::Connection::new(
                shared.request_ids.next(),
                accepted,
                false,
            ));
            serve(
                stream,
                socket,
                Peer::Unix,
                on,
                None,
                shared,
                tuning,
                token,
                guard,
                true,
                connection,
            )
            .await;
        });
    }
}

/// A stream with what was read from it ahead of time put back in front:
/// the reads give those bytes first, then the stream's own.
struct Prefixed<S> {
    read: Vec<u8>,
    given: usize,
    stream: S,
}

impl<S: AsyncRead + Unpin> Prefixed<S> {
    fn new(stream: S) -> Self {
        Self {
            read: Vec::new(),
            given: 0,
            stream,
        }
    }

    /// Whether the stream opens with the HTTP/2 preface, read within
    /// `timeout` and kept for whoever reads the stream next.
    async fn opens_http2(&mut self, timeout: Duration) -> bool {
        use tokio::io::AsyncReadExt as _;

        let reading = async {
            while self.read.len() < HTTP2_PREFACE.len() {
                let mut buffer = [0u8; HTTP2_PREFACE.len()];
                let wanted = HTTP2_PREFACE.len() - self.read.len();
                let read = self.stream.read(&mut buffer[..wanted]).await.ok()?;
                self.read.extend_from_slice(&buffer[..read]);

                if read == 0 || self.read[..] != HTTP2_PREFACE[..self.read.len()] {
                    return Some(false);
                }
            }

            Some(true)
        };

        tokio::time::timeout(timeout, reading)
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = &mut *self;

        if this.given < this.read.len() {
            let take = (this.read.len() - this.given).min(buffer.remaining());
            buffer.put_slice(&this.read[this.given..this.given + take]);
            this.given += take;
            return std::task::Poll::Ready(Ok(()));
        }

        std::pin::Pin::new(&mut this.stream).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.stream).poll_write(context, buffer)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

/// Complete a TLS handshake. Under the daemon the ClientHello is read
/// first, so the certificate can be chosen by the listener, the name the
/// client asks for and the address the connection arrived on.
async fn handshake(
    tls: Tls,
    stream: tokio::net::TcpStream,
    listener: &SocketAddr,
) -> std::io::Result<tokio_rustls::server::TlsStream<tokio::net::TcpStream>> {
    let resolver = match tls {
        Tls::Single(acceptor) => return acceptor.accept(stream).await,
        Tls::Hosts(resolver) => resolver,
    };

    let local = stream.local_addr()?.ip();
    let start = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), stream).await?;
    let config = resolver
        .config_for(
            start.client_hello().server_name(),
            &listener.to_string(),
            local,
        )
        .ok_or_else(|| std::io::Error::other("no host on the listener has a certificate"))?;

    start.into_stream(config).await
}

/// The connection preface an HTTP/2 client opens with (RFC 9113).
const HTTP2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// Whether a plain connection opens with the HTTP/2 preface, looked at
/// without taking it from the socket, within `timeout`.
async fn opens_http2(stream: &tokio::net::TcpStream, timeout: Duration) -> bool {
    let mut buffer = [0u8; HTTP2_PREFACE.len()];

    tokio::time::timeout(timeout, async {
        loop {
            let read = stream.peek(&mut buffer).await.ok()?;

            if read == 0 || buffer[..read] != HTTP2_PREFACE[..read] {
                return Some(false);
            }

            if read == HTTP2_PREFACE.len() {
                return Some(true);
            }

            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

/// What `looking` at a connection that is not served yet comes to, or
/// nothing when the connection is told to close first (section 4.18).
async fn unless_told<F: Future>(guard: &connections::Guard, looking: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        found = looking => Some(found),
        _ = guard.activity().told() => None,
    }
}

/// Answer a client that may not speak HTTP/2 in cleartext with 505, in
/// HTTP/1.1, and close.
async fn refuse_http2<S: AsyncWrite + Unpin>(mut stream: S) {
    use tokio::io::AsyncWriteExt as _;

    let _ = stream
        .write_all(
            b"HTTP/1.1 505 HTTP Version Not Supported\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
    let _ = stream.shutdown().await;
}

/// Serve one connection, cleartext or already inside TLS, with the
/// limits current when it was accepted. The token is the connection's
/// count towards a drain, held until it ends.
#[allow(clippy::too_many_arguments)] // one call site per listener kind, each argument a distinct fact
async fn serve<I>(
    io: I,
    socket: std::os::fd::RawFd,
    peer: Peer,
    on: Arc<Local>,
    tls: Option<pb::TlsInfo>,
    shared: Arc<Shared>,
    tuning: Arc<Tuning>,
    token: Arc<()>,
    guard: connections::Guard,
    trusted: bool,
    connection: Arc<development::Connection>,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let tls = tls.map(Arc::new);
    let scheme = if tls.is_some() { "https" } else { "http" };
    let redirect_to = shared.redirect_to.filter(|_| tls.is_none());
    let state = Arc::clone(&shared);
    let listener = shared.listener_name(&on.listener);
    let local = on.address;
    let limits = Arc::clone(&tuning.limits);

    // Section 4.18: an idle connection waits this long for its next
    // request, whatever its protocol. A request head that is arriving has
    // a time of its own.

    let keep_alive = tuning.idle(trusted);
    let max_requests = limits.max_requests_per_connection;
    let head_timeout = limits.header_read_timeout;
    let served = Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Set once the first request head has been read, which a drain waits
    // for (below) before it closes the connection.

    let (first_request, mut first_request_seen) = tokio::sync::watch::channel(false);

    // Section 11.1: when each request's first byte arrived, which hyper
    // does not say, noted as the connection is read.

    let activity = Arc::clone(guard.activity());
    let hears = Arc::clone(&activity);
    let mark = Arc::clone(activity.mark());
    let io = reading::Marked::new(io, Arc::clone(&mark));
    let mut watch = activity::Watch::new(Arc::clone(&activity), keep_alive, head_timeout, socket);
    let guard = Arc::new(guard);
    let place = Arc::clone(&guard);
    let service = service_fn(move |mut request: http::Request<Incoming>| {
        // Section 4.18: the connection is in use from here until the
        // response has been sent, or until the WebSocket that the request
        // opens has closed. That takes the connection's place along too,
        // since the connection ends here when it becomes a WebSocket.

        let busy = activity.begin();
        let http2 = request.version() == http::Version::HTTP_2;

        if request
            .extensions()
            .get::<hyper::upgrade::OnUpgrade>()
            .is_some()
        {
            request
                .extensions_mut()
                .insert(activity::Upgraded::new(busy.clone(), Arc::clone(&place)));
        }

        // The head has just been parsed. A connection of HTTP/1.x reads
        // one request at a time, so the bytes it began with are this
        // request's; HTTP/2's reads are shared by its requests.

        let read = mark
            .take()
            .filter(|_| request.version() < http::Version::HTTP_2);
        let shared = Arc::clone(&shared);
        let tls = tls.clone();
        let listener = listener.clone();
        let base_id = shared.request_ids.next();
        let served = Arc::clone(&served);
        let limits = Arc::clone(&limits);
        let connection = Arc::clone(&connection);
        let on = Arc::clone(&on);
        let _ = first_request.send_replace(true);

        // Issue 1359: the future is boxed on its own, so that its
        // memory, some 19 KB, goes back when the response head is made.
        // hyper otherwise keeps the room for it in the connection's own
        // state, for as long as the connection is open: under every
        // streaming response and every idle keep-alive connection.

        let answer = Box::pin(async move {
            // Section 4.6: answered as the parser answers one it refuses,
            // before the request is anything to route or to record.

            if reading::head_too_large(&request, limits.max_header_bytes) {
                return Ok::<_, Infallible>(reading::refuse_head());
            }

            // Section 11.7: the request's place on its connection, and in
            // a development run that keeps records, its headers as they
            // arrived, masked.

            let arrival = connection.arrive(shared.development);
            let request_headers = shared
                .recorder
                .as_ref()
                .map(|_| recorder::headers(request.headers()));

            // Section 4.7: forwarding headers from a trusted proxy say who
            // the client is and how it connected; from anyone else they
            // are removed.

            let routing = shared.pools.current();
            let (mut parts, body) = request.into_parts();

            // Section 4.5: the path is compared decoded, so it is brought
            // to its canonical spelling before anything looks at it, and
            // one that decoding would change the segments of is refused
            // once the request has a record to be refused in.

            let mut refused = paths::arrive(&mut parts).err().map(paths::refused);

            // Section 13.17: a request that arrived through a run's
            // tunnel meets the gate before anything else looks at it,
            // the toolbar's paths included. What the gate answers itself
            // is given once the request has a record.

            let through_tunnel = shared.tunnel_on(&on.listener);
            let gate = through_tunnel.and_then(|tunnel| tunnel.gate.as_ref());
            let mut gated = gate.and_then(|gate| gate.answer(&mut parts));

            // Issue 1329: through the tunnel the toolbar is for a browser
            // that entered by an entry link, and for no one else: not a
            // visitor to an open path, nor one under open access who has
            // not entered, who would read the run's request records.

            let entered = gate.map(|gate| gate.admits(&parts.headers));

            // Section 4.21: the daemon's edge tells a detour's run how each
            // request reached it, in a header only it sets. The header is
            // taken off before anything looks at the request, and believed
            // only on the run's own Unix socket, which the daemon's edge
            // alone reaches.

            let detour_run = on.detour;
            let via = detour::Via::take(&mut parts.headers, detour_run);
            let toolbar_for_request = toolbar::for_request(detour_run, via.as_ref());

            // Section 4.20: the reserved prefix is the edge's in a
            // development run that keeps records, answered from them before
            // routing, and never recorded. A detour's run answers it only
            // for a request that reached it by its preview.

            // Section 4.21: a detour's run puts its toolbar under the path of
            // the route that reached it, so the toolbar's requests match the
            // application's route as the page's do.

            let toolbar_base = via.as_ref().map_or("", |via| via.base.as_str());

            if let Some(recorder) = shared.recorder.as_ref()
                && gated.is_none()
                && let Some(within) = toolbar::reserved_under(parts.uri.path(), toolbar_base)
            {
                if !toolbar_for_request {
                    return Ok::<_, Infallible>(toolbar::not_found());
                }

                if entered == Some(false) {
                    return Ok::<_, Infallible>(toolbar::not_entered());
                }

                let tunnel_name = gate.and_then(|gate| gate.hostname());

                let hosts = match (through_tunnel, detour_run) {
                    (Some(_), _) => toolbar::Hosts::Tunnel(tunnel_name.as_deref()),
                    (None, true) => toolbar::Hosts::Any,
                    (None, false) => toolbar::Hosts::Run,
                };

                let renderer = shared
                    .renderer
                    .get_or_init(|| panels::Renderer::new(shared.links.dashboard()));
                return Ok::<_, Infallible>(toolbar::answer(
                    &parts,
                    within,
                    &shared.links,
                    recorder,
                    renderer,
                    hosts,
                ));
            }

            let forwarded = match through_tunnel {
                Some(tunnel) => tunnel.trust.resolve(&peer, &mut parts.headers),
                None => routing
                    .trust_on(&on.listener)
                    .resolve(&peer, &mut parts.headers),
            };

            // Section 4.19: a trusted proxy's own identifier for the
            // request stands, so its records and the edge's match.

            let base_id = forwarded.request_id.clone().unwrap_or(base_id);
            let accept_encoding = parts.headers.get(http::header::ACCEPT_ENCODING).cloned();
            let method = parts.method.clone();

            // A tunnel's public side is HTTPS alone, so a request
            // through it is taken as https when its agent does not say.

            let scheme: &'static str = match forwarded.scheme.as_deref() {
                Some("https") => "https",
                Some("http") => "http",
                _ if through_tunnel.is_some() => "https",
                _ => scheme,
            };

            let secure = tls.is_some() || scheme == "https";

            // Section 4.22: the preview paths are a daemon's edge's own,
            // on every host, before routing; they are not recorded, so a
            // token never reaches a log.

            if routing.takes_previews() && preview::reserved(parts.uri.path()) {
                return Ok(preview::answer(
                    &parts.method,
                    parts.uri.path(),
                    shared.pools.previews(),
                    secure,
                    |app, release| routing.preview_secret(app, release),
                ));
            }

            let redirect_to = redirect_to.filter(|_| !secure);

            // ADR 0142: an application is told an address for the peer
            // of a Unix socket too, the loopback placeholder.

            let client = forwarded.client.unwrap_or_else(|| peer.address());
            let proxy = forwarded.client.map(|_| peer);

            // Issue 1337: what is matched against the client, a class's
            // addresses, a rate limit's key and a maintenance window's
            // exemptions, knows the untrusted peer of a Unix socket from
            // a loopback client, as `trusted` does.

            let asker = peer.client(forwarded.client);

            // Section 4.14: the client's class, from the address and
            // headers the request arrived with, and the TLS fingerprint
            // when the client connected itself rather than through a
            // trusted proxy.

            let ja4 = tls
                .as_ref()
                .filter(|tls| proxy.is_none() && !tls.ja4.is_empty())
                .map(|tls| tls.ja4.as_str());
            let client_class = routing.classify(asker, &parts.headers, ja4, &shared.verifier);
            let client_target = parts
                .uri
                .path_and_query()
                .map_or_else(|| parts.uri.path().to_owned(), |target| target.to_string());
            let arrived = Instant::now();

            // Sections 4.3 and 4.5: the host the client asked for and the
            // path select the application, or refuse the request. With no
            // TLS listener there is nowhere to redirect to, so a host's
            // https_redirect is ignored. Section 4.10: a response that is
            // an internal redirect sends the request through routing
            // again as the application's sub-request, up to the hop limit.

            let mut host = forwarded.host.clone().or_else(|| {
                parts
                    .headers
                    .get(HOST)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned)
                    .or_else(|| parts.uri.host().map(str::to_owned))
            });

            // Sections 4.7 and 4.17: what the host and the route the
            // client's request names set for it besides where it goes,
            // the compression policy and the header rules.

            let mut site =
                routing.site(host.as_deref(), parts.uri.path(), &client_class, &listener);

            // Section 4.6: what the rules of the release that serves the
            // client's own request set for it besides its limits, its
            // compression settings and its response headers, which its
            // sub-requests keep.

            let mut ruled_compression: Option<compression::Compression> = None;
            let mut ruled_headers: Option<Arc<headers::Rules>> = None;

            // Section 11.1: the body's bytes are counted as they are read,
            // and each record of the request takes what was counted.

            let received = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let mut body = Some(body::RequestBody::new(body, Arc::clone(&received)));
            let mut origin: Option<routing::Origin> = None;
            let mut internal: Option<link::Internal> = None;
            let mut hops: Vec<String> = Vec::new();
            let mut merged = HeaderMap::new();
            let mut request_id = base_id.clone();
            let mut issued: Vec<String> = Vec::new();
            let mut preview_ignored = false;
            let mut scoped_out: Option<String> = None;
            let mut handling: Option<Handling> = None;
            let mut checks = 0usize;
            let mut admitted = false;

            // Section 4.23: what rewrite rules have made of the client's
            // request, and whether a route's have been tried, which
            // they are once.

            let mut rewrites: Option<link::Rewritten> = None;
            let mut route_rewritten = false;

            // Issue 1240: the client's body, while what an application
            // that redirected left unread of it is discarded.

            let mut settling: Option<link::Settling> = None;

            // Section 4.20: what a development run tells the browser,
            // gathered over every hop of the request.

            let noted = shared.development.then(|| {
                Arc::new(development::Request::new(
                    shared.recorder.clone(),
                    Arc::clone(&connection),
                ))
            });

            // Section 4.6: the limits of the route the client's own
            // request matched, over its host's and the node's, which its
            // sub-requests keep.

            let mut in_force = Arc::clone(&limits);

            let response = loop {
                let asking = routing::Client {
                    headers: &parts.headers,
                    peer: asker,
                    secure,
                    ids: &shared.request_ids,
                    client_class: &client_class,
                    host: host.as_deref(),
                    virtual_host: None,
                    like: None,
                    method: parts.method.as_str(),
                    ja4,
                    verifier: Some(&shared.verifier),
                };

                let decision = if route_rewritten && origin.is_none() {
                    routing.select_rewritten(
                        host.as_deref(),
                        parts.uri.path(),
                        &listener,
                        secure || shared.https_port.is_none(),
                        &asking,
                    )
                } else {
                    routing.select(
                        host.as_deref(),
                        parts.uri.path(),
                        &listener,
                        secure || shared.https_port.is_none(),
                        &asking,
                        origin.as_ref(),
                    )
                };

                // Section 4.23: a rule of the route sends the request to
                // another path of the host, and it is routed again as
                // the client's own request for that path: what a route
                // sets comes from the one it lands on.

                let decision = match decision {
                    routing::Decision::Rewrite { outcome } => {
                        route_rewritten = true;

                        if let Err(problem) = rewrite_request(
                            &mut parts,
                            &mut rewrites,
                            &outcome,
                            rewrite::Level::Route,
                            "",
                            host.as_deref(),
                        ) {
                            refused = Some(problem);
                        }

                        site = routing.site(
                            host.as_deref(),
                            parts.uri.path(),
                            &client_class,
                            &listener,
                        );
                        continue;
                    }
                    decision => decision,
                };

                if origin.is_none() && handling.is_none() {
                    let own = decision.request_limits();

                    if !own.is_empty() {
                        in_force = Arc::new(own.resolve(&limits));
                    }

                    if let routing::Decision::Serve { selection, .. } = &decision {
                        ruled_compression = selection
                            .rules
                            .compression
                            .as_deref()
                            .map(|choice| site.compression_with(choice));
                        ruled_headers.clone_from(&selection.rules.response_headers);
                    }
                }

                let compression = ruled_compression.as_ref().unwrap_or(site.compression);

                // Section 4.12: the error pages in force come from the
                // route, the release the request was routed to, the host
                // and the node.

                let located = match &decision {
                    routing::Decision::Serve { selection, .. } => {
                        Some((selection.app.as_str(), selection.release.as_str()))
                    }
                    routing::Decision::Static {
                        fallback: Some(selection),
                        ..
                    } => Some((selection.app.as_str(), selection.release.as_str())),
                    _ => None,
                };

                let errors = routing.errors_for(
                    host.as_deref(),
                    parts.uri.path(),
                    &client_class,
                    &listener,
                    located,
                );

                // Issue 724: a request the rate limits or the method
                // restrictions refuse is still the application's it was
                // routed to, in its record and the metrics, as one that
                // maintenance refuses is.

                let (app, release, group) = match &decision {
                    routing::Decision::Serve { selection, .. } => (
                        selection.app.clone(),
                        selection.release.clone(),
                        selection.group.clone(),
                    ),
                    _ => Default::default(),
                };

                // Section 4.14: the class the request ends with is the
                // application's own when the node's rules left it
                // default and one of the application's matched. The
                // record, the metrics and the application see that one;
                // routes and rate limits act on the node's.

                let ended = match &decision {
                    routing::Decision::Serve { selection, .. }
                    | routing::Decision::Static {
                        fallback: Some(selection),
                        ..
                    } => selection.client_class.clone(),
                    _ => None,
                }
                .unwrap_or_else(|| Arc::clone(&client_class));

                let mut context = link::Context {
                    request_id: &request_id,
                    peer: client,
                    proxy,
                    local,
                    listener: &listener,
                    scheme,
                    tls: tls.as_deref(),
                    development: shared.development,
                    occasions: shared.occasions,
                    access_log: Arc::clone(&shared.access_log),
                    limits: Arc::clone(&in_force),
                    server_name: None,
                    virtual_host: routing.host_name(host.as_deref(), &listener),
                    names: shared
                        .access_log
                        .wants_hosts()
                        .then(|| routing.names_of(host.as_deref(), &listener)),
                    app,
                    release,
                    group,
                    snapshot: routing.version(),
                    mount: String::new(),
                    mount_path: String::new(),
                    stripped: String::new(),
                    route: Arc::default(),
                    sendfile: Arc::default(),
                    precompressed: precompressed_for(
                        compression,
                        &parts.method,
                        accept_encoding.as_ref(),
                    ),
                    grpc_web: Arc::default(),
                    forwarded_host: forwarded.host.clone(),
                    forwarded_port: forwarded.port,
                    prefix: forwarded.prefix.clone(),
                    internal: internal.clone(),
                    rewritten: rewrites.clone(),
                    arrived,
                    read,
                    client_target: (!hops.is_empty() || rewrites.is_some())
                        .then(|| client_target.clone()),
                    app_path: match &decision {
                        routing::Decision::Serve { selection, .. } => {
                            app_path(selection, parts.uri.path(), &client_target)
                        }
                        _ => None,
                    },
                    hops: hops.clone(),
                    errors,
                    handler: handling.as_ref().map(|_| link::HANDLER_TIMEOUT),
                    upload: None,
                    bodies: body::Asked::default(),
                    spool: shared.spool.clone(),
                    client_class: ended,
                    mode: None,
                    received: Arc::clone(&received),
                    noted: noted.clone(),
                    connection: Arc::clone(&connection),
                    connection_request: arrival.position,
                    detour: None,
                };

                // Section 13.17: the gate's own answer, recorded as any
                // response of the edge's is.

                if let Some(answer) = gated.take() {
                    link::record(
                        &context,
                        &parts,
                        answer.response.status().as_u16(),
                        answer.reason,
                        answer.bytes,
                    );
                    break answer.response;
                }

                if let Some(problem) = refused.take() {
                    break link::reject(&parts, &context, problem);
                }

                // Section 4.15: a client's own request draws from the
                // host's and the route's rate limits, then meets the
                // route's method restrictions.

                if !admitted && origin.is_none() && handling.is_none() && redirect_to.is_none() {
                    admitted = true;
                    let outcome = shared.buckets.check(
                        decision.limits(),
                        &client_class,
                        &asker,
                        &parts.headers,
                        Instant::now(),
                    );

                    for (limit, result) in &outcome.counted {
                        shared
                            .access_log
                            .metrics()
                            .count_rate_limit(limit, &client_class, result);
                    }

                    match outcome.verdict {
                        ratelimit::Verdict::Allow => {}
                        ratelimit::Verdict::Delay(wait) => {
                            let pending = link::Pending::new(&context, &parts);
                            tokio::time::sleep(wait).await;
                            pending.over();
                        }
                        ratelimit::Verdict::Reject { limit, retry_after } => {
                            break link::reject(
                                &parts,
                                &context,
                                ratelimit::rejected(&limit, retry_after),
                            );
                        }
                    }

                    if let routing::Decision::Serve {
                        methods: Some(methods),
                        ..
                    } = &decision
                        && let Some(problem) = methods.refuse(&parts.method)
                    {
                        break link::reject(&parts, &context, problem);
                    }

                    // Section 4.7: the host's and then the route's rules
                    // for request headers, once, before an authentication
                    // handler, a worker, an upstream or a redirect's
                    // target sees the request.

                    if matches!(
                        decision,
                        routing::Decision::Serve { .. } | routing::Decision::Static { .. }
                    ) {
                        for rules in site.request_headers.iter().flatten() {
                            rules.apply(&mut parts.headers);
                        }
                    }
                }

                // Section 4.16: a guarded route is served only once its
                // handler allows the client's request; a sub-request of
                // the edge's own is not checked again.

                let guard = match &decision {
                    routing::Decision::Serve {
                        auth: Some(auth), ..
                    }
                    | routing::Decision::Static {
                        auth: Some(auth), ..
                    } if origin.is_none() && redirect_to.is_none() => Some(Arc::clone(auth)),
                    _ => None,
                };

                if let Some(auth) = guard {
                    auth.strip(&mut parts.headers);
                    let hop = hops.len() as u32 + 1;
                    let sub_id = format!("{base_id}-{hop}");
                    hops.push(auth.path.clone());
                    checks += 1;
                    context.hops = hops.clone();
                    let pending = link::Pending::new(&context, &parts);
                    let outcome = auth::check(
                        &auth,
                        auth::Check {
                            routing: &routing,
                            parts: &parts,
                            context: &context,
                            request_id: &sub_id,
                            client: &routing::Client {
                                headers: &parts.headers,
                                peer: asker,
                                secure,
                                ids: &shared.request_ids,
                                client_class: &client_class,
                                host: host.as_deref(),
                                virtual_host: None,
                                like: None,
                                method: parts.method.as_str(),
                                ja4,
                                verifier: Some(&shared.verifier),
                            },
                        },
                    )
                    .await;
                    pending.over();

                    match outcome {
                        auth::Outcome::Allowed { copied, result } => {
                            shared.access_log.metrics().count_auth(result);

                            for (name, value) in copied {
                                parts.headers.append(name, value);
                            }
                        }
                        auth::Outcome::Denied(response) => {
                            shared.access_log.metrics().count_auth("denied");
                            let status = response.status();

                            // A page configured for the status and the
                            // reason replaces the handler's body.

                            if context
                                .errors
                                .reason_page(status.as_u16(), auth::DENIED_REASON)
                                .is_some()
                            {
                                let problem = auth::denied(status, response.headers());
                                break link::reject(&parts, &context, problem);
                            }

                            let bytes = response
                                .headers()
                                .get(CONTENT_LENGTH)
                                .and_then(|value| value.to_str().ok()?.parse().ok())
                                .unwrap_or(0);
                            link::record(
                                &context,
                                &parts,
                                status.as_u16(),
                                auth::DENIED_REASON,
                                bytes,
                            );
                            break response;
                        }
                        auth::Outcome::Unavailable(detail) => {
                            shared.access_log.metrics().count_auth("unavailable");
                            tracing::warn!(
                                app = %auth.app,
                                target = %parts.uri.path(),
                                "authentication sub-request failed: {detail}"
                            );
                            break link::reject(&parts, &context, auth::unavailable());
                        }
                    }
                }

                let handled = match (redirect_to, decision) {
                    (Some(to), _) => {
                        link::Handled::Response(link::redirect_to_https(&parts, &context, to))
                    }
                    (
                        None,
                        routing::Decision::Serve {
                            selection,
                            server_name,
                            cookies,
                            auth: _,
                            upload,
                            bodies,
                            request_limits: _,
                            limits: _,
                            methods: _,
                            mode,
                        },
                    ) => {
                        // Section 4.12: an application does not serve its
                        // own page for a capacity failure, and one in
                        // maintenance answers 503 to clients, except for
                        // what its exemptions let through.

                        if handling.as_ref().is_some_and(|handling| {
                            handling.capacity && selection.app == handling.app
                        }) {
                            break handling.take().expect("checked").fallback;
                        }

                        preview_ignored = origin.is_none()
                            && !selection.scoped_out
                            && routing::preview_ignored(&parts.headers, &selection);

                        // Issue 909: a previewed request outside its
                        // detour's paths went to the serving release,
                        // which its page's toolbar is told.

                        if origin.is_none() && selection.scoped_out {
                            scoped_out = Some(selection.release.clone());
                        }

                        context.server_name = server_name;
                        context.app = selection.app;
                        context.release = selection.release;
                        context.mode = mode;

                        if origin.is_none()
                            && let Some(maintenance) = &selection.maintenance
                            && !maintenance.exempts(parts.uri.path(), &asker, &parts.headers)
                        {
                            let mut problem = errors::Problem::new(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "maintenance",
                                "The application is down for maintenance.",
                            );
                            problem.retry_after = Some(maintenance.retry_after);
                            link::Handled::Response(link::reject(&parts, &context, problem))
                        } else {
                            issued = cookies;
                            context.group = selection.group;
                            context.mount = selection.mount;
                            context.mount_path = selection.script_name;
                            context.stripped = selection.stripped;
                            context.route = selection.route;
                            context.detour = selection.detour;
                            context.sendfile = selection.sendfile;
                            context.grpc_web = selection.grpc_web;

                            // Section 4.11: the route's uploads apply to
                            // a client's own request, whose body has not
                            // been read yet.

                            if origin.is_none() {
                                context.upload = upload;
                                context.bodies = bodies;
                            }

                            // Section 4.23: a rule of the release sent
                            // the request to another of its paths, which
                            // the selection is already for.

                            if let Some(outcome) = selection.rewrite
                                && let Err(problem) = rewrite_request(
                                    &mut parts,
                                    &mut rewrites,
                                    &outcome,
                                    rewrite::Level::Project,
                                    &context.stripped,
                                    host.as_deref(),
                                )
                            {
                                break link::reject(&parts, &context, problem);
                            }

                            context.rewritten.clone_from(&rewrites);

                            if rewrites.is_some() {
                                context.client_target = Some(client_target.clone());
                            }

                            // Section 4.9: a path under one of the
                            // release's own directories is answered by
                            // the file when there is one; otherwise, and
                            // for every other method, the workers take it.

                            let mut served = None;

                            if let Some(static_path) = &selection.static_path {
                                let path = parts.uri.path().to_owned();
                                let within = routing::after_strip(&path, &context.stripped)
                                    .strip_prefix(static_path.prefix.trim_end_matches('/'))
                                    .unwrap_or("")
                                    .to_owned();
                                let target = parts
                                    .uri
                                    .path_and_query()
                                    .map_or_else(|| path.clone(), |target| target.to_string());

                                if let static_files::Outcome::Served {
                                    response,
                                    status,
                                    reason,
                                    bytes,
                                } = static_files::serve(
                                    &static_path.route,
                                    &parts.method,
                                    &within,
                                    &target,
                                    &parts.headers,
                                    compression,
                                )
                                .await
                                {
                                    link::record(&context, &parts, status, reason, bytes);
                                    let mut response = response;
                                    response.extensions_mut().insert(toolbar::EdgeFile);
                                    served = Some(link::Handled::Response(response));
                                }
                            }

                            match served {
                                Some(served) => served,
                                None => {
                                    dispatch(
                                        &mut parts,
                                        body.take(),
                                        selection.pool,
                                        selection.upstream,
                                        &context,
                                        selection.redirects,
                                    )
                                    .await
                                }
                            }
                        }
                    }
                    (
                        None,
                        routing::Decision::Redirect {
                            https,
                            canonical,
                            permanent,
                        },
                    ) => link::Handled::Response(link::redirect(
                        &parts,
                        &context,
                        https
                            .then(|| SocketAddr::new(local.ip(), shared.https_port.unwrap_or(443))),
                        canonical.as_deref(),
                        permanent,
                    )),
                    (None, routing::Decision::Maintenance { retry_after }) => {
                        let mut problem = errors::Problem::new(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "maintenance",
                            "The site is down for maintenance.",
                        );
                        problem.retry_after = Some(retry_after);
                        link::Handled::Response(link::reject(&parts, &context, problem))
                    }
                    (None, routing::Decision::Misdirected) => {
                        // Section 4.3: a loopback name no application
                        // has is shown the names they do have.

                        let asked = parts
                            .uri
                            .authority()
                            .map(|authority| authority.as_str())
                            .or_else(|| {
                                parts
                                    .headers
                                    .get(http::header::HOST)
                                    .and_then(|value| value.to_str().ok())
                            })
                            .and_then(|value| value.parse::<http::uri::Authority>().ok());

                        // A Unix socket is no loopback listener a
                        // browser reaches by a name.

                        let listing = on.listener.tcp().and_then(|listener| {
                            routing.local_listing(
                                listener,
                                host.as_deref(),
                                context.scheme,
                                asked.and_then(|authority| authority.port_u16()),
                            )
                        });

                        link::Handled::Response(link::reject(
                            &parts,
                            &context,
                            listing.unwrap_or_else(|| {
                                errors::Problem::new(
                                    StatusCode::MISDIRECTED_REQUEST,
                                    "misdirected",
                                    "No virtual host answers to that name on this listener.",
                                )
                            }),
                        ))
                    }
                    (None, routing::Decision::NoHost) => link::Handled::Response(link::reject(
                        &parts,
                        &context,
                        errors::Problem::new(
                            StatusCode::MISDIRECTED_REQUEST,
                            "no_host",
                            "This server has several applications and no hosts to choose between them.",
                        ),
                    )),
                    (None, routing::Decision::InternalOnly) => {
                        link::Handled::Response(link::reject(
                            &parts,
                            &context,
                            errors::Problem::new(
                                StatusCode::NOT_FOUND,
                                "internal_only",
                                "The path is reachable only through an internal redirect.",
                            ),
                        ))
                    }
                    (None, routing::Decision::NotAccepted { app }) => {
                        tracing::warn!(
                            from = %app,
                            target = %parts.uri.path(),
                            "internal redirect refused: the route does not list the \
                             application in accept_redirects_from"
                        );
                        link::Handled::Response(link::reject(
                            &parts,
                            &context,
                            errors::Problem::new(
                                StatusCode::NOT_FOUND,
                                "no_route",
                                "The virtual host has no route for this path.",
                            ),
                        ))
                    }
                    (
                        None,
                        routing::Decision::Static {
                            route,
                            prefix,
                            fallback,
                            server_name,
                            cookies,
                            auth: _,
                            request_limits: _,
                            limits: _,
                        },
                    ) => {
                        // Section 4.9: the file, or the fallback application
                        // when no file answers, or a 404 or 405.

                        issued = cookies;
                        context.server_name = server_name;
                        let path = parts.uri.path().to_owned();
                        let within = path
                            .strip_prefix(prefix.trim_end_matches('/'))
                            .unwrap_or("")
                            .to_owned();
                        let target = parts
                            .uri
                            .path_and_query()
                            .map_or_else(|| path.clone(), |target| target.to_string());
                        let outcome = static_files::serve(
                            &route,
                            &parts.method,
                            &within,
                            &target,
                            &parts.headers,
                            compression,
                        )
                        .await;

                        match (outcome, fallback) {
                            (
                                static_files::Outcome::Served {
                                    response,
                                    status,
                                    reason,
                                    bytes,
                                },
                                _,
                            ) => {
                                link::record(&context, &parts, status, reason, bytes);
                                let mut response = response;
                                response.extensions_mut().insert(toolbar::EdgeFile);
                                link::Handled::Response(response)
                            }
                            (_, Some(selection)) => {
                                context.app = selection.app.clone();
                                context.release = selection.release.clone();
                                context.group = selection.group.clone();
                                context.mount = selection.mount.clone();
                                context.mount_path = selection.script_name.clone();
                                context.stripped = selection.stripped.clone();
                                context.route = Arc::clone(&selection.route);
                                context.app_path =
                                    app_path(&selection, parts.uri.path(), &client_target);
                                context.detour = selection.detour.clone();
                                context.sendfile = Arc::clone(&selection.sendfile);
                                context.grpc_web = Arc::clone(&selection.grpc_web);

                                // Section 4.23: the fallback
                                // application's own rules apply to what
                                // reaches it.

                                if let Some(outcome) = &selection.rewrite {
                                    if let Some(status) = outcome.redirect {
                                        let prefix = format!(
                                            "{}{}",
                                            forwarded.prefix.as_deref().unwrap_or(""),
                                            context.stripped
                                        );
                                        let location = outcome.target(&prefix, parts.uri.query());
                                        note_redirect(
                                            &mut context,
                                            &parts,
                                            outcome,
                                            rewrite::Level::Project,
                                            host.as_deref(),
                                            &client_target,
                                        );
                                        break link::rule_redirect(
                                            &parts, &context, status, &location,
                                        );
                                    }

                                    if let Err(problem) = rewrite_request(
                                        &mut parts,
                                        &mut rewrites,
                                        outcome,
                                        rewrite::Level::Project,
                                        &context.stripped,
                                        host.as_deref(),
                                    ) {
                                        break link::reject(&parts, &context, problem);
                                    }

                                    context.rewritten.clone_from(&rewrites);
                                    context.client_target = Some(client_target.clone());
                                }

                                dispatch(
                                    &mut parts,
                                    body.take(),
                                    selection.pool,
                                    selection.upstream,
                                    &context,
                                    selection.redirects,
                                )
                                .await
                            }
                            (static_files::Outcome::MethodNotAllowed, None) => {
                                link::record(&context, &parts, 405, "method_not_allowed", 0);
                                link::Handled::Response(static_files::method_not_allowed())
                            }
                            (static_files::Outcome::Fallback, None) => {
                                link::Handled::Response(link::reject(
                                    &parts,
                                    &context,
                                    errors::Problem::new(
                                        StatusCode::NOT_FOUND,
                                        "not_found",
                                        "No file answers to that path.",
                                    ),
                                ))
                            }
                        }
                    }
                    (
                        None,
                        routing::Decision::Answer {
                            outcome,
                            level,
                            prefix,
                        },
                    ) => {
                        // Section 4.23: a rule's redirect, to a path
                        // under what the client sees in front of it: a
                        // trusted proxy's prefix, and for a release's
                        // rule its mount point.

                        let prefix =
                            format!("{}{prefix}", forwarded.prefix.as_deref().unwrap_or(""));
                        let location = outcome.target(&prefix, parts.uri.query());
                        note_redirect(
                            &mut context,
                            &parts,
                            &outcome,
                            level,
                            host.as_deref(),
                            &client_target,
                        );
                        link::Handled::Response(link::rule_redirect(
                            &parts,
                            &context,
                            outcome.redirect.unwrap_or(StatusCode::TEMPORARY_REDIRECT),
                            &location,
                        ))
                    }
                    (None, routing::Decision::Rewrite { .. }) => {
                        // Handled where the decision was made.

                        link::Handled::Response(link::reject(
                            &parts,
                            &context,
                            paths::redirect_refused(),
                        ))
                    }
                    (None, routing::Decision::NoRoute) => link::Handled::Response(link::reject(
                        &parts,
                        &context,
                        errors::Problem::new(
                            StatusCode::NOT_FOUND,
                            "no_route",
                            "The virtual host has no route for this path.",
                        ),
                    )),
                };

                let redirect = match handled {
                    link::Handled::Response(mut response) => {
                        // Section 4.12: the handler's answer becomes the
                        // page, or the built-in page stands; and a
                        // generated error whose page is an application
                        // path asks that application for it.

                        if let Some(done) = handling.take() {
                            break error_page_from(done, response);
                        }

                        match response.extensions_mut().remove::<errors::Handler>() {
                            Some(handler) => {
                                let hop = hops.len() as u32 + 1;
                                hops.push(handler.path.clone());
                                internal = Some(link::Internal {
                                    kind: link::SubRequest::ErrorPage {
                                        status: handler.status.as_u16(),
                                        reason: handler.reason.to_owned(),
                                    },
                                    original: original_of(
                                        &internal,
                                        &rewrites,
                                        &parts,
                                        host.as_deref(),
                                    ),
                                    headers: Vec::new(),
                                    hop,
                                });
                                origin = Some(routing::Origin {
                                    app: context.app.clone(),
                                    release: context.release.clone(),
                                    privileged: true,
                                });

                                if parts.method != Method::HEAD {
                                    parts.method = Method::GET;
                                }

                                if paths::retarget(&mut parts, &handler.path).is_err() {
                                    parts.uri = Uri::from_static("/");
                                }

                                parts.headers.remove(EXPECT);
                                remove_body_headers(&mut parts.headers);
                                parts.extensions.remove::<body::Decoded>();
                                body = None;
                                handling = Some(Handling {
                                    capacity: capacity_failure(handler.reason),
                                    app: context.app.clone(),
                                    handler,
                                    fallback: response,
                                });
                                request_id = format!("{base_id}-{hop}");
                                continue;
                            }
                            None => break response,
                        }
                    }
                    link::Handled::Redirect(redirect) => {
                        if let Some(done) = handling.take() {
                            break done.fallback;
                        }

                        redirect
                    }
                };

                hops.push(redirect.target.clone());

                if hops.len() - checks > link::MAX_REDIRECT_HOPS {
                    break link::reject(
                        &parts,
                        &context,
                        errors::Problem::new(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "redirect_loop",
                            "The application redirected internally more times than allowed.",
                        ),
                    );
                }

                // The sub-request: a GET (HEAD stays HEAD) with no body
                // (issue 1235), the client's headers less those that
                // described one with the trusted ones added, and what the
                // target sees as the client's request (issue 1237).

                let hop = hops.len() as u32;
                internal = Some(link::Internal {
                    kind: link::SubRequest::Redirect,
                    original: original_of(&internal, &rewrites, &parts, host.as_deref()),
                    headers: redirect.headers.clone(),
                    hop,
                });
                origin = Some(routing::Origin {
                    app: context.app.clone(),
                    release: context.release.clone(),
                    privileged: false,
                });

                if parts.method != Method::HEAD {
                    parts.method = Method::GET;
                }

                // Section 4.5: the target is routed as a client's path
                // is, decoded, and one that cannot be is refused when the
                // sub-request comes round.

                if paths::retarget(&mut parts, &redirect.target).is_err() {
                    refused = Some(paths::redirect_refused());
                }

                parts.headers.remove(EXPECT);

                remove_body_headers(&mut parts.headers);
                parts.extensions.remove::<body::Decoded>();

                for (name, value) in &redirect.headers {
                    if let (Ok(name), Ok(value)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_bytes(value),
                    ) {
                        parts.headers.insert(name, value);
                    }
                }

                if let Some(name) = redirect.host {
                    if let Ok(value) = HeaderValue::from_str(&name) {
                        parts.headers.insert(HOST, value);
                    }

                    host = Some(name);
                }

                merged.extend(redirect.merged);

                if settling.is_none() {
                    settling = redirect.settling;
                }

                body = None;
                request_id = format!("{base_id}-{hop}");
            };

            // Section 4.10: what the redirecting application said about
            // the final response.

            let mut response = response;

            // Section 4.6 (issue 1240): the response waits for what is
            // left of a redirected request's body to be read or given
            // up, as any response does for its own request's, and the
            // connection is kept only when it was read.

            if let Some(settling) = settling.take()
                && !settling.read().await
            {
                response = close_after(response, parts.version);
            }

            for (name, value) in &merged {
                if name == http::header::SET_COOKIE {
                    response.headers_mut().append(name.clone(), value.clone());
                } else {
                    response.headers_mut().insert(name.clone(), value.clone());
                }
            }

            // Sections 4.6 and 4.7: the rules for response headers of
            // the release's rule, then the host's and then the route's,
            // whatever answered.

            if let Some(rules) = &ruled_headers {
                rules.apply(response.headers_mut());
            }

            for rules in site.response_headers.iter().flatten() {
                rules.apply(response.headers_mut());
            }

            // Section 4.20: with the toolbar on, a page a browser loads gets
            // its tag, before compression; a page whose policy would refuse
            // the tag gets none, and the terminal says why once.

            let mut response = response;

            if shared.links.toolbar_on()
                && toolbar_for_request
                && entered != Some(false)
                && noted.as_ref().is_some_and(|noted| noted.recorded())
            {
                match toolbar::insertable(&method, &parts.headers, &response) {
                    Ok(nonce) => {
                        let dashboard = shared.links.request_page(&base_id);
                        let detour = shared.links.detour();
                        let tag = toolbar::tag(
                            &format!(
                                "{}{toolbar_base}",
                                forwarded.prefix.as_deref().unwrap_or("")
                            ),
                            &base_id,
                            dashboard.as_deref(),
                            nonce.as_deref(),
                            detour.as_deref(),
                        );
                        let append = toolbar::said_document(&parts.headers);
                        response = toolbar::insert(response, tag, append);
                    }
                    Err(toolbar::Skip::Policy) => {
                        if shared.warned.first(parts.uri.path()) {
                            muru_common::muru_println!(
                                "no toolbar on {}: its content security policy allows scripts \
                                 only by hash or from elsewhere",
                                parts.uri.path()
                            );
                        }
                    }
                    Err(toolbar::Skip::NotAPage) => {}
                }
            }

            // Section 4.17: compressed for the client when the policy and
            // the response allow it.

            let compression = ruled_compression.as_ref().unwrap_or(site.compression);
            let (mut response, compressed) =
                compression::apply(compression, &method, accept_encoding.as_ref(), response);

            // Section 4.18: the connection closes after its share of
            // requests.

            let count = served.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let closed_after = max_requests > 0 && count >= max_requests;

            if closed_after {
                response
                    .headers_mut()
                    .insert(CONNECTION, HeaderValue::from_static("close"));
            }

            // Section 4.19: every response names its request.

            if let Ok(value) = HeaderValue::from_str(&base_id) {
                response
                    .headers_mut()
                    .insert(errors::X_REQUEST_ID.clone(), value);
            }

            // Section 4.20: a development run's timings and the link to
            // the request's page.

            if shared.development {
                development::annotate(
                    response.headers_mut(),
                    &base_id,
                    noted.as_ref(),
                    &shared.links,
                );
            }

            // Section 9.4: the cookies the release choice issued.

            for cookie in &issued {
                if let Ok(value) = HeaderValue::from_str(cookie) {
                    response
                        .headers_mut()
                        .append(http::header::SET_COOKIE, value);
                }
            }

            // Section 9.4: a preview the route could not honor is not
            // silently routed as usual.

            if preview_ignored {
                response.headers_mut().insert(
                    routing::PREVIEW_HEADER,
                    HeaderValue::from_static(routing::PREVIEW_IGNORED),
                );
            }

            // Issue 909: the detour's toolbar shows such a request as the
            // serving release's, which its run has no record of.

            if let Some(release) = &scoped_out
                && let Ok(value) =
                    HeaderValue::from_str(&format!("{SERVED_ELSEWHERE};desc=\"{release}\""))
            {
                response.headers_mut().append(
                    http::header::HeaderName::from_static("server-timing"),
                    value,
                );
            }

            // Section 11.7: the head of a development run's record of the
            // request, with the response's headers as the client gets them.

            if let (Some(noted), Some(request_headers)) = (&noted, request_headers)
                && noted.recorded()
            {
                noted.opened(recorder::head(recorder::Head {
                    request_id: &base_id,
                    method: method.as_str(),
                    target: &client_target,
                    version: parts.version,
                    client: client.ip(),
                    request_headers,
                    response_headers: response.headers(),
                    compressed,
                    connection: &connection,
                    arrival,
                    closed_after,
                }));
            }

            Ok::<_, Infallible>(response)
        });

        // Issue 1552: only the box goes into this future, which hyper
        // keeps in the connection's state. An async block has room twice
        // for a future it captures and awaits, so that one which took the
        // request's own future would double what a request holds.

        let answer = async move {
            answer.await.map(|mut response| {
                let patience = activity::Patience::take(&mut response);
                response.map(|body| activity::Tracked::new(body, busy, http2, patience))
            })
        };
        debug_assert!(size_of_val(&answer) < 256);

        answer
    });

    // With upgrades, so a 101 hands the connection over for WebSockets.
    // A drain tells the connection to finish: HTTP/1.1 closes once the
    // response in flight is done, or at once when idle, and HTTP/2 sends
    // GOAWAY and lets its streams complete. A connection just accepted
    // is idle too, with its first request still on the wire, and closing
    // it would reset that request unanswered (the client has no response
    // to retry on, unlike an idle keep-alive connection), so the drain
    // first gives the first request the head read timeout to arrive and
    // then closes after its response.

    let connection = tuning
        .protocols
        .serve_connection_with_upgrades(TokioIo::new(io), service);
    let mut connection = std::pin::pin!(connection);
    let mut draining = state.draining.subscribe();

    let drain = async {
        if *draining.borrow_and_update() == Phase::Serving {
            let _ = draining.wait_for(|phase| *phase != Phase::Serving).await;
        }

        if !*first_request_seen.borrow_and_update() {
            let _ = tokio::time::timeout(head_timeout, first_request_seen.changed()).await;
        }
    };
    let mut drain = std::pin::pin!(drain);

    // Section 4.18: one that has been idle for its timeout is told to
    // finish in the same way. hyper waits for the client to answer a
    // GOAWAY, which one that has gone never does, so a connection that
    // was told to finish and does nothing more is dropped. One may be
    // told from outside as well, to make room for others.

    let mut drained = false;
    let mut evicted = false;
    let now = Instant::now();

    let first = match watch.due(now) {
        activity::Due::At(when) => when,
        activity::Due::Close | activity::Due::Cut => now,
    };

    let mut timer = std::pin::pin!(tokio::time::sleep_until(first.into()));

    let ended = loop {
        tokio::select! {
            biased;
            ended = connection.as_mut() => break ended.map_err(|error| error.to_string()),
            () = &mut drain, if !drained => {
                drained = true;
                connection.as_mut().graceful_shutdown();
                timer.as_mut().reset(watch.close(Instant::now()).into());
            }
            told = hears.told() => match told {
                activity::Told::Idle if hears.idle_since().is_none() => {}
                activity::Told::Dropped => break Err("its place was needed".to_owned()),
                told => {
                    evicted |= told == activity::Told::Evicted;
                    watch.ask();
                    timer.as_mut().reset(tokio::time::Instant::now());
                }
            },
            () = &mut timer => {
                let now = Instant::now();
                let due = watch.due(now);
                guard.stalled(watch.stalled());

                let next = match due {
                    activity::Due::At(when) => when,
                    activity::Due::Close => {
                        if !evicted {
                            guard.closed_idle();
                        }

                        connection.as_mut().graceful_shutdown();
                        watch.close(now)
                    }
                    activity::Due::Cut => break Err("it was given up on".to_owned()),
                };

                timer.as_mut().reset(next.into());
            }
        }
    };

    if let Err(error) = ended {
        tracing::debug!(%peer, %error, "connection ended with an error");
    }

    drop(token);
    drop(guard);
}

/// Send a request where its selection says: to the workers of the pool,
/// or to an HTTP upstream (section 4.13).
#[allow(clippy::too_many_arguments)] // each argument is a distinct part of the request
pub(crate) async fn dispatch(
    parts: &mut http::request::Parts,
    body: Option<crate::body::RequestBody>,
    pool: Arc<link::LinkPool>,
    upstream: Option<Arc<upstream::Upstream>>,
    context: &link::Context<'_>,
    flags: routing::RedirectFlags,
) -> link::Handled {
    match upstream {
        Some(upstream) => upstream::handle(parts, body, upstream, context).await,
        None => link::handle(parts, body, pool, context, flags).await,
    }
}

/// An error page being asked of an application (section 4.12): the page
/// it is for, the built-in page to send if the handler fails, and the
/// application that failed.
struct Handling {
    handler: errors::Handler,
    fallback: Response<ResponseBody>,
    /// The application that failed; empty when none was selected.
    app: String,
    /// The failure was one of capacity, which the failing application
    /// may not be asked to answer.
    capacity: bool,
}

/// Section 4.12: the reasons that mean the application's workers could
/// not take the request.
fn capacity_failure(reason: &str) -> bool {
    matches!(
        reason,
        "no_workers"
            | "queue_full"
            | "queue_too_slow"
            | "queue_timeout"
            | "cold_start_timeout"
            | "upstream_starting"
            | "upstream_down"
            | "draining"
            | "release_failed"
            | "edge_overloaded"
    )
}

/// The page an application answered for an error (section 4.12), with
/// the error's own status and headers; the built-in page when the
/// handler failed, so an error never recurses.
fn error_page_from(
    handling: Handling,
    mut response: Response<ResponseBody>,
) -> Response<ResponseBody> {
    if response.status().as_u16() >= 400 {
        return handling.fallback;
    }

    *response.status_mut() = handling.handler.status;
    let headers = response.headers_mut();

    for (name, value) in handling.handler.headers {
        headers.insert(name, value);
    }

    if !headers.contains_key(http::header::CACHE_CONTROL) {
        headers.insert(
            http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
    }

    response
}

/// Headers that describe this connection rather than the request, which
/// never reach the application (section 4.7). Those named by a Connection
/// header are removed as well.
const HOP_BY_HOP: [&str; 7] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

pub(crate) fn is_hop_by_hop(name: &str, named_in_connection: &[String]) -> bool {
    HOP_BY_HOP.contains(&name) || named_in_connection.iter().any(|named| named == name)
}

/// The headers a Connection header lists as hop-by-hop, lower-cased.
fn connection_options(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|option| option.trim().to_ascii_lowercase())
        .filter(|option| !option.is_empty())
        .collect()
}

/// The request headers that describe a body, which a sub-request made
/// without the client's body must not carry (sections 4.10, 4.12 and
/// 4.16): an error page handler's, an internal redirect's that brings no
/// body and an authentication check's.
const BODY_HEADERS: [HeaderName; 7] = [
    CONTENT_LENGTH,
    http::header::CONTENT_TYPE,
    http::header::CONTENT_ENCODING,
    http::header::CONTENT_LANGUAGE,
    HeaderName::from_static("content-md5"),
    HeaderName::from_static("content-digest"),
    HeaderName::from_static("repr-digest"),
];

/// Remove the headers that describe the client's body from a request
/// that goes on without it.
pub(crate) fn remove_body_headers(headers: &mut HeaderMap) {
    for name in &BODY_HEADERS {
        headers.remove(name);
    }
}

/// Whether the client waits for 100 Continue before sending the body.
/// hyper ignores the expectation on HTTP/1.0, so the edge does too.
pub(crate) fn expects_continue(parts: &http::request::Parts) -> bool {
    parts.version > Version::HTTP_10
        && parts
            .headers
            .get(EXPECT)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"100-continue"))
}

/// The encodings a precompressed variant may be served in for a request
/// (section 4.9): those of the policy the client accepts, in the
/// policy's order, for GET and HEAD alone, as a static route offers them.
fn precompressed_for(
    policy: &compression::Compression,
    method: &Method,
    accept: Option<&HeaderValue>,
) -> Vec<compression::Encoding> {
    if !policy.enabled || (method != Method::GET && method != Method::HEAD) {
        return Vec::new();
    }

    policy.accepted(accept)
}

/// Section 4.23: send a client's request on as the path a rewrite rule
/// gives it, with its method, headers and body as they are, and note the
/// rule and the request as the client sent it. `prefix` goes in front of
/// the rule's path: what the route strips, for a release's rule.
fn rewrite_request(
    parts: &mut http::request::Parts,
    rewrites: &mut Option<link::Rewritten>,
    outcome: &rewrite::Outcome,
    level: rewrite::Level,
    prefix: &str,
    host: Option<&str>,
) -> Result<(), errors::Problem> {
    let original = original_of(&None, rewrites, parts, host);
    let target = outcome.target(prefix, parts.uri.query());
    paths::retarget(parts, &target).map_err(|_| paths::redirect_refused())?;

    let note = rewrite::Applied {
        level,
        rule: Arc::clone(&outcome.rule),
        path: parts.uri.path().to_owned(),
    }
    .noted();
    let rewritten = rewrites.get_or_insert_with(|| link::Rewritten {
        level,
        original,
        notes: Vec::new(),
    });
    rewritten.level = level;
    rewritten.notes.push(note);

    Ok(())
}

/// Section 11.2: the path a selection's release sees of the request at
/// `path`, which its record keeps when it is not the client's.
fn app_path(selection: &routing::Selection, path: &str, client_target: &str) -> Option<String> {
    let seen = selection.path_seen(path);
    let client = client_target.split('?').next().unwrap_or_default();

    (seen != client).then(|| seen.to_owned())
}

/// Section 4.23: note on a request's record the rule whose redirect
/// answers it.
fn note_redirect(
    context: &mut link::Context<'_>,
    parts: &http::request::Parts,
    outcome: &rewrite::Outcome,
    level: rewrite::Level,
    host: Option<&str>,
    client_target: &str,
) {
    let note = rewrite::Applied {
        level,
        rule: Arc::clone(&outcome.rule),
        path: outcome.location.clone(),
    }
    .noted();
    let original = original_of(&None, &context.rewritten, parts, host);
    let rewritten = context.rewritten.get_or_insert_with(|| link::Rewritten {
        level,
        original,
        notes: Vec::new(),
    });
    rewritten.notes.push(note);
    context.client_target = Some(client_target.to_owned());
}

/// The client's request a sub-request stands in for: the one the chain
/// began with when there is a sub-request already, the one rewrite
/// rules were given when they sent it on, else the request in `parts`,
/// which is then the client's own.
fn original_of(
    internal: &Option<link::Internal>,
    rewrites: &Option<link::Rewritten>,
    parts: &http::request::Parts,
    host: Option<&str>,
) -> link::Original {
    match (internal, rewrites) {
        (Some(internal), _) => internal.original.clone(),
        (None, Some(rewritten)) => rewritten.original.clone(),
        (None, None) => link::Original::of(
            parts,
            host.map(|host| routing::host_only(host).to_owned())
                .unwrap_or_default(),
        ),
    }
}

/// The address an application is told the server has, its `SERVER_NAME`
/// when no virtual host matched: the listener's own, and for a Unix
/// socket listener, which has none, the host name of the request's Host
/// (`asked`, a forwarded host in its place), or `localhost` without one.
fn server_address(local: SocketAddr, asked: Option<&[u8]>) -> String {
    if local != UNIX_ADDRESS {
        return local.ip().to_string();
    }

    let name = asked
        .and_then(|host| std::str::from_utf8(host).ok())
        .map(routing::host_only)
        .unwrap_or_default();
    let name = name.trim_start_matches('[').trim_end_matches(']');

    if name.is_empty() {
        "localhost".to_owned()
    } else {
        name.to_owned()
    }
}

/// The port an application is told the server has, its `SERVER_PORT`:
/// the one a trusted proxy forwarded, else the listener's own, and for a
/// Unix socket listener, which has none, the default port of the
/// request's scheme.
pub(crate) fn server_port(local: SocketAddr, scheme: &str, forwarded: Option<u16>) -> u16 {
    if let Some(port) = forwarded {
        return port;
    }

    match (local == UNIX_ADDRESS, scheme) {
        (false, _) => local.port(),
        (true, "https") => 443,
        (true, _) => 80,
    }
}

/// Copies of the bytes a request head is made of, in one piece of memory
/// for all of them. One of its own for each name and value was two, the
/// second to share it with the frame the head is written to.
struct Copies(BytesMut);

impl Copies {
    fn of(&mut self, bytes: &[u8]) -> Bytes {
        self.0.extend_from_slice(bytes);
        self.0.split().freeze()
    }
}

pub(crate) fn request_head(
    parts: &http::request::Parts,
    context: &link::Context<'_>,
) -> pb::RequestHead {
    let (peer, local) = (context.peer, context.local);
    let decoded = parts.extensions.get::<body::Decoded>();
    let content_length = parts
        .headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    let named_in_connection = connection_options(&parts.headers);

    let received = paths::received(parts);
    let query = parts.uri.query().unwrap_or_default();
    let mut copies = Copies(BytesMut::with_capacity(
        received.len()
            + query.len()
            + parts
                .headers
                .iter()
                .map(|(name, value)| name.as_str().len() + value.len())
                .sum::<usize>(),
    ));

    // HTTP/2 carries the host in :authority rather than a Host header, and
    // applications expect HTTP_HOST either way; a host forwarded by a
    // trusted proxy replaces what the proxy itself asked for.

    let forwarded_host = context
        .forwarded_host
        .as_deref()
        .map(|host| copies.of(host.as_bytes()));

    let authority = match (parts.headers.get(HOST), parts.uri.authority()) {
        (None, Some(authority)) => Some(copies.of(authority.as_str().as_bytes())),
        _ => None,
    };

    // Issue 1342: a Unix socket has no address a client could use, so
    // the name an application is told when no virtual host matched is
    // the host the request is for.

    let asked = forwarded_host
        .as_deref()
        .or(authority.as_deref())
        .or_else(|| parts.headers.get(HOST).map(HeaderValue::as_bytes));
    let server_address = server_address(local, asked);

    let host = forwarded_host.or(authority).map(|value| pb::Header {
        name: Bytes::from_static(b"host"),
        value,
    });
    let replaces_host = context.forwarded_host.is_some();

    // A prefix the proxy stripped is put back, so SCRIPT_NAME and
    // PATH_INFO (ASGI root_path and path) come out as the client sent
    // them; the mount's path joins it as SCRIPT_NAME (section 6.7).

    let raw_path = match &context.prefix {
        Some(prefix) => Bytes::from(format!("{prefix}{received}")),
        None => copies.of(received.as_bytes()),
    };

    // Section 4.5: what the route strips is the application's mount
    // point, between the proxy's prefix and the mount's path. The three
    // are in the canonical spelling, whose decoded bytes are the leading
    // part of the decoded path, and the worker decodes them as it does
    // the path.

    let prefix = context.prefix.as_deref().unwrap_or_default();

    let script_name = format!(
        "{}{}{}",
        muru_common::paths::canonical(prefix)
            .as_deref()
            .unwrap_or(prefix),
        context.stripped,
        context.mount_path
    );

    let query = copies.of(query.as_bytes());
    let mut headers = Vec::with_capacity(parts.headers.len() + 1);
    headers.extend(host);
    headers.extend(parts.headers.iter().filter_map(|(name, value)| {
        // Section 4.7: a name with an underscore could masquerade as
        // another header's HTTP_ key, so it never reaches the
        // application, and neither does anything hop-by-hop.

        let name = name.as_str();

        if name.contains('_') || is_hop_by_hop(name, &named_in_connection) {
            return None;
        }

        // Section 4.10: X-Muru headers are the edge's own; a
        // client's never reach the application.

        if name.starts_with("x-muru-") {
            return None;
        }

        if replaces_host && name == "host" {
            return None;
        }

        // Section 4.22: the preview header and cookie carry a
        // release's secret, which the application never sees.

        if preview::is_header(name) {
            return None;
        }

        let value = if name == "cookie" {
            preview::cookies_without(value.as_bytes())?
        } else {
            std::borrow::Cow::Borrowed(value.as_bytes())
        };

        Some(pb::Header {
            name: copies.of(name.as_bytes()),
            value: copies.of(&value),
        })
    }));

    pb::RequestHead {
        protocol_version: pb::PROTOCOL_VERSION.to_owned(),
        request_id: context.request_id.to_owned(),
        method: parts.method.as_str().to_owned(),
        scheme: context.scheme.to_owned(),
        raw_path,
        script_name,
        mount: context.mount.clone(),
        query,
        headers,
        client: Some(pb::Peer {
            address: peer.ip().to_string(),
            port: u32::from(peer.port()),
        }),
        server: Some(pb::Peer {
            address: server_address,
            port: u32::from(context.server_port()),
        }),
        proxy: context.proxy.map(|proxy| match proxy {
            Peer::Tcp(proxy) => pb::Peer {
                address: proxy.ip().to_string(),
                port: u32::from(proxy.port()),
            },

            // The proxy on a Unix socket is named by the socket, the
            // listener's name: `unix:` and its path.
            Peer::Unix => pb::Peer {
                address: context.listener.to_owned(),
                port: 0,
            },
        }),
        tls: context.tls.cloned(),
        content_length,
        request_encoding: decoded
            .map(|decoded| decoded.coding.name().to_owned())
            .unwrap_or_default(),
        received_length: decoded.and_then(|decoded| decoded.received_length),
        http_version: format!("{:?}", parts.version),
        expect_continue: expects_continue(parts) && content_length != Some(0),
        server_name: context.server_name.clone().unwrap_or_default(),
        precompressed: context
            .precompressed
            .iter()
            .map(|encoding| encoding.token().to_owned())
            .collect(),
        client_class: context.client_class.to_string(),
        mode: context.mode.as_deref().unwrap_or_default().to_owned(),
        internal: context.internal.as_ref().map(|internal| {
            let (original_status, error_reason) = match &internal.kind {
                link::SubRequest::ErrorPage { status, reason } => {
                    (u32::from(*status), reason.clone())
                }
                _ => (0, String::new()),
            };

            pb::InternalContext {
                subrequest: internal.kind.name().to_owned(),
                original_method: internal.original.method.clone(),
                original_path: internal.original.path.clone(),
                original_query: internal.original.query.clone(),
                original_host: internal.original.host.clone(),
                original_status,
                error_reason,
                headers: internal
                    .headers
                    .iter()
                    .map(|(name, value)| pb::Header {
                        name: Bytes::from(name.to_ascii_lowercase()),
                        value: value.clone(),
                    })
                    .collect(),
                hop: internal.hop,
            }
        }),
        rewritten: context
            .rewritten
            .as_ref()
            .filter(|_| context.internal.is_none())
            .map(|rewritten| pb::Rewritten {
                by: rewritten.level.name().to_owned(),
                original_method: rewritten.original.method.clone(),
                original_path: rewritten.original.path.clone(),
                original_query: rewritten.original.query.clone(),
                original_host: rewritten.original.host.clone(),
            }),
        ..Default::default()
    }
}

/// Map a worker status to an HTTP status code, with 500 for anything invalid.
pub(crate) fn status_code(status: u32) -> StatusCode {
    u16::try_from(status)
        .ok()
        .and_then(|code| StatusCode::from_u16(code).ok())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Copy the worker's headers into a response, dropping any that are
/// invalid, and the X-Muru-Redirect headers, which are for the edge
/// alone (section 4.10).
pub(crate) fn copy_headers(headers: &mut http::HeaderMap, from: Vec<pb::Header>) {
    for header in from {
        // Sections 4.10 and 4.12: the redirect and override headers
        // instruct the edge and never reach the client; the compression
        // header is consumed by section 4.17 later.

        let name = header.name.as_ref();

        if name
            .get(..15)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"x-muru-redirect"))
            || name.eq_ignore_ascii_case(b"x-muru-sendfile")
            || name.eq_ignore_ascii_case(errors::X_MURU_ERROR_OVERRIDE.as_str().as_bytes())
        {
            continue;
        }

        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(&header.name),
            HeaderValue::from_maybe_shared(header.value),
        ) {
            headers.append(name, value);
        }
    }

    headers.insert(SERVER, HeaderValue::from_static("muru"));
}

/// Whether the HSTS warning of section 13.1 has been given this run.
static HSTS_WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// In development, warn once when the application sends
/// Strict-Transport-Security: browsers apply it to every server on that
/// host name, so on localhost it reaches every other local server too.
pub(crate) fn warn_about_hsts(headers: &http::HeaderMap, host: &str, target: &str) {
    if headers.contains_key(http::header::STRICT_TRANSPORT_SECURITY)
        && !HSTS_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        tracing::warn!(
            "the application sent Strict-Transport-Security on {target}; browsers will apply it \
             to every server on {host}, so leave HSTS to production"
        );
    }
}

/// Mark a response as the last on its HTTP/1.1 connection, which hyper
/// closes once it has been written. An HTTP/2 stream needs nothing: the
/// connection carries on and an unread body resets only the stream.
pub(crate) fn close_after(
    mut response: Response<ResponseBody>,
    version: Version,
) -> Response<ResponseBody> {
    if version <= Version::HTTP_11 {
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    }

    response
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::time::Duration;

    use super::{
        Address, Bounds, CapLevel, Config, Edge, Limits, ListenerLimits, Peer, RequestLimits,
        RequestValues, Shared, Socket, TUNNEL_KEEP_ALIVE, TunnelListener, access, compression,
        errors, occasions, proxy, tunnel,
    };

    #[test]
    fn a_unix_socket_listener_tells_the_application_a_name_and_port_a_client_could_use() {
        // Issue 1342: the placeholder address of a Unix socket listener
        // is not what an application is told the server is.

        let unix = super::UNIX_ADDRESS;
        let tcp: SocketAddr = "192.0.2.7:8443".parse().unwrap();

        assert_eq!(super::server_port(unix, "https", None), 443);
        assert_eq!(super::server_port(unix, "http", None), 80);
        assert_eq!(super::server_port(unix, "https", Some(8443)), 8443);
        assert_eq!(super::server_port(tcp, "https", None), 8443);
        assert_eq!(super::server_port(tcp, "http", Some(443)), 443);

        let name = |host: Option<&str>| super::server_address(unix, host.map(str::as_bytes));
        assert_eq!(name(Some("shop.example.com")), "shop.example.com");
        assert_eq!(name(Some("shop.example.com:8443")), "shop.example.com");
        assert_eq!(name(Some("[2001:db8::1]:8443")), "2001:db8::1");
        assert_eq!(name(Some("")), "localhost");
        assert_eq!(name(None), "localhost");

        // A TCP listener's address is its own, whatever the Host.

        assert_eq!(
            super::server_address(tcp, Some(b"shop.example.com")),
            "192.0.2.7"
        );
    }

    #[test]
    fn a_listening_socket_is_told_apart_by_the_family_of_its_address() {
        // Section 13.4: what an edge hands back to a restarted daemon is
        // descriptors alone, of TCP and Unix listeners in any order.

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("http.sock");
        let unix = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let tcp = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let tcp6 = std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)).unwrap();
        let bound = tcp.local_addr().unwrap();
        let bound6 = tcp6.local_addr().unwrap();

        let socket = super::Socket::from(std::os::fd::OwnedFd::from(unix));
        assert!(matches!(socket, super::Socket::Unix(_)));
        assert_eq!(
            socket.address().unwrap(),
            super::Address::Unix(path.clone())
        );
        assert_eq!(
            socket.address().unwrap().to_string(),
            format!("unix:{}", path.display())
        );

        for (listener, bound) in [(tcp, bound), (tcp6, bound6)] {
            let socket = super::Socket::from(std::os::fd::OwnedFd::from(listener));
            assert!(matches!(socket, super::Socket::Tcp(_)));
            assert_eq!(socket.address().unwrap(), super::Address::Tcp(bound));
            assert_eq!(socket.try_clone().unwrap().address().unwrap(), bound.into());
        }
    }

    #[tokio::test]
    async fn what_was_read_to_look_for_the_http2_preface_is_given_back() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        // Section 6.13: a Unix socket cannot be peeked at, so the bytes
        // read to tell HTTP/2 by prior knowledge from HTTP/1.1 are put
        // back in front of the stream.

        for (sent, http2) in [
            (&b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\nrest"[..], true),
            (&b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n"[..], false),
            (&b"PRI"[..], false),
        ] {
            let (mut client, server) = tokio::io::duplex(256);
            client.write_all(sent).await.unwrap();
            drop(client);

            let mut stream = super::Prefixed::new(server);
            assert_eq!(stream.opens_http2(Duration::from_secs(5)).await, http2);

            let mut read = Vec::new();
            stream.read_to_end(&mut read).await.unwrap();
            assert_eq!(read, sent);
        }
    }

    #[test]
    fn a_request_without_its_body_loses_the_headers_that_describe_it() {
        let mut headers = http::HeaderMap::new();

        for (name, value) in [
            ("content-length", "11"),
            ("content-type", "text/plain"),
            ("content-encoding", "gzip"),
            ("content-language", "en"),
            ("content-md5", "x"),
            ("content-digest", "sha-256=:x:"),
            ("repr-digest", "sha-256=:x:"),
            ("cookie", "session=ok"),
        ] {
            headers.insert(name, http::HeaderValue::from_static(value));
        }

        super::remove_body_headers(&mut headers);

        let left: Vec<&str> = headers.keys().map(http::HeaderName::as_str).collect();
        assert_eq!(left, ["cookie"]);
    }

    #[test]
    fn a_request_has_what_is_asked_or_the_default_lowered_to_its_caps() {
        let mb = 1024 * 1024;
        let body = |size: u64| RequestLimits {
            max_body_size: Some(size * mb),
            ..Default::default()
        };
        let none = RequestLimits::default();
        let node = Limits::default();
        let small = Limits::default().with_caps(RequestValues {
            max_body_size: mb,
            ..RequestValues::CAPS
        });

        // The cases of section 4.6: asked, the host's cap, the
        // application's, the route's, and what comes of them in MB.

        for (asked, host, app, route, expected, by) in [
            (none, none, none, none, 10, None),
            (none, body(1), none, none, 1, Some(CapLevel::Host)),
            (body(5), body(20), none, none, 5, None),
            (body(30), body(20), none, none, 20, Some(CapLevel::Host)),
            (body(30), none, body(50), none, 30, None),
            (body(300), none, none, body(500), 100, Some(CapLevel::Node)),
            (none, none, none, body(500), 10, None),
            (body(40), body(20), body(50), none, 40, None),
            (
                body(80),
                body(20),
                body(50),
                body(60),
                60,
                Some(CapLevel::Route),
            ),
        ] {
            let limits = Bounds {
                asked,
                route,
                app,
                host,
            }
            .resolve(&node);
            assert_eq!(limits.max_body_size, expected * mb, "{asked:?} {host:?}");
            assert_eq!(limits.capped.max_body_size, by, "{asked:?} {host:?}");
        }

        // A node's cap below the default lowers what asks nothing, and
        // everything else.

        assert_eq!(small.max_body_size, mb);
        assert_eq!(small.capped.max_body_size, Some(CapLevel::Node));

        let limits = Bounds {
            asked: body(5),
            route: body(500),
            ..Default::default()
        }
        .resolve(&small);
        assert_eq!(limits.max_body_size, mb);
        assert!(
            limits
                .body_cap_note()
                .contains("the cap of the daemon's [limits]")
        );

        // The timeouts go the same way, and the node's caps travel in
        // the snapshot.

        let limits = Bounds {
            asked: RequestLimits {
                request_deadline: Some(Duration::from_secs(3600)),
                queue_timeout: Some(Duration::from_secs(1)),
                ..Default::default()
            },
            ..Default::default()
        }
        .resolve(&node);
        assert_eq!(limits.request_deadline, Duration::from_secs(600));
        assert_eq!(limits.queue_timeout, Duration::from_secs(1));
        assert_eq!(limits.body_idle_timeout, Duration::from_secs(60));
        assert_eq!(Limits::from_message(&small.to_message()), small);

        // Section 4.18: a WebSocket's largest message goes the same
        // way: 1MB where nothing is asked, what a rule asks under the
        // most specific cap, and never more than the node's 64MB.

        let message = |size: u64| RequestLimits {
            websocket_max_message_size: Some(size * mb),
            ..Default::default()
        };

        for (asked, host, expected) in [
            (none, none, 1),
            (message(16), none, 16),
            (message(16), message(4), 4),
            (message(200), none, 64),
        ] {
            let limits = Bounds {
                asked,
                host,
                ..Default::default()
            }
            .resolve(&node);
            assert_eq!(limits.websocket_max_message_size as u64, expected * mb);
        }
    }

    /// What an edge on a free loopback port with no workers is made
    /// from.
    fn bare_config() -> Config {
        Config {
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            app: String::new(),
            release: String::new(),
            sockets: Vec::new(),
            groups: Vec::new(),
            mounts: Vec::new(),
            static_dirs: Vec::new(),
            requests: Vec::new(),
            rewrite: Vec::new(),
            client_classes: Default::default(),
            asked: RequestLimits::default(),
            max_queued_requests: 0,
            accel_redirect: false,
            cgi_local_redirect: false,
            grpc_web_origins: Vec::new(),
            errors: Arc::new(errors::ErrorPolicy::default()),
            development: false,
            occasions: occasions::Setting::Calendar,
            access_log: access::Config {
                destination: access::Destination::Off,
                ..access::Config::default()
            },
            limits: Limits::default(),
            compression: compression::Compression::off(),
            trust: proxy::Trust::loopback(),
            https: None,
            spool: None,
            rate_buckets: None,
            recorder: None,
            tunnel: None,
        }
    }

    /// An edge on a free loopback port with no workers.
    async fn bare_edge() -> Edge {
        Edge::bind(bare_config()).await.expect("binding the edge")
    }

    // Section 13.18: a tunnel's listener is one of the listeners, named
    // by its tunnel, with no gate when it is a named tunnel's, and its
    // idle wait for the agent has a floor that its own limits raise.

    #[tokio::test]
    async fn a_tunnel_listener_is_named_and_keeps_its_agent_s_idle_connections_longer() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("office.sock");
        let socket = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let address = Address::Unix(path);

        let edge = Edge::bind(Config {
            tunnel: Some(TunnelListener {
                name: "office".to_owned(),
                listener: Arc::new(Socket::Unix(socket)),
                gate: None,
            }),
            ..bare_config()
        })
        .await
        .unwrap();

        let shared = Arc::clone(&edge.shared);
        let own = Address::Tcp(edge.local_addr());
        assert_eq!(shared.addresses, [own.clone(), address.clone()]);
        assert_eq!(shared.listener_name(&address), "office");
        assert_eq!(shared.listener_name(&own), own.to_string());
        assert!(shared.tunnel_on(&own).is_none());

        let tunnel = shared.tunnel_on(&address).unwrap();
        assert!(tunnel.gate.is_none());
        assert!(tunnel.trust.trusts(&Peer::Unix));

        let waits = |shared: &Shared| {
            [0, 1].map(|index| shared.tuning(index).limits.keep_alive_timeout_proxy)
        };

        assert_eq!(
            waits(&shared),
            [
                Limits::default().keep_alive_timeout_proxy,
                TUNNEL_KEEP_ALIVE
            ]
        );

        // The listener's own wait is in force when it is the longer, and
        // the floor when it is not.

        let own_wait = |seconds| {
            std::collections::HashMap::from([(
                address.clone(),
                ListenerLimits {
                    keep_alive_timeout_proxy: Some(Duration::from_secs(seconds)),
                    ..ListenerLimits::default()
                },
            )])
        };

        edge.limits().apply(Limits::default(), &own_wait(150));
        assert_eq!(waits(&shared)[1], Duration::from_secs(150));

        edge.limits().apply(Limits::default(), &own_wait(30));
        assert_eq!(waits(&shared)[1], TUNNEL_KEEP_ALIVE);

        // A name is told from an address by having no colon.

        assert!(tunnel::names("office") && tunnel::names(tunnel::LISTENER));
        assert!(!tunnel::names("127.0.0.1:80") && !tunnel::names("unix:/run/muru/t/office.sock"));
        assert!(!tunnel::names(""));
    }

    /// The accept loop counts as a connection while it runs, so a drain
    /// waits for it to notice: a connection accepted as the drain begins
    /// is counted before the loop lets go, and once the drain returns the
    /// edge no longer accepts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_drain_waits_for_the_accept_loop() {
        let edge = bare_edge().await;
        let address = edge.local_addr();
        let drainer = edge.drainer();
        let shared = Arc::clone(&drainer.shared);
        let running = tokio::spawn(edge.run());

        // The edge's own share, and the running loop's.

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

        while Arc::strong_count(&shared.connections) < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the accept loop never counted itself"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        assert!(
            drainer.drain(Duration::from_secs(5)).await,
            "the drain timed out"
        );
        assert_eq!(Arc::strong_count(&shared.connections), 1);

        let refused = tokio::net::TcpStream::connect(address).await.is_err();
        assert!(refused, "the edge still accepted after the drain returned");

        running.await.expect("the edge task").expect("the edge run");
    }
}
