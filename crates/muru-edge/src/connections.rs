//! Connection limits (design specification section 4.18): how many
//! connections a listener holds open, how many one client may hold, and
//! what happens as the limit nears and at it. Idle connections close
//! sooner once a listener is nearly full, and at the limit each new one
//! takes the place of the connection that has been idle the longest. Only
//! where none is idle is a new one refused: answered 503 while the
//! overload reserve lasts and closed beyond it. One over its client's
//! share is closed at once, before any of that.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::activity::{Activity, Told};
use crate::metrics::Sample;

/// How much of `max_connections` is left, as one part in so many, when
/// idle connections begin to close sooner: that is above 80% of it.
const HIGH_WATER: usize = 5;

/// The shortest idle timeout that a nearly full listener goes down to, and
/// how long a connection may be silent before its place can be given away.
const LEAST_IDLE: Duration = Duration::from_secs(2);

/// How seldom the log says that a listener is closing idle connections to
/// make room, and how long it has to have closed none for that to be over.
const TOLD_INTERVAL: Duration = Duration::from_secs(60);
const QUIET: Duration = Duration::from_secs(10);

/// The open connections of one listener and what it refused.
pub struct Connections {
    listener: String,
    /// The limits, which a snapshot may change while connections are
    /// open (section 4.6); those open stay counted against the new ones.
    max: AtomicUsize,
    per_client: AtomicUsize,
    reserve: AtomicUsize,
    /// The connections that hold a place, changed with `places` locked.
    open: AtomicUsize,
    overloading: AtomicUsize,
    places: Mutex<Places>,
    refused_client: AtomicU64,
    overloaded: AtomicU64,
    paused: AtomicU64,
    closed_idle: AtomicU64,
    /// Responses ended because their client took nothing of them.
    stalled: AtomicU64,
    evicted: AtomicU64,
}

/// Who holds the places of a listener.
struct Places {
    /// How many each client holds.
    clients: HashMap<IpAddr, usize>,
    /// The connections that hold one, by number.
    held: HashMap<u64, Arc<Held>>,
    next: u64,
    /// Some of those that were idle when they were last looked through,
    /// by number and since when, the one to go first in front.
    oldest: VecDeque<(u64, Instant)>,
    /// When it is worth looking through them all again.
    look_again: Instant,
    /// Those whose place was given away and that are still closing, the
    /// first of them in front.
    closing: VecDeque<Arc<Held>>,
    log: Log,
}

/// What the log was last told of a listener that makes room.
struct Log {
    /// How many had been closed to make room when the log was last told,
    /// and when it was last looked at.
    told: u64,
    seen: u64,
    told_at: Option<Instant>,
    /// When the last was closed to make room.
    last: Option<Instant>,
    /// The log has said that it goes on, and not yet that it is over.
    going_on: bool,
}

/// What the log is told of a listener that makes room.
#[derive(Debug, PartialEq, Eq)]
pub enum Report {
    /// So many idle connections were closed to make room since this was
    /// last said.
    Evicting(u64),
    /// None has been for a while.
    Over,
}

/// A connection that holds a place, as the listener knows it.
struct Held {
    number: u64,
    client: IpAddr,
    trusted: bool,
    /// How long it may be idle while the listener is not nearly full.
    idle: Duration,
    activity: Arc<Activity>,
}

/// What happens to a connection just accepted.
pub enum Admission {
    /// Served; the guard releases its place when the connection ends.
    Accept(Guard),
    /// The client holds its share already: closed at once.
    ClientLimit,
    /// The listener is full: answered 503 and closed.
    Overloaded,
    /// The listener is full and the overload reserve too: closed.
    Paused,
}

/// A served connection's place in the counts, given back on drop.
pub struct Guard {
    connections: Arc<Connections>,
    held: Arc<Held>,
}

impl Guard {
    /// What the connection is doing, which it keeps up to date.
    pub fn activity(&self) -> &Arc<Activity> {
        &self.held.activity
    }

    /// The connection is being closed because it was idle for its timeout.
    pub fn closed_idle(&self) {
        self.connections.closed_idle.fetch_add(1, Ordering::Relaxed);
    }

    /// So many of its responses were given up on, because the client took
    /// nothing of them.
    pub fn stalled(&self, responses: u64) {
        if responses > 0 {
            self.connections
                .stalled
                .fetch_add(responses, Ordering::Relaxed);
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let mut places = self.connections.places();
        let number = self.held.number;

        if places.held.contains_key(&number) {
            self.connections.release(&mut places, number);
        } else {
            places.closing.retain(|held| held.number != number);
        }
    }
}

impl Places {
    fn new() -> Self {
        Self {
            clients: HashMap::new(),
            held: HashMap::new(),
            next: 0,
            oldest: VecDeque::new(),
            look_again: Instant::now(),
            closing: VecDeque::new(),
            log: Log {
                told: 0,
                seen: 0,
                told_at: None,
                last: None,
                going_on: false,
            },
        }
    }

    /// The connection whose place is the next to be given away: the one
    /// that has been idle the longest, a trusted proxy's only when no
    /// other is idle.
    fn longest_idle(&mut self, now: Instant) -> Option<Arc<Held>> {
        loop {
            // A connection is passed over that has gone, or has had a
            // request since it was seen to be idle.

            while let Some((number, since)) = self.oldest.pop_front() {
                if let Some(held) = self.held.get(&number)
                    && held.activity.idle_since() == Some(since)
                {
                    return Some(Arc::clone(held));
                }
            }

            if now < self.look_again {
                return None;
            }

            self.look(now);

            if self.oldest.is_empty() {
                return None;
            }
        }
    }

    /// Look through all the connections for those that have been idle the
    /// longest. It takes a batch of them, so that the next connections to
    /// come need not look again, and is not done again before ten times as
    /// long as it took, so that a listener with nothing idle does not
    /// spend itself on looking.
    fn look(&mut self, now: Instant) {
        let began = Instant::now();
        let mut idle: Vec<(bool, Instant, u64)> = self
            .held
            .values()
            .filter_map(|held| {
                let since = held.activity.idle_since()?;

                // One that has sent nothing yet may be about to.

                let ready =
                    held.activity.asked() || now.saturating_duration_since(since) >= LEAST_IDLE;
                ready.then_some((held.trusted, since, held.number))
            })
            .collect();
        let batch = (self.held.len() / 32).max(16);

        if idle.len() > batch {
            idle.select_nth_unstable(batch);
            idle.truncate(batch);
        }

        idle.sort_unstable();
        self.oldest = idle
            .into_iter()
            .map(|(_, since, number)| (number, since))
            .collect();
        let ended = Instant::now();
        self.look_again = ended + (ended - began) * 10;
    }
}

impl Log {
    /// What to say now that `evicted` connections have been closed to make
    /// room in all.
    fn report(&mut self, evicted: u64, now: Instant) -> Option<Report> {
        if evicted > self.seen {
            self.seen = evicted;
            self.last = Some(now);
        }

        let since = |then: Instant| now.saturating_duration_since(then);
        let due = self
            .told_at
            .is_none_or(|told_at| since(told_at) >= TOLD_INTERVAL);

        if evicted > self.told && due {
            let count = evicted - self.told;
            self.told = evicted;
            self.told_at = Some(now);
            self.going_on = true;
            return Some(Report::Evicting(count));
        }

        if self.going_on && self.last.is_some_and(|last| since(last) >= QUIET) {
            self.going_on = false;
            self.told = evicted;
            return Some(Report::Over);
        }

        None
    }
}

/// How near a listener is to its limit: 0 up to the high water mark, and
/// from there in a straight line to 1 at the limit.
fn nearness(open: usize, max: usize) -> f64 {
    let span = max.div_ceil(HIGH_WATER);
    let over = open.saturating_sub(max - span);

    (over as f64 / span as f64).min(1.0)
}

/// How long a connection with this timeout may be idle with the listener
/// so near to its limit: the least there is at the limit itself.
fn shortened(idle: Duration, near: f64) -> Duration {
    idle - idle.saturating_sub(LEAST_IDLE).mul_f64(near)
}

impl Connections {
    /// The counts for one listener, with the limits of section 4.18.
    pub fn new(listener: String, max: usize, per_client: usize) -> Self {
        Self {
            listener,
            max: AtomicUsize::new(max.max(1)),
            per_client: AtomicUsize::new(per_client),
            reserve: AtomicUsize::new((max / 100).max(1)),
            open: AtomicUsize::new(0),
            overloading: AtomicUsize::new(0),
            places: Mutex::new(Places::new()),
            refused_client: AtomicU64::new(0),
            overloaded: AtomicU64::new(0),
            paused: AtomicU64::new(0),
            closed_idle: AtomicU64::new(0),
            stalled: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
        }
    }

    /// Change the limits for the connections accepted from now on.
    pub fn set_limits(&self, max: usize, per_client: usize) {
        self.max.store(max.max(1), Ordering::Relaxed);
        self.per_client.store(per_client, Ordering::Relaxed);
        self.reserve.store((max / 100).max(1), Ordering::Relaxed);
    }

    fn places(&self) -> MutexGuard<'_, Places> {
        self.places.lock().expect("places poisoned")
    }

    /// Take a connection out of the counts.
    fn release(&self, places: &mut Places, number: u64) -> Option<Arc<Held>> {
        let held = places.held.remove(&number)?;
        self.open.fetch_sub(1, Ordering::Relaxed);

        if let Some(count) = places.clients.get_mut(&held.client) {
            *count -= 1;

            if *count == 0 {
                places.clients.remove(&held.client);
            }
        }

        Some(held)
    }

    /// Decide about a connection from `peer`, which may be idle for
    /// `idle`. A trusted proxy has no per-client limit.
    pub fn admit(self: &Arc<Self>, peer: IpAddr, trusted: bool, idle: Duration) -> Admission {
        let client = client_key(peer);
        let per_client = self.per_client.load(Ordering::Relaxed);
        let mut places = self.places();

        // The client's share is looked at first: one that is over it must
        // not have the connections of others closed on its way out.

        let holds = places.clients.get(&client).copied().unwrap_or(0);

        if !trusted && per_client > 0 && holds >= per_client {
            self.refused_client.fetch_add(1, Ordering::Relaxed);
            return Admission::ClientLimit;
        }

        let full = self.open() >= self.max.load(Ordering::Relaxed);

        if full && !self.evict(&mut places) {
            // Up to the reserve, a fast 503 says why; beyond it the
            // connection is closed, which is what pausing accept amounts
            // to for a connection already accepted.

            if self.overloading.load(Ordering::Relaxed) < self.reserve.load(Ordering::Relaxed) {
                self.overloaded.fetch_add(1, Ordering::Relaxed);
                return Admission::Overloaded;
            }

            self.paused.fetch_add(1, Ordering::Relaxed);
            return Admission::Paused;
        }

        let number = places.next;
        places.next += 1;
        let held = Arc::new(Held {
            number,
            client,
            trusted,
            idle,
            activity: Activity::new(),
        });
        places.held.insert(number, Arc::clone(&held));
        *places.clients.entry(client).or_insert(0) += 1;
        self.open.fetch_add(1, Ordering::Relaxed);
        drop(places);

        Admission::Accept(Guard {
            connections: Arc::clone(self),
            held,
        })
    }

    /// Give away the place of the connection that has been idle the
    /// longest, when there is one. It closes behind the one that takes its
    /// place, which over HTTP/2 takes at least as long as the client is
    /// away. As many as the overload reserve has room for may be at that at
    /// once, and the first of them is then dropped.
    fn evict(&self, places: &mut Places) -> bool {
        let crowded = places.closing.len() >= self.reserve.load(Ordering::Relaxed);

        // One that had a request just as its place was given away finishes
        // it, and is not dropped.

        let first = places
            .closing
            .iter()
            .position(|held| held.activity.idle_since().is_some());

        if crowded && first.is_none() {
            return false;
        }

        let Some(held) = places.longest_idle(Instant::now()) else {
            return false;
        };

        if let Some(first) = first.filter(|_| crowded)
            && let Some(dropped) = places.closing.remove(first)
        {
            dropped.activity.tell(Told::Dropped);
        }

        self.release(places, held.number);
        held.activity.tell(Told::Evicted);
        places.closing.push_back(held);
        self.evicted.fetch_add(1, Ordering::Relaxed);

        true
    }

    /// Close the connections that have been idle for longer than they may
    /// be with the listener as full as it is, and say what there is to
    /// say of it in the log. It is done every second, and costs nothing
    /// until the listener is nearly full. The connections of trusted
    /// proxies keep their timeout, so that it is the proxy that closes
    /// them.
    pub fn relieve(&self, now: Instant) -> Option<Report> {
        let near = nearness(self.open(), self.max.load(Ordering::Relaxed));
        let mut places = self.places();

        if near > 0.0 {
            for held in places.held.values().filter(|held| !held.trusted) {
                let Some(since) = held.activity.idle_since() else {
                    continue;
                };

                if now.saturating_duration_since(since) >= shortened(held.idle, near) {
                    held.activity.tell(Told::Idle);
                }
            }
        }

        places.log.report(self.evicted.load(Ordering::Relaxed), now)
    }

    /// Do what there is to do every second for a listener, and log it.
    pub fn tick(&self) {
        let listener = self.listener.as_str();

        match self.relieve(Instant::now()) {
            Some(Report::Evicting(count)) => tracing::warn!(
                listener,
                "all {} connections that max_connections allows are taken: idle ones are closed to make room for new ones ({count} since this was last said), and a new one is refused when none is idle",
                self.max.load(Ordering::Relaxed),
            ),
            Some(Report::Over) => tracing::info!(
                listener,
                "idle connections are no longer closed to make room for new ones"
            ),
            None => {}
        }
    }

    /// Note that an overload answer is being written, and when it is done.
    pub fn overload_started(&self) {
        self.overloading.fetch_add(1, Ordering::Relaxed);
    }

    /// The counterpart of `overload_started`.
    pub fn overload_finished(&self) {
        self.overloading.fetch_sub(1, Ordering::Relaxed);
    }

    /// Connections open now, those not among them whose place was given
    /// away and that are still closing.
    pub fn open(&self) -> usize {
        self.open.load(Ordering::Relaxed)
    }

    /// The listener's samples (section 11.1).
    pub fn samples(&self) -> Vec<Sample> {
        let listener = self.listener.as_str();
        let refused = |reason: &str, count: &AtomicU64| {
            Sample::new(
                "muru_connections_refused_total",
                &[("listener", listener), ("reason", reason)],
                count.load(Ordering::Relaxed) as f64,
            )
        };

        vec![
            Sample::new(
                "muru_connections_open",
                &[("listener", listener)],
                self.open() as f64,
            ),
            refused("client_limit", &self.refused_client),
            refused("overloaded", &self.overloaded),
            refused("paused", &self.paused),
            Sample::new(
                "muru_connections_closed_idle_total",
                &[("listener", listener)],
                self.closed_idle.load(Ordering::Relaxed) as f64,
            ),
            Sample::new(
                "muru_connections_evicted_total",
                &[("listener", listener)],
                self.evicted.load(Ordering::Relaxed) as f64,
            ),
            Sample::new(
                "muru_responses_stalled_total",
                &[("listener", listener)],
                self.stalled.load(Ordering::Relaxed) as f64,
            ),
        ]
    }
}

/// The address a client's connections are counted under: the address
/// itself for IPv4, the /64 for IPv6, since one host commonly has a
/// whole /64.
fn client_key(peer: IpAddr) -> IpAddr {
    match peer {
        IpAddr::V4(_) => peer,
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from(u128::from(v6) & (u128::MAX << 64))),
    }
}

/// The canned answer for a connection the listener cannot take: a 503
/// with Retry-After, written before the connection is closed.
pub const OVERLOADED: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Length: 60\r\n\
Retry-After: 1\r\n\
Connection: close\r\n\
Server: muru\r\n\
\r\n\
503 Service Unavailable\nreason: edge_overloaded\n\nTry again.\n";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Busy;

    const IDLE: Duration = Duration::from_secs(20);

    fn listener(max: usize, per_client: usize) -> Arc<Connections> {
        Arc::new(Connections::new("127.0.0.1:1".to_owned(), max, per_client))
    }

    fn address(last: u8) -> IpAddr {
        IpAddr::from([10, 0, 0, last])
    }

    /// A connection that is served, in use until what comes with it goes.
    fn served(connections: &Arc<Connections>, client: u8, trusted: bool) -> (Guard, Busy) {
        match connections.admit(address(client), trusted, IDLE) {
            Admission::Accept(guard) => {
                let busy = guard.activity().begin();
                (guard, busy)
            }
            _ => panic!("the connection is not served"),
        }
    }

    /// A connection that had a request and is idle now.
    fn idle(connections: &Arc<Connections>, client: u8, trusted: bool) -> Guard {
        served(connections, client, trusted).0
    }

    async fn told(guard: &Guard) -> Option<Told> {
        tokio::time::timeout(Duration::from_millis(1), guard.activity().told())
            .await
            .ok()
    }

    #[test]
    fn clients_are_held_to_their_share_and_the_listener_to_its_limit() {
        let connections = listener(3, 2);
        let first = served(&connections, 1, false);
        let second = served(&connections, 1, false);
        assert!(matches!(
            connections.admit(address(1), false, IDLE),
            Admission::ClientLimit
        ));
        let proxy = served(&connections, 1, true);
        assert_eq!(connections.open(), 3, "a trusted proxy has no share");

        // Every connection is in use, so none gives way to another.

        let other = || connections.admit(address(2), false, IDLE);
        assert!(matches!(other(), Admission::Overloaded));
        connections.overload_started();
        assert!(matches!(other(), Admission::Paused));
        connections.overload_finished();
        drop(first);
        assert_eq!(connections.open(), 2);
        let late = served(&connections, 2, false);
        assert_eq!(connections.open(), 3);
        drop((second, proxy, late));
        assert_eq!(connections.open(), 0);
        assert!(connections.places().clients.is_empty());
    }

    #[tokio::test]
    async fn the_longest_idle_gives_way_and_a_trusted_proxy_last() {
        let connections = listener(4, 2);
        let proxy = idle(&connections, 9, true);
        let (busy, _request) = served(&connections, 1, false);
        let older = idle(&connections, 1, false);
        let newer = idle(&connections, 2, false);

        // One over its client's share is refused before any gives way.

        assert!(matches!(
            connections.admit(address(1), false, IDLE),
            Admission::ClientLimit
        ));
        assert_eq!(told(&older).await, None);

        let (_third, _in_use) = served(&connections, 3, false);
        assert_eq!(told(&older).await, Some(Told::Evicted));
        assert_eq!(connections.open(), 4);

        // The reserve is one, so the first is dropped when the second is
        // told to close, if it is not gone by then.

        let (_fourth, _in_use) = served(&connections, 4, false);
        assert_eq!(told(&newer).await, Some(Told::Evicted));
        assert_eq!(told(&older).await, Some(Told::Dropped));
        drop((older, newer));
        assert!(connections.places().closing.is_empty());

        let (_fifth, _in_use) = served(&connections, 5, false);
        assert_eq!(told(&proxy).await, Some(Told::Evicted));
        assert_eq!(told(&busy).await, None);
        assert!(matches!(
            connections.admit(address(6), false, IDLE),
            Admission::Overloaded
        ));
        assert_eq!(connections.open(), 4);
        assert_eq!(connections.evicted.load(Ordering::Relaxed), 3);
    }

    /// A request that arrived as the connection's place was given away is
    /// finished, also when that leaves no room for another to close.
    #[tokio::test]
    async fn a_connection_that_is_closing_with_a_request_is_not_dropped() {
        let connections = listener(2, 0);
        let first = idle(&connections, 1, false);
        let second = idle(&connections, 2, false);
        let _third = idle(&connections, 3, false);
        assert_eq!(told(&first).await, Some(Told::Evicted));
        let request = first.activity().begin();
        assert!(matches!(
            connections.admit(address(4), false, IDLE),
            Admission::Overloaded
        ));
        assert_eq!(told(&first).await, None);
        drop(request);
        let _fourth = idle(&connections, 4, false);
        assert_eq!(told(&first).await, Some(Told::Dropped));
        assert_eq!(told(&second).await, Some(Told::Evicted));
    }

    #[test]
    fn a_silent_connection_has_two_seconds_to_begin() {
        let connections = listener(1, 0);
        let Admission::Accept(silent) = connections.admit(address(1), false, IDLE) else {
            panic!("the first is served");
        };
        let now = Instant::now();
        let mut places = connections.places();
        assert!(places.longest_idle(now).is_none());
        places.look_again = now;
        let found = places.longest_idle(now + LEAST_IDLE).expect("it is idle");
        assert_eq!(found.number, silent.held.number);
    }

    #[tokio::test]
    async fn idle_connections_close_sooner_as_the_limit_nears() {
        let seconds = Duration::from_secs;
        let left = |idle, open, max| shortened(idle, nearness(open, max));
        assert_eq!(left(seconds(20), 80, 100), seconds(20));
        assert_eq!(left(seconds(20), 90, 100), seconds(11));
        assert_eq!(left(seconds(20), 100, 100), seconds(2));
        assert_eq!(left(seconds(20), 120, 100), seconds(2));
        assert_eq!(left(seconds(1), 100, 100), seconds(1));
        assert_eq!(left(seconds(20), 1, 1), seconds(2));

        let connections = listener(10, 0);
        let mut guards: Vec<Guard> = (0..8).map(|_| idle(&connections, 1, false)).collect();
        let soon = Instant::now() + seconds(12);
        connections.relieve(soon);
        assert_eq!(told(&guards[0]).await, None, "8 of 10 is not near");

        guards.push(idle(&connections, 9, true));
        connections.relieve(soon);
        assert_eq!(told(&guards[0]).await, Some(Told::Idle));
        assert_eq!(told(&guards[8]).await, None, "a proxy closes its own");
    }

    #[test]
    fn the_log_hears_of_it_once_a_minute_and_when_it_is_over() {
        let mut log = Places::new().log;
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        assert_eq!(log.report(0, at(0)), None);
        assert_eq!(log.report(3, at(1)), Some(Report::Evicting(3)));
        assert_eq!(log.report(9, at(30)), None);
        assert_eq!(log.report(9, at(39)), None);
        assert_eq!(log.report(9, at(40)), Some(Report::Over));
        assert_eq!(log.report(12, at(50)), None);
        assert_eq!(log.report(12, at(61)), Some(Report::Evicting(3)));
        assert_eq!(log.report(20, at(121)), Some(Report::Evicting(8)));
        assert_eq!(log.report(20, at(131)), Some(Report::Over));
        assert_eq!(log.report(20, at(300)), None);
    }

    #[test]
    fn ipv6_clients_are_grouped_by_their_64() {
        let one: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let two: IpAddr = "2001:db8:1:2:bbbb::9".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        assert_eq!(client_key(one), client_key(two));
        assert_ne!(client_key(one), client_key(other));
    }

    #[test]
    fn the_overload_answer_declares_its_own_length() {
        let text = std::str::from_utf8(OVERLOADED).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(
            head.contains(&format!("Content-Length: {}", body.len())),
            "{head}"
        );
    }
}
