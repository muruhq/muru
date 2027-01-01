//! Sends requests as visits: connections that arrive at a steady rate, each
//! sending a few requests one after another and then closing.
//!
//!     visits --port 18080 --path '/hello' --rate 1000 --per-visit 6 --seconds 15 --tls
//!
//! A browser loading a page opens a connection, sends the page's requests
//! over it and goes idle, and the server's idle timeout closes it before
//! the next page; so each visit here pays for a new connection, and over
//! TLS for a handshake, where a load generator that keeps its connections
//! for the whole run pays once. `--rate` is requests a second, so visits
//! arrive at `--rate` / `--per-visit` a second, evenly spaced. A visit's
//! requests are sent one after another, each when the last is answered.
//!
//! With `--random` visits arrive at random moments at that average rate, as
//! those of people who know nothing of each other do. With `--slow-path`,
//! `--slow-share` of the requests ask for that path instead. Both are drawn
//! from `--seed`, so every server given the same seed is sent the same
//! requests at the same moments.
//!
//! The first request of a visit is timed from when the visit was due, so
//! its time holds the connection, the handshake and any delay in starting
//! it; later ones from when each was sent. Where the server closes the
//! connection with a response, as it says in a `connection` header, the
//! visit's next request goes over a new connection, which its time holds
//! too. With `--no-resume` every
//! handshake is a full one; otherwise a visit resumes the TLS session of an
//! earlier one where the server allows it, as a returning browser does.
//! The certificate is not verified, as a self-signed one cannot be.
//!
//! With `--idle` a visit's connection is then left open for that many
//! seconds, or until the server closes it, as a browser leaves one until
//! the server's idle timeout; the idle connections are not timed.
//!
//! A connection is not bound to an address of its own: Linux reuses a
//! closed loopback connection's port after a second, and Lima's guest agent
//! wakes at every `bind` in the VM, so one for each visit kept it at more
//! than a CPU, taken from the servers.
//!
//! The output is one line of JSON: visits and requests, those answered by
//! status, the errors, the requests answered 200 a second, the handshakes
//! that resumed, the connections opened because the server had closed the
//! visit's last one, and the percentiles of every request answered 200, of the
//! first of each visit, of the rest, of the connection and handshake alone,
//! and of how late the client itself started each visit, in milliseconds.
//!
//! With `--records` every request answered is also written to that file, a
//! line of comma-separated values each, under a heading: its visit and its
//! place in it, whether it was a slow one, when it was due, sent and
//! answered in nanoseconds of Unix time, its status, and what the
//! application said of it in an `x-bench` header, where it sends one.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::ring::kx_group;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio_rustls::TlsConnector;

/// How long a request may take before the visit gives up on it.
const PATIENCE: Duration = Duration::from_secs(30);

struct Options {
    port: u16,
    path: String,
    rate: f64,
    per_visit: usize,
    seconds: f64,
    tls: bool,
    resume: bool,
    idle: f64,
    random: bool,
    slow_path: String,
    slow_share: f64,
    seed: u64,
    records: String,
}

impl Options {
    /// The bytes of a GET for that path.
    fn request(&self, path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").into_bytes()
    }

    /// Whether that request of that visit is one of the slow ones.
    fn slow(&self, visit: usize, index: usize) -> bool {
        let place = (visit * self.per_visit + index) as u64;
        !self.slow_path.is_empty() && uniform(self.seed ^ 0x736c_6f77, place) < self.slow_share
    }
}

/// A number from 0 up to 1, the same for the same seed and place
/// (SplitMix64, whose outputs are independent of one another).
fn uniform(seed: u64, place: u64) -> f64 {
    let mut mixed = seed
        .wrapping_mul(0x2545_f491_4f6c_dd1d)
        .wrapping_add(place.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^= mixed >> 31;
    (mixed >> 11) as f64 / (1u64 << 53) as f64
}

/// Nanoseconds of Unix time, the clock the application reads too.
fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

/// One request that was answered, as `--records` writes it.
struct Record {
    visit: usize,
    index: usize,
    slow: bool,
    due: u128,
    sent: u128,
    answered: u128,
    status: String,
    said: String,
}

/// What a response said: its status line, and its `x-bench` header.
struct Answer {
    status: String,
    said: String,
    /// Whether the server closes the connection after it.
    closes: bool,
}

#[derive(Default)]
struct Tally {
    visits: usize,
    resumed: usize,
    reconnected: usize,
    first: Vec<f64>,
    rest: Vec<f64>,
    connect: Vec<f64>,
    late: Vec<f64>,
    records: Vec<Record>,
    statuses: BTreeMap<String, usize>,
    errors: BTreeMap<String, usize>,
}

fn options() -> Options {
    let mut found = Options {
        port: 18080,
        path: "/hello".to_string(),
        rate: 100.0,
        per_visit: 6,
        seconds: 10.0,
        tls: false,
        resume: true,
        idle: 0.0,
        random: false,
        slow_path: String::new(),
        slow_share: 0.0,
        seed: 1,
        records: String::new(),
    };
    let mut arguments = std::env::args().skip(1);

    while let Some(flag) = arguments.next() {
        let mut value = || arguments.next().unwrap_or_default();

        match flag.as_str() {
            "--port" => found.port = value().parse().expect("--port takes a number"),
            "--path" => found.path = value(),
            "--rate" => found.rate = value().parse().expect("--rate takes requests a second"),
            "--per-visit" => found.per_visit = value().parse().expect("--per-visit takes a number"),
            "--seconds" => found.seconds = value().parse().expect("--seconds takes seconds"),
            "--tls" => found.tls = true,
            "--no-resume" => found.resume = false,
            "--idle" => found.idle = value().parse().expect("--idle takes seconds"),
            "--random" => found.random = true,
            "--slow-path" => found.slow_path = value(),
            "--slow-share" => {
                found.slow_share = value().parse().expect("--slow-share takes a share of 1");
            }
            "--seed" => found.seed = value().parse().expect("--seed takes a number"),
            "--records" => found.records = value(),
            other => panic!("unknown option {other}"),
        }
    }

    found.per_visit = found.per_visit.max(1);
    found
}

/// A certificate verifier that accepts any certificate: the server's is
/// self-signed, and what is measured is the handshake, not the trust.
#[derive(Debug)]
struct Unverified(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for Unverified {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signed,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signed,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// The client's TLS: the ring provider, as Muru's edge is built on (ADR
/// 0024), which rustls now marks deprecated for its lack of post-quantum
/// key exchange (Muru issue 1316), so the client offers what the edge can
/// answer; with or without resuming earlier sessions.
///
/// The key exchange is X25519 where the server has it, as a browser's is.
/// rustls would put P-384 first, which takes ring over 2 ms a connection.
#[allow(deprecated)]
fn connector(resume: bool) -> TlsConnector {
    let mut provider = rustls::crypto::ring::default_provider();
    provider.kx_groups = vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1];

    let provider = Arc::new(provider);
    let mut config = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .expect("the provider supports the default versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Unverified(provider)))
        .with_no_client_auth();

    if !resume {
        config.resumption = rustls::client::Resumption::disabled();
    }

    TlsConnector::from(Arc::new(config))
}

/// Read one response to the end of its body, and return what it said.
async fn response<S: AsyncRead + Unpin>(reader: &mut BufReader<S>) -> Result<Answer, String> {
    let mut said = String::new();
    let mut status = String::new();

    if reader
        .read_line(&mut status)
        .await
        .map_err(|error| format!("read: {:?}", error.kind()))?
        == 0
    {
        return Err("closed before a status".to_string());
    }

    let mut length = 0usize;
    let mut chunked = false;
    let mut closes = false;
    let mut line = String::new();

    loop {
        line.clear();

        if reader
            .read_line(&mut line)
            .await
            .map_err(|error| format!("read: {:?}", error.kind()))?
            == 0
        {
            return Err("closed in the head".to_string());
        }

        let header = line.trim_end();

        if header.is_empty() {
            break;
        }

        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value
                    .trim()
                    .parse()
                    .map_err(|_| "a bad content-length".to_string())?;
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value.to_ascii_lowercase().contains("chunked");
            } else if name.eq_ignore_ascii_case("connection") {
                closes = value.to_ascii_lowercase().contains("close");
            } else if name.eq_ignore_ascii_case("x-bench") {
                said = value.trim().to_string();
            }
        }
    }

    if chunked {
        loop {
            line.clear();
            reader
                .read_line(&mut line)
                .await
                .map_err(|error| format!("read: {:?}", error.kind()))?;
            let size =
                usize::from_str_radix(line.trim(), 16).map_err(|_| "a bad chunk".to_string())?;
            let mut body = vec![0; size + 2];
            reader
                .read_exact(&mut body)
                .await
                .map_err(|error| format!("read: {:?}", error.kind()))?;

            if size == 0 {
                break;
            }
        }
    } else {
        let mut body = vec![0; length];
        reader
            .read_exact(&mut body)
            .await
            .map_err(|error| format!("read: {:?}", error.kind()))?;
    }

    Ok(Answer {
        status: status.trim().to_string(),
        said,
        closes,
    })
}

/// A visit that has arrived: which it is, and when it was due by each clock.
#[derive(Clone, Copy)]
struct Arrival {
    visit: usize,
    due: Instant,
    due_unix: u128,
}

/// What every visit shares.
struct Shared {
    options: Options,
    tls: Option<TlsConnector>,
    quick: Vec<u8>,
    slow: Vec<u8>,
    tally: Mutex<Tally>,
}

impl Shared {
    /// Count a connection that is ready for requests, `since` being when it was wanted.
    fn connected(&self, since: Instant, resumed: bool) {
        let mut tally = self.tally.lock().expect("the tally is never poisoned");
        tally.connect.push(since.elapsed().as_secs_f64() * 1000.0);
        tally.resumed += usize::from(resumed);
    }
}

/// A visit's requests from `first` on over a connection already made, each
/// timed into the tally: the first from `since`, when it was due, the rest
/// from when each was sent. Returns the place of the request to send next,
/// over another connection, where the server closes this one before the last.
async fn requests<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    arrival: Arrival,
    first: usize,
    since: (Instant, u128),
    shared: &Shared,
) -> Result<usize, String> {
    let options = &shared.options;
    let mut reader = BufReader::new(stream);

    for index in first..options.per_visit {
        let slow = options.slow(arrival.visit, index);
        let sent_unix = now();

        let (from, due_unix) = if index == first {
            since
        } else {
            (Instant::now(), sent_unix)
        };

        reader
            .get_mut()
            .write_all(if slow { &shared.slow } else { &shared.quick })
            .await
            .map_err(|error| format!("write: {:?}", error.kind()))?;

        let answer = tokio::time::timeout(PATIENCE, response(&mut reader))
            .await
            .map_err(|_| "timed out".to_string())??;
        let took = from.elapsed().as_secs_f64() * 1000.0;
        let answered = now();
        let mut tally = shared.tally.lock().expect("the tally is never poisoned");

        // One refused is answered at once, which is no response time.

        if answer.status.split(' ').nth(1) == Some("200") {
            if index == 0 {
                tally.first.push(took);
            } else {
                tally.rest.push(took);
            }
        }

        if !options.records.is_empty() {
            tally.records.push(Record {
                visit: arrival.visit,
                index,
                slow,
                due: due_unix,
                sent: sent_unix,
                answered,
                status: answer.status.clone(),
                said: answer.said,
            });
        }

        *tally.statuses.entry(answer.status).or_default() += 1;

        if answer.closes {
            return Ok(index + 1);
        }
    }

    // Left open as a browser leaves it: what arrives now is the server
    // closing it, or nothing before the time is up.

    if options.idle > 0.0 {
        let idle = Duration::from_secs_f64(options.idle);
        let mut byte = [0u8; 1];
        let _ = tokio::time::timeout(idle, reader.read(&mut byte)).await;
    }

    Ok(options.per_visit)
}

/// Connect, shake hands if over TLS, and send a visit's requests from
/// `first` on. Returns what `requests` does.
async fn connection(
    arrival: Arrival,
    first: usize,
    since: (Instant, u128),
    shared: &Shared,
) -> Result<usize, String> {
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, shared.options.port));
    let refused = |error: std::io::Error| format!("connect: {:?}", error.kind());
    let stream = TcpStream::connect(target).await.map_err(refused)?;
    stream.set_nodelay(true).map_err(refused)?;

    let Some(connector) = &shared.tls else {
        shared.connected(since.0, false);
        return requests(stream, arrival, first, since, shared).await;
    };

    let name = ServerName::try_from("localhost").expect("localhost is a name");
    let secured = connector
        .connect(name, stream)
        .await
        .map_err(|error| format!("handshake: {:?}", error.kind()))?;
    let resumed = secured.get_ref().1.handshake_kind() == Some(rustls::HandshakeKind::Resumed);
    shared.connected(since.0, resumed);
    requests(secured, arrival, first, since, shared).await
}

/// One visit: its requests over a connection, and over another each time
/// the server closes the last one before they are all sent.
async fn visit(arrival: Arrival, shared: Arc<Shared>) {
    let late = arrival.due.elapsed().as_secs_f64() * 1000.0;
    let mut since = (arrival.due, arrival.due_unix);
    let mut next = 0;
    let mut reconnected = 0;

    let failed = loop {
        match connection(arrival, next, since, &shared).await {
            Err(error) => break Some(error),
            Ok(sent) if sent >= shared.options.per_visit => break None,
            Ok(sent) => {
                next = sent;
                since = (Instant::now(), now());
                reconnected += 1;
            }
        }
    };

    let mut tally = shared.tally.lock().expect("the tally is never poisoned");
    tally.visits += 1;
    tally.reconnected += reconnected;
    tally.late.push(late);

    if let Some(error) = failed {
        *tally.errors.entry(error).or_default() += 1;
    }
}

/// The 50th, 90th, 95th and 99th percentiles and the mean, as JSON.
fn percentiles(values: &mut [f64]) -> String {
    if values.is_empty() {
        return "null".to_string();
    }

    values.sort_by(f64::total_cmp);
    let at =
        |quantile: f64| values[((values.len() as f64 * quantile) as usize).min(values.len() - 1)];
    let mean = values.iter().sum::<f64>() / values.len() as f64;

    format!(
        "{{\"count\": {}, \"mean\": {mean:.4}, \"p50\": {:.4}, \"p90\": {:.4}, \"p95\": {:.4}, \"p99\": {:.4}}}",
        values.len(),
        at(0.5),
        at(0.9),
        at(0.95),
        at(0.99),
    )
}

fn counts(map: &BTreeMap<String, usize>) -> String {
    map.iter()
        .map(|(key, value)| format!("\"{}\": {value}", key.replace('"', "'")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// When each visit is due, in seconds from the start: evenly spaced, or at
/// random moments whose gaps average the same.
fn schedule(options: &Options) -> Vec<f64> {
    let interval = options.per_visit as f64 / options.rate;

    if !options.random {
        return (0..(options.seconds / interval) as usize)
            .map(|visit| visit as f64 * interval)
            .collect();
    }

    let mut due = Vec::new();
    let mut at = 0.0;

    loop {
        at -= interval * (1.0 - uniform(options.seed, due.len() as u64)).ln();

        if at >= options.seconds {
            return due;
        }

        due.push(at);
    }
}

/// Write the requests answered to `--records`, in the order they were sent.
fn write_records(path: &str, records: &mut [Record]) {
    records.sort_by_key(|record| record.sent);
    let mut text = String::from("visit,index,slow,due,sent,answered,status,said\n");

    for record in records {
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{},{}",
            record.visit,
            record.index,
            u8::from(record.slow),
            record.due,
            record.sent,
            record.answered,
            record.status.split(' ').nth(1).unwrap_or(""),
            record.said,
        );
    }

    std::fs::write(path, text).expect("--records names a file that can be written");
}

#[tokio::main]
async fn main() {
    let options = options();
    let shared = Arc::new(Shared {
        tls: options.tls.then(|| connector(options.resume)),
        quick: options.request(&options.path),
        slow: options.request(&options.slow_path),
        tally: Mutex::new(Tally::default()),
        options,
    });

    // Visits are started from a thread of their own, which sleeps to within
    // some tens of microseconds of each one's time, where the runtime's
    // timer is only good to a millisecond.

    let starter = Arc::clone(&shared);
    let runtime = tokio::runtime::Handle::current();

    let started = std::thread::spawn(move || {
        let mut tasks = JoinSet::new();
        let (began, began_unix) = (Instant::now(), now());

        for (visit_number, seconds) in schedule(&starter.options).into_iter().enumerate() {
            let after = Duration::from_secs_f64(seconds);
            std::thread::sleep(after.saturating_sub(began.elapsed()));

            let arrival = Arrival {
                visit: visit_number,
                due: began + after,
                due_unix: began_unix + after.as_nanos(),
            };
            tasks.spawn_on(visit(arrival, Arc::clone(&starter)), &runtime);
        }

        tasks
    });

    let mut tasks = tokio::task::spawn_blocking(move || started.join())
        .await
        .expect("the wait for the starting thread is not cancelled")
        .expect("the starting thread does not panic");

    while tasks.join_next().await.is_some() {}

    let options = &shared.options;
    let mut tally = shared.tally.lock().expect("the tally is never poisoned");
    let answered: usize = tally.statuses.values().sum();
    let mut first = std::mem::take(&mut tally.first);
    let mut rest = std::mem::take(&mut tally.rest);
    let mut connect = std::mem::take(&mut tally.connect);
    let mut late = std::mem::take(&mut tally.late);
    let mut every: Vec<f64> = first.iter().chain(&rest).copied().collect();

    if !options.records.is_empty() {
        write_records(&options.records, &mut tally.records);
    }

    println!(
        "{{\"visits\": {}, \"requests\": {answered}, \"rps\": {:.2}, \"resumed\": {}, \"reconnected\": {}, \"statuses\": {{{}}}, \"errors\": {{{}}}, \"all\": {}, \"first\": {}, \"rest\": {}, \"connect\": {}, \"late\": {}}}",
        tally.visits,
        every.len() as f64 / options.seconds,
        tally.resumed,
        tally.reconnected,
        counts(&tally.statuses),
        counts(&tally.errors),
        percentiles(&mut every),
        percentiles(&mut first),
        percentiles(&mut rest),
        percentiles(&mut connect),
        percentiles(&mut late),
    );
}
