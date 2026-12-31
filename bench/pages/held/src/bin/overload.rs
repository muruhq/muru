//! Sends requests at a rate that changes, and gives up on those that take
//! too long, as a site is sent them when more people come than it can serve.
//!
//!     overload --port 18080 --path '/wait?ms=20&cpu=5' --phases 560x10,1200x15,560x35 --patience 2
//!
//! `--phases` are rates in requests a second, each with the seconds it
//! lasts; the requests of a phase are evenly spaced. Each comes on a
//! connection of its own, which is closed once it is answered or given up,
//! and none is sent again. `--patience` is the seconds a client waits for
//! its answer, from when it was due, before it closes its connection.
//! `--burst` sends that many requests at once instead.
//!
//! Each request carries its number as `n` in the query, so that what the
//! application says it ran can be matched with who was waiting for it.
//! `--records` names a file for a line a request: its number, when it was
//! due and when it ended, in nanoseconds of Unix time, and its status, or
//! what became of it.

use std::fmt::Write as _;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;

struct Options {
    port: u16,
    path: String,
    phases: Vec<(f64, f64)>,
    burst: usize,
    patience: f64,
    records: String,
}

/// One request: its number, when it was due and when it ended.
struct Record {
    number: usize,
    due: u128,
    ended: u128,
    outcome: String,
}

fn options() -> Options {
    let mut found = Options {
        port: 18080,
        path: "/hello".to_string(),
        phases: Vec::new(),
        burst: 0,
        patience: 60.0,
        records: String::new(),
    };
    let mut arguments = std::env::args().skip(1);

    while let Some(flag) = arguments.next() {
        let mut value = || arguments.next().unwrap_or_default();

        match flag.as_str() {
            "--port" => found.port = value().parse().expect("--port takes a number"),
            "--path" => found.path = value(),
            "--phases" => {
                found.phases = value()
                    .split(',')
                    .map(|phase| {
                        let (rate, seconds) =
                            phase.split_once('x').expect("a phase is RATExSECONDS");
                        (
                            rate.parse().expect("a phase's rate is a number"),
                            seconds.parse().expect("a phase's seconds are a number"),
                        )
                    })
                    .collect();
            }
            "--burst" => found.burst = value().parse().expect("--burst takes a number"),
            "--patience" => found.patience = value().parse().expect("--patience takes seconds"),
            "--records" => found.records = value(),
            other => panic!("unknown option {other}"),
        }
    }

    found
}

/// When each request is due, in seconds from the start.
fn schedule(options: &Options) -> Vec<f64> {
    let mut due = vec![0.0; options.burst];
    let mut start = 0.0;

    for (rate, seconds) in &options.phases {
        due.extend((0..(rate * seconds) as usize).map(|index| start + index as f64 / rate));
        start += seconds;
    }

    due
}

/// Connect, send the request and read its answer to the end; its status.
async fn ask(number: usize, options: &Options) -> std::io::Result<String> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, options.port)).await?;
    stream.set_nodelay(true)?;

    let joint = if options.path.contains('?') { '&' } else { '?' };
    let head = format!(
        "GET {}{joint}n={number} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        options.path
    );
    stream.write_all(head.as_bytes()).await?;

    let mut answer = Vec::with_capacity(2048);
    stream.read_to_end(&mut answer).await?;

    if answer.len() < 12 {
        return Ok("closed".to_string());
    }

    Ok(String::from_utf8_lossy(&answer[9..12]).into_owned())
}

#[tokio::main]
async fn main() {
    let options = Arc::new(options());
    let patience = Duration::from_secs_f64(options.patience);
    let runtime = tokio::runtime::Handle::current();
    let shared = Arc::clone(&options);

    // Requests are started from a thread of their own, which sleeps to
    // within some tens of microseconds of each one's time.

    let started = tokio::task::spawn_blocking(move || {
        let mut tasks = JoinSet::new();
        let began = Instant::now();
        let began_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("the clock is past 1970")
            .as_nanos();

        for (number, seconds) in schedule(&shared).into_iter().enumerate() {
            let after = Duration::from_secs_f64(seconds);
            std::thread::sleep(after.saturating_sub(began.elapsed()));
            let options = Arc::clone(&shared);

            tasks.spawn_on(
                async move {
                    let due = began + after;
                    let limit = tokio::time::Instant::from_std(due + patience);

                    let outcome = match tokio::time::timeout_at(limit, ask(number, &options)).await
                    {
                        Err(_) => "gave up".to_string(),
                        Ok(Err(error)) => format!("{:?}", error.kind()),
                        Ok(Ok(status)) => status,
                    };

                    Record {
                        number,
                        due: began_unix + after.as_nanos(),
                        ended: began_unix + began.elapsed().as_nanos(),
                        outcome,
                    }
                },
                &runtime,
            );
        }

        tasks
    });

    let mut tasks = started.await.expect("the starting thread does not panic");
    let mut records = Vec::new();

    while let Some(record) = tasks.join_next().await {
        records.push(record.expect("a request does not panic"));
    }

    records.sort_by_key(|record| record.number);
    let mut text = String::from("number,due,ended,outcome\n");

    for record in &records {
        let _ = writeln!(
            text,
            "{},{},{},{}",
            record.number, record.due, record.ended, record.outcome
        );
    }

    std::fs::write(&options.records, text).expect("--records names a file that can be written");
}
