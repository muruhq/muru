//! Sections 4.18 and 7.6 (issue 1509): how many requests may wait for a
//! worker at once, and for how long while the workers are behind. A
//! request that would wait is refused when it would not be reached in
//! time, or when as many wait already as its worker group, its
//! application or the edge allows. One that finds a worker free never
//! comes here.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The most requests that may wait in the edge unless told otherwise.
pub const MAX_QUEUED_REQUESTS: usize = 2500;

/// The same for `muructl serve`, whose container has a limit on its
/// memory and leaves the edge as little as 128 MB of it, which 1,000
/// were measured to use up in an overload and 500 to fit in.
pub const MAX_QUEUED_REQUESTS_SERVED: usize = 500;

/// What refuses a request that would wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// The time it may wait, in which the workers would not reach it.
    Wait,
    /// Those of one worker group of a release.
    Group,
    /// Those of one application, in all its groups and releases.
    App,
    /// Every one in the edge.
    Edge,
}

impl Limit {
    /// Every limit, in the order they are tried: what is said of a
    /// request is the narrowest that refused it.
    pub const ALL: [Self; 4] = [Self::Wait, Self::Group, Self::App, Self::Edge];

    /// Those on how many requests wait.
    const ROOMS: [Self; 3] = [Self::Group, Self::App, Self::Edge];

    /// The limit as the metrics name it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Group => "group",
            Self::App => "app",
            Self::Edge => "edge",
        }
    }
}

/// The requests that wait under one limit.
#[derive(Debug, Default)]
pub struct Room {
    waiting: AtomicUsize,
    /// 0 for no limit.
    limit: AtomicUsize,
    /// For a worker group's room, the lines its requests wait in.
    lines: Mutex<BTreeMap<(String, &'static str), Arc<Line>>>,
}

impl Room {
    fn new(limit: usize) -> Self {
        Self {
            limit: AtomicUsize::new(limit),
            ..Self::default()
        }
    }

    /// The line of the requests that wait for the same slots: those of a
    /// mount that has its own, or of a side of the workers for every
    /// other mount, whose name is empty.
    fn line(&self, mount: &str, side: &'static str) -> Arc<Line> {
        let mut lines = self.lines.lock().expect("lines poisoned");
        Arc::clone(lines.entry((mount.to_owned(), side)).or_default())
    }

    /// How long a request may wait now, while the workers are behind; the
    /// longest where they are in more than one line.
    fn shortened(&self) -> Option<Duration> {
        let lines = self.lines.lock().expect("lines poisoned");
        lines.values().filter_map(|line| line.shortened()).max()
    }

    /// Allow as many from now on; 0 for no limit. Those that wait stay.
    pub fn set_limit(&self, limit: usize) {
        self.limit.store(limit, Ordering::Relaxed);
    }

    /// How many may wait; 0 for no limit.
    pub fn limit(&self) -> usize {
        self.limit.load(Ordering::Relaxed)
    }

    /// Take a place, whatever the limit when the request is `admitted`
    /// already.
    fn take(self: &Arc<Self>, admitted: bool) -> Option<Place> {
        let limit = self.limit();
        let mut waiting = self.waiting.load(Ordering::Relaxed);

        while admitted || limit == 0 || waiting < limit {
            match self.waiting.compare_exchange_weak(
                waiting,
                waiting + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(Place(Arc::clone(self))),
                Err(now) => waiting = now,
            }
        }

        None
    }
}

/// A request's place under one limit, given back when dropped.
#[derive(Debug)]
struct Place(Arc<Room>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How many requests a line has to have given a slot, and over how long,
/// before the rate they got them at is taken as known.
const MEASURED: (u32, Duration) = (32, Duration::from_millis(250));

/// How seldom the log says that a line's workers are behind.
const TOLD_INTERVAL: Duration = Duration::from_secs(60);

/// The requests of a worker group that wait for the same slots, and how
/// they fare.
///
/// The workers are behind when, for half as long as a request may wait,
/// none got a slot promptly, which is within a tenth of that time. A burst
/// ends before, and an overload does not. They stay behind until every
/// request has got a slot promptly for as long, or none waits. A single
/// one that does says little: when requests that took long take less for a
/// moment, a line that is kept short is soon passed.
///
/// While they are behind a request may wait a fifth of its time, and longer
/// where the requests themselves take long: never less than twice what one
/// holds its slot for. So the line stays short enough that those served are
/// served while someone still waits for them, and long enough to keep every
/// slot in use. This is the controlled delay of Nichols and Jacobson in the
/// form Facebook gave it for requests.
#[derive(Debug, Default)]
pub struct Line(Mutex<Spell>);

/// A line since it was last empty.
#[derive(Debug, Default)]
struct Spell {
    waiting: usize,
    /// When a request last got a slot promptly, or the line began.
    prompt: Option<Instant>,
    /// Since when every slot was given promptly, if the last one was.
    all_prompt: Option<Instant>,
    /// The workers are behind.
    behind: bool,
    /// The requests given a slot, and since when, in the stretch being
    /// measured and in the one before it.
    now: Option<(Instant, u32)>,
    before: Option<(Instant, u32)>,
    /// How long the last request to join may wait, when that is less
    /// than its queue timeout.
    shortened: Option<Duration>,
    /// When the log last said that the workers are behind, and whether it
    /// has still to say that they no longer are.
    told: Option<Instant>,
    untold: bool,
}

impl Spell {
    /// Slots given a second, once enough were to know.
    fn rate(&self, now: Instant) -> Option<f64> {
        let (since, before) = self.before?;
        let given = before + self.now.map_or(0, |(_, given)| given);
        let over = now.saturating_duration_since(since).as_secs_f64();
        Some(f64::from(given) / over.max(f64::EPSILON))
    }

    /// How long a request may wait when that is less than its `timeout`,
    /// for a line in front of this many slots.
    fn shorten(&mut self, now: Instant, timeout: Duration, slots: usize) -> Option<Duration> {
        self.behind |= now.saturating_duration_since(self.prompt?) >= timeout / 2;

        if !self.behind {
            return None;
        }

        let turn = Duration::try_from_secs_f64(slots as f64 / self.rate(now)?).ok()?;
        Some((timeout / 5).max(turn.saturating_mul(2))).filter(|wait| *wait < timeout)
    }

    /// The workers are not behind, or no longer.
    fn recover(&mut self) -> bool {
        self.behind = false;
        self.shortened = None;
        std::mem::take(&mut self.untold)
    }
}

/// What a line says of a request that would join it.
#[derive(Debug)]
struct Joined {
    /// Its turn; none when it would not be reached in the time it may
    /// wait.
    turn: Option<Turn>,
    /// How long it may, when that is less than its queue timeout.
    shortened: Option<Duration>,
    /// The log has yet to say so of the line.
    tell: bool,
}

/// A request's place in a line, given up when dropped.
#[derive(Debug)]
pub(crate) struct Turn {
    line: Arc<Line>,
    since: Instant,
    timeout: Duration,
}

impl Line {
    fn spell(&self) -> MutexGuard<'_, Spell> {
        self.0.lock().expect("line poisoned")
    }

    fn shortened(&self) -> Option<Duration> {
        self.spell().shortened
    }

    /// Join the line in front of this many slots, for at most `timeout`.
    /// A request that is `admitted` already, because it is sent again or
    /// waited for its group to start, is never refused and has the whole
    /// of it.
    fn join(
        self: &Arc<Self>,
        now: Instant,
        timeout: Duration,
        slots: usize,
        admitted: bool,
    ) -> Joined {
        let mut spell = self.spell();

        if spell.waiting == 0 {
            spell.prompt = Some(now);
            spell.all_prompt = None;
            spell.behind = false;
            spell.now = Some((now, 0));
            spell.before = None;
        }

        let mut shortened = None;
        let mut tell = false;

        if !admitted {
            shortened = spell.shorten(now, timeout, slots);
            spell.shortened = shortened;

            tell = shortened.is_some()
                && spell
                    .told
                    .is_none_or(|told| now.saturating_duration_since(told) >= TOLD_INTERVAL);

            if tell {
                spell.told = Some(now);
                spell.untold = true;
            }

            let reached = spell
                .rate(now)
                .map(|rate| spell.waiting as f64 / rate)
                .is_none_or(|wait| wait <= shortened.unwrap_or(timeout).as_secs_f64());

            if !reached {
                return Joined {
                    turn: None,
                    shortened,
                    tell,
                };
            }
        }

        spell.waiting += 1;

        Joined {
            turn: Some(Turn {
                line: Arc::clone(self),
                since: now,
                timeout,
            }),
            shortened,
            tell,
        }
    }
}

impl Turn {
    /// The request has its slot. Whether the log has to say that the
    /// workers are no longer behind.
    pub(crate) fn served(self, now: Instant) -> bool {
        let mut spell = self.line.spell();
        let waited = now.saturating_duration_since(self.since);

        if let Some((since, given)) = spell.now {
            let given = given + 1;
            let (enough, over) = MEASURED;

            if given >= enough && now.saturating_duration_since(since) >= over {
                spell.before = Some((since, given));
                spell.now = Some((now, 0));
            } else {
                spell.now = Some((since, given));
            }
        }

        let mut caught_up = spell.waiting == 1;

        if waited < self.timeout / 10 {
            spell.prompt = Some(now);
            let since = *spell.all_prompt.get_or_insert(now);
            caught_up |= !spell.behind || now.saturating_duration_since(since) >= self.timeout / 2;
        } else {
            spell.all_prompt = None;
        }

        caught_up && spell.recover()
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut spell = self.line.spell();
        spell.waiting -= 1;

        if spell.waiting == 0 {
            spell.shortened = None;
        }
    }
}

/// A waiting request's places under every limit over it, given back when
/// dropped.
#[derive(Debug)]
pub(crate) struct Places {
    _held: [Option<Place>; 3],
}

/// The limits over the requests of one worker group.
#[derive(Debug, Clone)]
pub struct Rooms {
    /// The group's, which has no limit for a pool that is not a named
    /// group's.
    group: Arc<Room>,
    /// Its application's, for one that is.
    app: Option<Arc<Room>>,
    edge: Arc<Room>,
    /// The application, release and group, for the log.
    names: [String; 3],
}

impl Default for Rooms {
    /// The edge's alone.
    fn default() -> Self {
        Self {
            group: Arc::default(),
            app: None,
            edge: edge(),
            names: Default::default(),
        }
    }
}

impl Rooms {
    /// Those of a worker group, which it has over every change of its
    /// routing.
    pub fn of(app: &str, release: &str, group: &str) -> Self {
        Self {
            group: REGISTRY.room([app, release, group]),
            app: Some(app_room(app)),
            edge: edge(),
            names: [app, release, group].map(str::to_owned),
        }
    }

    /// How long a request may wait now, while the group's workers are
    /// behind, when that is less than its queue timeout.
    pub fn shortened(&self) -> Option<Duration> {
        self.group.shortened()
    }

    /// Join the line for the slots of a mount that has its own, or of a
    /// side, for at most `timeout`: the request's turn in it, and how
    /// long it may wait when that is less. Nothing for one that would not
    /// be reached in time.
    pub(crate) fn join(
        &self,
        (mount, side): (&str, &'static str),
        slots: usize,
        timeout: Duration,
        admitted: bool,
    ) -> Option<(Turn, Option<Duration>)> {
        let line = self.group.line(mount, side);

        let joined = line.join(Instant::now(), timeout, slots, admitted);

        if let Some(wait) = joined.shortened.filter(|_| joined.tell) {
            let [app, release, group] = &self.names;
            tracing::warn!(
                app,
                release,
                group,
                mount,
                "the workers are behind: no request has had one within {:?} for the last {:?}, so a request that comes now may wait {:?} and not its whole queue timeout of {:?}, and is answered 503 at once when it would not be reached in that time",
                timeout / 10,
                timeout / 2,
                wait,
                timeout,
            );
        }

        joined.turn.map(|turn| (turn, joined.shortened))
    }

    /// The request has its slot.
    pub(crate) fn served(&self, turn: Turn) {
        if turn.served(Instant::now()) {
            let [app, release, group] = &self.names;
            tracing::info!(
                app,
                release,
                group,
                "the workers have caught up: a request may wait its whole queue timeout again"
            );
        }
    }

    /// Take the request's places, or say which limit has none left. One
    /// `admitted` before, which is sent again, is not refused.
    pub(crate) fn enter(&self, admitted: bool) -> Result<Places, Limit> {
        let mut held = [None, None, None];

        for (place, limit) in held.iter_mut().zip(Limit::ROOMS) {
            let room = match limit {
                Limit::Wait => None,
                Limit::Group => Some(&self.group),
                Limit::App => self.app.as_ref(),
                Limit::Edge => Some(&self.edge),
            };

            if let Some(room) = room {
                *place = Some(room.take(admitted).ok_or(limit)?);
            }
        }

        Ok(Places { _held: held })
    }
}

/// The rooms of the groups and the applications, by their names.
struct Registry(Mutex<BTreeMap<[String; 3], Arc<Room>>>);

static REGISTRY: Registry = Registry(Mutex::new(BTreeMap::new()));

static EDGE: LazyLock<Arc<Room>> = LazyLock::new(|| Arc::new(Room::new(MAX_QUEUED_REQUESTS)));

impl Registry {
    fn room(&self, names: [&str; 3]) -> Arc<Room> {
        let key = names.map(str::to_owned);
        let mut rooms = self.0.lock().expect("queue rooms poisoned");

        if let Some(room) = rooms.get(&key) {
            return Arc::clone(room);
        }

        // The rooms of releases that are gone go as others come.

        rooms.retain(|_, room| Arc::strong_count(room) > 1);
        Arc::clone(rooms.entry(key).or_default())
    }
}

/// The whole edge's room.
pub fn edge() -> Arc<Room> {
    Arc::clone(&EDGE)
}

/// The room of an application's requests together.
pub fn app_room(app: &str) -> Arc<Room> {
    REGISTRY.room([app, "", ""])
}

/// The room of a worker group of a release.
pub fn group_room(app: &str, release: &str, group: &str) -> Arc<Room> {
    REGISTRY.room([app, release, group])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rooms(group: usize, app: usize, edge: usize) -> Rooms {
        let room = |limit| Arc::new(Room::new(limit));

        Rooms {
            group: room(group),
            app: Some(room(app)),
            edge: room(edge),
            names: Default::default(),
        }
    }

    #[test]
    fn a_request_is_refused_by_the_narrowest_limit_that_is_reached() {
        let both = rooms(1, 1, 1);
        let held = both.enter(false).unwrap();
        assert_eq!(both.enter(false).unwrap_err(), Limit::Group);
        drop(held);

        let app = rooms(0, 2, 3);
        let _held = [app.enter(false).unwrap(), app.enter(false).unwrap()];
        assert_eq!(app.enter(false).unwrap_err(), Limit::App);

        let edge = rooms(0, 0, 1);
        let _held = edge.enter(false).unwrap();
        assert_eq!(edge.enter(false).unwrap_err(), Limit::Edge);
    }

    #[test]
    fn a_refused_request_and_one_that_is_done_leave_no_place_taken() {
        let rooms = rooms(5, 5, 1);
        let held = rooms.enter(false).unwrap();
        assert_eq!(rooms.enter(false).unwrap_err(), Limit::Edge);
        let group = &rooms.group;
        assert_eq!(group.waiting.load(Ordering::Relaxed), 1);
        drop(held);
        assert_eq!(group.waiting.load(Ordering::Relaxed), 0);
        assert!(rooms.enter(false).is_ok());
    }

    #[test]
    fn a_request_sent_again_waits_whatever_the_limit_and_is_counted() {
        let rooms = rooms(1, 0, 0);
        let first = rooms.enter(false).unwrap();
        let again = rooms.enter(true).unwrap();
        drop(first);
        assert_eq!(rooms.enter(false).unwrap_err(), Limit::Group);
        drop(again);
        assert!(rooms.enter(false).is_ok());
    }

    #[test]
    fn a_group_and_an_application_keep_their_rooms_over_a_change_of_routing() {
        let before = Rooms::of("rooms-app", "r1", "default");
        group_room("rooms-app", "r1", "default").set_limit(1);
        let _held = before.enter(false).unwrap();
        let after = Rooms::of("rooms-app", "r1", "default");
        assert_eq!(after.enter(false).unwrap_err(), Limit::Group);

        app_room("rooms-app").set_limit(1);
        let next = Rooms::of("rooms-app", "r2", "default");
        assert_eq!(next.enter(false).unwrap_err(), Limit::App);
    }

    const TIMEOUT: Duration = Duration::from_secs(5);

    /// A line whose workers give a slot to its oldest request `rate`
    /// times a second, with time as the test has it.
    struct Fed {
        line: Arc<Line>,
        waiting: std::collections::VecDeque<(Turn, Option<Duration>)>,
        slots: usize,
        rate: u32,
        start: Instant,
        passed: Duration,
        refused: usize,
        told: usize,
    }

    impl Fed {
        fn new(slots: usize, rate: u32) -> Self {
            Self {
                line: Arc::default(),
                waiting: Default::default(),
                slots,
                rate,
                start: Instant::now(),
                passed: Duration::ZERO,
                refused: 0,
                told: 0,
            }
        }

        fn now(&self) -> Instant {
            self.start + self.passed
        }

        fn come(&mut self, requests: usize) {
            for _ in 0..requests {
                let joined = self.line.join(self.now(), TIMEOUT, self.slots, false);
                self.told += usize::from(joined.tell);

                match joined.turn {
                    Some(turn) => self.waiting.push_back((turn, joined.shortened)),
                    None => self.refused += 1,
                }
            }
        }

        /// Let this many seconds pass, with `arrivals` requests for every
        /// two that are given a slot. The longest wait of one that was.
        fn pass(&mut self, seconds: u32, arrivals: usize) -> Duration {
            let mut longest = Duration::ZERO;

            for step in 0..seconds * self.rate {
                self.passed += Duration::from_secs(1) / self.rate;
                let now = self.now();

                if step % 2 == 0 {
                    self.come(arrivals);
                }

                // Those whose time is over are gone from the front.

                while let Some((turn, shortened)) = self.waiting.front()
                    && now - turn.since > shortened.unwrap_or(TIMEOUT)
                {
                    self.waiting.pop_front();
                }

                if let Some((turn, _)) = self.waiting.pop_front() {
                    longest = longest.max(now - turn.since);
                    turn.served(now);
                }
            }

            longest
        }
    }

    #[test]
    fn a_burst_that_the_workers_get_through_in_time_is_served_whole() {
        let mut line = Fed::new(16, 700);
        line.come(2500);
        line.pass(2, 0);
        assert_eq!((line.refused, line.told), (0, 0));

        // The workers reach the last of them after 3.5 seconds.

        let longest = line.pass(2, 0);
        assert!(longest > Duration::from_secs(3), "{longest:?}");
        assert!(line.waiting.is_empty());
        assert_eq!(line.line.shortened(), None);
    }

    #[test]
    fn a_request_that_would_not_be_reached_in_time_is_refused_at_once() {
        // Nothing is known of the rate as the burst comes, so all of it
        // waits. Once it is, the line is five seconds long and one more
        // is not let in.

        let mut line = Fed::new(16, 700);
        line.come(4500);
        assert_eq!(line.refused, 0);
        line.pass(1, 0);
        line.come(1);
        assert_eq!(line.refused, 1);
        line.pass(2, 0);
        let refused = line.refused;
        line.waiting.truncate(100);
        line.come(1);
        assert_eq!(line.refused, refused);
    }

    #[test]
    fn a_lasting_overload_shortens_the_wait_until_the_workers_catch_up() {
        // Three requests come for every two that are served. The waits
        // pass half a second after one, and the workers are behind after
        // two and a half more.

        let mut line = Fed::new(16, 700);
        line.come(1);
        line.pass(3, 3);
        assert_eq!((line.refused, line.told), (0, 0));
        line.pass(5, 3);
        assert_eq!(line.line.shortened(), Some(Duration::from_secs(1)));
        assert_eq!(line.told, 1, "the log says so once");
        assert!(line.refused > 0);

        // From then on no one waits for much more than a second, and
        // there is always a request for a slot that frees.

        let longest = line.pass(5, 3);
        assert!(longest < Duration::from_millis(1100), "{longest:?}");
        assert!(longest > Duration::from_millis(900), "{longest:?}");
        assert!(line.waiting.len() > 600, "{}", line.waiting.len());

        // With fewer requests than are served, the line goes.

        line.pass(3, 1);
        assert_eq!(line.line.shortened(), None);
        let refused = line.refused;
        line.pass(3, 1);
        assert_eq!(line.refused, refused);
    }

    #[test]
    fn the_wait_stays_short_through_an_overload_whose_requests_take_more_and_less() {
        // 160 requests a second come to workers that serve 80 of them and
        // 20 by turns. When they are quick again the line, which was kept
        // short for the slow ones, is passed in a moment, and that is not
        // the end of the overload. Those let in before the workers were
        // behind have their whole wait, and are gone after ten seconds.

        let mut line = Fed::new(4, 80);
        line.pass(10, 4);

        for _ in 0..8 {
            line.rate = 20;
            line.pass(2, 16);
            line.rate = 80;
            let longest = line.pass(2, 4);
            assert!(longest < Duration::from_millis(1100), "{longest:?}");
            assert!(line.line.shortened().is_some());
        }

        assert_eq!(line.told, 1);
    }

    #[test]
    fn the_wait_is_whole_again_once_every_request_is_served_promptly_for_a_while() {
        // As many come as are served from now on, behind what is left of
        // the line, a wait of 0.3 seconds, which never empties.

        let mut line = Fed::new(16, 700);
        line.pass(10, 3);
        line.waiting.truncate(210);
        line.pass(2, 2);
        assert!(line.line.shortened().is_some());
        line.pass(1, 2);
        assert_eq!(line.line.shortened(), None);
        assert!(line.waiting.len() > 200, "{}", line.waiting.len());
        let refused = line.refused;
        line.pass(3, 2);
        assert_eq!(line.refused, refused);
    }

    #[test]
    fn a_wait_is_not_cut_below_twice_what_a_request_takes() {
        // Four slots and four requests a second: each takes a second.

        let mut line = Fed::new(4, 4);
        line.come(16);

        for _ in 0..40 {
            line.pass(1, 2);
            line.come(16 - line.waiting.len());
        }

        assert_eq!(line.line.shortened(), Some(Duration::from_secs(2)));

        // One slot and requests of two and a half seconds: the wait stays
        // what it is.

        let mut spell = Spell {
            prompt: Some(line.start),
            before: Some((line.start, 32)),
            ..Spell::default()
        };
        let after = |seconds| line.start + Duration::from_secs(seconds);
        assert_eq!(spell.shorten(after(80), TIMEOUT, 1), None);
        assert!(spell.shorten(after(40), TIMEOUT, 1).is_some());
    }

    #[test]
    fn steady_waits_shorter_than_a_tenth_of_the_timeout_change_nothing() {
        // As many come as are served, behind a line of 0.4 seconds that
        // never empties.

        let mut line = Fed::new(16, 700);
        line.come(280);
        line.pass(20, 2);
        assert!(line.waiting.len() > 200);
        assert_eq!((line.refused, line.told), (0, 0));
        assert_eq!(line.line.shortened(), None);
    }

    #[test]
    fn a_request_let_in_before_has_its_whole_wait() {
        let mut line = Fed::new(16, 700);
        line.come(1);
        line.pass(8, 3);
        let now = line.now();
        let joined = line.line.join(now, TIMEOUT, 16, true);
        assert!(joined.turn.is_some());
        assert_eq!(joined.shortened, None);
        assert!(line.line.shortened().is_some());
    }

    #[test]
    fn the_requests_for_other_slots_are_in_a_line_of_their_own() {
        let room = Room::default();
        let threads = room.line("", "threads");
        assert!(Arc::ptr_eq(&threads, &room.line("", "threads")));
        assert!(!Arc::ptr_eq(&threads, &room.line("", "loop")));
        assert!(!Arc::ptr_eq(&threads, &room.line("reports", "threads")));
    }
}
