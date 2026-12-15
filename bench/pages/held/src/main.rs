//! Holds event streams open against a server and records how late each event arrives.
//!
//!     held --port 18080 --count 2000 --path '/events?s=60' --ramp 4 --out held.txt
//!
//! Opens `--count` streams over `--ramp` seconds, spread over `--sources`
//! loopback addresses (127.0.0.1, 127.0.0.2, ...) so that tens of thousands
//! of them do not run out of local ports. Each stream is an HTTP/1.1 GET
//! whose response is a server-sent event stream: a `: open` comment once
//! the server has started it, then `data: DUE` lines, where DUE is the Unix
//! time the event was due. An event's lateness is the time it arrived less
//! the time it was due; both clocks are the same machine's.
//!
//! The first line of the output is a JSON summary: streams opened, those
//! answered with another status, by status line, those that failed, by
//! error, and those cut off before their end. Every line after it is one
//! event, its arrival time and its lateness in seconds.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpSocket;
use tokio::task::JoinSet;

struct Options {
    port: u16,
    count: usize,
    path: String,
    ramp: f64,
    sources: u8,
    out: String,
}

#[derive(Default)]
struct Tally {
    opened: usize,
    ended: usize,
    cut: usize,
    statuses: BTreeMap<String, usize>,
    errors: BTreeMap<String, usize>,
    events: Vec<(f64, f64)>,
}

enum Outcome {
    Ended,
    Cut,
    Status(String),
    Failed(String),
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.0)
}

fn options() -> Options {
    let mut found = Options {
        port: 18080,
        count: 1000,
        path: "/events?s=60".to_string(),
        ramp: 4.0,
        sources: 1,
        out: "held.txt".to_string(),
    };
    let arguments: Vec<String> = std::env::args().skip(1).collect();

    for pair in arguments.chunks(2) {
        let value = pair.get(1).cloned().unwrap_or_default();

        match pair[0].as_str() {
            "--port" => found.port = value.parse().expect("--port takes a number"),
            "--count" => found.count = value.parse().expect("--count takes a number"),
            "--path" => found.path = value,
            "--ramp" => found.ramp = value.parse().expect("--ramp takes seconds"),
            "--sources" => found.sources = value.parse().expect("--sources takes 1 to 250"),
            "--out" => found.out = value,
            other => panic!("unknown option {other}"),
        }
    }

    found.sources = found.sources.clamp(1, 250);
    found
}

/// One stream from start to end, its events added to `events`.
async fn stream(
    index: usize,
    port: u16,
    sources: u8,
    request: Arc<Vec<u8>>,
    events: &mut Vec<(f64, f64)>,
    opened: &Mutex<usize>,
) -> Outcome {
    let source = Ipv4Addr::new(127, 0, 0, 1 + (index % usize::from(sources)) as u8);
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

    let connected = async {
        let socket = TcpSocket::new_v4()?;

        // Bound only when one address has too few ports: a `bind` wakes
        // Lima's guest agent, which then takes CPU from the servers.

        if sources > 1 {
            socket.bind(SocketAddr::from((source, 0)))?;
        }

        socket.connect(target).await
    };

    let mut connection = match connected.await {
        Ok(connection) => connection,
        Err(error) => return Outcome::Failed(format!("connect: {:?}", error.kind())),
    };

    if let Err(error) = connection.write_all(&request).await {
        return Outcome::Failed(format!("write: {:?}", error.kind()));
    }

    let mut reader = BufReader::new(connection);
    let mut line = String::new();

    match reader.read_line(&mut line).await {
        Ok(0) => return Outcome::Failed("closed before a status".to_string()),
        Ok(_) if !line.starts_with("HTTP/1.1 200") => {
            return Outcome::Status(line.trim().to_string());
        }
        Ok(_) => {}
        Err(error) => return Outcome::Failed(format!("status: {:?}", error.kind())),
    }

    let mut started = false;

    loop {
        line.clear();

        match reader.read_line(&mut line).await {
            Ok(0) => return Outcome::Cut,
            Ok(_) => {}
            Err(_) => return Outcome::Cut,
        }

        if let Some(due) = line.strip_prefix("data: ") {
            let arrived = now();

            if let Ok(due) = due.trim().parse::<f64>() {
                events.push((arrived, arrived - due));
            }
        } else if line.starts_with(": open") {
            started = true;
            *opened.lock().expect("the count is never poisoned") += 1;
        } else if started && line.trim() == "0" {
            // The chunked body's last chunk: the server ended the stream.

            return Outcome::Ended;
        }
    }
}

#[tokio::main]
async fn main() {
    let options = options();
    let request =
        Arc::new(format!("GET {} HTTP/1.1\r\nHost: pages\r\n\r\n", options.path).into_bytes());
    let tally = Arc::new(Mutex::new(Tally::default()));
    let opened = Arc::new(Mutex::new(0usize));
    let mut tasks = JoinSet::new();
    let began = Instant::now();
    let mut spawned = 0;

    // The streams are opened at an even pace over the ramp, a batch every
    // millisecond, so that a ramp of tens of thousands is not stretched by
    // the timer's resolution.

    while spawned < options.count {
        let elapsed = began.elapsed().as_secs_f64();

        let due = if options.ramp <= 0.0 {
            options.count
        } else {
            ((elapsed / options.ramp * options.count as f64) as usize + 1).min(options.count)
        };

        while spawned < due {
            let request = Arc::clone(&request);
            let tally = Arc::clone(&tally);
            let opened = Arc::clone(&opened);
            let (index, port, sources) = (spawned, options.port, options.sources);

            tasks.spawn(async move {
                let mut events = Vec::new();
                let outcome = stream(index, port, sources, request, &mut events, &opened).await;
                let mut tally = tally.lock().expect("the tally is never poisoned");
                tally.events.append(&mut events);

                match outcome {
                    Outcome::Ended => tally.ended += 1,
                    Outcome::Cut => tally.cut += 1,
                    Outcome::Status(status) => *tally.statuses.entry(status).or_default() += 1,
                    Outcome::Failed(error) => *tally.errors.entry(error).or_default() += 1,
                }
            });
            spawned += 1;
        }

        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    while tasks.join_next().await.is_some() {}

    let mut tally = tally.lock().expect("the tally is never poisoned");
    tally.opened = *opened.lock().expect("the count is never poisoned");
    let mut text = String::new();

    let quoted = |map: &BTreeMap<String, usize>| {
        map.iter()
            .map(|(key, value)| format!("\"{}\": {value}", key.replace('"', "'")))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let _ = writeln!(
        text,
        "{{\"opened\": {}, \"ended\": {}, \"cut\": {}, \"statuses\": {{{}}}, \"errors\": {{{}}}}}",
        tally.opened,
        tally.ended,
        tally.cut,
        quoted(&tally.statuses),
        quoted(&tally.errors),
    );

    for (arrived, late) in &tally.events {
        let _ = writeln!(text, "{arrived:.6} {late:.6}");
    }

    std::fs::write(&options.out, text).expect("the output is written");
}
