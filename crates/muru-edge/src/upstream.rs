//! HTTP upstreams (design specification section 4.13): unmanaged HTTP
//! servers that routes, static fallbacks, traffic shares and
//! authentication sub-requests can target. A request to an upstream is
//! re-serialized as HTTP/1.1 or HTTP/2 after strict normalization, with
//! its body re-framed by the edge. The addresses take requests in turn;
//! one whose requests fail is ejected for a while and then tried again
//! gradually, and probes of a configured path mark each address healthy
//! or not.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_LENGTH, EXPECT, HOST, TRANSFER_ENCODING, UPGRADE};
use http::{HeaderMap, HeaderName, HeaderValue, Request, Response, StatusCode, Uri, Version};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Body as _, Frame, Incoming};
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use muru_proto::edge::v1 as pb;
use muru_proto::worker::v1 as worker;
use rustls_pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};

use crate::BoxError;
use crate::activity::Patience;
use crate::errors::Problem;
use crate::link::{self, Context, Handled, Recording};
use crate::metrics::Sample;
use crate::routing::RedirectFlags;

/// The reason an upstream that could not answer is reported with.
pub const FAILED_REASON: &str = "upstream_failed";

/// The reason a request is refused while every address of a managed
/// server is starting and `MAX_HELD` requests already wait (issue 919).
pub const STARTING_REASON: &str = "upstream_starting";

/// The reason of the 503 answered while every instance of a managed
/// server has exited and none is to be started again (issue 1001).
pub const DOWN_REASON: &str = "upstream_down";

/// The most requests one upstream holds at a time, in one edge process,
/// while every one of its addresses is starting (issue 919).
const MAX_HELD: usize = 256;

/// How long a connection may take to open when the upstream does not say.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long an ejected address is left out when the upstream does not say.
const DEFAULT_EJECT_FOR: Duration = Duration::from_secs(30);

/// The most an ejection grows to, as a multiple of `eject_for`.
const MAX_EJECTION_GROWTH: u32 = 10;

/// How often addresses are probed when the upstream does not say.
const DEFAULT_PROBE_INTERVAL: Duration = Duration::from_secs(10);

/// How long a probe may take when the upstream does not say.
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Idle connections kept per address, and how long one is kept when the
/// server does not say for less with Keep-Alive.
const IDLE_PER_ADDRESS: usize = 16;
const IDLE_FOR: Duration = Duration::from_secs(60);

/// The name an upstream's requests are logged under as their group.
pub const GROUP: &str = "upstream";

/// The body sent to an upstream: the client's, streamed, or one the edge
/// buffered.
type OutBody = UnsyncBoxBody<Bytes, BoxError>;

/// A connection to an upstream, whichever transport carries it.
trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

type Connection = TokioIo<Box<dyn Stream>>;

/// The HTTP version an upstream speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Http1,
    H2c,
    H2,
}

impl Protocol {
    fn is_h2(self) -> bool {
        matches!(self, Self::H2c | Self::H2)
    }
}

/// Where an address listens.
enum Target {
    Tcp(String),
    Unix(PathBuf),
}

/// What probes and requests have found out about an address.
#[derive(Default)]
struct State {
    /// What probes say: nothing yet, or without probes.
    probed: Option<bool>,
    probe_successes: u32,
    probe_failures: u32,
    /// Failed requests in a row.
    failures: u32,
    /// Set aside until then, after failures.
    ejected_until: Option<Instant>,
    /// Ejections in a row, each longer than the last.
    ejections: u32,
    /// A trial request is in flight after an ejection.
    trying: bool,
}

/// Whether a request may try an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admission {
    /// In service.
    Open,
    /// Ejected, but its time is up and no trial is in flight.
    Trial,
    /// Ejected or unhealthy.
    Closed,
}

/// The claim on an ejected address's one trial request. Dropped with no
/// outcome, because the client left first or its body broke off, it leaves
/// the address due another.
struct Trial(Arc<Address>);

impl Drop for Trial {
    fn drop(&mut self) {
        self.0.state.lock().expect("upstream state poisoned").trying = false;
    }
}

/// One address of an upstream, with its connections and its health.
struct Address {
    text: String,
    target: Target,
    state: Mutex<State>,
    /// HTTP/1.1 connections between requests, newest last, each with
    /// when it stops being used.
    idle: Mutex<VecDeque<(http1::SendRequest<OutBody>, Instant)>>,
    /// The HTTP/2 connection, which multiplexes.
    h2: Mutex<Option<http2::SendRequest<OutBody>>>,
}

impl Address {
    fn new(text: &str) -> Result<Self, String> {
        let target = match text.strip_prefix("unix:") {
            Some(path) if path.starts_with('/') => Target::Unix(PathBuf::from(path)),
            Some(_) => return Err(format!("{text:?}: a Unix socket path must be absolute")),
            None => {
                let (host, port) = text
                    .rsplit_once(':')
                    .ok_or_else(|| format!("{text:?} is not host:port or unix:/path"))?;

                if host.is_empty() || port.parse::<u16>().is_err() {
                    return Err(format!("{text:?} is not host:port or unix:/path"));
                }

                Target::Tcp(text.to_owned())
            }
        };

        Ok(Self {
            text: text.to_owned(),
            target,
            state: Mutex::new(State::default()),
            idle: Mutex::new(VecDeque::new()),
            h2: Mutex::new(None),
        })
    }

    /// The host part of a TCP address, for TLS.
    fn host(&self) -> Option<String> {
        match &self.target {
            Target::Tcp(text) => text.rsplit_once(':').map(|(host, _)| {
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned()
            }),
            Target::Unix(_) => None,
        }
    }

    fn admission(&self, now: Instant) -> Admission {
        let state = self.state.lock().expect("upstream state poisoned");

        if state.probed == Some(false) {
            return Admission::Closed;
        }

        match state.ejected_until {
            None => Admission::Open,
            Some(until) if now < until || state.trying => Admission::Closed,
            Some(_) => Admission::Trial,
        }
    }

    /// Whether the address takes requests now.
    fn available(&self) -> bool {
        self.admission(Instant::now()) != Admission::Closed
    }

    /// Claim the one trial request an ejected address gets once its time
    /// is up.
    fn claim_trial(self: &Arc<Self>) -> Option<Trial> {
        let mut state = self.state.lock().expect("upstream state poisoned");

        if state.trying {
            return None;
        }

        state.trying = true;
        Some(Trial(Arc::clone(self)))
    }

    /// A request got its response head: the address is in service, and
    /// an ejection it was recovering from is over.
    fn succeeded(&self, upstream: &str) {
        let mut state = self.state.lock().expect("upstream state poisoned");
        state.failures = 0;
        state.trying = false;

        if state.ejected_until.take().is_some() {
            state.ejections = 0;
            tracing::info!(upstream, address = %self.text, "upstream address back in service");
        }
    }

    /// A request could not be sent or got no response head: after
    /// enough in a row, the address is ejected, for longer each time.
    fn failed(&self, upstream: &str, eject_after: u32, eject_for: Duration) {
        let mut state = self.state.lock().expect("upstream state poisoned");
        state.failures += 1;
        let trial_failed = std::mem::take(&mut state.trying);

        if eject_after == 0 || (state.failures < eject_after && !trial_failed) {
            return;
        }

        state.ejections = (state.ejections + 1).min(MAX_EJECTION_GROWTH);
        let growth = (1u32 << (state.ejections - 1).min(4)).min(MAX_EJECTION_GROWTH);
        let period = eject_for * growth;
        state.ejected_until = Some(Instant::now() + period);
        state.failures = 0;
        tracing::warn!(
            upstream,
            address = %self.text,
            "upstream address ejected for {}s after failed requests",
            period.as_secs()
        );
    }

    /// A probe's verdict, counted towards the thresholds.
    fn probed(&self, ok: bool, config: &Probe, upstream: &str) {
        let mut state = self.state.lock().expect("upstream state poisoned");

        if ok {
            state.probe_successes += 1;
            state.probe_failures = 0;
        } else {
            state.probe_failures += 1;
            state.probe_successes = 0;
        }

        let verdict = if state.probe_failures >= config.unhealthy_after {
            Some(false)
        } else if state.probe_successes >= config.healthy_after || state.probed.is_none() && ok {
            Some(true)
        } else {
            state.probed
        };

        if verdict != state.probed {
            match verdict {
                Some(true) => {
                    tracing::info!(upstream, address = %self.text, "upstream address healthy")
                }
                Some(false) => {
                    tracing::warn!(upstream, address = %self.text, "upstream address unhealthy")
                }
                None => {}
            }

            state.probed = verdict;
        }
    }
}

/// Active health checks.
struct Probe {
    path: Option<String>,
    interval: Duration,
    timeout: Duration,
    unhealthy_after: u32,
    healthy_after: u32,
}

/// Section 9.9: the addresses the daemon says are still starting, each a
/// managed server's instance started again that has not yet answered its
/// readiness probe (issue 917), and the requests held while every
/// address is (issue 919). The upstreams that successive snapshots make
/// under one name share it, so a request held on an earlier snapshot's
/// upstream hears the snapshot that clears a mark.
#[derive(Default)]
struct Starting {
    addresses: tokio::sync::watch::Sender<Marks>,
    /// Requests held now.
    held: AtomicUsize,
}

/// The marks of one snapshot: the addresses out of service as starting,
/// and those of them whose instance exited and is not to be started
/// again, which nothing is gained by waiting for (issue 1001).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Marks {
    starting: HashSet<String>,
    down: HashSet<String>,
}

/// Why a request is not sent to a managed server at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    /// Every address is starting and too many requests wait already.
    TooManyHeld,
    /// Every address is down.
    Down,
}

/// Counts a request as held while it lives.
struct Held<'a>(&'a AtomicUsize);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// What requests and the probe task share.
struct Shared {
    name: String,
    addresses: Vec<Arc<Address>>,
    protocol: Protocol,
    /// The TLS configuration and the name checked, when the upstream
    /// speaks TLS.
    tls: Option<(Arc<rustls::ClientConfig>, Option<String>)>,
    trust_muru_headers: bool,
    /// Section 4.21: a detour's run, whose protocol is chosen request by
    /// request.
    detour: bool,
    /// The file hints by path the upstream may give when trusted
    /// (section 4.9).
    sendfile: Arc<crate::routing::Sendfile>,
    connect_timeout: Duration,
    eject_after: u32,
    eject_for: Duration,
    /// The address the next request starts with.
    next: AtomicUsize,
    starting: Arc<Starting>,
}

impl Shared {
    /// The addresses a request tries, in turn from where the last
    /// request left off: those in service (not ejected, unhealthy or
    /// starting), and among them, at its turn,
    /// one whose ejection is over and which may take its one trial
    /// request (section 4.13), so that an address comes back while the
    /// others serve. When none is in service or due a trial, every
    /// address, which is better than answering nothing.
    fn in_turn(&self, now: Instant) -> Vec<(&Arc<Address>, Admission)> {
        let count = self.addresses.len();
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let in_order = (0..count).map(|offset| &self.addresses[(start + offset) % count]);
        let marks = self.starting.addresses.borrow();
        let starting = &marks.starting;

        let candidates: Vec<(&Arc<Address>, Admission)> = in_order
            .clone()
            .map(|address| {
                if starting.contains(&address.text) {
                    (address, Admission::Closed)
                } else {
                    (address, address.admission(now))
                }
            })
            .filter(|(_, admission)| *admission != Admission::Closed)
            .collect();

        if candidates.is_empty() {
            return in_order
                .map(|address| (address, Admission::Closed))
                .collect();
        }

        candidates
    }

    /// A request to `address` failed, which counts against it unless the
    /// address is still starting (issue 917): it is never ejected, or its
    /// ejection lengthened, for refusing connections while it starts.
    fn failed(&self, address: &Address) {
        if self
            .starting
            .addresses
            .borrow()
            .starting
            .contains(&address.text)
        {
            return;
        }

        address.failed(&self.name, self.eject_after, self.eject_for);
    }

    /// Whether every address is still starting, by the marks given.
    fn all_starting(&self, marks: &Marks) -> bool {
        self.addresses
            .iter()
            .all(|address| marks.starting.contains(&address.text))
    }

    /// Whether every address is down, by the marks given: nothing is
    /// going to answer until someone starts an instance by hand.
    fn all_down(&self, marks: &Marks) -> bool {
        self.addresses
            .iter()
            .all(|address| marks.down.contains(&address.text))
    }

    /// Section 9.9 (issue 919): with every address still starting, hold
    /// the request until a snapshot brings one into service, for as long
    /// as `wait` within the request's `deadline`; the time held counts
    /// against the deadline, which was set when the request arrived. A
    /// request held to its bound goes on to be tried as any other is.
    /// When `MAX_HELD` requests are held already the request is refused,
    /// and with every address down it is refused without waiting, now or
    /// when a snapshot says so while it is held (issue 1001); `Err` says
    /// which.
    async fn hold(&self, wait: Duration, deadline: Instant) -> Result<(), Refused> {
        let mut marks = self.starting.addresses.subscribe();

        {
            let now = marks.borrow_and_update();

            if self.all_down(&now) {
                return Err(Refused::Down);
            }

            if !self.all_starting(&now) {
                return Ok(());
            }
        }

        if self.starting.held.fetch_add(1, Ordering::Relaxed) >= MAX_HELD {
            self.starting.held.fetch_sub(1, Ordering::Relaxed);
            return Err(Refused::TooManyHeld);
        }

        let _held = Held(&self.starting.held);
        let until = tokio::time::Instant::from_std((Instant::now() + wait).min(deadline));

        loop {
            match tokio::time::timeout_at(until, marks.changed()).await {
                Ok(Ok(())) => {
                    let now = marks.borrow_and_update();

                    if self.all_down(&now) {
                        return Err(Refused::Down);
                    }

                    if !self.all_starting(&now) {
                        return Ok(());
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    /// The deadline for a client's request to the upstream: the limits'
    /// for any upstream, none to speak of for a detour (section 4.21).
    fn request_deadline(&self, limits: &crate::Limits) -> Duration {
        if self.detour {
            DETOUR_DEADLINE
        } else {
            limits.request_deadline
        }
    }

    /// How long a response may pause between pieces.
    fn response_idle_timeout(&self, limits: &crate::Limits) -> Duration {
        if self.detour {
            DETOUR_IDLE_TIMEOUT
        } else {
            limits.response_idle_timeout
        }
    }

    /// Whether the error override and error pages may replace the
    /// upstream's own error responses: never a detour's.
    fn overrides_errors(&self) -> bool {
        !self.detour
    }

    /// The protocol a request goes over: the upstream's, or for a detour
    /// h2c when the request is gRPC (gRPC-Web included, which the run's
    /// edge translates) and HTTP/1.1 otherwise (section 4.21).
    fn protocol_for(&self, headers: &HeaderMap) -> Protocol {
        if !self.detour {
            return self.protocol;
        }

        if crate::grpc::Protocol::of(headers).is_some() {
            Protocol::H2c
        } else {
            Protocol::Http1
        }
    }
}

/// Whether the client said it takes trailers, as a gRPC client does.
fn wants_trailers(headers: &HeaderMap) -> bool {
    headers
        .get_all(http::header::TE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|option| option.trim().eq_ignore_ascii_case("trailers"))
}

/// How long a detour's response may pause between pieces: a request
/// held at a breakpoint is answered when the debugger lets it go
/// (section 4.21).
const DETOUR_IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// A detour's request deadline, which in effect it has none of: far
/// enough off that nothing a person does at a breakpoint reaches it.
const DETOUR_DEADLINE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// An upstream of a snapshot.
pub struct Upstream {
    shared: Arc<Shared>,
    probe: Option<tokio::task::JoinHandle<()>>,
    /// Section 4.21: set when a detour leaves the routing, which closes
    /// the WebSockets relayed to it. The upstreams successive snapshots
    /// make for one detour share it.
    ended: Arc<tokio::sync::watch::Sender<bool>>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        if let Some(probe) = &self.probe {
            probe.abort();
        }
    }
}

impl Upstream {
    /// Compile an upstream from a snapshot, starting its probes.
    pub fn from_message(message: &pb::Upstream) -> Result<Self, String> {
        Self::from_message_after(message, None)
    }

    /// Compile an upstream from a snapshot as `from_message` does, taking
    /// over the starting marks of `earlier`, the upstream of the same
    /// name the previous snapshot made, with the requests it holds.
    pub fn from_message_after(
        message: &pb::Upstream,
        earlier: Option<&Upstream>,
    ) -> Result<Self, String> {
        if message.addresses.is_empty() {
            return Err("addresses names nowhere".to_owned());
        }

        let addresses = message
            .addresses
            .iter()
            .map(|text| Address::new(text).map(Arc::new))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("addresses: {error}"))?;

        // The marks an earlier snapshot's upstream of the same name
        // shares are replaced, which wakes the requests it holds.

        let starting =
            earlier.map_or_else(Arc::default, |earlier| Arc::clone(&earlier.shared.starting));
        starting.addresses.send_replace(Marks {
            starting: message.starting.iter().cloned().collect(),
            down: message.down.iter().cloned().collect(),
        });

        let protocol = match message.protocol.as_str() {
            "" | "http1" => Protocol::Http1,
            "h2c" => Protocol::H2c,
            "h2" => Protocol::H2,
            other => return Err(format!("protocol {other:?} is not http1, h2c or h2")),
        };

        let tls = if message.tls || protocol == Protocol::H2 {
            let server_name =
                (!message.tls_server_name.is_empty()).then(|| message.tls_server_name.clone());

            if server_name.is_none() && addresses.iter().any(|address| address.host().is_none()) {
                return Err("tls.server_name is needed with a Unix socket address".to_owned());
            }

            Some((
                Arc::new(client_config(
                    &message.tls_ca_pem,
                    message.tls_insecure,
                    protocol,
                )?),
                server_name,
            ))
        } else {
            None
        };

        let millis = |value: u64, default: Duration| {
            if value == 0 {
                default
            } else {
                Duration::from_millis(value)
            }
        };
        let shared = Arc::new(Shared {
            name: message.name.clone(),
            addresses,
            protocol,
            tls,
            trust_muru_headers: message.trust_muru_headers,
            detour: message.detour,
            sendfile: crate::routing::Sendfile::new(
                &message.sendfile_roots,
                &message.sendfile_header,
            ),
            connect_timeout: millis(message.connect_timeout_ms, DEFAULT_CONNECT_TIMEOUT),
            eject_after: message.eject_after,
            eject_for: millis(message.eject_for_ms, DEFAULT_EJECT_FOR),
            next: AtomicUsize::new(0),
            starting,
        });

        let probe = message.probe.as_ref().map(|probe| {
            let config = Probe {
                path: (!probe.path.is_empty()).then(|| probe.path.clone()),
                interval: millis(probe.interval_ms, DEFAULT_PROBE_INTERVAL),
                timeout: millis(probe.timeout_ms, DEFAULT_PROBE_TIMEOUT),
                unhealthy_after: if probe.unhealthy_after == 0 {
                    3
                } else {
                    probe.unhealthy_after
                },
                healthy_after: if probe.healthy_after == 0 {
                    2
                } else {
                    probe.healthy_after
                },
            };
            tokio::spawn(run_probes(Arc::clone(&shared), config))
        });

        Ok(Self {
            shared,
            probe,
            ended: Arc::new(tokio::sync::watch::Sender::new(false)),
        })
    }

    /// Whether the upstream is a detour's run (section 4.21).
    pub fn is_detour(&self) -> bool {
        self.shared.detour
    }

    /// Take over the WebSockets relayed through the upstream an earlier
    /// snapshot made for the same detour, so that they last as long as
    /// the detour and not as long as one snapshot.
    pub fn carry_relays(&mut self, earlier: &Upstream) {
        self.ended = Arc::clone(&earlier.ended);
    }

    /// Let go of the requests held for an address to come into service,
    /// as a snapshot that leaves the upstream out does: they are tried
    /// as they are.
    pub fn release_held(&self) {
        self.shared
            .starting
            .addresses
            .send_replace(Marks::default());
    }

    /// Close every WebSocket relayed through the upstream, as the end of
    /// a detour does.
    pub fn end_relays(&self) {
        self.ended.send_replace(true);
    }

    /// The upstream's name.
    pub fn name(&self) -> &str {
        &self.shared.name
    }

    /// Whether X-Muru-Redirect from the upstream is honored.
    pub fn trusts_muru_headers(&self) -> bool {
        self.shared.trust_muru_headers
    }

    /// The file hints by path the upstream may give (section 4.9).
    pub fn sendfile(&self) -> Arc<crate::routing::Sendfile> {
        Arc::clone(&self.shared.sendfile)
    }

    /// The health gauge of each address: 1 when it takes requests.
    pub fn samples(&self) -> Vec<Sample> {
        self.shared
            .addresses
            .iter()
            .map(|address| {
                Sample::new(
                    "muru_upstream_health",
                    &[
                        ("upstream", self.shared.name.as_str()),
                        ("address", address.text.as_str()),
                    ],
                    if address.available() { 1.0 } else { 0.0 },
                )
            })
            .collect()
    }
}

/// The TLS client configuration for an upstream: the given roots or the
/// public ones, or no checking at all when the operator says so, and the
/// protocol through ALPN.
fn client_config(
    ca_pem: &str,
    insecure: bool,
    protocol: Protocol,
) -> Result<rustls::ClientConfig, String> {
    use rustls_pki_types::pem::PemObject;

    let builder = rustls::ClientConfig::builder_with_provider(crate::tls::crypto_provider())
        .with_safe_default_protocol_versions()
        .map_err(|error| format!("tls: {error}"))?;

    let mut config = if insecure {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerification))
            .with_no_client_auth()
    } else {
        let mut roots = rustls::RootCertStore::empty();

        if ca_pem.is_empty() {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        } else {
            let certificates = rustls_pki_types::CertificateDer::pem_slice_iter(ca_pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| format!("tls.ca: {error}"))?;
            let (added, _) = roots.add_parsable_certificates(certificates);

            if added == 0 {
                return Err("tls.ca holds no certificate".to_owned());
            }
        }

        builder.with_root_certificates(roots).with_no_client_auth()
    };

    config.alpn_protocols = vec![if protocol.is_h2() {
        b"h2".to_vec()
    } else {
        b"http/1.1".to_vec()
    }];
    Ok(config)
}

/// A verifier that accepts any certificate, for `verify = false`.
#[derive(Debug)]
struct NoVerification;

impl rustls::client::danger::ServerCertVerifier for NoVerification {
    fn verify_server_cert(
        &self,
        _: &rustls_pki_types::CertificateDer<'_>,
        _: &[rustls_pki_types::CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls_pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls_pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        crate::tls::crypto_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Open a connection to an address, with TLS when the upstream speaks it.
async fn connect(shared: &Shared, address: &Address) -> std::io::Result<Box<dyn Stream>> {
    let stream: Box<dyn Stream> = match &address.target {
        Target::Tcp(target) => {
            let stream = TcpStream::connect(target).await?;
            stream.set_nodelay(true)?;
            Box::new(stream)
        }
        Target::Unix(path) => Box::new(UnixStream::connect(path).await?),
    };

    let Some((config, server_name)) = &shared.tls else {
        return Ok(stream);
    };

    let name = server_name
        .clone()
        .or_else(|| address.host())
        .unwrap_or_default();
    let name = ServerName::try_from(name)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let connector = tokio_rustls::TlsConnector::from(Arc::clone(config));
    let tls = connector.connect(name, stream).await?;
    Ok(Box::new(tls))
}

/// Open a connection within the connect timeout.
async fn connect_in_time(shared: &Shared, address: &Address) -> std::io::Result<Connection> {
    match tokio::time::timeout(shared.connect_timeout, connect(shared, address)).await {
        Ok(Ok(stream)) => Ok(TokioIo::new(stream)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the connection did not open within connect_timeout",
        )),
    }
}

/// A way to send one request to an address.
enum Sender {
    Http1 {
        sender: http1::SendRequest<OutBody>,
        /// Taken from the idle connections rather than opened now.
        reused: bool,
    },
    Http2(http2::SendRequest<OutBody>),
}

/// A connection ready to take a request over `protocol`: an idle one,
/// unless `fresh` asks for a new one, else a new one.
async fn sender_for(
    shared: &Shared,
    address: &Address,
    protocol: Protocol,
    fresh: bool,
) -> std::io::Result<Sender> {
    if protocol.is_h2() {
        let existing = address.h2.lock().expect("upstream h2 poisoned").clone();

        if let Some(sender) = existing
            && !sender.is_closed()
        {
            return Ok(Sender::Http2(sender));
        }

        let io = connect_in_time(shared, address).await?;
        let (sender, connection) = http2::Builder::new(TokioExecutor::new())
            .handshake(io)
            .await
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::debug!(%error, "an upstream HTTP/2 connection ended with an error");
            }
        });
        *address.h2.lock().expect("upstream h2 poisoned") = Some(sender.clone());
        return Ok(Sender::Http2(sender));
    }

    let now = Instant::now();
    let idle = || {
        if fresh {
            return None;
        }

        address
            .idle
            .lock()
            .expect("upstream idle poisoned")
            .pop_back()
    };

    while let Some((sender, until)) = idle() {
        if now < until && !sender.is_closed() && sender.is_ready() {
            return Ok(Sender::Http1 {
                sender,
                reused: true,
            });
        }
    }

    let io = connect_in_time(shared, address).await?;
    let (sender, connection) = http1::Builder::new()
        .handshake(io)
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    tokio::spawn(async move {
        if let Err(error) = connection.with_upgrades().await {
            tracing::debug!(%error, "an upstream connection ended with an error");
        }
    });

    Ok(Sender::Http1 {
        sender,
        reused: false,
    })
}

/// Put an HTTP/1.1 connection back for the next request, once its
/// response is fully read, for `idle_for`.
fn keep(address: &Address, sender: http1::SendRequest<OutBody>, idle_for: Duration) {
    if sender.is_closed() || idle_for.is_zero() {
        return;
    }

    let mut idle = address.idle.lock().expect("upstream idle poisoned");

    while idle.len() >= IDLE_PER_ADDRESS {
        idle.pop_front();
    }

    idle.push_back((sender, Instant::now() + idle_for));
}

/// How long a connection may sit idle before the edge stops using it: a
/// second less than the server's Keep-Alive timeout when it sends one,
/// since a server may close a connection at its timeout as a request
/// arrives, and never more than `IDLE_FOR`.
fn idle_for(headers: &HeaderMap) -> Duration {
    let timeout = headers
        .get_all("keep-alive")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|parameter| {
            let (name, value) = parameter.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("timeout")
                .then(|| value.trim().parse::<u64>().ok())
                .flatten()
        });

    match timeout {
        Some(seconds) => Duration::from_secs(seconds.saturating_sub(1)).min(IDLE_FOR),
        None => IDLE_FOR,
    }
}

/// Why a request to an address did not get a response head.
enum Failure {
    /// Nothing was sent, and the request is back in its slot for another
    /// address to try.
    Unsent(String),
    /// The request went out and the response did not come whole.
    Sent(String),
    /// The request went out whole on a connection kept from an earlier
    /// request, and the connection closed with nothing read back: the
    /// server had let the connection go, which it may do at any time.
    Dropped(String),
    /// The deadline passed first.
    Timeout,
}

/// The response head and, over HTTP/1.1, the connection to keep once
/// the body has arrived.
type Answer = (Response<Incoming>, Option<http1::SendRequest<OutBody>>);

/// Send the request in `slot` to an address over `protocol` and wait for
/// the response head, on a new connection when `fresh`. A request that
/// was never sent goes back into the slot. The record says an address
/// has the request from the moment it goes out, since its client may
/// leave before the answer.
async fn send(
    shared: &Shared,
    failing: &link::Failing<'_>,
    address: &Address,
    protocol: Protocol,
    slot: &mut Option<Request<OutBody>>,
    deadline: Instant,
    fresh: bool,
) -> Result<Answer, Failure> {
    loop {
        let sender = match sender_for(shared, address, protocol, fresh).await {
            Ok(sender) => sender,
            Err(error) => return Err(Failure::Unsent(error.to_string())),
        };

        let outgoing = slot.take().expect("the request is sent once");
        failing.taken(true);

        let (sent, kept) = match sender {
            Sender::Http1 { mut sender, reused } => {
                let sent =
                    tokio::time::timeout_at(deadline.into(), sender.try_send_request(outgoing));

                match sent.await {
                    Ok(Ok(response)) => return Ok((response, Some(sender))),
                    Ok(Err(error)) => (error, reused),
                    Err(_) => return Err(Failure::Timeout),
                }
            }
            Sender::Http2(mut sender) => {
                let sent =
                    tokio::time::timeout_at(deadline.into(), sender.try_send_request(outgoing));

                match sent.await {
                    Ok(Ok(response)) => return Ok((response, None)),
                    Ok(Err(error)) => (error, false),
                    Err(_) => return Err(Failure::Timeout),
                }
            }
        };

        // A connection kept between requests may have gone away unseen:
        // the request was not sent, so a fresh connection takes it.

        let mut sent = sent;
        let message = sent.take_message();
        let error = sent.into_error();
        failing.taken(message.is_none());

        match message {
            Some(message) if kept => {
                *slot = Some(message);
                continue;
            }
            Some(message) => {
                *slot = Some(message);
                return Err(Failure::Unsent(error.to_string()));
            }
            None if kept && closed_under(&error) => {
                return Err(Failure::Dropped(error.to_string()));
            }
            None => return Err(Failure::Sent(error.to_string())),
        }
    }
}

/// Whether a request's connection closed before anything came back: at
/// its end, or reset by a server that had already let it go.
fn closed_under(error: &hyper::Error) -> bool {
    error.is_incomplete_message()
        || std::error::Error::source(error)
            .and_then(|source| source.downcast_ref::<std::io::Error>())
            .is_some_and(|io| {
                matches!(
                    io.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                )
            })
}

/// Probe each address in turn, forever: the task ends when the upstream
/// is dropped with its snapshot.
async fn run_probes(shared: Arc<Shared>, config: Probe) {
    loop {
        for address in &shared.addresses {
            let ok = tokio::time::timeout(config.timeout, probe_once(&shared, address, &config))
                .await
                .unwrap_or(false);
            address.probed(ok, &config, &shared.name);
        }

        tokio::time::sleep(config.interval).await;
    }
}

/// One probe: a connection that opens, and a 2xx or 3xx to the path
/// when one is configured, over a connection of the probe's own.
async fn probe_once(shared: &Shared, address: &Address, config: &Probe) -> bool {
    let io = match connect(shared, address).await {
        Ok(stream) => TokioIo::new(stream),
        Err(error) => {
            tracing::debug!(upstream = %shared.name, address = %address.text, %error, "probe could not connect");
            return false;
        }
    };

    let Some(path) = &config.path else {
        return true;
    };

    let host = address.host().unwrap_or_else(|| shared.name.clone());
    let request = Request::builder()
        .method(http::Method::GET)
        .uri(if shared.protocol.is_h2() {
            format!("{}://{host}{path}", scheme(shared))
        } else {
            path.clone()
        })
        .version(if shared.protocol.is_h2() {
            Version::HTTP_2
        } else {
            Version::HTTP_11
        })
        .header(HOST, host.as_str())
        .header(http::header::USER_AGENT, "muru-probe")
        .body(
            Empty::<Bytes>::new()
                .map_err(|never| match never {})
                .boxed_unsync(),
        );
    let Ok(request) = request else {
        return false;
    };

    let response = if shared.protocol.is_h2() {
        let Ok((mut sender, connection)) = http2::Builder::new(TokioExecutor::new())
            .handshake(io)
            .await
        else {
            return false;
        };

        tokio::spawn(connection);
        sender.send_request(request).await
    } else {
        let Ok((mut sender, connection)) = http1::Builder::new().handshake(io).await else {
            return false;
        };
        tokio::spawn(connection);
        sender.send_request(request).await
    };

    match response {
        Ok(response) => response.status().is_success() || response.status().is_redirection(),
        Err(error) => {
            tracing::debug!(upstream = %shared.name, address = %address.text, %error, "probe failed");
            false
        }
    }
}

fn scheme(shared: &Shared) -> &'static str {
    if shared.tls.is_some() {
        "https"
    } else {
        "http"
    }
}

/// The request body as it goes to the upstream: nothing, bytes the edge
/// holds, the client's stream as it is (a gRPC call's), or the client's
/// stream counted and timed on the way.
enum Payload {
    Empty,
    Buffered(Bytes),
    Streamed(crate::body::RequestBody),
    Guarded(crate::body::Guarded),
}

impl Payload {
    /// The same body again, for a request sent a second time; none for
    /// the client's stream, which is read once.
    fn again(&self) -> Option<Self> {
        match self {
            Self::Empty => Some(Self::Empty),
            Self::Buffered(data) => Some(Self::Buffered(data.clone())),
            Self::Streamed(_) | Self::Guarded(_) => None,
        }
    }

    fn into_body(self) -> OutBody {
        match self {
            Self::Empty => Empty::<Bytes>::new()
                .map_err(|never| match never {})
                .boxed_unsync(),
            Self::Buffered(data) => Full::new(data)
                .map_err(|never| match never {})
                .boxed_unsync(),
            Self::Streamed(incoming) => incoming.map_err(BoxError::from).boxed_unsync(),
            Self::Guarded(guarded) => guarded.boxed_unsync(),
        }
    }
}

/// Send a request to the upstream and answer with its response: a 502
/// `upstream_failed` when no address answers, 504 `deadline` when none
/// answers in time. An X-Muru-Redirect from a trusted upstream is an
/// internal redirect, as from an application.
pub async fn handle(
    parts: &mut http::request::Parts,
    mut body: Option<crate::body::RequestBody>,
    upstream: Arc<Upstream>,
    context: &Context<'_>,
) -> Handled {
    let shared = &upstream.shared;
    let upgrade = crate::websocket::detect(parts);
    let limits = &context.limits;
    let recording = Recording::new(context, parts);
    let failing = link::failing(context, parts, Some(recording));

    // Section 4.13: strict normalization. The message is re-serialized,
    // so a request whose framing is ambiguous never reaches the upstream.

    if parts.headers.contains_key(CONTENT_LENGTH) && parts.headers.contains_key(TRANSFER_ENCODING) {
        return Handled::Response(failing.close(Problem::new(
            StatusCode::BAD_REQUEST,
            "malformed",
            "The request carries both Content-Length and Transfer-Encoding.",
        )));
    }

    let content_length = match parts.headers.get(CONTENT_LENGTH) {
        None => None,
        Some(value) => match value
            .to_str()
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
        {
            Some(length) => Some(length),
            None => {
                return Handled::Response(failing.close(Problem::new(
                    StatusCode::BAD_REQUEST,
                    "malformed",
                    "The request's Content-Length is not a number.",
                )));
            }
        },
    };

    if content_length.is_some_and(|length| length > limits.max_body_size) {
        return Handled::Response(failing.too_large());
    }

    // Section 4.21: a detour is reached over h2c for gRPC, which needs
    // HTTP/2 end to end, and over HTTP/1.1 for everything else, upgrades
    // included.

    let protocol = shared.protocol_for(&parts.headers);

    if upgrade.is_some() && protocol.is_h2() {
        return Handled::Response(failing.respond(Problem::new(
            StatusCode::BAD_GATEWAY,
            FAILED_REASON,
            "WebSocket upgrades reach an upstream over HTTP/1.1 only.",
        )));
    }

    // Section 4.13 (issue 1232): the client's body goes to the upstream
    // as it arrives, with its length when it declared one and chunked,
    // or as DATA frames, when it did not; whether a body without a
    // length is taken is the upstream's to say. One without a length is
    // counted against max_body_size on the way, and a client that stops
    // sending is given up. A sub-request brings none.

    let mut payload = Payload::Empty;

    let cut = Arc::new(crate::body::CutNote::default());

    if matches!(payload, Payload::Empty)
        && body.as_ref().is_some_and(|body| !body.is_end_stream())
        && let Some(incoming) = body.take()
    {
        // A gRPC call to an HTTP/2 upstream, a detour's included, is a
        // stream of messages that may pause for as long as the call
        // lasts, and max_body_size does not bound it.

        let streams = protocol.is_h2() && crate::grpc::Protocol::of(&parts.headers).is_some();

        payload = if streams {
            Payload::Streamed(incoming)
        } else {
            Payload::Guarded(crate::body::Guarded::new(
                incoming,
                content_length.is_none().then_some(limits.max_body_size),
                limits.body_idle_timeout,
                Arc::clone(&cut),
            ))
        };
    }

    let host = requested_host(parts, context);
    let mut headers = outgoing_headers(parts, context, &host, upgrade.is_some());

    // Section 4.21: the run is told how the request reached it, whether
    // by its preview, and under which path its route lies. The client's
    // own header went with the other X-Muru headers.

    if shared.detour {
        headers.insert(
            crate::detour::HEADER,
            context.detour.clone().unwrap_or_default().value(),
        );
    }

    // Section 4.21: a detour's run is told the port the client came to,
    // since it has none of its own for SERVER_PORT.

    if shared.detour
        && !headers.contains_key("x-forwarded-port")
        && let Ok(value) = HeaderValue::from_str(&context.server_port().to_string())
    {
        headers.insert(HeaderName::from_static("x-forwarded-port"), value);
    }

    // Section 4.5: behind a route that strips part of the path, the
    // upstream is sent the rest, and the stripped part is appended to the
    // trusted forwarded prefix, as a gateway's strip-prefix does.

    let target = target_after_strip(parts, &context.stripped);

    if !context.stripped.is_empty()
        && let Ok(value) = HeaderValue::from_str(&format!(
            "{}{}",
            context.prefix.as_deref().unwrap_or_default(),
            context.stripped
        ))
    {
        headers.insert(HeaderName::from_static("x-forwarded-prefix"), value);
    }

    // gRPC servers look for `te: trailers`, the one value HTTP/2 allows,
    // which goes as a hop-by-hop header otherwise.

    if protocol.is_h2() && wants_trailers(&parts.headers) {
        headers.insert(http::header::TE, HeaderValue::from_static("trailers"));
    }

    // Section 4.13: a WebSocket the client opened over HTTP/2 reaches the
    // HTTP/1.1 upstream as the HTTP/1.1 handshake, a GET with a key of the
    // edge's own, whose accept value the upstream's 101 must then carry.

    let (method, accept) = match &upgrade {
        Some(upgrade) if upgrade.over_http2() => (
            http::Method::GET,
            Some(crate::websocket::http1_handshake(&mut headers)),
        ),
        _ => (parts.method.clone(), None),
    };

    let length = match &payload {
        Payload::Empty => None,
        Payload::Buffered(data) => Some(data.len() as u64),
        Payload::Streamed(_) | Payload::Guarded(_) => content_length,
    };

    // The deadline: what is left of the client's, or a sub-request's
    // budget within it (sections 4.12 and 4.16).

    let deadline = match context.handler {
        Some(budget) => (context.arrived + limits.request_deadline).min(Instant::now() + budget),
        None => context.arrived + shared.request_deadline(limits),
    };

    // Section 9.9 (issue 919): with every address of a managed server
    // starting, the request waits for one to answer, within the queue
    // timeout and its deadline, rather than failing on a refused
    // connection.

    match shared.hold(limits.queue_timeout, deadline).await {
        Ok(()) => {}
        Err(Refused::TooManyHeld) => {
            let mut problem = Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                STARTING_REASON,
                "Every instance of the server was starting, and too many requests were waiting for one.",
            );
            problem.retry_after = Some(1);
            return Handled::Response(failing.respond(problem));
        }

        // Issue 1001: nothing is going to answer, so the request is not
        // held for the queue timeout to fail on a refused connection.
        Err(Refused::Down) => {
            return Handled::Response(failing.respond(Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                DOWN_REASON,
                "Every instance of the server has exited, and none is to be started again.",
            )));
        }
    }

    let candidates = shared.in_turn(Instant::now());

    // A request that may go again if a kept connection turns out to have
    // been closed by the server: one whose method is idempotent and whose
    // body the edge holds whole, or has none.

    let mut again = parts
        .method
        .is_idempotent()
        .then(|| payload.again().map(|payload| (payload, headers.clone())))
        .flatten();
    let mut retried = false;

    let dispatched = Instant::now();
    failing.sent(dispatched);
    failing.note_in_flight(|in_flight| in_flight.upstream());
    let mut slot = Some(build_request(
        &target,
        &method,
        shared,
        protocol,
        &host,
        headers,
        length,
        payload.into_body(),
    ));
    let mut last_error = String::new();
    let mut answered = None;

    // A request that was never sent stays in the slot for the next
    // address; one that went out in part cannot be sent again.

    for (address, admission) in candidates {
        if slot.is_none() {
            break;
        }

        // An address due a trial takes one request at a time; the claim
        // is made here, so an address never tried keeps none.

        let _trial = match admission {
            Admission::Trial => match address.claim_trial() {
                Some(trial) => Some(trial),
                None => continue,
            },
            _ => None,
        };

        // Section 4.13: the server closed a kept connection as the request
        // went out on it, so the request goes once more on a new one to
        // the same address, and the other kept connections, idle as long,
        // are let go.

        let mut fresh = false;

        let outcome = loop {
            match send(
                shared, &failing, address, protocol, &mut slot, deadline, fresh,
            )
            .await
            {
                Err(Failure::Dropped(error)) => match again.take() {
                    Some((payload, headers)) => {
                        tracing::debug!(
                            upstream = %shared.name,
                            address = %address.text,
                            "a kept upstream connection was closed under the request ({error}); sending it again"
                        );
                        address.idle.lock().expect("upstream idle poisoned").clear();
                        slot = Some(build_request(
                            &target,
                            &method,
                            shared,
                            protocol,
                            &host,
                            headers,
                            length,
                            payload.into_body(),
                        ));
                        retried = true;
                        fresh = true;
                    }
                    None => break Err(Failure::Sent(error)),
                },
                outcome => break outcome,
            }
        };

        match outcome {
            Ok((response, sender)) => {
                address.succeeded(&shared.name);
                answered = Some((address, response, sender));
                break;
            }
            Err(Failure::Unsent(error)) => {
                tracing::warn!(
                    upstream = %shared.name,
                    address = %address.text,
                    "upstream request could not be sent: {error}"
                );
                shared.failed(address);
                last_error = error;
            }
            Err(Failure::Sent(_) | Failure::Dropped(_) | Failure::Timeout)
                if cut.get().is_some() =>
            {
                // The client's body broke off, which abandoned the
                // request; the upstream is not at fault, and the answer
                // is for the body.

                return Handled::Response(match cut.get() {
                    Some(crate::body::Cut::TooLarge) => failing.too_large(),
                    Some(crate::body::Cut::Stalled) => failing.stalled(),
                    _ => failing.close(Problem::new(
                        StatusCode::BAD_REQUEST,
                        "malformed",
                        "The request body could not be read.",
                    )),
                });
            }
            Err(Failure::Sent(error) | Failure::Dropped(error)) => {
                tracing::warn!(
                    upstream = %shared.name,
                    address = %address.text,
                    "upstream request failed: {error}"
                );
                shared.failed(address);
                return Handled::Response(failing.respond(Problem::new(
                    StatusCode::BAD_GATEWAY,
                    FAILED_REASON,
                    "The upstream did not answer the request.",
                )));
            }
            Err(Failure::Timeout) => {
                shared.failed(address);
                return Handled::Response(failing.respond(failing.past_deadline("upstream")));
            }
        }
    }

    let Some((address, mut response, sender)) = answered else {
        return Handled::Response(failing.respond(Problem::new(
            StatusCode::BAD_GATEWAY,
            FAILED_REASON,
            if last_error.is_empty() {
                "No address of the upstream could be reached.".to_owned()
            } else {
                format!("No address of the upstream could be reached: {last_error}.")
            },
        )));
    };

    let status = response.status();
    let mut recording = failing.take_recording();

    if let Some(recording) = recording.as_mut() {
        recording.head_arrived(dispatched.elapsed(), Duration::ZERO, Duration::ZERO);
        recording.record.status = status.as_u16();
        recording
            .in_flight
            .responding(status.as_u16(), recording.record.application, None);
        recording.record.mount = address.text.clone();
        recording.record.retried = retried;
    }

    // Section 4.13: X-Muru headers from an upstream mean nothing unless
    // the operator trusts it; a trusted redirect goes through routing
    // again as from an application.

    if !shared.trust_muru_headers {
        let muru: Vec<HeaderName> = response
            .headers()
            .keys()
            .filter(|name| name.as_str().starts_with("x-muru-"))
            .cloned()
            .collect();

        for name in muru {
            response.headers_mut().remove(name);
        }
    }

    let head = worker::ResponseHead {
        status: u32::from(status.as_u16()),
        headers: headers_message(response.headers()),
        ..Default::default()
    };
    let response_end = response.body().is_end_stream();

    if upgrade.is_none()
        && shared.trust_muru_headers
        && let Some(redirect) = link::redirect_from(&head, response_end, RedirectFlags::default())
    {
        if let Some(recording) = recording.take() {
            recording.hop(status.as_u16());
        }

        drop(response);
        return Handled::Redirect(Box::new(redirect));
    }

    // Section 4.21: a detour's responses are the run's own, tracebacks
    // and all, so no error override or error page replaces them.

    if upgrade.is_none()
        && context.handler.is_none()
        && shared.overrides_errors()
        && let Some(problem) =
            link::override_from(&head, response_end, failing.negotiation(), &context.errors)
    {
        failing.put_recording(recording.take());
        drop(response);
        return Handled::Response(failing.respond(problem));
    }

    // Section 4.9: a trusted upstream's file hint by path is served by
    // the edge like an application's.

    if upgrade.is_none()
        && shared.trust_muru_headers
        && let Some(path) = link::sendfile_from(&head, &context.sendfile)
    {
        drop(response);
        return Handled::Response(
            link::serve_hint(
                &path,
                parts,
                context,
                &head,
                &failing,
                recording.take(),
                None,
            )
            .await,
        );
    }

    // The upstream accepted the WebSocket: the connection is handed over
    // on both sides and bytes are copied between them.

    if let Some(upgrade) = upgrade
        && status == StatusCode::SWITCHING_PROTOCOLS
    {
        if let Some(accept) = &accept
            && response
                .headers()
                .get(http::header::SEC_WEBSOCKET_ACCEPT)
                .is_none_or(|value| value.as_bytes() != accept.as_bytes())
        {
            failing.put_recording(recording.take());
            drop(response);
            return Handled::Response(failing.respond(Problem::new(
                StatusCode::BAD_GATEWAY,
                FAILED_REASON,
                "The upstream accepted the WebSocket without the key it was sent.",
            )));
        }

        // The handshake's own headers are the edge's to answer the client
        // with, as its protocol needs; the rest, a subprotocol say, go on.

        let named = connection_options(response.headers());
        let kept: Vec<worker::Header> = head
            .headers
            .into_iter()
            .filter(|header| {
                let name = String::from_utf8_lossy(&header.name);
                !crate::is_hop_by_hop(&name, &named)
                    && !name.eq_ignore_ascii_case(http::header::SEC_WEBSOCKET_ACCEPT.as_str())
            })
            .collect();
        let upstream_side = hyper::upgrade::on(&mut response);
        let answer = crate::websocket::accepted_response(&upgrade, kept);
        let ended = shared.detour.then(|| upstream.ended.subscribe());
        tokio::spawn(relay(upgrade, upstream_side, recording, ended));
        return Handled::Response(answer);
    }

    let mut builder = Response::builder().status(status);

    if let Some(headers) = builder.headers_mut() {
        let named = connection_options(response.headers());
        let kept: Vec<worker::Header> = head
            .headers
            .into_iter()
            .filter(|header| {
                let name = String::from_utf8_lossy(&header.name);
                !crate::is_hop_by_hop(&name, &named)
            })
            .collect();
        crate::copy_headers(headers, kept);
    }

    let idle_for = idle_for(response.headers());
    let body = response.into_body();

    let response = if response_end {
        if let Some(sender) = sender {
            keep(address, sender, idle_for);
        }

        if let Some(recording) = recording.take() {
            recording.complete(status.as_u16(), "", 0);
        }

        builder.body(
            Empty::<Bytes>::new()
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
    } else {
        let stream = futures::stream::unfold(
            BodyState {
                body: Some(body),
                address: Arc::clone(address),
                sender,
                idle_for,
                recording,
                status: status.as_u16(),
                bytes: 0,
                idle_timeout: shared.response_idle_timeout(limits),
            },
            next_chunk,
        );
        builder.body(UnsyncBoxBody::new(StreamBody::new(stream)))
    };

    match response {
        Ok(mut response) => {
            Patience::note(&mut response, shared.response_idle_timeout(limits));
            Handled::Response(response)
        }
        Err(_) => Handled::Response(failing.respond(Problem::new(
            StatusCode::BAD_GATEWAY,
            FAILED_REASON,
            "The upstream sent an invalid response head.",
        ))),
    }
}

/// Copy bytes between the client and the upstream for the life of a
/// WebSocket the upstream accepted, or for a detour's until it ends.
async fn relay(
    upgrade: crate::websocket::Upgrade,
    upstream_side: hyper::upgrade::OnUpgrade,
    recording: Option<Recording>,
    ended: Option<tokio::sync::watch::Receiver<bool>>,
) {
    let (client_side, _held) = upgrade.into_parts();

    let (client, server) = match (client_side.await, upstream_side.await) {
        (Ok(client), Ok(server)) => (client, server),
        (Err(error), _) | (_, Err(error)) => {
            tracing::debug!(%error, "the WebSocket handover failed");

            if let Some(recording) = recording {
                recording.complete(101, "", 0);
            }

            return;
        }
    };

    let mut client = TokioIo::new(client);
    let mut server = TokioIo::new(server);
    let copying = tokio::io::copy_bidirectional(&mut client, &mut server);

    // A detour's WebSocket closes when the detour ends; its sender gone
    // means the same.

    let copied = match ended {
        Some(mut ended) => {
            tokio::select! {
                copied = copying => copied.map_or(0, |(_, from_server)| from_server),
                _ = ended.wait_for(|ended| *ended) => 0,
            }
        }
        None => copying.await.map_or(0, |(_, from_server)| from_server),
    };

    if let Some(recording) = recording {
        recording.complete(101, "", copied);
    }
}

/// The host the upstream is told about: what a trusted proxy forwarded,
/// else what the client asked for.
fn requested_host(parts: &http::request::Parts, context: &Context<'_>) -> String {
    context
        .forwarded_host
        .clone()
        .or_else(|| {
            parts
                .headers
                .get(HOST)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        })
        .or_else(|| parts.uri.authority().map(|authority| authority.to_string()))
        .unwrap_or_default()
}

/// The request headers as the upstream gets them: the client's, less
/// hop-by-hop ones, names with underscores, X-Muru headers and the
/// preview header and cookie, which carry a release's secret (section
/// 4.22), with the forwarding headers and the request identifier added.
fn outgoing_headers(
    parts: &http::request::Parts,
    context: &Context<'_>,
    host: &str,
    upgrade: bool,
) -> HeaderMap {
    let named = connection_options(&parts.headers);
    let mut headers = HeaderMap::with_capacity(parts.headers.len() + 6);

    for (name, value) in &parts.headers {
        let text = name.as_str();
        let kept_for_upgrade = upgrade && (name == CONNECTION || name == UPGRADE);

        if (crate::is_hop_by_hop(text, &named) && !kept_for_upgrade)
            || text.contains('_')
            || text.starts_with("x-muru-")
            || crate::preview::is_header(text)
            || name == HOST
            || name == CONTENT_LENGTH
            || name == EXPECT
        {
            continue;
        }

        if name == http::header::COOKIE {
            let kept = crate::preview::cookies_without(value.as_bytes())
                .and_then(|kept| HeaderValue::from_bytes(&kept).ok());

            if let Some(kept) = kept {
                headers.append(name.clone(), kept);
            }

            continue;
        }

        headers.append(name.clone(), value.clone());
    }

    if let Ok(value) = HeaderValue::from_str(host) {
        headers.insert(HOST, value);
    }

    let client = context.peer.ip().to_string();
    let forwarded_for = match headers
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok())
    {
        Some(existing) => format!("{existing}, {client}"),
        None => client.clone(),
    };

    for (name, value) in [
        ("x-forwarded-for", forwarded_for.as_str()),
        ("x-forwarded-proto", context.scheme),
        ("x-real-ip", client.as_str()),
        ("x-request-id", context.request_id),
    ] {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    }

    if !headers.contains_key("x-forwarded-host")
        && let Ok(value) = HeaderValue::from_str(host)
    {
        headers.insert(HeaderName::from_static("x-forwarded-host"), value);
    }

    headers
}

/// The request's path and query as an upstream is sent them: the path
/// as the client spelled it, with the route's stripped part taken off
/// (section 4.5), and `/` when nothing is left, since a request names a
/// path.
fn target_after_strip(parts: &http::request::Parts, stripped: &str) -> String {
    let rest = match crate::paths::received_after_strip(parts, stripped) {
        "" => "/",
        rest => rest,
    };

    match parts.uri.query() {
        Some(query) => format!("{rest}?{query}"),
        None => rest.to_owned(),
    }
}

/// The request as sent over `protocol`: origin form over HTTP/1.1, the
/// full URI with the host as its authority over HTTP/2.
#[allow(clippy::too_many_arguments)]
fn build_request(
    target: &str,
    method: &http::Method,
    shared: &Shared,
    protocol: Protocol,
    host: &str,
    mut headers: HeaderMap,
    length: Option<u64>,
    body: OutBody,
) -> Request<OutBody> {
    let (uri, version) = if protocol.is_h2() {
        headers.remove(HOST);
        (
            format!("{}://{host}{target}", scheme(shared))
                .parse()
                .unwrap_or_else(|_| Uri::from_static("/")),
            Version::HTTP_2,
        )
    } else {
        (
            target.parse().unwrap_or_else(|_| Uri::from_static("/")),
            Version::HTTP_11,
        )
    };

    if let Some(length) = length {
        headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    }

    let mut request = Request::new(body);
    *request.method_mut() = method.clone();
    *request.uri_mut() = uri;
    *request.version_mut() = version;
    *request.headers_mut() = headers;
    request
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

/// Headers in the worker message form, which the redirect and override
/// checks read.
fn headers_message(headers: &HeaderMap) -> Vec<worker::Header> {
    headers
        .iter()
        .map(|(name, value)| worker::Header {
            name: Bytes::copy_from_slice(name.as_str().as_bytes()),
            value: Bytes::copy_from_slice(value.as_bytes()),
        })
        .collect()
}

/// The response body in flight from the upstream.
struct BodyState {
    body: Option<Incoming>,
    address: Arc<Address>,
    /// The HTTP/1.1 connection, kept for the next request once the body
    /// has arrived whole.
    sender: Option<http1::SendRequest<OutBody>>,
    /// How long the connection may then sit idle.
    idle_for: Duration,
    recording: Option<Recording>,
    status: u16,
    bytes: u64,
    idle_timeout: Duration,
}

impl BodyState {
    /// The body is done: the connection goes back for the next request
    /// when the body arrived whole, and the request is logged with
    /// `reason` when the edge cut it short.
    fn finish(&mut self, intact: bool, reason: &str) {
        self.body = None;

        if let Some(sender) = self.sender.take()
            && intact
        {
            keep(&self.address, sender, self.idle_for);
        }

        if let Some(recording) = self.recording.take() {
            recording.complete(self.status, reason, self.bytes);
        }
    }
}

impl Drop for BodyState {
    /// hyper drops a body once the declared length is written, before the
    /// stream has been polled to its end; the upstream's body is whole by
    /// then when it declared the same length.
    fn drop(&mut self) {
        let intact = self.body.as_ref().is_some_and(|body| body.is_end_stream());

        if self.body.is_some() {
            self.finish(intact, "");
        }
    }
}

async fn next_chunk(mut state: BodyState) -> Option<(Result<Frame<Bytes>, BoxError>, BodyState)> {
    let body = state.body.as_mut()?;

    let next = match tokio::time::timeout(state.idle_timeout, body.frame()).await {
        Ok(next) => next,
        Err(_) => {
            state.finish(false, FAILED_REASON);
            return Some((
                Err(BoxError::from("the upstream stopped sending the response")),
                state,
            ));
        }
    };

    match next {
        Some(Ok(frame)) => {
            if let Some(data) = frame.data_ref() {
                state.bytes += data.len() as u64;

                if let Some(recording) = &state.recording {
                    recording.in_flight.sent(state.bytes);
                }
            }

            Some((Ok(frame), state))
        }
        Some(Err(error)) => {
            state.finish(false, FAILED_REASON);
            Some((Err(BoxError::from(error)), state))
        }
        None => {
            state.finish(true, "");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_servers_keep_alive_timeout_bounds_how_long_a_connection_is_kept() {
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("keep-alive", HeaderValue::from_str(value).unwrap());
            idle_for(&headers)
        };

        assert_eq!(idle_for(&HeaderMap::new()), IDLE_FOR);
        assert_eq!(with("timeout=5, max=100"), Duration::from_secs(4));
        assert_eq!(with("max=100, Timeout = 2"), Duration::from_secs(1));
        assert_eq!(with("timeout=1"), Duration::ZERO);
        assert_eq!(with("timeout=600"), IDLE_FOR);
        assert_eq!(with("timeout=soon"), IDLE_FOR);
    }

    #[test]
    fn an_ejected_address_gets_its_trial_at_its_turn_while_the_others_serve() {
        let upstream = Upstream::from_message(&pb::Upstream {
            name: "legacy@r1".to_owned(),
            addresses: vec!["127.0.0.1:9001".to_owned(), "127.0.0.1:9002".to_owned()],
            eject_after: 1,
            eject_for_ms: 5_000,
            ..Default::default()
        })
        .unwrap();
        let shared = &upstream.shared;
        let texts = |now: Instant| -> Vec<(String, Admission)> {
            shared
                .in_turn(now)
                .into_iter()
                .map(|(address, admission)| (address.text.clone(), admission))
                .collect()
        };
        let now = Instant::now();

        // Ejected, the second address is left out while its time runs.

        shared.addresses[1].failed("legacy@r1", 1, Duration::from_secs(5));
        assert_eq!(texts(now), [("127.0.0.1:9001".to_owned(), Admission::Open)]);

        // Once it is up, the address takes its turn again beside the one
        // in service, rather than only when nothing else serves.

        let later = now + Duration::from_secs(6);
        let turns = [texts(later), texts(later)];
        assert!(
            turns
                .iter()
                .any(|turn| turn.first().map(|(_, admission)| *admission) == Some(Admission::Trial)),
            "{turns:?}"
        );
        assert!(turns.iter().all(|turn| turn.len() == 2), "{turns:?}");

        // A trial in flight closes it to the rest, and its success puts
        // it back in service.

        let trial = shared.addresses[1].claim_trial();
        assert!(trial.is_some());
        assert!(shared.addresses[1].claim_trial().is_none());
        assert_eq!(texts(later).len(), 1);

        // One whose client left says nothing of the address, which is due
        // another.

        drop(trial);
        assert_eq!(texts(later).len(), 2);
        let _trial = shared.addresses[1].claim_trial();
        shared.addresses[1].succeeded("legacy@r1");
        assert!(
            texts(later)
                .iter()
                .all(|(_, admission)| *admission == Admission::Open)
        );

        // With every address out, a request still tries them all.

        shared.addresses[0].failed("legacy@r1", 1, Duration::from_secs(5));
        shared.addresses[1].failed("legacy@r1", 1, Duration::from_secs(5));
        assert_eq!(texts(Instant::now()).len(), 2);
    }

    #[test]
    fn a_starting_address_is_out_of_service_and_never_ejected() {
        let upstream = Upstream::from_message(&pb::Upstream {
            name: "legacy@r1".to_owned(),
            addresses: vec!["127.0.0.1:9001".to_owned(), "127.0.0.1:9002".to_owned()],
            starting: vec!["127.0.0.1:9002".to_owned()],
            eject_after: 1,
            eject_for_ms: 5_000,
            ..Default::default()
        })
        .unwrap();
        let shared = &upstream.shared;
        let texts = || -> Vec<String> {
            shared
                .in_turn(Instant::now())
                .into_iter()
                .map(|(address, _)| address.text.clone())
                .collect()
        };

        // Issue 917: the starting address takes nothing while the other
        // serves, and its failures, as when it is tried with every
        // address out, are not counted against it.

        assert_eq!(texts(), ["127.0.0.1:9001"]);
        shared.failed(&shared.addresses[1]);
        let state = shared.addresses[1].state.lock().unwrap();
        assert_eq!((state.failures, state.ejected_until), (0, None));
        drop(state);

        // With the other ejected, the starting one is still tried.

        shared.failed(&shared.addresses[0]);
        assert_eq!(texts().len(), 2);
    }

    #[tokio::test]
    async fn a_request_waits_while_every_address_starts_until_a_snapshot_clears_one() {
        let message = |starting: &[&str]| pb::Upstream {
            name: "legacy@r1".to_owned(),
            addresses: vec!["127.0.0.1:9001".to_owned()],
            starting: starting.iter().map(|text| (*text).to_owned()).collect(),
            ..Default::default()
        };
        let first = Arc::new(Upstream::from_message(&message(&["127.0.0.1:9001"])).unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);

        // Issue 919: held on the first snapshot's upstream, the request
        // goes on when the next snapshot clears the mark.

        let held = {
            let first = Arc::clone(&first);
            tokio::spawn(async move { first.shared.hold(Duration::from_secs(20), deadline).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!held.is_finished());
        assert_eq!(first.shared.starting.held.load(Ordering::Relaxed), 1);
        let second = Upstream::from_message_after(&message(&[]), Some(&first)).unwrap();
        let waited = tokio::time::timeout(Duration::from_secs(2), held).await;
        assert_eq!(waited.unwrap().unwrap(), Ok(()));
        assert_eq!(second.shared.starting.held.load(Ordering::Relaxed), 0);

        // Starting again, a request waits for as long as it may and is
        // then tried; past the limit on requests held, one is refused.

        let third =
            Upstream::from_message_after(&message(&["127.0.0.1:9001"]), Some(&second)).unwrap();
        let started = Instant::now();
        assert_eq!(
            third
                .shared
                .hold(Duration::from_millis(100), deadline)
                .await,
            Ok(())
        );
        assert!(started.elapsed() >= Duration::from_millis(100));
        third
            .shared
            .starting
            .held
            .store(MAX_HELD, Ordering::Relaxed);
        assert_eq!(
            third.shared.hold(Duration::from_secs(5), deadline).await,
            Err(Refused::TooManyHeld)
        );
        third.shared.starting.held.store(0, Ordering::Relaxed);

        // Issue 1001: with every address down nothing waits, and a
        // request held when a snapshot says so is let go at once.

        let down = |down: &[&str]| pb::Upstream {
            down: down.iter().map(|text| (*text).to_owned()).collect(),
            ..message(&["127.0.0.1:9001"])
        };
        let held = {
            let third = Arc::new(third);
            let waiting = Arc::clone(&third);
            let held = tokio::spawn(async move {
                waiting.shared.hold(Duration::from_secs(20), deadline).await
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!held.is_finished());
            let fourth =
                Upstream::from_message_after(&down(&["127.0.0.1:9001"]), Some(&third)).unwrap();
            assert_eq!(
                fourth.shared.hold(Duration::from_secs(20), deadline).await,
                Err(Refused::Down)
            );
            held
        };
        let waited = tokio::time::timeout(Duration::from_secs(2), held).await;
        assert_eq!(waited.unwrap().unwrap(), Err(Refused::Down));

        // With an address not starting, nothing waits.

        let open = Upstream::from_message(&message(&[])).unwrap();
        assert_eq!(
            open.shared.hold(Duration::from_secs(5), deadline).await,
            Ok(())
        );
    }

    #[test]
    fn a_detour_takes_grpc_over_h2c_and_everything_else_over_http1() {
        let upstream = |detour: bool, protocol: &str| {
            Upstream::from_message(&pb::Upstream {
                name: "shop@dev-7f3a".to_owned(),
                addresses: vec!["unix:/run/user/1000/muru/run-1/detour.sock".to_owned()],
                protocol: protocol.to_owned(),
                detour,
                ..Default::default()
            })
            .unwrap()
        };
        let typed = |content_type: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                HeaderValue::from_str(content_type).unwrap(),
            );
            headers
        };

        let detour = upstream(true, "http1");

        for grpc in [
            "application/grpc",
            "application/grpc+proto",
            "application/grpc+json",
            "application/grpc-web+proto",
            "application/grpc-web-text",
        ] {
            assert_eq!(
                detour.shared.protocol_for(&typed(grpc)),
                Protocol::H2c,
                "{grpc}"
            );
        }

        for other in ["text/html", "application/json"] {
            assert_eq!(
                detour.shared.protocol_for(&typed(other)),
                Protocol::Http1,
                "{other}"
            );
        }

        assert_eq!(
            detour.shared.protocol_for(&HeaderMap::new()),
            Protocol::Http1
        );

        // Any other upstream keeps the protocol it was given, gRPC or not.

        let plain = upstream(false, "http1");
        assert_eq!(
            plain.shared.protocol_for(&typed("application/grpc")),
            Protocol::Http1
        );
        let h2c = upstream(false, "h2c");
        assert_eq!(h2c.shared.protocol_for(&typed("text/html")), Protocol::H2c);
    }

    #[test]
    fn a_detour_has_no_deadline_a_long_pause_and_no_error_override() {
        let upstream = |detour: bool| {
            Upstream::from_message(&pb::Upstream {
                name: "shop@dev-7f3a".to_owned(),
                addresses: vec!["unix:/run/user/1000/muru/run-1/detour.sock".to_owned()],
                detour,
                ..Default::default()
            })
            .unwrap()
        };
        let limits = crate::Limits::default();

        let detour = upstream(true);
        assert!(detour.shared.request_deadline(&limits) >= Duration::from_secs(24 * 60 * 60));
        assert_eq!(
            detour.shared.response_idle_timeout(&limits),
            Duration::from_secs(60 * 60)
        );
        assert!(!detour.shared.overrides_errors());
        assert!(detour.is_detour());

        let plain = upstream(false);
        assert_eq!(
            plain.shared.request_deadline(&limits),
            limits.request_deadline
        );
        assert_eq!(
            plain.shared.response_idle_timeout(&limits),
            limits.response_idle_timeout
        );
        assert!(plain.shared.overrides_errors());
        assert!(!plain.is_detour());
    }

    #[test]
    fn a_detours_websockets_last_across_snapshots_and_close_when_it_ends() {
        let upstream = || {
            Upstream::from_message(&pb::Upstream {
                name: "shop@dev-7f3a".to_owned(),
                addresses: vec!["unix:/run/user/1000/muru/run-1/detour.sock".to_owned()],
                detour: true,
                ..Default::default()
            })
            .unwrap()
        };

        let first = upstream();
        let relaying = first.ended.subscribe();

        // The next snapshot's upstream for the same detour takes over the
        // relays, and the first one going leaves them open.

        let mut second = upstream();
        second.carry_relays(&first);
        drop(first);
        assert!(!*relaying.borrow());

        second.end_relays();
        assert!(*relaying.borrow());
    }

    #[test]
    fn trailers_are_asked_for_by_te_among_other_options() {
        let te = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(http::header::TE, HeaderValue::from_str(value).unwrap());
            headers
        };

        assert!(wants_trailers(&te("trailers")));
        assert!(wants_trailers(&te("gzip, Trailers")));
        assert!(!wants_trailers(&te("gzip")));
        assert!(!wants_trailers(&HeaderMap::new()));
    }
}
