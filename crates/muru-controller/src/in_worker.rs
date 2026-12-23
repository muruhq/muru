//! What the workers say of the requests and WebSockets an edge lists, for
//! `muructl requests --detail` and `muructl websockets --detail` (design
//! specification section 11.7). The edge knows which worker has each; the
//! worker is asked for its bookkeeping, which it answers without the
//! interpreter, and the two are matched by request ID.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::time::Duration;

use muru_proto::admin::v1 as pb;
use serde::Deserialize;

use crate::host::WorkerReply;

/// The operation that asks a worker for its requests in flight.
pub const OPERATION: &str = "bookkeeping";

/// How long the host waits for a worker's answer, in seconds.
const WORKER_WAIT_S: f64 = 1.0;

/// How long the host itself is waited for.
const HOST_WAIT: Duration = Duration::from_millis(2500);

/// The arguments of the operation.
pub fn arguments() -> serde_json::Value {
    serde_json::json!({ "timeout_s": WORKER_WAIT_S })
}

/// A worker's answer, of which only the requests are read.
#[derive(Deserialize)]
struct Bookkeeping {
    #[serde(default)]
    active: Vec<Active>,
}

/// One request a worker has. A worker of an earlier version leaves out
/// what it does not know of.
#[derive(Deserialize)]
struct Active {
    request_id: String,
    #[serde(default)]
    thread_index: Option<u32>,
    #[serde(default)]
    thread: Option<u64>,
    #[serde(default)]
    native: Option<u64>,
    #[serde(default)]
    sync_threads: Vec<u64>,
    #[serde(default)]
    app_phase: Option<String>,
    #[serde(default)]
    blocked_on: Option<String>,
    #[serde(default)]
    timed_out: bool,
    #[serde(default)]
    exempt: bool,
    #[serde(default)]
    abandoned: bool,
}

impl From<Active> for pb::InWorker {
    fn from(active: Active) -> Self {
        Self {
            thread: active.thread_index,
            thread_ident: active.thread,
            native_thread: active.native,
            sync_threads: active.sync_threads,
            app_phase: active.app_phase.unwrap_or_default(),
            blocked_on: active.blocked_on.unwrap_or_default(),
            timed_out: active.timed_out,
            exempt: active.exempt,
            abandoned: active.abandoned,
        }
    }
}

/// Where a request is: its application, release, worker group, worker
/// and ID.
type Place = (String, String, String, u32, String);

/// What the workers said, by request.
type Found = HashMap<Place, pb::InWorker>;

/// Ask the workers of each of `releases`, at once, with `ask`, which has
/// an application and a release. One that does not answer in time, or
/// whose answer cannot be read, is left out: what the edge knows of its
/// requests stands without it.
async fn found<A, F>(releases: BTreeSet<(String, String)>, ask: A) -> Found
where
    A: Fn(String, String) -> F,
    F: Future<Output = Vec<WorkerReply>>,
{
    let ask = &ask;

    let answers =
        futures::future::join_all(releases.into_iter().map(|(app, release)| async move {
            let replies = tokio::time::timeout(HOST_WAIT, ask(app.clone(), release.clone()))
                .await
                .unwrap_or_default();
            (app, release, replies)
        }))
        .await;

    let mut found = Found::new();

    for (app, release, replies) in answers {
        for reply in replies.into_iter().filter(|reply| reply.ok) {
            let Ok(kept) = serde_json::from_str::<Bookkeeping>(&reply.result_json) else {
                continue;
            };

            for active in kept.active {
                let place = (
                    app.clone(),
                    release.clone(),
                    reply.group.clone(),
                    reply.index,
                    active.request_id.clone(),
                );
                found.insert(place, active.into());
            }
        }
    }

    found
}

/// The place of a request on `worker`, none when no worker has it.
fn place(app: &str, release: &str, group: &str, worker: i32, request_id: &str) -> Option<Place> {
    Some((
        app.to_owned(),
        release.to_owned(),
        group.to_owned(),
        u32::try_from(worker).ok()?,
        request_id.to_owned(),
    ))
}

/// Add what its worker says to each request of `list`.
pub async fn of_requests<A, F>(list: &mut pb::RequestList, ask: A)
where
    A: Fn(String, String) -> F,
    F: Future<Output = Vec<WorkerReply>>,
{
    let releases = list
        .requests
        .iter()
        .filter(|request| request.worker >= 0)
        .map(|request| (request.app.clone(), request.release.clone()))
        .collect();
    let mut found = found(releases, ask).await;

    for request in &mut list.requests {
        request.in_worker = place(
            &request.app,
            &request.release,
            &request.group,
            request.worker,
            &request.request_id,
        )
        .and_then(|place| found.remove(&place));
    }
}

/// Add what its worker says to each WebSocket of `list`.
pub async fn of_websockets<A, F>(list: &mut pb::WebSocketList, ask: A)
where
    A: Fn(String, String) -> F,
    F: Future<Output = Vec<WorkerReply>>,
{
    let releases = list
        .sockets
        .iter()
        .filter(|socket| socket.worker >= 0)
        .map(|socket| (socket.app.clone(), socket.release.clone()))
        .collect();
    let mut found = found(releases, ask).await;

    for socket in &mut list.sockets {
        socket.in_worker = place(
            &socket.app,
            &socket.release,
            &socket.group,
            socket.worker,
            &socket.request_id,
        )
        .and_then(|place| found.remove(&place));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: &str, release: &str, worker: i32) -> pb::InFlightRequest {
        pb::InFlightRequest {
            request_id: id.to_owned(),
            app: "shop".to_owned(),
            release: release.to_owned(),
            group: "default".to_owned(),
            worker,
            ..Default::default()
        }
    }

    fn reply(index: u32, ok: bool, result: &str) -> WorkerReply {
        WorkerReply {
            index,
            group: "default".to_owned(),
            pid: 100 + index,
            ok,
            error: String::new(),
            result_json: result.to_owned(),
        }
    }

    #[tokio::test]
    async fn each_request_takes_what_its_own_worker_says() {
        let mut list = pb::RequestList {
            requests: vec![
                request("a", "r1", 0),
                request("b", "r1", 1),
                request("c", "r2", 0),
                request("queued", "r3", -1),
                request("old", "r1", 2),
            ],
            ..Default::default()
        };

        of_requests(&mut list, |app, release| async move {
            assert_eq!(app, "shop");
            assert_ne!(release, "r3", "no worker has a request of it");

            // The host of the second release does not answer.

            if release == "r2" {
                std::future::pending::<()>().await;
            }

            vec![
                reply(
                    0,
                    true,
                    r#"{"active": [
                        {"request_id": "a", "thread_index": 0, "thread": 71, "native": 72,
                         "sync_threads": [], "app_phase": "iteration", "blocked_on": "output",
                         "timed_out": true, "exempt": false, "abandoned": false},
                        {"request_id": "b", "thread_index": 5}
                    ], "names": {}}"#,
                ),
                reply(1, false, ""),
                reply(
                    2,
                    true,
                    r#"{"active": [{"request_id": "old", "thread": 9}]}"#,
                ),
            ]
        })
        .await;

        let first = list.requests[0].in_worker.as_ref().expect("an answer");
        assert_eq!((first.thread, first.thread_ident), (Some(0), Some(71)));
        assert_eq!(first.app_phase, "iteration");
        assert_eq!(first.blocked_on, "output");
        assert!(first.timed_out && !first.exempt);

        // Another worker's answer under the same ID is not taken, and one
        // that failed or never came leaves the row as the edge has it.

        assert!(
            list.requests[1..4]
                .iter()
                .all(|request| request.in_worker.is_none())
        );

        // A worker from before the additions says what it knows.

        let old = list.requests[4].in_worker.as_ref().expect("an answer");
        assert_eq!((old.thread, old.thread_ident), (None, Some(9)));
    }
}
