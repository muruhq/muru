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
//! The first request of a visit is timed from when the visit was due, so
//! its time holds the connection, the handshake and any delay in starting
//! it; later ones from when each was sent. With `--no-resume` every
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
//! status, the errors, requests a second, the handshakes that resumed, and
//! the percentiles of every request, of the first of each visit, of the
//! rest, and of the connection and handshake alone, in milliseconds.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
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
}

#[derive(Default)]
struct Tally {
    visits: usize,
    resumed: usize,
    first: Vec<f64>,
    rest: Vec<f64>,
    connect: Vec<f64>,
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
#[allow(deprecated)]
fn connector(resume: bool) -> TlsConnector {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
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

/// Read one response to the end of its body, and return its status line.
async fn response<S: AsyncRead + Unpin>(reader: &mut BufReader<S>) -> Result<String, String> {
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

    Ok(status.trim().to_string())
}

/// A visit's requests over a connection already made, each timed into the
/// tally: the first from `due`, the rest from when each was sent.
async fn requests<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    count: usize,
    request: &[u8],
    due: Instant,
    idle: Duration,
    tally: &Mutex<Tally>,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);

    for index in 0..count {
        let sent = if index == 0 { due } else { Instant::now() };

        reader
            .get_mut()
            .write_all(request)
            .await
            .map_err(|error| format!("write: {:?}", error.kind()))?;

        let status = tokio::time::timeout(PATIENCE, response(&mut reader))
            .await
            .map_err(|_| "timed out".to_string())??;
        let took = sent.elapsed().as_secs_f64() * 1000.0;
        let mut tally = tally.lock().expect("the tally is never poisoned");
        *tally.statuses.entry(status).or_default() += 1;

        if index == 0 {
            tally.first.push(took);
        } else {
            tally.rest.push(took);
        }
    }

    // Left open as a browser leaves it: what arrives now is the server
    // closing it, or nothing before the time is up.

    if !idle.is_zero() {
        let mut byte = [0u8; 1];
        let _ = tokio::time::timeout(idle, reader.read(&mut byte)).await;
    }

    Ok(())
}

/// One visit: connect, shake hands if over TLS, send the requests, close.
async fn visit(
    options: Arc<Options>,
    tls: Option<TlsConnector>,
    request: Arc<Vec<u8>>,
    tally: Arc<Mutex<Tally>>,
) {
    let due = Instant::now();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, options.port));
    let idle = Duration::from_secs_f64(options.idle.max(0.0));

    let connected = async {
        let stream = TcpStream::connect(target).await?;
        stream.set_nodelay(true)?;
        Ok::<_, std::io::Error>(stream)
    };

    let outcome = match connected.await {
        Err(error) => Err(format!("connect: {:?}", error.kind())),
        Ok(stream) => match tls {
            None => {
                tally
                    .lock()
                    .expect("the tally is never poisoned")
                    .connect
                    .push(due.elapsed().as_secs_f64() * 1000.0);
                requests(stream, options.per_visit, &request, due, idle, &tally).await
            }
            Some(connector) => {
                let name = ServerName::try_from("localhost").expect("localhost is a name");

                match connector.connect(name, stream).await {
                    Err(error) => Err(format!("handshake: {:?}", error.kind())),
                    Ok(secured) => {
                        {
                            let mut tally = tally.lock().expect("the tally is never poisoned");
                            tally.connect.push(due.elapsed().as_secs_f64() * 1000.0);

                            if secured.get_ref().1.handshake_kind()
                                == Some(rustls::HandshakeKind::Resumed)
                            {
                                tally.resumed += 1;
                            }
                        }

                        requests(secured, options.per_visit, &request, due, idle, &tally).await
                    }
                }
            }
        },
    };

    let mut tally = tally.lock().expect("the tally is never poisoned");
    tally.visits += 1;

    if let Err(error) = outcome {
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

#[tokio::main]
async fn main() {
    let options = Arc::new(options());
    let request =
        Arc::new(format!("GET {} HTTP/1.1\r\nHost: localhost\r\n\r\n", options.path).into_bytes());
    let tls = options.tls.then(|| connector(options.resume));
    let tally = Arc::new(Mutex::new(Tally::default()));
    let interval = options.per_visit as f64 / options.rate;
    let total = (options.seconds / interval) as usize;
    let mut tasks = JoinSet::new();
    let began = Instant::now();
    let mut spawned = 0;

    // Visits start on an even schedule, checked every millisecond, so that
    // the rate does not depend on the timer's resolution.

    while spawned < total {
        let due = ((began.elapsed().as_secs_f64() / interval) as usize + 1).min(total);

        while spawned < due {
            tasks.spawn(visit(
                Arc::clone(&options),
                tls.clone(),
                Arc::clone(&request),
                Arc::clone(&tally),
            ));
            spawned += 1;
        }

        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    while tasks.join_next().await.is_some() {}

    let mut tally = tally.lock().expect("the tally is never poisoned");
    let answered: usize = tally.statuses.values().sum();
    let mut first = std::mem::take(&mut tally.first);
    let mut rest = std::mem::take(&mut tally.rest);
    let mut connect = std::mem::take(&mut tally.connect);
    let mut every: Vec<f64> = first.iter().chain(&rest).copied().collect();

    println!(
        "{{\"visits\": {}, \"requests\": {answered}, \"rps\": {:.2}, \"resumed\": {}, \"statuses\": {{{}}}, \"errors\": {{{}}}, \"all\": {}, \"first\": {}, \"rest\": {}, \"connect\": {}}}",
        tally.visits,
        answered as f64 / options.seconds,
        tally.resumed,
        counts(&tally.statuses),
        counts(&tally.errors),
        percentiles(&mut every),
        percentiles(&mut first),
        percentiles(&mut rest),
        percentiles(&mut connect),
    );
}
