//! A release's log relay (design specification section 11.3, ADR 0059):
//! the process, run as `muructl relay run`, that reads the output of a
//! host and its workers and writes it to the release log, or under
//! `muructl run` and `muructl serve` to muructl's pipe.
//!
//! The host keeps the read end of every worker's pipes and never reads
//! them. It listens on `output.sock` in its run directory and sends a
//! relay that connects every read end it holds, one per message with
//! SCM_RIGHTS, and each new worker's as it forks; the relay says on the
//! same connection when it has read a pipe to its end, so the host can
//! close its copy. The host's own standard output and error are one more
//! pipe, whose read end the first relay inherits.
//!
//! Reading runs on a current-thread runtime, a task a pipe. Each line is
//! stamped with the time it was read and tagged with its worker and
//! stream, and goes into its worker's queue, bounded in bytes. A writer
//! thread drains the queues in turn into writes of up to 64 KiB, so a
//! destination that stalls holds up that thread alone: under
//! `drop_oldest` a full queue drops its oldest lines, and the writer
//! later says how many where they were; under `block` the relay stops
//! reading a worker whose queue is full. The relay reports its counts
//! and stalls on `relay.sock`, a control socket of its own.
//!
//! A client of that socket may also ask the relay to flush (issue 838):
//! the relay asks the host on `output.sock`, which answers once it has
//! sent every pipe it holds, so the relay has taken them all; it then
//! reads each pipe until it would block, waits for the writer to write
//! everything queued before the request, and answers. muructl asks
//! before it says it has switched to a new release, so that what the
//! release's workers wrote before they were ready comes first.
//!
//! In its second mode (issue 492) the relay is the parent of the one
//! process whose output it carries, a managed server's instance: it
//! starts the process with pipes for its standard output and error, is
//! the only holder of their read ends, passes the stop signal on when
//! sent SIGTERM and kills the process's group on SIGUSR2, and writes
//! the process's pid, start time and exit status to a record of its own,
//! for a daemon that adopts it. It exits once the process has ended and
//! its pipes have.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read as _, Write as _};
use std::os::fd::{AsFd as _, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context as _;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};

/// The socket a host listens on for its relay, in its run directory.
pub const OUTPUT_SOCKET: &str = "output.sock";

/// The relay's control socket, beside the host's.
pub const CONTROL_SOCKET: &str = "relay.sock";

/// The record of a release's relay, beside the host's, for adoption.
pub const RECORD: &str = "relay.toml";

/// The descriptor a relay or a host is given the read end of the host's
/// own output pipe on.
pub const HOST_OUTPUT_FD: RawFd = 3;

/// A queue's bound when nothing sets one: 1 MiB.
pub const DEFAULT_QUEUE: usize = 1024 * 1024;

/// The smallest queue that is accepted, so a single long line fits.
pub const MIN_QUEUE: usize = 64 * 1024;

/// The longest line kept whole; a longer one is cut here, with a marker.
pub const MAX_LINE: usize = 64 * 1024;

/// The most one write to the destination gathers.
const BATCH: usize = 64 * 1024;

/// How much of one queue the writer takes on its turn before moving on
/// to the next, unless one entry is larger.
const QUANTUM: usize = 16 * 1024;

/// How much is read from a pipe at once.
const READ_SIZE: usize = 64 * 1024;

/// The most reads of one pipe a flush makes: enough for everything the
/// largest pipe Linux gives by default holds, so a worker that never
/// stops writing cannot keep a flush reading.
const FLUSH_READS: usize = 16;

/// How long, once the host has gone, the relay keeps reading pipes that
/// have not reached their end (a process a worker left behind may hold
/// one open).
const DRAIN_AFTER_HOST: Duration = Duration::from_secs(5);

/// How long SIGTERM gives the writer to write what the relay holds.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// How long a relay that has not inherited the host's stream tries to
/// reach a host that is not listening before it gives up.
const CONNECT_GIVE_UP: Duration = Duration::from_secs(10);

/// The longest wait between tries to reach a host that is not listening
/// yet: a worker's first lines wait in its pipe until the relay connects.
const CONNECT_RETRY_MAX: Duration = Duration::from_millis(25);

/// What a full queue does (`[logs] on_overflow`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    /// Drop the queue's oldest lines to make room.
    #[default]
    DropOldest,
    /// Stop reading the worker's pipes until the queue has room.
    Block,
}

impl Overflow {
    /// The setting's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DropOldest => "drop_oldest",
            Self::Block => "block",
        }
    }

    /// Parse the setting's spelling.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "drop_oldest" => Ok(Self::DropOldest),
            "block" => Ok(Self::Block),
            other => Err(format!(
                "on_overflow = {other:?} is not drop_oldest or block"
            )),
        }
    }
}

/// What a relay that is a process's parent starts, and how it tags and
/// stops it.
#[derive(Debug, Clone)]
pub struct Exec {
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// The file the relay records the process in, for the daemon.
    pub record: PathBuf,
    /// What each line of the process's standard error starts with, after
    /// the time: `muru.instance[0]: `.
    pub tag: String,
    /// What each line of its standard output starts with.
    pub stdout_tag: String,
    /// What the relay's own lines call the process: `instance 0`.
    pub name: String,
    /// The signal that SIGTERM to the relay sends the process.
    pub stop_signal: i32,
    /// Whether that signal goes to the process's whole group, rather than
    /// to the process alone.
    pub stop_group: bool,
}

/// What a relay that is a process's parent records of it: written once
/// the process has started, or could not be, and again when it ends.
/// Pids and start times together name processes, as the kernel's start
/// time tells a reused pid apart.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProcessRecord {
    /// The relay's pid.
    pub relay_pid: u32,
    /// The relay's start time, as `host::start_time` gives it.
    #[serde(default)]
    pub relay_start_time: u64,
    /// The process's pid; 0 when it could not be started.
    #[serde(default)]
    pub pid: u32,
    /// The process's start time.
    #[serde(default)]
    pub start_time: u64,
    /// When the process started, Unix milliseconds.
    #[serde(default)]
    pub started_unix_ms: u64,
    /// The wait status the process ended with, as waitpid gives it; none
    /// while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<i32>,
    /// When the process ended, Unix milliseconds; 0 while it runs.
    #[serde(default)]
    pub ended_unix_ms: u64,
    /// Why the process could not be started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ProcessRecord {
    /// The record at `path`, when there is one that can be read.
    pub fn read(path: &Path) -> Option<Self> {
        toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// Write the record, whole or not at all: a reader never sees half.
    fn write(&self, path: &Path) {
        let written = toml::to_string(self)
            .map_err(std::io::Error::other)
            .and_then(|text| muru_common::files::write_whole(path, text));

        if let Err(error) = written {
            eprintln!(
                "muru.relay[{}]: could not record the process in {}: {error}",
                std::process::id(),
                path.display()
            );
        }
    }
}

/// What a relay is started with.
#[derive(Debug, Clone)]
pub struct RelayArgs {
    /// The host's output socket, to connect to; none when the host serves
    /// in its own process (`--single`) and has only its own output.
    pub connect: Option<PathBuf>,
    /// The control socket to serve.
    pub control: PathBuf,
    /// The read end of the host's own output, when inherited.
    pub host_output_fd: Option<RawFd>,
    /// The release log to write, opened again by name on SIGUSR1; none
    /// writes to standard error.
    pub log_file: Option<PathBuf>,
    /// A second file every line is written to as well, opened again with
    /// the first: a command run's own output file.
    pub also_log_file: Option<PathBuf>,
    /// Each queue's bound in bytes.
    pub queue: usize,
    /// What a full queue does.
    pub overflow: Overflow,
    /// The release, as app@release, which the process title names.
    pub release: Option<String>,
    /// The process to start and be the parent of, in place of a host to
    /// connect to.
    pub exec: Option<Exec>,
}

/// Where a line came from, which is also its queue. The relay's own
/// lines sort first, then the host's, then the workers' by name: a
/// worker's index within its group, after the group's name and a slash
/// outside the default group, as the host offers it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Source {
    Relay,
    Host,
    Worker(Arc<str>),
    /// The process a relay is the parent of, by what its lines call it.
    Child(Arc<str>),
}

impl Source {
    /// The words a gap line uses for what was dropped.
    fn whose(&self) -> String {
        match self {
            Self::Relay => "the relay's own output".to_owned(),
            Self::Host => "the host's output".to_owned(),
            Self::Worker(index) => format!("worker {index}'s output"),
            Self::Child(name) => format!("{name}'s output"),
        }
    }

    /// The words an event uses for whom the relay holds back.
    fn who(&self) -> String {
        match self {
            Self::Worker(index) => format!("worker {index}"),
            Self::Child(name) => name.to_string(),
            Self::Relay | Self::Host => "the host".to_owned(),
        }
    }
}

/// One item of a queue.
enum Entry {
    /// Stamped, tagged lines, each ending in a newline.
    Text { bytes: Vec<u8>, lines: u64 },
    /// Lines dropped from here.
    Gap(u64),
}

/// One source's queue.
#[derive(Default)]
struct Queue {
    entries: VecDeque<Entry>,
    bytes: usize,
    room: Arc<Notify>,
    /// The position of the entry at the front, counting from the first
    /// ever queued: every entry taken or dropped moves it on, and a gap
    /// put in front stands at the position of the last line it replaced.
    head: u64,
    /// The position the next entry queued gets.
    next: u64,
}

/// A flush waiting for the writer: answered once every queue's front has
/// passed the position it had reached when the flush asked, and the
/// write that took the last of those entries has finished.
struct Barrier {
    targets: Vec<(Source, u64)>,
    answer: oneshot::Sender<()>,
}

/// What kind of stall is in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StallKind {
    Dropping,
    Holding,
    Failing,
}

/// A stall in progress: from the first line dropped or held back, or the
/// first write that failed, until every queue is empty again.
struct Stall {
    since: Instant,
    dropped_before: u64,
}

/// What the relay reports on its control socket whenever it changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Status {
    /// Lines dropped since this relay started, for a full queue or a
    /// failed write.
    pub dropped: u64,
    /// Lines waiting in the queues.
    pub queued_lines: u64,
    /// Bytes waiting in the queues.
    pub queued_bytes: u64,
    /// Pipes being read.
    pub pipes: u64,
    /// `dropping`, `holding` or `failing` while a stall lasts, else none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<String>,
}

/// An event the relay reports on its control socket.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Event {
    /// The event's kind: `output.dropping`, `output.held`,
    /// `output.failing` or `output.caught_up`.
    pub kind: String,
    /// `warning` or `info`.
    pub level: String,
    /// What happened, in words.
    pub message: String,
}

/// A line on the relay's control socket.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Report {
    /// The relay's counts.
    Status(Status),
    /// A stall began or ended.
    Event(Event),
    /// The release log was opened again by name, as SIGUSR1 asked: what
    /// the relay takes from here on goes to the file now at its path.
    Reopened,
    /// The answer to a flush this client asked for: what the relay's
    /// pipes held when it asked, and what it had queued, is written.
    Flushed,
    /// Issue 922: the process the relay runs as its parent has ended and
    /// been reaped, with its wait status. It comes as soon as the relay
    /// reaps it, before the relay has read the process's pipes to their
    /// end and exited, and to a client that connects later at once.
    Ended {
        /// The wait status, as waitpid gives it.
        status: i32,
    },
}

/// A line a client sends on the relay's control socket.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Have the host offer every pipe it holds, read each pipe until it
    /// would block, write what is queued, and answer with `Flushed`.
    Flush,
}

/// How a flush is answered as it passes from one part of the relay to
/// the next; dropping it answers too, as there is nothing more to do.
type FlushAnswer = oneshot::Sender<()>;

/// The state the readers and the writer share.
struct State {
    queues: BTreeMap<Source, Queue>,
    /// The source served last, so the next turn starts after it.
    cursor: Option<Source>,
    limit: usize,
    overflow: Overflow,
    dropped: u64,
    queued_lines: u64,
    queued_bytes: usize,
    pipes: u64,
    stall: Option<(StallKind, Stall)>,
    /// No more lines will come: the writer writes what is left and ends.
    finished: bool,
    /// The writer has taken a batch it has not finished writing.
    writing: bool,
    /// Flushes waiting for the writer.
    barriers: Vec<Barrier>,
}

/// The readers' and the writer's meeting point.
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    reopen: AtomicBool,
    /// How many times the writer has acted on SIGUSR1, for the control
    /// socket to report each one.
    reopens: watch::Sender<u64>,
    status: watch::Sender<Status>,
    events: broadcast::Sender<Event>,
    /// The wait status of the process the relay runs, once it has reaped
    /// it, for the control socket to report (issue 922).
    ended: watch::Sender<Option<i32>>,
    tag: String,
}

impl Shared {
    fn new(queue: usize, overflow: Overflow) -> Self {
        Self {
            state: Mutex::new(State {
                queues: BTreeMap::new(),
                cursor: None,
                limit: queue.max(MIN_QUEUE),
                overflow,
                dropped: 0,
                queued_lines: 0,
                queued_bytes: 0,
                pipes: 0,
                stall: None,
                finished: false,
                writing: false,
                barriers: Vec::new(),
            }),
            ready: Condvar::new(),
            reopen: AtomicBool::new(false),
            reopens: watch::channel(0).0,
            status: watch::channel(Status::default()).0,
            events: broadcast::channel(16).0,
            ended: watch::channel(None).0,
            tag: format!("muru.relay[{}]: ", std::process::id()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The notifier a reader of `source` waits on for room.
    fn room(&self, source: &Source) -> Arc<Notify> {
        Arc::clone(&self.lock().queues.entry(source.clone()).or_default().room)
    }

    /// Whether `source`'s queue has room for more, under `block`; a
    /// queue that has none starts a stall when none is in progress.
    fn has_room(&self, source: &Source) -> bool {
        let mut state = self.lock();

        if state.overflow != Overflow::Block {
            return true;
        }

        let limit = state.limit;
        let full = state
            .queues
            .get(source)
            .is_some_and(|queue| queue.bytes >= limit);

        if full && state.stall.is_none() {
            let dropped = state.dropped;
            state.stall = Some((
                StallKind::Holding,
                Stall {
                    since: Instant::now(),
                    dropped_before: dropped,
                },
            ));
            drop(state);

            self.event(
                "output.held",
                "warning",
                format!(
                    "{} is held on its output: the log is not keeping up",
                    source.who()
                ),
            );
            self.publish();
        }

        !full
    }

    /// Queue an entry of `lines` lines for `source`, dropping the queue's
    /// oldest under `drop_oldest` to make room.
    fn push(&self, source: Source, bytes: Vec<u8>, lines: u64) {
        let mut state = self.lock();
        let limit = state.limit;
        let overflow = state.overflow;
        let size = bytes.len();
        let queue = state.queues.entry(source.clone()).or_default();
        let mut dropped = 0u64;
        let mut carried = 0u64;
        let mut freed = 0usize;

        if overflow == Overflow::DropOldest {
            while queue.bytes + size > limit {
                match queue.entries.pop_front() {
                    Some(Entry::Text { bytes, lines }) => {
                        queue.bytes -= bytes.len();
                        freed += bytes.len();
                        dropped += lines;
                    }
                    Some(Entry::Gap(count)) => carried += count,
                    None => break,
                }

                queue.head += 1;
            }

            // The gap stands where the dropped lines were, ahead of what
            // is left, merged with a gap already there.

            if dropped + carried > 0 {
                queue.entries.push_front(Entry::Gap(dropped + carried));
                queue.head -= 1;
            }
        }

        queue.bytes += size;
        queue.entries.push_back(Entry::Text { bytes, lines });
        queue.next += 1;

        state.queued_bytes = state.queued_bytes + size - freed;
        state.queued_lines = (state.queued_lines + lines).saturating_sub(dropped);
        state.dropped += dropped;

        let started = dropped > 0 && state.stall.is_none();

        if started {
            let before = state.dropped - dropped;
            state.stall = Some((
                StallKind::Dropping,
                Stall {
                    since: Instant::now(),
                    dropped_before: before,
                },
            ));
        }

        drop(state);
        self.ready.notify_one();

        if started {
            self.event(
                "output.dropping",
                "warning",
                format!(
                    "the oldest lines of {} are being dropped: the log is not keeping up",
                    source.whose()
                ),
            );
        }

        if dropped > 0 || started {
            self.publish();
        }
    }

    /// Queue one of the relay's own lines.
    fn note(&self, message: &str) {
        let line = format!(
            "{} {}{message}\n",
            muru_common::log::full(SystemTime::now()),
            self.tag
        );
        self.push(Source::Relay, line.into_bytes(), 1);
    }

    /// Take up to `BATCH` bytes from the queues, a turn of each in order,
    /// waiting while there is nothing; none once the relay has finished
    /// and every queue is empty. Gaps become lines saying what was
    /// dropped. Gives the batch and how many lines it holds.
    fn take(&self) -> Option<(Vec<u8>, u64)> {
        let mut state = self.lock();

        while state.queued_bytes == 0 && !gaps_waiting(&state) {
            if state.finished {
                return None;
            }

            if self.reopen.load(Ordering::Relaxed) {
                return Some((Vec::new(), 0));
            }

            state = self
                .ready
                .wait_timeout(state, Duration::from_millis(500))
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }

        let mut batch = Vec::with_capacity(BATCH);
        let mut lines = 0u64;
        let mut queued = 0u64;
        let mut freed = 0usize;
        let mut served = Vec::new();
        let tag = self.tag.clone();

        // Turns go round the sources, starting after the one served last,
        // until the batch is full or every queue is empty.

        while batch.len() < BATCH {
            let order: Vec<Source> = turn_order(&state);

            if order.is_empty() {
                break;
            }

            let mut progress = false;

            for source in order {
                let Some(queue) = state.queues.get_mut(&source) else {
                    continue;
                };
                let mut taken = 0usize;

                while let Some(entry) = queue.entries.front() {
                    let size = match entry {
                        Entry::Text { bytes, .. } => bytes.len(),
                        Entry::Gap(_) => 0,
                    };

                    if (taken > 0 && taken + size > QUANTUM)
                        || (!batch.is_empty() && batch.len() + size > BATCH)
                    {
                        break;
                    }

                    let popped = queue.entries.pop_front();

                    if popped.is_some() {
                        queue.head += 1;
                    }

                    match popped {
                        Some(Entry::Text {
                            bytes,
                            lines: count,
                        }) => {
                            queue.bytes -= bytes.len();
                            freed += bytes.len();
                            taken += bytes.len();
                            lines += count;
                            queued += count;
                            batch.extend_from_slice(&bytes);
                        }
                        Some(Entry::Gap(count)) => {
                            let line = format!(
                                "{} {tag}dropped {count} line{} of {} here: the log was not \
                                 keeping up\n",
                                muru_common::log::full(SystemTime::now()),
                                if count == 1 { "" } else { "s" },
                                source.whose()
                            );
                            taken += line.len();
                            lines += 1;
                            batch.extend_from_slice(line.as_bytes());
                        }
                        None => break,
                    }
                }

                if taken > 0 {
                    served.push(Arc::clone(&queue.room));
                    state.cursor = Some(source);
                    progress = true;
                }

                if batch.len() >= BATCH {
                    break;
                }
            }

            // Whatever is next is too big for what is left of this write.

            if !progress {
                break;
            }
        }

        state.queued_bytes -= freed;
        state.queued_lines = state.queued_lines.saturating_sub(queued);
        state.writing = !batch.is_empty();
        drop(state);

        // A reader held back under `block` may read again.

        for room in served {
            room.notify_one();
        }

        Some((batch, lines))
    }

    /// Count lines a failed write lost, starting a stall if none is in
    /// progress.
    fn lost(&self, lines: u64, why: &str) {
        let mut state = self.lock();
        state.dropped += lines;
        let started = state.stall.is_none();

        if started {
            let before = state.dropped - lines;
            state.stall = Some((
                StallKind::Failing,
                Stall {
                    since: Instant::now(),
                    dropped_before: before,
                },
            ));
        }

        drop(state);

        if started {
            self.event(
                "output.failing",
                "warning",
                format!("the release's output cannot be written: {why}"),
            );
        }

        self.publish();
    }

    /// After a write that succeeded: a stall ends once every queue is
    /// empty, with an event saying how long it lasted and what it cost.
    fn wrote(&self) {
        let mut state = self.lock();

        if state.queued_bytes > 0 || gaps_waiting(&state) {
            return;
        }

        let Some((kind, stall)) = state.stall.take() else {
            return;
        };

        let dropped = state.dropped - stall.dropped_before;
        drop(state);

        let seconds = stall.since.elapsed().as_secs_f64();

        let what = match (kind, dropped) {
            (StallKind::Holding, 0) => "no lines were dropped".to_owned(),
            (_, 1) => "1 line was dropped".to_owned(),
            (_, count) => format!("{count} lines were dropped"),
        };

        self.event(
            "output.caught_up",
            "info",
            format!("the log caught up after {seconds:.1} s; {what}"),
        );
        self.publish();
    }

    /// Answered once the writer has written every entry queued before
    /// now, or at once when nothing is queued or being written.
    fn written_up_to_now(&self) -> oneshot::Receiver<()> {
        let (answer, answered) = oneshot::channel();
        let mut state = self.lock();

        let targets: Vec<(Source, u64)> = state
            .queues
            .iter()
            .filter(|(_, queue)| queue.head < queue.next)
            .map(|(source, queue)| (source.clone(), queue.next))
            .collect();

        if targets.is_empty() && !state.writing {
            let _ = answer.send(());
        } else {
            state.barriers.push(Barrier { targets, answer });
        }

        answered
    }

    /// After a write, whether it succeeded or not: answer the flushes
    /// whose entries have all been taken.
    fn finished_writing(&self) {
        let mut state = self.lock();
        state.writing = false;

        let waiting = std::mem::take(&mut state.barriers);

        for barrier in waiting {
            let passed = barrier.targets.iter().all(|(source, target)| {
                state
                    .queues
                    .get(source)
                    .is_none_or(|queue| queue.head >= *target)
            });

            if passed {
                let _ = barrier.answer.send(());
            } else {
                state.barriers.push(barrier);
            }
        }
    }

    /// Change the number of pipes being read.
    fn pipes(&self, change: i64) {
        let mut state = self.lock();
        state.pipes = state.pipes.saturating_add_signed(change);
        drop(state);
        self.publish();
    }

    /// No more lines will come.
    fn finish(&self) {
        self.lock().finished = true;
        self.ready.notify_all();
    }

    /// Tell the control socket's clients the counts as they are now.
    fn publish(&self) {
        let state = self.lock();
        let status = Status {
            dropped: state.dropped,
            queued_lines: state.queued_lines,
            queued_bytes: state.queued_bytes as u64,
            pipes: state.pipes,
            stall: state.stall.as_ref().map(|(kind, _)| {
                match kind {
                    StallKind::Dropping => "dropping",
                    StallKind::Holding => "holding",
                    StallKind::Failing => "failing",
                }
                .to_owned()
            }),
        };
        drop(state);
        self.status.send_replace(status);
    }

    /// Report an event on the control socket and write it as a line of
    /// the relay's own.
    fn event(&self, kind: &str, level: &str, message: String) {
        self.note(&format!("{kind}: {message}"));
        let _ = self.events.send(Event {
            kind: kind.to_owned(),
            level: level.to_owned(),
            message,
        });
    }
}

/// Whether some queue holds a gap still to be written.
fn gaps_waiting(state: &State) -> bool {
    state
        .queues
        .values()
        .any(|queue| matches!(queue.entries.front(), Some(Entry::Gap(_))))
}

/// The sources with something waiting, starting after the one served
/// last.
fn turn_order(state: &State) -> Vec<Source> {
    let waiting: Vec<Source> = state
        .queues
        .iter()
        .filter(|(_, queue)| !queue.entries.is_empty())
        .map(|(source, _)| source.clone())
        .collect();

    let start = match &state.cursor {
        Some(cursor) => waiting
            .iter()
            .position(|source| source > cursor)
            .unwrap_or(0),
        None => 0,
    };

    waiting[start..]
        .iter()
        .chain(&waiting[..start])
        .cloned()
        .collect()
}

/// Where the writer writes.
enum Destination {
    /// The release log, opened again by name on SIGUSR1, and a second
    /// file written beside it.
    File {
        path: PathBuf,
        file: std::fs::File,
        also: Option<(PathBuf, std::fs::File)>,
    },
    /// Standard error: muructl's pipe under `muructl run` and `serve`.
    Stderr,
}

impl Destination {
    fn open(log_file: Option<&Path>, also: Option<&Path>) -> anyhow::Result<Self> {
        let opened = |path: &Path| {
            open_log(path)
                .map(|file| (path.to_owned(), file))
                .with_context(|| format!("opening {}", path.display()))
        };

        match log_file {
            Some(path) => {
                let (path, file) = opened(path)?;

                Ok(Self::File {
                    path,
                    file,
                    also: also.map(opened).transpose()?,
                })
            }
            None => Ok(Self::Stderr),
        }
    }

    /// Write to the destination. What the second file cannot take is
    /// lost there alone.
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Self::File { file, also, .. } => {
                if let Some((_, also)) = also {
                    let _ = also.write_all(bytes);
                }

                file.write_all(bytes)
            }
            Self::Stderr => std::io::stderr().lock().write_all(bytes),
        }
    }

    /// Open the files again by name, saying so in the new file. A file
    /// that cannot be opened keeps the old one, and the failure is
    /// written there.
    fn reopen(&mut self, shared: &Shared) {
        let Self::File { path, file, also } = self else {
            return;
        };

        let files =
            std::iter::once((&*path, file)).chain(also.as_mut().map(|(path, file)| (&*path, file)));

        for (path, file) in files {
            match open_log(path) {
                Ok(opened) => {
                    *file = opened;
                    shared.note(&format!("reopened {}", path.display()));
                }
                Err(error) => {
                    shared.note(&format!("could not reopen {}: {error}", path.display()));
                }
            }
        }
    }
}

fn open_log(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o644)
        .open(path)
}

/// The writer thread: take batches and write them, until the relay has
/// finished and the queues are empty.
fn write_loop(shared: &Shared, mut destination: Destination) {
    let mut failed = 0u64;
    let mut failure = String::new();

    while let Some((batch, lines)) = shared.take() {
        // SIGUSR1 asks for the file again, in order with the lines: what
        // was taken before it goes to the old file.

        let reopen = shared.reopen.swap(false, Ordering::Relaxed);

        if !batch.is_empty() {
            match destination.write(&batch) {
                Ok(()) => {
                    if failed > 0 {
                        let line = format!(
                            "{} {}dropped {failed} line{} that could not be written ({failure})\n",
                            muru_common::log::full(SystemTime::now()),
                            shared.tag,
                            if failed == 1 { "" } else { "s" },
                        );

                        if destination.write(line.as_bytes()).is_ok() {
                            failed = 0;
                        }
                    }

                    shared.wrote();
                }
                Err(error) => {
                    failure = error
                        .raw_os_error()
                        .map_or_else(|| error.to_string(), describe_os_error);
                    failed += lines;
                    shared.lost(lines, &failure);
                }
            }

            shared.finished_writing();
        }

        if reopen {
            destination.reopen(shared);
            shared.reopens.send_modify(|count| *count += 1);
        }
    }
}

/// An OS error in words, without Rust's `(os error N)`.
fn describe_os_error(code: i32) -> String {
    let text = std::io::Error::from_raw_os_error(code).to_string();

    match text.find(" (os error") {
        Some(at) => text[..at].to_owned(),
        None => text,
    }
}

/// Run a relay until the host and every pipe it was given have ended.
pub fn run(args: RelayArgs) -> anyhow::Result<()> {
    // Section 2.1: the relay says whose output it carries.

    if let Some(release) = &args.release {
        let title = match &args.exec {
            Some(exec) => format!("muru relay {release} {}", exec.name),
            None => format!("muru relay {release}"),
        };

        // Section 13.10: the instance it belongs to, as its starter's
        // environment names it.

        let title = crate::instance::tagged_from_environment(&title);
        muru_common::title::set(&title, "muru-relay");
    }

    let shared = Arc::new(Shared::new(args.queue, args.overflow));
    let destination = Destination::open(args.log_file.as_deref(), args.also_log_file.as_deref())?;

    let writer = {
        let shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("muru-relay-writer".to_owned())
            .spawn(move || write_loop(&shared, destination))
            .context("starting the relay's writer")?
    };

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting the relay's runtime")?;

    let terminated = match args.exec.clone() {
        Some(exec) => runtime.block_on(exec_loop(args, exec, Arc::clone(&shared)))?,
        None => runtime.block_on(read_loop(args, Arc::clone(&shared)))?,
    };

    shared.finish();

    // SIGTERM gives the writer a moment; otherwise it writes everything,
    // however long the destination takes.

    if terminated {
        let deadline = Instant::now() + TERM_GRACE;

        while !writer.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        return Ok(());
    }

    let _ = writer.join();
    Ok(())
}

/// What a pipe task says when it ends.
struct Ended {
    pipe: u64,
}

/// A pipe as the host names it.
#[derive(Debug, serde::Deserialize)]
struct Offered {
    pipe: u64,
    /// The worker's name, for a worker's pipe.
    #[serde(default)]
    worker: Option<String>,
    stream: String,
}

/// Read until the host has gone and every pipe has ended; true when
/// SIGTERM ended it instead.
async fn read_loop(args: RelayArgs, shared: Arc<Shared>) -> anyhow::Result<bool> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut usr1 = signal(SignalKind::user_defined1()).context("installing the SIGUSR1 handler")?;

    // Ctrl-C and a closed terminal are muructl's to act on: the relay
    // ends when the host's output does.

    let _int = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    let _hup = signal(SignalKind::hangup()).context("installing the SIGHUP handler")?;

    let (flush_tx, mut flush_rx) = mpsc::unbounded_channel::<FlushAnswer>();
    serve_control(&args.control, &shared, flush_tx)?;

    let (ended_tx, mut ended_rx) = mpsc::unbounded_channel::<Ended>();
    let mut tasks = tokio::task::JoinSet::new();

    // Pipes being read, by the host's number, each with the way to ask
    // its task to flush; the host's own stream is number 0 whether
    // inherited or offered.

    let mut reading: Pipes = HashMap::new();

    if let Some(fd) = args.host_output_fd {
        let owned = crate::fdpass::take_inherited(fd);
        let flush = spawn_pipe(
            &mut tasks,
            &shared,
            0,
            Source::Host,
            String::new(),
            owned,
            &ended_tx,
        )?;
        reading.insert(0, flush);
    }

    let inherited = args.host_output_fd.is_some();
    let started = Instant::now();
    let mut connection: Option<Connection> = None;
    let mut connected_once = false;
    let mut host_gone_at: Option<Instant> = None;
    let mut retry = Duration::from_millis(10);
    let mut next_attempt = Instant::now();

    loop {
        // The relay is done once the host has gone and the pipes have
        // ended, or once they have been given their time.

        if let Some(gone) = host_gone_at
            && (reading.is_empty() || gone.elapsed() >= DRAIN_AFTER_HOST)
        {
            break;
        }

        if host_gone_at.is_none() && connection.is_none() {
            let gave_up = !inherited && !connected_once && started.elapsed() >= CONNECT_GIVE_UP;
            let host_stream_ended = inherited && !reading.contains_key(&0);

            if gave_up || connected_once || host_stream_ended {
                host_gone_at = Some(Instant::now());
                continue;
            }

            if let Some(path) = &args.connect
                && Instant::now() >= next_attempt
            {
                match UnixStream::connect(path).await {
                    Ok(stream) => {
                        connection = Some(Connection::new(stream));
                        connected_once = true;
                        continue;
                    }
                    Err(_) => {
                        next_attempt = Instant::now() + retry;
                        retry = (retry * 2).min(CONNECT_RETRY_MAX);
                    }
                }
            }
        }

        let wait = next_attempt.saturating_duration_since(Instant::now());

        let tick = if host_gone_at.is_some() {
            Duration::from_millis(100)
        } else if connection.is_none() && args.connect.is_some() {
            wait.max(Duration::from_millis(5))
        } else {
            Duration::from_secs(1)
        };

        tokio::select! {
            _ = term.recv() => return Ok(true),
            _ = usr1.recv() => {
                shared.reopen.store(true, Ordering::Relaxed);
                shared.ready.notify_all();
            }
            Some(ended) = ended_rx.recv() => {
                reading.remove(&ended.pipe);

                if let Some(connection) = &mut connection {
                    connection.ended(ended.pipe).await;
                }
            }
            Some(answer) = flush_rx.recv() => {
                // The host is asked first, so the pipes flushed include
                // every worker it has forked. A relay that has not reached
                // the host yet tries at once, rather than at its next try;
                // one whose host has gone has every pipe it will get.

                if connection.is_none()
                    && !connected_once
                    && host_gone_at.is_none()
                    && let Some(path) = &args.connect
                    && let Ok(stream) = UnixStream::connect(path).await
                {
                    connection = Some(Connection::new(stream));
                    connected_once = true;
                }

                let unasked = match &mut connection {
                    Some(connection) => connection.flush(answer).await,
                    None => Some(answer),
                };

                if let Some(answer) = unasked {
                    flush_pipes(&reading, &shared, answer);
                }
            }
            offered = next_offer(&mut connection) => match offered {
                Some(Offer::Pipe(offer, fd)) => {
                    if reading.contains_key(&offer.pipe) {
                        drop(fd);
                        continue;
                    }

                    let source = match offer.worker {
                        Some(name) => Source::Worker(name.into()),
                        None => Source::Host,
                    };

                    let stream = (offer.stream != "host").then_some(offer.stream);
                    let tag = worker_tag(&source, stream.as_deref());

                    if let Ok(flush) = spawn_pipe(&mut tasks, &shared, offer.pipe, source, tag, fd, &ended_tx) {
                        reading.insert(offer.pipe, flush);
                    }
                }
                Some(Offer::Flushed(number)) => {
                    let answer = connection
                        .as_mut()
                        .and_then(|connection| connection.flushes.remove(&number));

                    if let Some(answer) = answer {
                        flush_pipes(&reading, &shared, answer);
                    }
                }
                None => {
                    // Flushes the host will not answer now go ahead with
                    // the pipes the relay has.

                    if let Some(gone) = connection.take() {
                        for answer in gone.flushes.into_values() {
                            flush_pipes(&reading, &shared, answer);
                        }
                    }
                }
            },
            _ = tokio::time::sleep(tick) => {}
        }
    }

    tasks.abort_all();
    Ok(false)
}

/// Start the process and carry its output until it has ended and its
/// pipes have, or have been given their time; true when SIGTERM ended it
/// instead, which in this mode it never does.
///
/// The process is never reaped before its end is recorded, and never
/// signalled once it has been reaped: until then its pid, which is also
/// its group's id, is its own. SIGTERM sends it the stop signal and
/// SIGUSR2 kills its group, every time either comes; SIGINT and SIGHUP
/// are ignored, so the relay outlives whatever sent them to a group it
/// was in.
async fn exec_loop(args: RelayArgs, exec: Exec, shared: Arc<Shared>) -> anyhow::Result<bool> {
    use std::os::unix::process::ExitStatusExt;
    use tokio::signal::unix::{SignalKind, signal};

    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut usr1 = signal(SignalKind::user_defined1()).context("installing the SIGUSR1 handler")?;
    let mut usr2 = signal(SignalKind::user_defined2()).context("installing the SIGUSR2 handler")?;
    let _int = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    let _hup = signal(SignalKind::hangup()).context("installing the SIGHUP handler")?;

    let (flush_tx, mut flush_rx) = mpsc::unbounded_channel::<FlushAnswer>();
    serve_control(&args.control, &shared, flush_tx)?;

    let relay_pid = std::process::id();
    let mut record = ProcessRecord {
        relay_pid,
        relay_start_time: crate::host::start_time(relay_pid).unwrap_or(0),
        ..ProcessRecord::default()
    };

    // The process runs in a session of its own, so its pid is its
    // group's id, with the relay's environment, working directory and
    // user, which its starter gave the relay for it.

    let program = exec.argv.first().context("no program to run")?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(&exec.argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::host::own_session(&mut command, None);

    // Issue 1014: the process raises its own oom_score_adj before it
    // execs, as a worker does, and the relay keeps its own.

    crate::host::raise_oom_score(command.as_std_mut());

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let message = format!("starting {program}: {error}");
            shared.note(&format!("{} could not be started: {message}", exec.name));
            record.error = Some(message);
            record.write(&exec.record);
            announce(&record);
            return Ok(false);
        }
    };

    let pid = child.id().unwrap_or(0);
    record.pid = pid;
    record.start_time = crate::host::start_time(pid).unwrap_or(0);
    record.started_unix_ms = crate::model::now_unix_ms();
    record.write(&exec.record);
    announce(&record);

    let (ended_tx, mut ended_rx) = mpsc::unbounded_channel::<Ended>();
    let mut tasks = tokio::task::JoinSet::new();
    let mut reading: Pipes = HashMap::new();
    let source = Source::Child(exec.name.as_str().into());

    let pipes = [
        (
            1,
            child.stdout.take().map(|out| out.into_owned_fd()),
            &exec.stdout_tag,
        ),
        (
            2,
            child.stderr.take().map(|err| err.into_owned_fd()),
            &exec.tag,
        ),
    ];

    for (number, fd, tag) in pipes {
        if let Some(Ok(fd)) = fd
            && let Ok(flush) = spawn_pipe(
                &mut tasks,
                &shared,
                number,
                source.clone(),
                tag.clone(),
                fd,
                &ended_tx,
            )
        {
            reading.insert(number, flush);
        }
    }

    let mut exited_at: Option<Instant> = None;
    let mut stop_asked = false;

    loop {
        // Once the process has ended, its pipes are read to their end, or
        // for as long as a process it left behind may be given.

        if let Some(exited) = exited_at
            && (reading.is_empty() || exited.elapsed() >= DRAIN_AFTER_HOST)
        {
            break;
        }

        tokio::select! {
            _ = term.recv() => {
                stop_asked = true;

                if exited_at.is_none() {
                    if exec.stop_group {
                        crate::host::signal_group(pid, exec.stop_signal);
                    } else {
                        crate::host::signal_process(pid, exec.stop_signal);
                    }
                }
            }
            _ = usr2.recv() => {
                // A group outlives its leader while anything is left in
                // it, and its id is not given out again until it is empty.

                crate::host::signal_group(pid, libc::SIGKILL);

                if exited_at.is_none() {
                    crate::host::signal_process(pid, libc::SIGKILL);
                }
            }
            _ = usr1.recv() => {
                shared.reopen.store(true, Ordering::Relaxed);
                shared.ready.notify_all();
            }
            Some(ended) = ended_rx.recv() => {
                reading.remove(&ended.pipe);
            }
            Some(answer) = flush_rx.recv() => flush_pipes(&reading, &shared, answer),
            status = child.wait(), if exited_at.is_none() => {
                // The end is recorded at once, so a relay killed while it
                // writes the last lines has still said how it ended.

                record.status = Some(status.map_or(0, ExitStatusExt::into_raw));
                record.ended_unix_ms = crate::model::now_unix_ms();
                record.write(&exec.record);
                shared.ended.send_replace(record.status);
                exited_at = Some(Instant::now());

                // Issue 1016: a process asked to stop alone has gone, so
                // what is left of its group is asked to stop too. The
                // group's id is not given out again while anything is in
                // it.

                if stop_asked && !exec.stop_group {
                    crate::host::signal_group(pid, exec.stop_signal);
                }
            }
            () = tokio::time::sleep(Duration::from_millis(100)), if exited_at.is_some() => {}
        }
    }

    tasks.abort_all();
    Ok(false)
}

/// Tell whoever started the relay how the start went: the record, as a
/// JSON line on standard output, which the starter reads and closes.
fn announce(record: &ProcessRecord) {
    if let Ok(mut line) = serde_json::to_string(record) {
        line.push('\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
}

/// The pipes being read, by the host's number, each with the way to ask
/// its task to read what the pipe holds now.
type Pipes = HashMap<u64, mpsc::UnboundedSender<FlushAnswer>>;

/// What the task reading the host's connection hands on, in order.
enum Offer {
    /// A pipe the host offers, with its read end.
    Pipe(Offered, OwnedFd),
    /// The host's answer to the flush of this number: every pipe it held
    /// when it read the request has been offered before this.
    Flushed(u64),
}

/// The host's answer to a flush, on its connection.
#[derive(Debug, serde::Deserialize)]
struct HostFlushed {
    flushed: u64,
}

/// The connection to the host's output socket. Offers are read on a
/// task of their own, since a read of a line that a `select!` cancels
/// could lose part of it.
struct Connection {
    offers: mpsc::Receiver<Offer>,
    writer: tokio::net::unix::OwnedWriteHalf,
    /// The flushes asked of the host and not yet answered, by number.
    flushes: HashMap<u64, FlushAnswer>,
    next_flush: u64,
}

impl Connection {
    fn new(stream: UnixStream) -> Self {
        let (read, write) = stream.into_split();
        let (sender, offers) = mpsc::channel(64);

        tokio::spawn(read_offers(
            BufReader::new(muru_proto::descriptors::FdReader::new(read)),
            sender,
        ));

        Self {
            offers,
            writer: write,
            flushes: HashMap::new(),
            next_flush: 0,
        }
    }

    /// Tell the host a pipe has reached its end, so it closes its copy.
    async fn ended(&mut self, pipe: u64) {
        let line = format!("{{\"ended\":{pipe}}}\n");
        let _ = self.writer.write_all(line.as_bytes()).await;
    }

    /// Ask the host to say when it has offered every pipe it holds; the
    /// answer is given back when the host cannot be asked.
    async fn flush(&mut self, answer: FlushAnswer) -> Option<FlushAnswer> {
        let number = self.next_flush;
        self.next_flush += 1;
        let line = format!("{{\"flush\":{number}}}\n");

        if self.writer.write_all(line.as_bytes()).await.is_err() {
            return Some(answer);
        }

        self.flushes.insert(number, answer);
        None
    }
}

/// Read the host's offers, and its answers to flushes, until the
/// connection closes. Every offer carries exactly one descriptor, on its
/// first byte, and an answer none, so the oldest one received belongs to
/// the offer just read.
async fn read_offers(
    mut reader: BufReader<muru_proto::descriptors::FdReader>,
    offers: mpsc::Sender<Offer>,
) {
    let mut line = String::new();

    loop {
        line.clear();

        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }

        let line = line.trim_end();

        let offer = if let Ok(answer) = serde_json::from_str::<HostFlushed>(line) {
            Offer::Flushed(answer.flushed)
        } else {
            let Ok(offer) = serde_json::from_str::<Offered>(line) else {
                continue;
            };
            let Some(fd) = reader.get_mut().take_fd() else {
                continue;
            };

            Offer::Pipe(offer, fd)
        };

        if offers.send(offer).await.is_err() {
            return;
        }
    }
}

/// What comes next from the host's connection; none once it has closed.
/// Waits forever without a connection.
async fn next_offer(connection: &mut Option<Connection>) -> Option<Offer> {
    match connection {
        Some(connection) => connection.offers.recv().await,
        None => std::future::pending().await,
    }
}

/// Have every pipe's task read what its pipe holds now, then the writer
/// write everything queued by then, and answer. The waiting is a task of
/// its own, so a stalled destination under `block` holds up nothing but
/// the answer.
fn flush_pipes(pipes: &Pipes, shared: &Arc<Shared>, answer: FlushAnswer) {
    let read: Vec<oneshot::Receiver<()>> = pipes
        .values()
        .filter_map(|pipe| {
            let (asked, answered) = oneshot::channel();
            pipe.send(asked).ok().map(|()| answered)
        })
        .collect();

    let shared = Arc::clone(shared);

    tokio::spawn(async move {
        // A pipe whose task has ended has given everything it read.

        for answered in read {
            let _ = answered.await;
        }

        let _ = shared.written_up_to_now().await;
        let _ = answer.send(());
    });
}

/// The tag a worker's line gets for its stream, as the host tagged it;
/// the host's own lines carry their tags already.
fn worker_tag(source: &Source, stream: Option<&str>) -> String {
    match (source, stream) {
        (Source::Worker(index), Some("stderr") | None) => format!("muru.worker[{index}]: "),
        (Source::Worker(index), Some(stream)) => format!("muru.worker[{index}].{stream}: "),
        _ => String::new(),
    }
}

/// Start reading one pipe into `source`'s queue, each line tagged with
/// `tag`. Gives the way to ask the task to read what the pipe holds now.
fn spawn_pipe(
    tasks: &mut tokio::task::JoinSet<()>,
    shared: &Arc<Shared>,
    pipe: u64,
    source: Source,
    tag: String,
    fd: OwnedFd,
    ended: &mpsc::UnboundedSender<Ended>,
) -> std::io::Result<mpsc::UnboundedSender<FlushAnswer>> {
    let receiver = tokio::net::unix::pipe::Receiver::from_owned_fd(fd)?;

    let shared = Arc::clone(shared);
    let ended = ended.clone();
    let (flush, flushes) = mpsc::unbounded_channel();
    shared.pipes(1);

    tasks.spawn(async move {
        read_pipe(receiver, &shared, source, &tag, flushes).await;
        shared.pipes(-1);
        let _ = ended.send(Ended { pipe });
    });

    Ok(flush)
}

/// Read a pipe to its end, a read at a time: every complete line read is
/// stamped with the time of the read and tagged, and a partial line waits
/// for the rest, or is written as it is at the end. A flush has the pipe
/// read until it would block before it is answered.
async fn read_pipe(
    mut receiver: tokio::net::unix::pipe::Receiver,
    shared: &Shared,
    source: Source,
    tag: &str,
    mut flushes: mpsc::UnboundedReceiver<FlushAnswer>,
) {
    let room = shared.room(&source);
    let mut buffer = vec![0u8; READ_SIZE];
    let mut lines = Lines::new(tag);

    loop {
        wait_for_room(shared, &source, &room).await;

        tokio::select! {
            biased;
            Some(answer) = flushes.recv() => {
                let open = read_now(&receiver, shared, &source, &room, &mut lines, &mut buffer).await;
                let _ = answer.send(());

                if !open {
                    break;
                }
            }
            read = receiver.read(&mut buffer) => {
                let count = match read {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };

                for (bytes, count) in lines.feed(&buffer[..count], SystemTime::now()) {
                    shared.push(source.clone(), bytes, count);
                }
            }
        }
    }

    if let Some((bytes, count)) = lines.finish(SystemTime::now()) {
        shared.push(source, bytes, count);
    }
}

/// Under `block` a full queue stops the reading here, so the worker's own
/// writes wait and nothing else does.
async fn wait_for_room(shared: &Shared, source: &Source, room: &Notify) {
    loop {
        let notified = room.notified();

        if shared.has_room(source) {
            return;
        }

        notified.await;
    }
}

/// Read what the pipe holds now, for a flush, until it would block or
/// `FLUSH_READS` reads have been made; false once it has reached its end.
/// The runtime may not have heard yet that the pipe is readable, and a
/// read through it would then wait for that, so the pipe is read here
/// through a copy of its descriptor, which shares its non-blocking mode.
async fn read_now(
    receiver: &tokio::net::unix::pipe::Receiver,
    shared: &Shared,
    source: &Source,
    room: &Notify,
    lines: &mut Lines,
    buffer: &mut [u8],
) -> bool {
    let Ok(copy) = receiver.as_fd().try_clone_to_owned() else {
        return true;
    };
    let mut pipe = std::fs::File::from(copy);

    for _ in 0..FLUSH_READS {
        wait_for_room(shared, source, room).await;

        let count = match pipe.read(buffer) {
            Ok(0) => return false,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return true,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        };

        for (bytes, count) in lines.feed(&buffer[..count], SystemTime::now()) {
            shared.push(source.clone(), bytes, count);
        }
    }

    true
}

/// Splits what a pipe gives into stamped, tagged lines, in entries of up
/// to `BATCH` bytes, cutting a line longer than `MAX_LINE`.
struct Lines {
    tag: String,
    partial: Vec<u8>,
    /// The rest of a line already cut is being skipped.
    cutting: bool,
}

impl Lines {
    fn new(tag: &str) -> Self {
        Self {
            tag: tag.to_owned(),
            partial: Vec::new(),
            cutting: false,
        }
    }

    /// The entries the complete lines in `data` make, all with `time`.
    fn feed(&mut self, data: &[u8], time: SystemTime) -> Vec<(Vec<u8>, u64)> {
        let stamp = muru_common::log::full(time);
        let mut entries = Vec::new();
        let mut entry = Vec::new();
        let mut count = 0u64;
        let mut rest = data;

        while let Some(at) = rest.iter().position(|byte| *byte == b'\n') {
            let (line, after) = rest.split_at(at);
            rest = &after[1..];

            if self.cutting {
                self.cutting = false;
                continue;
            }

            if self.partial.is_empty() {
                self.format(&mut entry, &stamp, line, false);
            } else {
                let mut whole = std::mem::take(&mut self.partial);
                whole.extend_from_slice(line);
                self.format(&mut entry, &stamp, &whole, false);
            }

            count += 1;

            if entry.len() >= BATCH {
                entries.push((std::mem::take(&mut entry), count));
                count = 0;
            }
        }

        // What is left has no newline yet; past the longest line it is
        // written cut, and the rest of the line skipped.

        if !self.cutting {
            self.partial.extend_from_slice(rest);

            if self.partial.len() > MAX_LINE {
                let whole = std::mem::take(&mut self.partial);
                self.format(&mut entry, &stamp, &whole, true);
                count += 1;
                self.cutting = true;
            }
        }

        if count > 0 {
            entries.push((entry, count));
        }

        entries
    }

    /// The last partial line, at the pipe's end.
    fn finish(&mut self, time: SystemTime) -> Option<(Vec<u8>, u64)> {
        if self.partial.is_empty() {
            return None;
        }

        let whole = std::mem::take(&mut self.partial);
        let mut entry = Vec::new();
        self.format(&mut entry, &muru_common::log::full(time), &whole, false);
        Some((entry, 1))
    }

    /// One line: the time, the tag, the line (cut at `MAX_LINE`, with a
    /// marker, when `cut`) and a newline. Bytes that are not UTF-8 are
    /// replaced, so every reader can take the line as text.
    fn format(&self, entry: &mut Vec<u8>, stamp: &str, line: &[u8], cut: bool) {
        let line = if line.len() > MAX_LINE {
            &line[..MAX_LINE]
        } else {
            line
        };

        entry.extend_from_slice(stamp.as_bytes());
        entry.push(b' ');
        entry.extend_from_slice(self.tag.as_bytes());

        match std::str::from_utf8(line) {
            Ok(_) => entry.extend_from_slice(line),
            Err(_) => entry.extend_from_slice(String::from_utf8_lossy(line).as_bytes()),
        }

        if cut {
            entry.extend_from_slice(b" [cut: the line was longer than 64 KiB]");
        }

        entry.push(b'\n');
    }
}

/// Serve the control socket: each client gets the status at once and
/// whenever it changes, at most once a second, every event, and the end
/// of the process the relay runs, and may ask for flushes, which are
/// handed to `flushes`.
fn serve_control(
    path: &Path,
    shared: &Arc<Shared>,
    flushes: mpsc::UnboundedSender<FlushAnswer>,
) -> anyhow::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    let shared = Arc::clone(shared);

    tokio::spawn(async move {
        let mut failures = muru_common::accept::Failures::new();

        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    let failed = crate::listen::accept_failed(
                        "a relay's control socket",
                        error,
                        &mut failures,
                    );

                    if failed.await.is_err() {
                        break;
                    }

                    continue;
                }
            };

            let status = shared.status.subscribe();
            let events = shared.events.subscribe();
            let reopens = shared.reopens.subscribe();
            let ended = shared.ended.subscribe();
            tokio::spawn(report_to(
                stream,
                status,
                events,
                reopens,
                ended,
                flushes.clone(),
            ));
        }
    });

    Ok(())
}

/// Write reports to one control client until it goes away, and answer
/// each flush it asks for.
async fn report_to(
    stream: UnixStream,
    mut status: watch::Receiver<Status>,
    mut events: broadcast::Receiver<Event>,
    mut reopens: watch::Receiver<u64>,
    mut ended: watch::Receiver<Option<i32>>,
    flushes: mpsc::UnboundedSender<FlushAnswer>,
) {
    let (read, mut stream) = stream.into_split();

    // A client that connects after the process ended hears so first.

    let already = *ended.borrow_and_update();

    if let Some(status) = already
        && send(&mut stream, &Report::Ended { status }).await.is_err()
    {
        return;
    }

    let mut requests = BufReader::new(read).lines();
    let mut asking = true;
    let (flushed_tx, mut flushed) = mpsc::unbounded_channel::<()>();

    // The status goes at most once a second: a change waits for its time
    // here, rather than in the branch, so a flush is answered meanwhile.

    let mut last_sent = Instant::now() - Duration::from_secs(1);
    let mut due: Option<tokio::time::Instant> = None;
    status.mark_changed();

    loop {
        let wake = due.unwrap_or_else(tokio::time::Instant::now);

        tokio::select! {
            changed = status.changed(), if due.is_none() => {
                if changed.is_err() {
                    return;
                }

                due = Some((last_sent + Duration::from_secs(1)).into());
            }
            () = tokio::time::sleep_until(wake), if due.is_some() => {
                due = None;
                let current = status.borrow_and_update().clone();
                last_sent = Instant::now();

                if send(&mut stream, &Report::Status(current)).await.is_err() {
                    return;
                }
            }
            request = requests.next_line(), if asking => match request {
                Ok(Some(line)) => {
                    if let Ok(Request::Flush) = serde_json::from_str::<Request>(&line) {
                        let (answer, answered) = oneshot::channel();
                        let _ = flushes.send(answer);
                        let flushed_tx = flushed_tx.clone();

                        tokio::spawn(async move {
                            let _ = answered.await;
                            let _ = flushed_tx.send(());
                        });
                    }
                }

                // A client that has stopped asking may still be reading.

                _ => asking = false,
            },
            Some(()) = flushed.recv() => {
                if send(&mut stream, &Report::Flushed).await.is_err() {
                    return;
                }
            }
            event = events.recv() => match event {
                Ok(event) => {
                    if send(&mut stream, &Report::Event(event)).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            },
            changed = reopens.changed() => {
                if changed.is_err() || send(&mut stream, &Report::Reopened).await.is_err() {
                    return;
                }
            }
            changed = ended.changed() => {
                let status = *ended.borrow_and_update();

                match (changed, status) {
                    (Err(_), _) => return,
                    (Ok(()), Some(status)) => {
                        if send(&mut stream, &Report::Ended { status }).await.is_err() {
                            return;
                        }
                    }
                    (Ok(()), None) => {}
                }
            }
        }
    }
}

async fn send(
    stream: &mut tokio::net::unix::OwnedWriteHalf,
    report: &Report,
) -> std::io::Result<()> {
    let mut line = serde_json::to_string(report).map_err(std::io::Error::other)?;
    line.push('\n');
    stream.write_all(line.as_bytes()).await
}

/// Ask the relay whose control socket is at `path` to flush, and wait
/// for its answer; the caller bounds the wait.
pub async fn flush(path: &Path) -> std::io::Result<()> {
    let stream = UnixStream::connect(path).await?;
    let (read, mut write) = stream.into_split();
    let mut line = serde_json::to_string(&Request::Flush).map_err(std::io::Error::other)?;
    line.push('\n');
    write.write_all(line.as_bytes()).await?;

    let mut lines = BufReader::new(read).lines();

    while let Some(line) = lines.next_line().await? {
        if let Ok(Report::Flushed) = serde_json::from_str::<Report>(&line) {
            return Ok(());
        }
    }

    Err(std::io::ErrorKind::UnexpectedEof.into())
}

/// Read a relay's reports from its control socket, handing each to
/// `report`, until the relay goes away.
pub async fn watch_reports(path: &Path, mut report: impl FnMut(Report)) -> std::io::Result<()> {
    let stream = UnixStream::connect(path).await?;
    let mut lines = BufReader::new(stream).lines();

    while let Some(line) = lines.next_line().await? {
        if let Ok(parsed) = serde_json::from_str::<Report>(&line) {
            report(parsed);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(entries: &[(Vec<u8>, u64)]) -> String {
        entries
            .iter()
            .map(|(bytes, _)| String::from_utf8_lossy(bytes).into_owned())
            .collect()
    }

    #[test]
    fn lines_are_stamped_tagged_and_kept_whole_across_reads() {
        let mut lines = Lines::new("muru.worker[0]: ");
        let time = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);

        let first = lines.feed(b"one\ntw", time);
        let second = lines.feed(b"o\n", time);

        assert_eq!(
            text(&first),
            "2023-11-14T22:13:20.123Z muru.worker[0]: one\n"
        );
        assert_eq!(
            text(&second),
            "2023-11-14T22:13:20.123Z muru.worker[0]: two\n"
        );
        assert!(lines.finish(time).is_none());
    }

    #[test]
    fn a_line_past_the_longest_is_cut_with_a_marker_and_its_rest_skipped() {
        let mut lines = Lines::new("");
        let time = SystemTime::UNIX_EPOCH;
        let long = vec![b'x'; MAX_LINE + 10];

        let cut = lines.feed(&long, time);
        let after = lines.feed(b"yyy\nnext\n", time);

        let cut = text(&cut);
        assert!(
            cut.ends_with("x [cut: the line was longer than 64 KiB]\n"),
            "{cut}"
        );
        assert_eq!(cut.matches('x').count(), MAX_LINE);
        assert_eq!(text(&after), "1970-01-01T00:00:00.000Z next\n");
    }

    #[test]
    fn bytes_that_are_not_utf8_are_replaced() {
        let mut lines = Lines::new("");
        let entries = lines.feed(b"a\xffb\n", SystemTime::UNIX_EPOCH);

        assert!(text(&entries).ends_with("a\u{fffd}b\n"));
    }

    fn entry(text: &str) -> (Vec<u8>, u64) {
        (text.as_bytes().to_vec(), 1)
    }

    fn drain(shared: &Shared) -> String {
        shared.finish();
        let mut out = String::new();

        while let Some((batch, _)) = shared.take() {
            out.push_str(&String::from_utf8_lossy(&batch));
        }

        out
    }

    #[test]
    fn a_full_queue_drops_its_oldest_lines_and_says_where() {
        let shared = Shared::new(MIN_QUEUE, Overflow::DropOldest);
        let line = "x".repeat(1023) + "\n";

        for _ in 0..80 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("3".into()), bytes, lines);
        }

        let (bytes, lines) = entry("last\n");
        shared.push(Source::Worker("3".into()), bytes, lines);
        assert_eq!(shared.lock().dropped, 17);

        let out = drain(&shared);
        let gap = out
            .lines()
            .position(|line| line.contains("dropped 17 lines of worker 3's output here"))
            .expect("a gap line");
        let first_kept = out.lines().position(|line| line.starts_with('x')).unwrap();

        // The relay's own line about the stall comes first, then the gap,
        // then what was kept.

        assert!(gap < first_kept, "{out}");
        assert!(out.lines().next().unwrap().contains("output.dropping"));
        assert!(out.ends_with("last\n"));
    }

    #[test]
    fn a_quiet_worker_is_not_kept_behind_a_noisy_ones_backlog() {
        let shared = Shared::new(DEFAULT_QUEUE, Overflow::DropOldest);
        let line = "n".repeat(1023) + "\n";

        for _ in 0..200 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("0".into()), bytes, lines);
        }

        let (bytes, lines) = entry("quiet\n");
        shared.push(Source::Worker("1".into()), bytes, lines);

        let (first, _) = shared.take().unwrap();
        let first = String::from_utf8_lossy(&first);

        assert!(first.contains("quiet"), "the first write leaves it out");
        assert!(first.len() <= BATCH);
    }

    #[test]
    fn under_block_a_full_queue_has_no_room_until_the_writer_takes_from_it() {
        let shared = Shared::new(MIN_QUEUE, Overflow::Block);
        let line = "b".repeat(1023) + "\n";

        for _ in 0..64 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("0".into()), bytes, lines);
        }

        assert!(!shared.has_room(&Source::Worker("0".into())));
        assert!(shared.has_room(&Source::Worker("1".into())));
        assert_eq!(shared.lock().dropped, 0);

        let _ = shared.take().unwrap();
        assert!(shared.has_room(&Source::Worker("0".into())));
    }

    #[test]
    fn a_stall_is_one_event_when_it_starts_and_one_when_it_ends() {
        let shared = Shared::new(MIN_QUEUE, Overflow::DropOldest);
        let mut events = shared.events.subscribe();
        let line = "s".repeat(1023) + "\n";

        for _ in 0..200 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("0".into()), bytes, lines);
        }

        loop {
            let waiting = {
                let state = shared.lock();
                state.queued_bytes > 0 || gaps_waiting(&state)
            };

            if !waiting {
                break;
            }

            let _ = shared.take();
            shared.wrote();
        }

        let started = events.try_recv().unwrap();
        let ended = events.try_recv().unwrap();

        assert_eq!(started.kind, "output.dropping");
        assert_eq!(started.level, "warning");
        assert_eq!(ended.kind, "output.caught_up");
        assert!(
            ended.message.contains("136 lines were dropped"),
            "{}",
            ended.message
        );
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn lines_a_failed_write_lost_are_counted() {
        let shared = Shared::new(DEFAULT_QUEUE, Overflow::DropOldest);
        shared.lost(5, "No space left on device");

        assert_eq!(shared.status.borrow().dropped, 5);
        assert_eq!(shared.status.borrow().stall.as_deref(), Some("failing"));
    }

    #[test]
    fn on_overflow_is_drop_oldest_or_block() {
        assert_eq!(Overflow::parse("block"), Ok(Overflow::Block));
        assert_eq!(Overflow::parse("drop_oldest"), Ok(Overflow::DropOldest));
        assert!(Overflow::parse("drop").is_err());
    }

    #[tokio::test]
    async fn a_relay_reads_the_pipes_a_host_offers_and_tells_it_their_end() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join(OUTPUT_SOCKET);
        let log = dir.path().join("release.log");
        let listener = UnixListener::bind(&output).unwrap();

        let args = RelayArgs {
            connect: Some(output.clone()),
            control: dir.path().join(CONTROL_SOCKET),
            host_output_fd: None,
            log_file: Some(log.clone()),
            also_log_file: None,
            queue: DEFAULT_QUEUE,
            overflow: Overflow::DropOldest,
            release: None,
            exec: None,
        };
        let relay = std::thread::spawn(move || run(args));

        // The host's side: offer one worker's stderr, write to it, close
        // it, and wait for the relay to say it has read it to its end.

        let (host, _) = listener.accept().await.unwrap();
        let (read_half, mut write_half) = host.into_split();
        let (read, mut write) = std::io::pipe().unwrap();

        muru_proto::descriptors::write_with_fd(
            &mut write_half,
            b"{\"pipe\":7,\"worker\":\"crawlers/0\",\"stream\":\"stderr\"}\n",
            std::os::fd::AsFd::as_fd(&read),
        )
        .await
        .unwrap();
        drop(read);
        write.write_all(b"hello\n").unwrap();
        drop(write);

        let mut ended = BufReader::new(read_half).lines();
        let line = tokio::time::timeout(Duration::from_secs(10), ended.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(line, "{\"ended\":7}");

        // The host goes away, and the relay ends once it has written.

        drop(ended);
        drop(write_half);
        tokio::task::spawn_blocking(move || relay.join().unwrap().unwrap())
            .await
            .unwrap();

        let written = std::fs::read_to_string(&log).unwrap();
        assert!(
            written.ends_with(" muru.worker[crawlers/0]: hello\n"),
            "{written}"
        );
    }

    #[test]
    fn a_flush_waits_for_the_writer_to_write_what_was_queued_before_it_and_no_more() {
        let shared = Shared::new(DEFAULT_QUEUE, Overflow::DropOldest);

        // With nothing queued or being written the answer is at once.

        assert!(shared.written_up_to_now().try_recv().is_ok());

        let (bytes, lines) = entry("before\n");
        shared.push(Source::Worker("0".into()), bytes, lines);
        let mut flushed = shared.written_up_to_now();

        // More than one write holds, queued after the flush asked.

        let line = "a".repeat(1023) + "\n";

        for _ in 0..200 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("0".into()), bytes, lines);
        }

        assert!(flushed.try_recv().is_err());

        // Taking the line is not enough: the answer waits for the write.

        let (batch, _) = shared.take().unwrap();
        assert!(batch.starts_with(b"before\n"));
        assert!(flushed.try_recv().is_err());

        shared.finished_writing();
        assert!(flushed.try_recv().is_ok());
        assert!(shared.lock().queued_lines > 0);
    }

    #[test]
    fn a_flush_waits_for_the_gap_that_stands_for_lines_dropped_before_it() {
        let shared = Shared::new(MIN_QUEUE, Overflow::DropOldest);
        let line = "d".repeat(1023) + "\n";

        for _ in 0..60 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("0".into()), bytes, lines);
        }

        let mut flushed = shared.written_up_to_now();

        // Dropping lines queued before the flush leaves a gap in their
        // place, which is still to be written.

        for _ in 0..60 {
            let (bytes, lines) = entry(&line);
            shared.push(Source::Worker("0".into()), bytes, lines);
        }

        assert!(shared.lock().dropped > 0);
        assert!(flushed.try_recv().is_err());

        let (batch, _) = shared.take().unwrap();
        shared.finished_writing();
        let batch = String::from_utf8_lossy(&batch);
        assert!(batch.contains("dropped "), "{batch}");
        assert!(flushed.try_recv().is_ok());
    }

    #[tokio::test]
    async fn a_flush_takes_the_hosts_offers_reads_the_pipes_and_answers_once_written() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join(OUTPUT_SOCKET);
        let control = dir.path().join(CONTROL_SOCKET);
        let log = dir.path().join("release.log");
        let listener = UnixListener::bind(&output).unwrap();

        let args = RelayArgs {
            connect: Some(output.clone()),
            control: control.clone(),
            host_output_fd: None,
            log_file: Some(log.clone()),
            also_log_file: None,
            queue: DEFAULT_QUEUE,
            overflow: Overflow::DropOldest,
            release: None,
            exec: None,
        };
        let relay = std::thread::spawn(move || run(args));

        // The host's side. The relay serves its control socket before it
        // connects, so a flush can be asked for once it has.

        let (host, _) = listener.accept().await.unwrap();
        let (read_half, mut write_half) = host.into_split();
        let mut from_relay = BufReader::new(read_half).lines();
        let flushing = tokio::spawn(async move { flush(&control).await });

        let asked = tokio::time::timeout(Duration::from_secs(10), from_relay.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(asked, "{\"flush\":0}");

        // A worker's line written before its pipe is offered, and the
        // offer before the answer: the flush reads the line and has it
        // written before it is answered.

        let (read, mut write) = std::io::pipe().unwrap();
        write.write_all(b"early\n").unwrap();

        muru_proto::descriptors::write_with_fd(
            &mut write_half,
            b"{\"pipe\":7,\"worker\":\"0\",\"stream\":\"stderr\"}\n",
            std::os::fd::AsFd::as_fd(&read),
        )
        .await
        .unwrap();
        drop(read);
        write_half.write_all(b"{\"flushed\":0}\n").await.unwrap();

        tokio::time::timeout(Duration::from_secs(10), flushing)
            .await
            .unwrap()
            .unwrap()
            .unwrap();

        let written = std::fs::read_to_string(&log).unwrap();
        assert!(written.ends_with(" muru.worker[0]: early\n"), "{written}");

        // The pipe ends, the host goes away and the relay with it.

        drop(write);
        let ended = tokio::time::timeout(Duration::from_secs(10), from_relay.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(ended, "{\"ended\":7}");

        drop(from_relay);
        drop(write_half);
        tokio::task::spawn_blocking(move || relay.join().unwrap().unwrap())
            .await
            .unwrap();
    }

    #[test]
    fn a_relay_that_is_the_parent_tags_both_streams_and_records_the_exit() {
        use std::os::unix::process::ExitStatusExt as _;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("release.log");
        let record = dir.path().join("relay-0.toml");

        let args = RelayArgs {
            connect: None,
            control: dir.path().join("relay-0.sock"),
            host_output_fd: None,
            log_file: Some(log.clone()),
            also_log_file: None,
            queue: DEFAULT_QUEUE,
            overflow: Overflow::DropOldest,
            release: None,
            exec: Some(Exec {
                argv: ["/bin/sh", "-c", "echo out; echo err >&2; exit 3"]
                    .map(str::to_owned)
                    .to_vec(),
                record: record.clone(),
                tag: "muru.instance[0]: ".to_owned(),
                stdout_tag: "muru.instance[0].stdout: ".to_owned(),
                name: "instance 0".to_owned(),
                stop_signal: libc::SIGTERM,
                stop_group: false,
            }),
        };
        run(args).unwrap();

        // Each line has the time in front and the stream's tag, and the
        // record names the process and how it ended.

        let written = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = written
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .collect();
        assert!(lines.contains(&"muru.instance[0].stdout: out"), "{written}");
        assert!(lines.contains(&"muru.instance[0]: err"), "{written}");

        let recorded = ProcessRecord::read(&record).unwrap();
        assert_eq!(recorded.relay_pid, std::process::id());
        assert_ne!(recorded.pid, 0);
        assert!(recorded.ended_unix_ms >= recorded.started_unix_ms);
        assert_eq!(
            recorded
                .status
                .map(|status| std::process::ExitStatus::from_raw(status).code()),
            Some(Some(3))
        );
    }

    #[test]
    fn a_relay_reports_its_processs_end_before_it_has_read_the_last_of_its_output() {
        use std::os::unix::process::ExitStatusExt as _;

        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("relay-0.sock");

        // The process leaves a child behind that holds its output for a
        // second, so the relay reads on after the process has ended.

        let args = RelayArgs {
            connect: None,
            control: control.clone(),
            host_output_fd: None,
            log_file: Some(dir.path().join("release.log")),
            also_log_file: None,
            queue: DEFAULT_QUEUE,
            overflow: Overflow::DropOldest,
            release: None,
            exec: Some(Exec {
                argv: ["/bin/sh", "-c", "sleep 1 & exit 3"]
                    .map(str::to_owned)
                    .to_vec(),
                record: dir.path().join("relay-0.toml"),
                tag: String::new(),
                stdout_tag: String::new(),
                name: "instance 0".to_owned(),
                stop_signal: libc::SIGTERM,
                stop_group: false,
            }),
        };
        let relay = std::thread::spawn(move || run(args));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Issue 922: the end comes on the control socket while the relay
        // still runs, to a client that may connect after it.

        let status = runtime.block_on(async {
            let stream = loop {
                match UnixStream::connect(&control).await {
                    Ok(stream) => break stream,
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            };

            let mut lines = BufReader::new(stream).lines();

            loop {
                let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();

                if let Ok(Report::Ended { status }) = serde_json::from_str::<Report>(&line) {
                    break status;
                }
            }
        });

        assert!(!relay.is_finished(), "the relay was still reading");
        assert_eq!(std::process::ExitStatus::from_raw(status).code(), Some(3));
        relay.join().unwrap().unwrap();
    }

    #[test]
    fn a_process_that_cannot_be_started_is_recorded_with_why() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("relay-0.toml");

        let args = RelayArgs {
            connect: None,
            control: dir.path().join("relay-0.sock"),
            host_output_fd: None,
            log_file: Some(dir.path().join("release.log")),
            also_log_file: None,
            queue: DEFAULT_QUEUE,
            overflow: Overflow::DropOldest,
            release: None,
            exec: Some(Exec {
                argv: vec![dir.path().join("missing").display().to_string()],
                record: record.clone(),
                tag: String::new(),
                stdout_tag: String::new(),
                name: "instance 0".to_owned(),
                stop_signal: libc::SIGTERM,
                stop_group: false,
            }),
        };
        run(args).unwrap();

        let recorded = ProcessRecord::read(&record).unwrap();
        assert_eq!(recorded.pid, 0);
        assert!(
            recorded.error.as_deref().unwrap().starts_with("starting "),
            "{recorded:?}"
        );
    }
}
