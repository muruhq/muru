//! When the edge is told how far a request has got (design specification
//! section 5.5, issue 1451): the schedule of one request's PROGRESS
//! frames, apart from the table of requests that is gone over for it.

use std::time::Duration;

use muru_proto::worker::v1::progress::Stage;

/// How long the worker has had a request with no response head before the
/// edge is first told of it. Most are answered by then and cost no frame.
pub const FIRST: Duration = Duration::from_millis(200);

/// The least time between two looks over the requests in flight, and how
/// soon one that has been told of and is still held up before its
/// application starts is looked at again.
pub const SPACING: Duration = Duration::from_millis(25);

/// When a request on an application thread is first told of again though
/// neither its stage nor its thread has changed: its CPU time has.
const REPEAT: Duration = Duration::from_millis(500);

/// And from here on, how often.
const REPEATS: Duration = Duration::from_secs(1);

/// Where a request is: its stage, and the application thread it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// How far it has got.
    pub stage: Stage,
    /// The thread's index among the worker's; none when it is on none.
    pub thread: Option<u32>,
}

/// What the edge has been told of one request.
#[derive(Debug, Clone, Copy)]
pub struct Told {
    place: Option<Place>,
    /// The age at which one on a thread is told of again.
    repeat: Duration,
}

impl Default for Told {
    fn default() -> Self {
        Self {
            place: None,
            repeat: REPEAT,
        }
    }
}

impl Told {
    /// In how long there may be something to say of a request of this
    /// `age`, at this `place`, whose response head has or has not been
    /// produced: zero for now, and none when only a change of its place
    /// would make it so, which a look made for another finds as well.
    pub fn due(&self, age: Duration, place: Place, head: bool) -> Option<Duration> {
        let repeat = place.thread.map(|_| self.repeat.saturating_sub(age));

        if head {
            return repeat;
        }

        match self.place {
            None => Some(FIRST.saturating_sub(age)),
            Some(told) if told != place => Some(Duration::ZERO),
            Some(_) if place.stage == Stage::Handler => repeat,
            Some(_) => Some(repeat.map_or(SPACING, |repeat| repeat.min(SPACING))),
        }
    }

    /// The edge was told of the request at this `age` and `place`.
    pub fn told(&mut self, age: Duration, place: Place) {
        self.place = Some(place);

        while self.repeat <= age {
            self.repeat = if self.repeat < REPEATS {
                REPEATS
            } else {
                Duration::from_secs(age.as_secs()) + REPEATS
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn at(stage: Stage, thread: Option<u32>) -> Place {
        Place { stage, thread }
    }

    /// The ages at which a request is told of, looked at every 25 ms until
    /// `until`, whose place at each age is what `place` says and whose
    /// head comes at `head`.
    fn ages(until: u64, head: Option<u64>, place: impl Fn(u64) -> Place) -> Vec<u64> {
        let mut told = Told::default();
        let mut ages = Vec::new();

        for age in (0..=until).step_by(25) {
            let now = place(age);
            let headed = head.is_some_and(|head| age >= head);

            if told.due(ms(age), now, headed) == Some(Duration::ZERO) {
                told.told(ms(age), now);
                ages.push(age);
            }
        }

        ages
    }

    #[test]
    fn a_request_on_a_thread_is_told_of_again_as_it_goes_on() {
        let on = |_| at(Stage::Handler, Some(0));
        assert_eq!(ages(3100, None, on), [200, 500, 1000, 2000, 3000]);

        // The head ends nothing for it: it can be stuck in its body. One
        // whose head came at once is told of from the first repeat on.

        assert_eq!(ages(2100, Some(300), on), [200, 500, 1000, 2000]);
        assert_eq!(ages(1100, Some(25), on), [500, 1000]);
    }

    #[test]
    fn a_request_on_the_event_loop_is_told_of_as_it_changes_until_its_head() {
        let on = |age| {
            if age < 900 {
                at(Stage::Loop, None)
            } else {
                at(Stage::Handler, None)
            }
        };
        assert_eq!(ages(5000, None, on), [200, 900]);
        assert_eq!(ages(5000, Some(400), on), [200]);
        assert_eq!(ages(5000, Some(100), on), [0; 0]);
    }

    #[test]
    fn a_stage_that_passed_between_two_looks_is_not_told_of() {
        // Held at the GIL until 310, prepared at once.

        let on = |age| match age {
            0..110 => at(Stage::Pickup, None),
            110..310 => at(Stage::Gil, Some(1)),
            _ => at(Stage::Handler, Some(1)),
        };
        assert_eq!(ages(600, None, on), [200, 325, 500]);

        // Handed to the event loop, and run there.

        let handed = |age| match age {
            0..700 => at(Stage::Handler, Some(1)),
            700..800 => at(Stage::Loop, None),
            _ => at(Stage::Handler, None),
        };
        assert_eq!(ages(4000, None, handed), [200, 500, 700, 800]);
    }

    #[test]
    fn the_next_look_is_no_sooner_than_there_is_a_reason_for() {
        let mut told = Told::default();
        let held = at(Stage::Loop, None);
        assert_eq!(told.due(ms(50), held, false), Some(ms(150)));
        assert_eq!(told.due(ms(50), held, true), None);
        told.told(ms(210), held);
        assert_eq!(told.due(ms(220), held, false), Some(SPACING));

        // One whose application has started is on its way.

        let running = at(Stage::Handler, None);
        told.told(ms(300), running);
        assert_eq!(told.due(ms(310), running, false), None);

        // A look that came late does not make up for those it missed.

        let on = at(Stage::Handler, Some(0));
        told.told(ms(3700), on);
        assert_eq!(told.due(ms(3700), on, false), Some(ms(300)));
    }
}
