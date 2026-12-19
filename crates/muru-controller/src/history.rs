//! The history through the admin API (design specification sections 10.7
//! and 11.9): the points the charts draw, as `GetHistory` answers with
//! them and `WatchHistory` streams them, for the daemon and for a run
//! alike. The points themselves are recorded by whoever holds the
//! `History`.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;

use futures::Stream;
use muru_dashboard::{History, Point};
use muru_proto::admin::v1 as pb;
use tokio::sync::broadcast;
use tonic::Status;

/// What `WatchHistory` answers with.
pub type PointStream = Pin<Box<dyn Stream<Item = Result<pb::HistoryPoint, Status>> + Send>>;

/// A point as the admin API gives it, each value under its name.
pub fn point(point: &Point) -> pb::HistoryPoint {
    let [
        edge_ms,
        queue_ms,
        transit_ms,
        pickup_ms,
        gil_ms,
        prepare_ms,
        loop_ms,
        handler_ms,
        return_ms,
        body_ms,
    ] = point.phases_ms;

    pb::HistoryPoint {
        unix_s: point.unix_s,
        requests_per_second: point.requests,
        errors_per_second: point.errors,
        p50_ms: point.p50_ms,
        p95_ms: point.p95_ms,
        in_flight: point.in_flight,
        workers: point.workers,
        websockets: point.websockets,
        mean_ms: point.total_ms,
        phases: Some(pb::HistoryPhases {
            edge_ms,
            queue_ms,
            transit_ms,
            pickup_ms,
            gil_ms,
            prepare_ms,
            loop_ms,
            handler_ms,
            return_ms,
            body_ms,
        }),
        gil_wait_p95_ms: point.gil_wait_p95_ms,
        loop_wait_p95_ms: point.loop_held_p95_ms,
        gc_pause_p95_ms: point.gc_pause_p95_ms,
        utilization: point.utilization,
        edge_loop_lag_p95_ms: point.edge_lag_p95_ms,
        edge_cpu: point.edge_cpu,
    }
}

/// What `GetHistory` answers: the last hour at one second, or the last
/// day at one minute, and of either only the points after the second
/// asked for. A range that is neither is refused.
pub fn answer(history: &History, request: &pb::GetHistoryRequest) -> Result<pb::History, Status> {
    let daily = match request.range.as_str() {
        "" | "1h" => false,
        "24h" => true,
        other => {
            return Err(Status::invalid_argument(format!(
                "the range {other:?} is neither 1h nor 24h"
            )));
        }
    };

    Ok(pb::History {
        range: if daily { "24h" } else { "1h" }.to_owned(),
        step_s: if daily { 60 } else { 1 },
        points: history
            .points(daily)
            .iter()
            .filter(|kept| kept.unix_s > request.after_unix_s)
            .map(point)
            .collect(),
    })
}

/// The points of the last hour after `after`, none when it is zero.
fn kept(history: &History, after: u64) -> VecDeque<Point> {
    if after == 0 {
        return VecDeque::new();
    }

    history
        .points(false)
        .into_iter()
        .filter(|kept| kept.unix_s > after)
        .collect()
}

/// What `WatchHistory` streams: the points kept after the second asked
/// for, then each new point as it is recorded. No point is sent twice,
/// and a watcher that falls behind the new points is sent what it missed
/// from those kept.
pub fn watch(history: Arc<History>, request: &pb::WatchHistoryRequest) -> PointStream {
    // Subscribe first, then read what is kept, so that no point between
    // the two is missed.

    let live = history.subscribe();
    let pending = kept(&history, request.after_unix_s);
    let feed = (history, live, request.after_unix_s, pending);

    Box::pin(futures::stream::unfold(
        feed,
        |(history, mut live, mut after, mut pending)| async move {
            loop {
                if let Some(next) = pending.pop_front() {
                    after = next.unix_s;
                    return Some((Ok(point(&next)), (history, live, after, pending)));
                }

                match live.recv().await {
                    Ok(next) if next.unix_s > after => {
                        after = next.unix_s;
                        return Some((Ok(point(&next)), (history, live, after, pending)));
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        pending = kept(&history, after);
                    }
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::*;

    fn at(unix_s: u64) -> Point {
        Point {
            unix_s,
            requests: unix_s as f64,
            ..Point::default()
        }
    }

    /// Issue 560: each value of a point has its name, the phases in the
    /// order of `muru_dashboard::history::PHASES`.
    #[test]
    fn a_point_s_values_are_named() {
        let mut recorded = Point {
            unix_s: 1_000,
            requests: 12.5,
            errors: 0.5,
            p50_ms: 3.0,
            p95_ms: 9.0,
            in_flight: 2,
            workers: 4,
            websockets: 1,
            total_ms: 4.25,
            gil_wait_p95_ms: 0.1,
            loop_held_p95_ms: 0.2,
            gc_pause_p95_ms: 0.3,
            utilization: 0.5,
            edge_lag_p95_ms: 0.4,
            edge_cpu: 0.6,
            ..Point::default()
        };

        for (index, ms) in recorded.phases_ms.iter_mut().enumerate() {
            *ms = index as f64 + 1.0;
        }

        let named = point(&recorded);
        assert_eq!(named.unix_s, 1_000);
        assert_eq!(named.requests_per_second, 12.5);
        assert_eq!(named.errors_per_second, 0.5);
        assert_eq!(
            (named.p50_ms, named.p95_ms, named.mean_ms),
            (3.0, 9.0, 4.25)
        );
        assert_eq!(
            (named.in_flight, named.workers, named.websockets),
            (2, 4, 1)
        );
        assert_eq!(named.loop_wait_p95_ms, 0.2);
        assert_eq!(named.edge_loop_lag_p95_ms, 0.4);
        assert_eq!(named.edge_cpu, 0.6);

        let json = serde_json::to_value(named.phases.unwrap()).unwrap();
        let phases = json.as_object().unwrap();
        assert_eq!(phases.len(), muru_dashboard::history::PHASES.len());

        for (index, phase) in muru_dashboard::history::PHASES.iter().enumerate() {
            assert_eq!(
                phases[&format!("{phase}_ms")],
                index as f64 + 1.0,
                "{phase}"
            );
        }
    }

    #[test]
    fn a_range_is_an_hour_or_a_day_and_may_start_after_a_second() {
        let history = History::new();

        for second in 0..125 {
            history.record(at(1_200_000 + second));
        }

        let ask = |range: &str, after_unix_s: u64| {
            answer(
                &history,
                &pb::GetHistoryRequest {
                    range: range.to_owned(),
                    after_unix_s,
                },
            )
        };
        let hour = ask("", 0).unwrap();
        assert_eq!((hour.range.as_str(), hour.step_s), ("1h", 1));
        assert_eq!(hour.points.len(), 125);
        assert_eq!(ask("1h", 1_200_120).unwrap().points.len(), 4);

        let day = ask("24h", 0).unwrap();
        assert_eq!((day.range.as_str(), day.step_s), ("24h", 60));
        assert_eq!(day.points.len(), 2);
        assert_eq!(ask("24h", 1_200_000).unwrap().points.len(), 1);

        let refused = ask("7d", 0).unwrap_err();
        assert_eq!(refused.code(), tonic::Code::InvalidArgument);
    }

    #[tokio::test]
    async fn a_watch_sends_what_is_kept_after_a_second_and_then_each_new_point() {
        let history = Arc::new(History::new());

        for second in 1..=5 {
            history.record(at(second));
        }

        let mut caught_up = watch(
            Arc::clone(&history),
            &pb::WatchHistoryRequest { after_unix_s: 3 },
        );
        let mut new_only = watch(
            Arc::clone(&history),
            &pb::WatchHistoryRequest { after_unix_s: 0 },
        );
        history.record(at(6));

        let mut seconds = Vec::new();

        for _ in 0..3 {
            seconds.push(caught_up.next().await.unwrap().unwrap().unix_s);
        }

        assert_eq!(seconds, [4, 5, 6]);
        assert_eq!(new_only.next().await.unwrap().unwrap().unix_s, 6);

        // A watcher that fell behind is sent what it missed from the
        // points kept, each once.

        for second in 7..=200 {
            history.record(at(second));
        }

        let next: Vec<u64> = [
            caught_up.next().await.unwrap().unwrap().unix_s,
            caught_up.next().await.unwrap().unwrap().unix_s,
        ]
        .into();
        assert_eq!(next, [7, 8]);
    }
}
