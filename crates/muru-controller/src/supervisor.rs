//! Process supervision: starting the instances of a program, starting
//! again one that exits, recording them for the next daemon, taking them
//! over from such a record, and stopping them.
//!
//! Nothing here knows what the processes do. The instances of a managed
//! HTTP server (design specification section 9.9) are the one user, and
//! what is HTTP's (addresses, profiles, readiness probes) stays with
//! them in `servers.rs`. Time is tokio's throughout, so the tests run
//! under a paused clock and advance it instead of sleeping.
//!
//! Under the daemon each instance is started by a log relay of its own
//! (issue 492, ADR 0059), `muructl relay run` as the instance's parent:
//! the relay starts the process, carries its output to the log, sends
//! it the signals the supervisor asks for and records how it ended. The
//! supervisor signals the relay, never the instance, while the relay
//! runs. Without a relay, as in the tests here, the instance is started
//! directly with its output appended to the log.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Context as _;
use muru_config::RestartMode;
use tokio::io::AsyncBufReadExt as _;
use tokio::process::{Child, Command};
use tokio::time::Instant;

use crate::host::{Identity, alive, leads_group, signal_group, signal_process, start_time};
use crate::relay::ProcessRecord;

/// How often a process that is not a child of this daemon is looked at
/// while it is waited for.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How often a process group is looked at while it empties.
const GROUP_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// The least that processes an instance left behind in its group get
/// between the stop signal and SIGKILL, when the time allowed for the
/// stop has less than this left; also how long a process that was
/// killed is given to go.
const LEFTOVER_GRACE: Duration = Duration::from_millis(500);

/// The event types a supervisor reports under. Its user names them, so
/// that an event says what kind of thing the instances are.
#[derive(Debug, Clone, Copy)]
pub struct EventNames {
    /// An instance exited and waits to be started again.
    pub exited: &'static str,
    /// An instance was started again.
    pub started: &'static str,
    /// An instance could not be started.
    pub failed: &'static str,
    /// An instance keeps exiting soon after it starts.
    pub crash_looping: &'static str,
    /// An instance that keeps exiting is left failed.
    pub gave_up: &'static str,
    /// An instance asked to stop has stopped, and stays so.
    pub stopped: &'static str,
    /// An instance asked to stop did not, and was killed.
    pub killed: &'static str,
    /// An instance put itself in the background.
    pub daemonised: &'static str,
}

/// The quick exits in a row at which an instance is reported as crash
/// looping: the third, by when the wait has doubled twice.
pub const CRASH_LOOP_AFTER: u32 = 3;

/// What every instance of a supervised program shares.
#[derive(Debug, Clone)]
pub struct Spec {
    /// The directory the instances run in. A command whose program is a
    /// relative path with a directory in it is taken from here.
    pub cwd: PathBuf,
    /// The environment of every instance, which starts from nothing else.
    pub env: Vec<(String, String)>,
    /// Whom the instances run as, when not as the daemon.
    pub identity: Option<Identity>,
    /// The file each instance's standard output and error go to: through
    /// its relay, or appended to by the instance itself without one.
    pub log: PathBuf,
    /// How each instance's log relay is started; none starts the
    /// instances directly.
    pub relay: Option<RelaySpec>,
    /// Where the lines of an instance started directly go, in place of
    /// the log: whoever supervises takes them, as `muructl serve` does
    /// to put them on its own standard output.
    pub sink: Option<Sink>,
    /// The signal that asks an instance to stop.
    pub stop_signal: i32,
    /// Whether the stop signal goes to the instance's whole process
    /// group. It goes to the instance's own process alone otherwise,
    /// which is whom a server's stop signal is meant for.
    pub stop_group: bool,
    /// The event types to report under.
    pub events: EventNames,
    /// Gives variables at every start of an instance, set over the
    /// shared ones and the instance's own; none gives no more.
    pub start_env: Option<StartEnv>,
    /// The index of the first instance, the others following it. An
    /// index names an instance in its relay's files and its lines' tags,
    /// so two supervisors whose instances share directories are given
    /// indexes apart. Adoption takes each index from the record.
    pub first_index: u32,
}

/// Gives variables for an instance when it is asked, which is at every
/// start: the first, one after an exit and one by hand. What it gives
/// is what cannot be decided once, a secret that may have changed in
/// its store since the start before (issue 1340). The variables go to
/// the process and are kept nowhere: no record holds them. An error is
/// why there are none, and the start fails with it as a program that
/// cannot be started fails, to be tried again as the policy says.
#[derive(Clone)]
pub struct StartEnv(pub Arc<StartEnvFn>);

/// What a `StartEnv` calls.
pub type StartEnvFn = dyn Fn() -> futures::future::BoxFuture<'static, Result<Vec<(String, String)>, String>>
    + Send
    + Sync;

impl fmt::Debug for StartEnv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("StartEnv")
    }
}

/// Why a start had no environment: what `StartEnv` gave as its error,
/// which a caller can tell from a program that could not be run.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StartEnvError(pub String);

/// Takes a line an instance wrote: the instance's index, whether the
/// line is from its standard error, and the line.
#[derive(Clone)]
pub struct Sink(pub Arc<dyn Fn(u32, bool, String) + Send + Sync>);

impl fmt::Debug for Sink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Sink")
    }
}

/// How the log relay of each instance is started, and what hears it.
#[derive(Clone)]
pub struct RelaySpec {
    /// The executable to run `relay run` from: this program.
    pub executable: PathBuf,
    /// The directories each relay's control socket and record are in.
    pub dirs: crate::locations::HostDirs,
    /// What each relay queues and does when full.
    pub settings: crate::host::RelaySettings,
    /// The release, as app@release, for the relay's process title.
    pub release: String,
    /// What an instance is called in its lines' tags: `instance` gives
    /// `muru.instance[0]:`.
    pub kind: &'static str,
    /// Hears what the relays report.
    pub watcher: crate::host::RelayWatcher,
    /// Lines the relays have dropped, across every relay, so the count
    /// never goes back when one is replaced.
    pub dropped: Arc<AtomicU64>,
}

impl fmt::Debug for RelaySpec {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RelaySpec")
            .field("dirs", &self.dirs)
            .field("release", &self.release)
            .finish_non_exhaustive()
    }
}

impl RelaySpec {
    /// The control socket of the relay of the instance with `index`.
    fn control(&self, index: u32) -> PathBuf {
        self.dirs.sockets.join(format!("relay-{index}.sock"))
    }

    /// The record the relay of the instance with `index` keeps.
    fn record(&self, index: u32) -> PathBuf {
        self.dirs.files.join(format!("relay-{index}.toml"))
    }
}

/// What differs from one instance to the next.
#[derive(Debug, Clone)]
pub struct InstanceSpec {
    /// The command line, complete: the program and its arguments.
    pub command: Vec<String>,
    /// The instance's own environment variables, set over the shared
    /// ones.
    pub env: Vec<(String, String)>,
    /// Files the process leaves behind that the next one could not start
    /// beside, such as a socket it binds: removed before every start and
    /// once the instance has stopped.
    pub stale: Vec<PathBuf>,
}

/// When an instance that exited is started again, and after what wait:
/// the `restart` table (ADR 0090), which `restart_after` applies, the
/// one place an exit is judged. The defaults are the table's.
#[derive(Debug, Clone)]
pub struct RestartPolicy {
    /// Which exits are followed by a start.
    pub mode: RestartMode,
    /// The exit statuses that count as a clean exit. Any other status,
    /// death by a signal, a process that is simply gone and one that
    /// lost its relay are failures.
    pub success_exit_codes: Vec<i32>,
    /// The wait before the start that follows an exit, doubled with each
    /// quick exit in a row after the first.
    pub delay: Duration,
    /// The longest that wait gets.
    pub max_delay: Duration,
    /// A run this long is not a quick exit: the exit that ends it clears
    /// the count of them, so the waits start over.
    pub stable_after: Duration,
    /// Quick exits in a row after which the instance is left failed;
    /// none never gives up.
    pub give_up_after: Option<u32>,
    /// The part of each wait that is added to it at random, so that
    /// instances that failed together do not all start together: a
    /// tenth is 0.1, and nothing is none.
    pub jitter: f32,
    /// Whether the program is to stay in the foreground: a quick clean
    /// exit that leaves processes behind is then a program that put
    /// itself in the background, which is named and not started again.
    pub foreground: bool,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            mode: RestartMode::Always,
            success_exit_codes: vec![0],
            delay: muru_config::DEFAULT_RESTART_DELAY,
            max_delay: muru_config::DEFAULT_RESTART_MAX_DELAY,
            stable_after: muru_config::DEFAULT_RESTART_STABLE_AFTER,
            give_up_after: None,
            jitter: 0.0,
            foreground: false,
        }
    }
}

/// What is done about an exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The instance is started again after this wait.
    Restart(Duration),
    /// The instance is left as it is, not started again.
    Leave(Left),
    /// The instance has exited quickly as often in a row as the policy
    /// allows, and is left failed.
    GiveUp,
}

/// Whether an exit was a clean one, for the count of exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Outcome {
    /// A status the policy counts as success.
    Clean,
    /// Any other end.
    Failed,
}

impl Outcome {
    /// The outcome as a metric's label names it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Failed => "failed",
        }
    }
}

/// Where an instance stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It has a process.
    Running,
    /// It exited, or could not be started, and its next start is due at
    /// a known time.
    Backoff {
        /// How long until the start is due; nothing when it is due now.
        wait: Duration,
    },
    /// It ended cleanly and the policy does not start it again.
    Exited,
    /// It ended in failure and is not started again: the policy is
    /// `never`, or it kept exiting and was given up on.
    Failed,
    /// It was stopped by hand, or never started, and nothing is due.
    Stopped,
    /// Its process was asked to stop and has not gone yet.
    Stopping,
}

/// How an instance that is not started again was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Left {
    /// It ended cleanly and the policy does not start it again.
    Exited,
    /// It ended in failure and the policy does not start it again.
    Failed,
    /// It was stopped by hand, or never started, and nothing is due.
    Stopped,
}

impl RestartPolicy {
    /// Whether `exit` is a clean one: a status the policy counts as
    /// success. A process killed by a signal has no status, and neither
    /// has one that is gone or lost its relay, so all three are failures.
    fn clean(&self, exit: &Exit) -> bool {
        match exit {
            Exit::Status(status) => status
                .code()
                .is_some_and(|code| self.success_exit_codes.contains(&code)),
            Exit::Gone | Exit::RelayLost => false,
        }
    }

    /// What is done about `exit`, with `quick_exits` the quick exits in
    /// a row it brings the instance to: `always` starts the instance
    /// again whatever the exit, `on-failure` after a failure alone, and
    /// `never` leaves it, as exited after a clean exit and failed after
    /// any other. An exit that would be followed by a start is not once
    /// the quick exits in a row reach `give_up_after`.
    fn restart_after(&self, exit: &Exit, quick_exits: u32) -> Verdict {
        let clean = self.clean(exit);

        match self.mode {
            RestartMode::OnFailure | RestartMode::Never if clean => Verdict::Leave(Left::Exited),
            RestartMode::Never => Verdict::Leave(Left::Failed),
            RestartMode::Always | RestartMode::OnFailure => self.again(quick_exits),
        }
    }

    /// The start that follows this many quick exits or failed starts in
    /// a row: after the wait, or not at all once the policy gives up.
    fn again(&self, in_a_row: u32) -> Verdict {
        if self.give_up_after.is_some_and(|limit| in_a_row >= limit) {
            return Verdict::GiveUp;
        }

        Verdict::Restart(self.backoff(in_a_row))
    }

    /// The wait before a start that failed is tried again, for whoever
    /// starts something whole under this policy, as the daemon does a
    /// release it restores (section 9.9): the wait after `failed` starts
    /// in a row, or none when it is not tried again, the policy being
    /// `never` or `failed` having reached `give_up_after`.
    pub fn retry_after(&self, failed: u32) -> Option<Duration> {
        if self.mode == RestartMode::Never {
            return None;
        }

        match self.again(failed) {
            Verdict::Restart(wait) => Some(wait),
            Verdict::Leave(_) | Verdict::GiveUp => None,
        }
    }

    /// The quick exits in a row after an exit that ended a run of `ran`,
    /// with `before` of them before it: a run that lasted clears the
    /// count, and any other adds to it.
    fn count(&self, before: u32, ran: Duration) -> u32 {
        if ran >= self.stable_after {
            0
        } else {
            before.saturating_add(1)
        }
    }

    /// When a start that is to follow `wait` is due: after the wait,
    /// lengthened at random by up to the policy's part of it.
    fn due(&self, now: Instant, wait: Duration) -> Instant {
        if self.jitter <= 0.0 {
            return now + wait;
        }

        // The standard library's hasher is seeded at random for each
        // one made, which is all the randomness this needs.

        use std::hash::{BuildHasher as _, Hasher as _};

        let drawn = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let part = (drawn % 10_000) as f32 / 10_000.0;

        now + wait + wait.mul_f32(self.jitter * part)
    }

    /// The wait before the next start after this many quick exits or
    /// failed starts in a row: the first wait after none and after the
    /// first, doubled with each one more.
    fn backoff(&self, in_a_row: u32) -> Duration {
        self.delay
            .saturating_mul(1 << in_a_row.saturating_sub(1).min(31))
            .min(self.max_delay)
    }
}

/// How a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// A child of this daemon, reaped with this status.
    Status(ExitStatus),
    /// A process adopted from a previous daemon, which has no status to
    /// give: it can only be seen to be gone.
    Gone,
    /// The process's relay exited without recording its end: whatever
    /// was left of the process was killed.
    RelayLost,
}

impl fmt::Display for Exit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status(status) => write!(formatter, "exited with {status}"),
            Self::Gone => formatter.write_str("is gone"),
            Self::RelayLost => formatter.write_str("lost its log relay and was stopped"),
        }
    }
}

/// The relay an instance runs under.
enum RelayProcess {
    /// One this daemon started.
    Child(Child),
    /// One a previous daemon started.
    Adopted,
}

/// An instance that runs under a log relay, which is its parent: the
/// relay's pid and start time name the relay, and the instance's name
/// the instance and its group.
struct Relayed {
    relay: RelayProcess,
    relay_pid: u32,
    relay_start_time: u64,
    pid: u32,
    start_time: u64,
    /// The record the relay keeps, with how the instance ended.
    record: PathBuf,
    /// Counts the reopens the relay has reported.
    reopens: tokio::sync::watch::Sender<u64>,
    /// The task reading the relay's reports, ended with it.
    reports: tokio::task::JoinHandle<()>,
}

impl Drop for Relayed {
    fn drop(&mut self) {
        self.reports.abort();
    }
}

impl Relayed {
    /// Take over the relay a previous daemon started, from what it
    /// recorded, and read its reports.
    fn adopt(relay: &RelaySpec, recorded: &InstanceRecord) -> Self {
        let reopens = tokio::sync::watch::channel(0).0;
        let reports = watch_relay(relay, recorded.index, recorded.pid, &reopens);

        Self {
            relay: RelayProcess::Adopted,
            relay_pid: recorded.relay_pid,
            relay_start_time: recorded.relay_start_time,
            pid: recorded.pid,
            start_time: recorded.start_time,
            record: relay.record(recorded.index),
            reopens,
            reports,
        }
    }

    /// Whether the relay is still running.
    fn relay_running(&mut self) -> std::io::Result<bool> {
        match &mut self.relay {
            RelayProcess::Child(child) => Ok(child.try_wait()?.is_none()),
            RelayProcess::Adopted => Ok(still_running(self.relay_pid, self.relay_start_time)),
        }
    }

    /// The pid to signal the relay by, while it is the relay.
    fn relay_pid(&self) -> Option<u32> {
        match &self.relay {
            RelayProcess::Child(child) => child.id(),
            RelayProcess::Adopted => {
                still_running(self.relay_pid, self.relay_start_time).then_some(self.relay_pid)
            }
        }
    }

    /// How the instance ended, once its relay has gone: the status the
    /// relay recorded, or, when it recorded none, the relay was lost and
    /// whatever is left of the instance is killed.
    fn ended(&self) -> Exit {
        let recorded = ProcessRecord::read(&self.record)
            .filter(|record| record.pid == self.pid && record.relay_pid == self.relay_pid);

        if let Some(status) = recorded.and_then(|record| record.status) {
            use std::os::unix::process::ExitStatusExt as _;

            return Exit::Status(ExitStatus::from_raw(status));
        }

        if still_running(self.pid, self.start_time) {
            if leads_group(self.pid) {
                signal_group(self.pid, libc::SIGKILL);
            }

            signal_process(self.pid, libc::SIGKILL);
        }

        Exit::RelayLost
    }

    /// Whether the relay has exited, without waiting, and how the
    /// instance ended if it has.
    fn try_exited(&mut self) -> std::io::Result<Option<Exit>> {
        if self.relay_running()? {
            return Ok(None);
        }

        Ok(Some(self.ended()))
    }

    /// Ask the relay to pass the stop signal on; the relay knows which.
    fn stop(&self) {
        if let Some(pid) = self.relay_pid() {
            signal_process(pid, libc::SIGTERM);
        }
    }

    /// Whether the relay exits by the deadline, waiting for it until then.
    async fn exits_by(&mut self, deadline: Instant) -> bool {
        match &mut self.relay {
            RelayProcess::Child(child) => tokio::time::timeout_at(deadline, child.wait())
                .await
                .is_ok(),
            RelayProcess::Adopted => {
                while still_running(self.relay_pid, self.relay_start_time)
                    && Instant::now() < deadline
                {
                    tokio::time::sleep(POLL_INTERVAL).await;
                }

                !still_running(self.relay_pid, self.relay_start_time)
            }
        }
    }

    /// Kill the instance and its group: the relay does it, and a relay
    /// that does not go is killed, with what is left of the instance.
    async fn kill(&mut self) {
        if let Some(pid) = self.relay_pid() {
            signal_process(pid, libc::SIGUSR2);
        }

        if self.exits_by(Instant::now() + LEFTOVER_GRACE).await {
            return;
        }

        if let Some(pid) = self.relay_pid() {
            signal_process(pid, libc::SIGKILL);
        }

        let _ = self.exits_by(Instant::now() + LEFTOVER_GRACE).await;
        let _ = self.ended();
    }

    /// Have the relay open its log again by name; gives what changes once
    /// it says it has, when it was told.
    fn reopen(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        let answer = self.reopens.subscribe();
        let pid = self.relay_pid()?;

        signal_process(pid, libc::SIGUSR1).then_some(answer)
    }
}

/// Ask the relay whose record for the instance `index` is among
/// `relay`'s files to stop its instance, when that relay still runs and
/// its record gives the instance no end: for an instance no supervisor's
/// record names, which whoever started it never came to record or to
/// stop. Gives the instance's pid when one was asked.
pub fn stop_unrecorded(relay: &RelaySpec, index: u32) -> Option<u32> {
    let record = ProcessRecord::read(&relay.record(index))?;

    if record.status.is_some() || !still_running(record.relay_pid, record.relay_start_time) {
        return None;
    }

    signal_process(record.relay_pid, libc::SIGTERM).then_some(record.pid)
}

/// How long a relay that was started has to say how the start went.
const RELAY_START_WAIT: Duration = Duration::from_secs(10);

/// Read a relay's reports from its control socket: its counts into the
/// release's total, its events to the watcher, its reopens into
/// `reopens`, and the end of its process, by `pid`, to the watcher, when
/// the relay reports it or its connection closes (issue 922). A relay
/// just started is given a moment to bind the socket.
fn watch_relay(
    relay: &RelaySpec,
    index: u32,
    pid: u32,
    reopens: &tokio::sync::watch::Sender<u64>,
) -> tokio::task::JoinHandle<()> {
    let socket = relay.control(index);
    let watcher = Arc::clone(&relay.watcher);
    let total = Arc::clone(&relay.dropped);
    let reopens = reopens.clone();

    tokio::spawn(async move {
        let mut counted = 0u64;
        let mut ended = false;

        for _ in 0..100 {
            let result = crate::relay::watch_reports(&socket, |report| match report {
                crate::relay::Report::Status(status) => {
                    let more = status.dropped.saturating_sub(counted);
                    counted = counted.max(status.dropped);
                    let sum = total.fetch_add(more, Ordering::Relaxed) + more;
                    watcher(crate::host::RelayNews::Dropped(sum));
                }
                crate::relay::Report::Event(event) => watcher(crate::host::RelayNews::Event {
                    kind: event.kind,
                    level: event.level,
                    message: event.message,
                }),
                crate::relay::Report::Reopened => reopens.send_modify(|count| *count += 1),
                crate::relay::Report::Flushed => {}
                crate::relay::Report::Ended { .. } => {
                    ended = true;
                    watcher(crate::host::RelayNews::Ended { index, pid });
                }
            })
            .await;

            // Issue 922: a relay that exits as soon as it has reaped its
            // process, with nothing left to read, can be gone before its
            // report of the end is written, as can one too old to send
            // it. Its connection closing says the same.

            if result.is_ok() {
                if !ended {
                    watcher(crate::host::RelayNews::Ended { index, pid });
                }

                return;
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
}

/// Hand each line of an instance's stream to the sink, until the stream
/// ends. A line that is not text is given with what is not replaced.
async fn read_lines(
    stream: impl tokio::io::AsyncRead + Unpin,
    index: u32,
    stderr: bool,
    sink: Sink,
) {
    let mut reader = tokio::io::BufReader::new(stream);
    let mut line = Vec::new();

    loop {
        line.clear();

        match tokio::io::AsyncBufReadExt::read_until(&mut reader, b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                (sink.0)(
                    index,
                    stderr,
                    text.trim_end_matches(['\n', '\r']).to_owned(),
                );
            }
        }
    }
}

/// A process this daemon started, or one it adopted from a previous
/// daemon. Either way it was started in a session of its own, so its
/// pid is also the id of its process group, which holds whatever it
/// started that did not leave.
///
/// Each carries the start time the kernel gives the process, 0 when it
/// could not be read. A pid is used again once its process has gone, so
/// the pid of a process this daemon does not hold as a child names it
/// only together with that time.
enum Process {
    /// A child, with the pid it was started with: its handle forgets the
    /// pid once the child has been reaped, and the group is still looked
    /// for under it then.
    Child {
        child: Child,
        pid: u32,
        start_time: u64,
    },
    /// A process a previous daemon started.
    Adopted { pid: u32, start_time: u64 },
    /// A process its log relay started, and the relay.
    Relayed(Box<Relayed>),
}

/// Whether the process recorded with this pid and start time is still
/// running: something has the pid, and it started when the recorded
/// process did. A pid whose process has another start time, or none
/// that can be read, has passed to another process, and the recorded
/// one is gone. A record with no start time has only the pid to go by.
/// Pid 0 is how a record shows an instance that had no process, and is
/// never looked for: as a pid it would name this daemon's own group.
fn still_running(pid: u32, started: u64) -> bool {
    pid != 0 && alive(pid) && (started == 0 || start_time(pid) == Some(started))
}

impl Process {
    /// The pid the process was started with, and so its group's id.
    fn pid(&self) -> u32 {
        match self {
            Self::Child { pid, .. } | Self::Adopted { pid, .. } => *pid,
            Self::Relayed(relayed) => relayed.pid,
        }
    }

    /// The start time the kernel gave the process; 0 when not known.
    fn start_time(&self) -> u64 {
        match self {
            Self::Child { start_time, .. } | Self::Adopted { start_time, .. } => *start_time,
            Self::Relayed(relayed) => relayed.start_time,
        }
    }

    /// The relay's pid and start time, for a process that has one.
    fn relay(&self) -> (u32, u64) {
        match self {
            Self::Relayed(relayed) => (relayed.relay_pid, relayed.relay_start_time),
            Self::Child { .. } | Self::Adopted { .. } => (0, 0),
        }
    }

    /// The pid to signal the process itself by. There is none for a
    /// child that has been reaped, nor for an adopted process that is no
    /// longer the one with its pid: the pid may be another process's by
    /// now, which must never be signalled.
    fn own_pid(&self) -> Option<u32> {
        match self {
            Self::Child { child, .. } => child.id(),
            Self::Adopted { pid, start_time } => still_running(*pid, *start_time).then_some(*pid),
            Self::Relayed(relayed) => {
                still_running(relayed.pid, relayed.start_time).then_some(relayed.pid)
            }
        }
    }

    /// Whether the process has exited, without waiting.
    fn try_exited(&mut self) -> std::io::Result<Option<Exit>> {
        match self {
            Self::Child { child, .. } => Ok(child.try_wait()?.map(Exit::Status)),
            Self::Adopted { pid, start_time } => {
                Ok((!still_running(*pid, *start_time)).then_some(Exit::Gone))
            }
            Self::Relayed(relayed) => relayed.try_exited(),
        }
    }

    /// Ask the process to stop: the signal to the process alone, or to
    /// its whole group. A relayed process is asked through its relay,
    /// which was started with the signal and where it goes.
    fn stop(&self, signal: i32, group: bool) {
        if let Self::Relayed(relayed) = self {
            relayed.stop();
        } else if group && self.group_is_own() {
            signal_group(self.pid(), signal);
        } else if let Some(pid) = self.own_pid() {
            signal_process(pid, signal);
        }
    }

    /// Whether the process exits by the deadline, waiting for it until
    /// then.
    async fn exits_by(&mut self, deadline: Instant) -> bool {
        match self {
            Self::Child { child, .. } => tokio::time::timeout_at(deadline, child.wait())
                .await
                .is_ok(),
            Self::Adopted { pid, start_time } => {
                while still_running(*pid, *start_time) && Instant::now() < deadline {
                    tokio::time::sleep(POLL_INTERVAL).await;
                }

                !still_running(*pid, *start_time)
            }
            Self::Relayed(relayed) => relayed.exits_by(deadline).await,
        }
    }

    /// Kill the process and everything in its group, and wait for the
    /// process to go. It is still there, so its pid, and the group under
    /// it, are its own.
    async fn kill(&mut self) {
        match self {
            Self::Child { child, pid, .. } => {
                signal_group(*pid, libc::SIGKILL);
                let _ = child.kill().await;
            }
            Self::Adopted { pid, start_time } => {
                // A process this daemon did not start is looked at once
                // more, and checked to lead its group, before anything
                // is signalled.

                if !still_running(*pid, *start_time) {
                    return;
                }

                if leads_group(*pid) {
                    signal_group(*pid, libc::SIGKILL);
                }

                signal_process(*pid, libc::SIGKILL);
                let gone_by = Instant::now() + LEFTOVER_GRACE;

                while still_running(*pid, *start_time) && Instant::now() < gone_by {
                    tokio::time::sleep(GROUP_POLL_INTERVAL).await;
                }
            }
            Self::Relayed(relayed) => relayed.kill().await,
        }
    }

    /// Kill the process and everything in its group without waiting
    /// for it to go: the next look at it sees the exit. An adopted
    /// process is looked at once more, and checked to lead its group,
    /// before anything is signalled, and a relayed one is killed by its
    /// relay.
    fn force(&self) {
        match self {
            Self::Child { pid, .. } => {
                signal_group(*pid, libc::SIGKILL);
            }
            Self::Adopted { pid, start_time } => {
                if !still_running(*pid, *start_time) {
                    return;
                }

                if leads_group(*pid) {
                    signal_group(*pid, libc::SIGKILL);
                }

                signal_process(*pid, libc::SIGKILL);
            }
            Self::Relayed(relayed) => {
                if let Some(pid) = relayed.relay_pid() {
                    signal_process(pid, libc::SIGUSR2);
                }
            }
        }
    }

    /// The process group of a process that has exited, if anything is
    /// still running in it.
    fn left_behind(&self) -> Option<u32> {
        (self.group_is_own() && signal_group(self.pid(), 0)).then(|| self.pid())
    }

    /// Whether the process group under the process's pid is the
    /// process's own. A child's is. An adopted process's is unless
    /// another process has its pid now, when a group under that id is
    /// the other's: an id is not used again while anything is left of
    /// its group.
    fn group_is_own(&self) -> bool {
        match self {
            Self::Child { .. } => true,
            Self::Adopted { pid, start_time } => !alive(*pid) || still_running(*pid, *start_time),
            Self::Relayed(relayed) => {
                !alive(relayed.pid) || still_running(relayed.pid, relayed.start_time)
            }
        }
    }

    /// Finish a stop that has been asked for: wait for the process to
    /// exit until `kill_at`, kill its whole group if it has not, and
    /// leave nothing of the group behind either way.
    async fn finish(mut self, kill_at: Instant, stop_signal: i32) {
        let group = self.pid();

        if !self.exits_by(kill_at).await {
            self.kill().await;
        }

        // The process is gone, and nothing is to be left of its group;
        // after a kill what is found there is on its way out.

        if self.group_is_own() {
            clear_group(group, kill_at, stop_signal).await;
        }
    }
}

/// Leave nothing of a process group whose leader has gone. Whatever is
/// still in it, workers that outlive their master say, is sent the stop
/// signal, and killed at `kill_at`, or after a short grace when that
/// has all but passed. A group id is not given to another group while
/// any member is left, so what answers under it is the instance's.
async fn clear_group(group: u32, kill_at: Instant, stop_signal: i32) {
    if !signal_group(group, 0) {
        return;
    }

    signal_group(group, stop_signal);
    let grace_ends = kill_at.max(Instant::now() + LEFTOVER_GRACE);

    while signal_group(group, 0) && Instant::now() < grace_ends {
        tokio::time::sleep(GROUP_POLL_INTERVAL).await;
    }

    if signal_group(group, 0) {
        signal_group(group, libc::SIGKILL);
    }
}

/// Processes an instance left running in its process group when it
/// exited, which are gone before the instance is started again.
struct Leftover {
    /// The group's id: the pid the instance's process had.
    group: u32,
    /// Whether the group has been sent SIGKILL.
    killed: bool,
    /// When what is still there is killed.
    kill_at: Instant,
}

/// One supervised instance.
pub struct Instance {
    index: u32,
    spec: InstanceSpec,
    process: Option<Process>,
    /// When the process was started, for the backoff reset.
    started: Instant,
    /// When the process was started, Unix milliseconds; 0 for one adopted
    /// from a record that did not say.
    started_unix_ms: u64,
    /// Quick exits and failed starts in a row, each after the first
    /// doubling the wait before the next start.
    quick_exits: u32,
    /// When the next start is due, after an exit.
    due: Option<Instant>,
    /// How the instance was left, when it exited and is not started
    /// again.
    left: Option<Left>,
    /// What the process that exited left running, until it has gone.
    leftover: Option<Leftover>,
    /// The stop asked of the process, until the process has gone.
    asked: Option<Asked>,
    /// Whether the instance has had a process, here or under a daemon
    /// before: its next start is then a start again.
    started_before: bool,
    /// Whether the instance is to be forgotten at the end of the check.
    removed: bool,
    /// Whether the start that is due was asked for by hand, and so is
    /// not a restart after an exit.
    by_hand: bool,
}

/// A stop asked of an instance's process.
struct Asked {
    /// When a process still there is killed.
    kill_at: Instant,
    /// Whether it has been.
    killed: bool,
    /// Whether it was killed at once, with no stop signal first, because
    /// that is what was asked for.
    at_once: bool,
    /// What the stop is for.
    why: Why,
}

/// What a stop asked of an instance's process is for, which decides what
/// follows once the process has gone.
enum Why {
    /// A restart by hand: the instance is started again at once.
    Restart,
    /// A stop by hand: the instance stays stopped.
    Stop,
    /// The instance is no longer wanted and is forgotten.
    Remove,
    /// The process failed in a way it did not show by exiting, with what
    /// it was: the exit is judged as a failure by the policy.
    Fail(Failure),
}

/// A failure a process did not show by exiting, for which it is stopped.
struct Failure {
    /// What the instance did: "was not ready within 60s".
    what: String,
    /// Whether the exit counts as a quick one however long the run was,
    /// as a failure to be ready or to answer does; one for memory is
    /// quick only as any exit is, within `stable_after` of the start
    /// (issue 1014).
    always_quick: bool,
}

impl Instance {
    fn new(index: u32, spec: InstanceSpec) -> Self {
        Self {
            index,
            spec,
            process: None,
            started: Instant::now(),
            started_unix_ms: 0,
            quick_exits: 0,
            due: None,
            left: None,
            leftover: None,
            asked: None,
            started_before: false,
            removed: false,
            by_hand: false,
        }
    }

    /// The instance's index, from 0.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The pid of the instance's process, when it has one.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(Process::pid)
    }

    /// Where the instance stands.
    pub fn state(&self) -> State {
        match (&self.process, self.left) {
            (Some(_), _) if self.asked.is_some() => State::Stopping,
            (Some(_), _) => State::Running,
            (None, Some(Left::Exited)) => State::Exited,
            (None, Some(Left::Failed)) => State::Failed,
            (None, Some(Left::Stopped)) => State::Stopped,
            (None, None) => State::Backoff {
                wait: self
                    .due
                    .map(|due| due.saturating_duration_since(Instant::now()))
                    .unwrap_or_default(),
            },
        }
    }

    /// Whether the instance's process has been asked to stop and has not
    /// gone yet.
    pub fn stopping(&self) -> bool {
        self.asked.is_some()
    }

    /// The instance's quick exits and failed starts in a row.
    pub fn quick_exits(&self) -> u32 {
        self.quick_exits
    }

    /// When the instance's process was started, Unix milliseconds; 0 for
    /// one adopted from a record that did not say.
    pub fn started_unix_ms(&self) -> u64 {
        self.started_unix_ms
    }

    /// Remove what the process left behind.
    fn clear_stale(&self) {
        for path in &self.spec.stale {
            let _ = std::fs::remove_file(path);
        }
    }

    /// As a record for the next daemon: pid 0 and no start time while
    /// the instance waits to be started.
    fn record(&self) -> InstanceRecord {
        InstanceRecord {
            index: self.index,
            pid: self.pid().unwrap_or(0),
            started_unix_ms: if self.process.is_some() {
                self.started_unix_ms
            } else {
                0
            },
            quick_exits: self.quick_exits,
            left: self.left,
            start_time: self.process.as_ref().map_or(0, Process::start_time),
            relay_pid: self.process.as_ref().map_or(0, |process| process.relay().0),
            relay_start_time: self.process.as_ref().map_or(0, |process| process.relay().1),
        }
    }
}

/// What adoption found of one instance, for the event that says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Adopted {
    /// Its process was there and is taken over, with this pid.
    Kept(u32),
    /// It ended while no daemon looked, as its relay recorded, and is
    /// started again after `wait`, as after any exit (issue 916), or
    /// left as it is where the policy does not start it again.
    Ended {
        /// How it ended.
        exit: Exit,
        /// The wait before it is started again; none when it is not.
        wait: Option<Duration>,
    },
    /// It had exited before and was not to be started again, and is
    /// left so.
    Left(Left),
    /// It was not there, with no record of how it ended, or it was
    /// waiting to be started when the record was written; it is started
    /// at once.
    Gone,
}

/// A change the supervisor reports, for the event stream.
pub struct Report {
    /// The event type.
    pub kind: &'static str,
    /// Its level.
    pub level: &'static str,
    /// What happened.
    pub message: String,
    /// For the report of an exit, whether it was a clean one.
    pub outcome: Option<Outcome>,
    /// The instance it is about, when it is about one.
    pub index: Option<u32>,
    /// What changed, for a user that keeps counts and a history.
    pub change: Change,
}

/// What a report says changed for its instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Nothing a count is kept of.
    None,
    /// Its process exited by itself after a run of this long.
    Exited(Duration),
    /// A process was started for it, after an exit of its own when
    /// `again`.
    Started {
        /// Whether the start followed an exit the program made.
        again: bool,
    },
}

impl Report {
    /// A report that is of no one instance's exit or start.
    pub fn new(kind: &'static str, level: &'static str, message: String) -> Self {
        Self {
            kind,
            level,
            message,
            outcome: None,
            index: None,
            change: Change::None,
        }
    }

    /// The report as one about the instance with `index`.
    fn of(mut self, index: u32, change: Change) -> Self {
        self.index = Some(index);
        self.change = change;
        self
    }
}

/// The instances as recorded for the next daemon.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Record {
    /// Each instance, in the order they were started in.
    pub instances: Vec<InstanceRecord>,
}

/// One instance as recorded.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InstanceRecord {
    /// The instance's index, from 0.
    pub index: u32,
    /// Its pid; 0 while it waits to be started.
    pub pid: u32,
    /// When its process was started, Unix milliseconds; 0 when not known.
    #[serde(default)]
    pub started_unix_ms: u64,
    /// Its exits and failed starts in a row, so that the waits between
    /// starts carry on under the next daemon.
    #[serde(default)]
    pub quick_exits: u32,
    /// How it was left, for one that exited and is not started again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Left>,
    /// The start time the kernel gives its process, which with the pid
    /// names the process: a number to compare for equality and nothing
    /// else (clock ticks since boot on Linux, microseconds on macOS).
    /// 0 when it is not known: there is no process, it could not be
    /// read, or the record was written before it was kept.
    #[serde(default)]
    pub start_time: u64,
    /// The pid of the log relay the process runs under; 0 for a process
    /// started without one.
    #[serde(default)]
    pub relay_pid: u32,
    /// The relay's start time, which with its pid names it.
    #[serde(default)]
    pub relay_start_time: u64,
}

/// How many of an instance's exits are kept for its status.
const HISTORY: usize = 5;

/// The file among an instance's runtime files its last exits are kept
/// in, for the daemon that takes the instances over.
pub const EXITS: &str = "exits.toml";

/// The last exits as kept in [`EXITS`].
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct KeptExits {
    #[serde(default)]
    instance: Vec<KeptInstance>,
}

/// One instance's last exits, oldest first.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct KeptInstance {
    index: u32,
    exits: Vec<KeptExit>,
}

/// One exit: when, Unix milliseconds, and what happened.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct KeptExit {
    at_unix_ms: u64,
    what: String,
}

/// The last exits of each instance, for `service status` and `release
/// show` (issues 1010 and 1014), kept in [`EXITS`] in a directory of
/// runtime files so that the daemon that takes the instances over has
/// them too. Each is the exit's report up to what follows it, with how
/// long the instance ran: "went over its hard limit of 200MB (pss 230MB)
/// and was stopped (exited with signal: 15 (SIGTERM)) after 2h 10m".
#[derive(Debug, Default)]
pub struct History {
    exits: std::collections::BTreeMap<u32, std::collections::VecDeque<(u64, String)>>,
    files: PathBuf,
}

impl History {
    /// The exits kept in `files`; none when the file is not there or
    /// cannot be read, since they are only shown.
    pub fn read(files: &Path) -> Self {
        let kept: KeptExits = std::fs::read_to_string(files.join(EXITS))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();

        let exits = kept
            .instance
            .into_iter()
            .map(|instance| {
                let skip = instance.exits.len().saturating_sub(HISTORY);
                (
                    instance.index,
                    instance
                        .exits
                        .into_iter()
                        .skip(skip)
                        .map(|exit| (exit.at_unix_ms, exit.what))
                        .collect(),
                )
            })
            .collect();

        Self {
            exits,
            files: files.to_owned(),
        }
    }

    /// No exits, for instances started from nothing: what was kept in
    /// `files` before is removed.
    pub fn fresh(files: &Path) -> Self {
        let _ = std::fs::remove_file(files.join(EXITS));

        Self {
            exits: Default::default(),
            files: files.to_owned(),
        }
    }

    /// Add the exits among a check's reports, and keep them when there
    /// were any.
    pub fn record(&mut self, reports: &[Report]) {
        let now_unix_ms = crate::model::now_unix_ms();
        let mut exited = false;

        for report in reports {
            let (Some(index), Change::Exited(ran)) = (report.index, report.change) else {
                continue;
            };

            let said = report.message.split(';').next().unwrap_or_default();
            let said = said
                .strip_prefix(&format!("instance {index} "))
                .unwrap_or(said);
            let ran = Duration::from_millis((ran.as_millis() as u64).div_ceil(100) * 100);
            let exits = self.exits.entry(index).or_default();
            exits.push_back((
                now_unix_ms,
                format!("{said} after {}", muru_config::format_duration(ran)),
            ));

            while exits.len() > HISTORY {
                exits.pop_front();
            }

            exited = true;
        }

        if exited {
            self.write();
        }
    }

    /// The last exits of the instance with `index`, oldest first: when,
    /// Unix milliseconds, and what was said.
    pub fn of(&self, index: u32) -> Vec<(u64, String)> {
        self.exits
            .get(&index)
            .map(|exits| exits.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Keep the exits, written beside the file and renamed over it. A
    /// failure is not reported: the exits are in the events, and this
    /// copy is only for a status.
    fn write(&self) {
        let kept = KeptExits {
            instance: self
                .exits
                .iter()
                .map(|(index, exits)| KeptInstance {
                    index: *index,
                    exits: exits
                        .iter()
                        .map(|(at_unix_ms, what)| KeptExit {
                            at_unix_ms: *at_unix_ms,
                            what: what.clone(),
                        })
                        .collect(),
                })
                .collect(),
        };

        let Ok(text) = toml::to_string(&kept) else {
            return;
        };

        let path = self.files.join(EXITS);
        let beside = self.files.join(format!("{EXITS}.new"));

        if std::fs::write(&beside, text).is_ok() {
            let _ = std::fs::rename(&beside, &path);
        }
    }
}

/// The instances of one supervised program.
pub struct Supervisor {
    spec: Spec,
    policy: RestartPolicy,
    instances: Vec<Instance>,
    /// What adoption found of each instance, in order; empty for
    /// instances this daemon started.
    adopted: Vec<Adopted>,
}

impl Supervisor {
    /// Start an instance for each of `instances`, indexed from 0 in that
    /// order. When one cannot be started, those started before it are
    /// stopped, with `stop_within` to stop in before they are killed,
    /// so a start that fails leaves nothing running.
    pub async fn start(
        spec: Spec,
        policy: RestartPolicy,
        instances: Vec<InstanceSpec>,
        stop_within: Duration,
    ) -> anyhow::Result<Self> {
        let instances = (spec.first_index..)
            .zip(instances)
            .map(|(index, instance)| Instance::new(index, instance))
            .collect();
        let mut supervisor = Self {
            spec,
            policy,
            instances,
            adopted: Vec::new(),
        };

        for position in 0..supervisor.instances.len() {
            if let Err(error) = supervisor.spawn(position).await {
                supervisor.stop_until(Instant::now() + stop_within).await;
                return Err(error);
            }
        }

        Ok(supervisor)
    }

    /// Take over the instances a previous daemon recorded, each of
    /// `instances` matching the record's instance at the same place.
    ///
    /// Adoption is instance by instance. One whose process is still
    /// there is taken over: it is stopped with signals rather than
    /// waited for, and when it exits it is started again as a child of
    /// this daemon. One whose relay recorded how it ended while no
    /// daemon was looking has its exit counted here, as `check` counts
    /// one, and waits as long before it is started again, so that the
    /// exit is reported once, by adoption, and not again by the first
    /// check (issue 916). One that is not there with no such record, or
    /// was waiting to be started when the record was written (pid 0),
    /// is due at once, so the next `check` starts it. One the record
    /// says exited and was not to be started again is left so.
    /// `adopted` says which each was. Only a record that names no
    /// instance is refused.
    ///
    /// The waits between starts carry on as if the daemon had not
    /// changed: an instance's exits in a row are as recorded, and one
    /// that is taken over has been running since its recorded start, so
    /// a run that has lasted is still a recovery.
    ///
    /// A process is there when something has the recorded pid and its
    /// start time is the recorded one. A pid whose process started at
    /// another time, or whose start time cannot be read, has passed to
    /// another process: the instance is not there, and that process is
    /// never signalled. A record with no start time for an instance has
    /// only the pid to go by, so its user should have other grounds for
    /// believing it, and clear the pid of one it does not believe.
    pub fn adopt(
        spec: Spec,
        policy: RestartPolicy,
        instances: Vec<InstanceSpec>,
        record: &Record,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(!record.instances.is_empty(), "no instances were recorded");
        anyhow::ensure!(
            instances.len() == record.instances.len(),
            "{} instances were recorded, not {}",
            record.instances.len(),
            instances.len()
        );
        let now = Instant::now();
        let now_unix_ms = crate::model::now_unix_ms();
        let mut found = Vec::with_capacity(instances.len());

        // How long a recorded process has run, by the wall clock; a
        // record that does not say when it started gives none.

        let since = |recorded: &InstanceRecord| {
            let run = match recorded.started_unix_ms {
                0 => Duration::ZERO,
                started => Duration::from_millis(now_unix_ms.saturating_sub(started)),
            };

            now.checked_sub(run).unwrap_or(now)
        };

        let instances = record
            .instances
            .iter()
            .zip(instances)
            .map(|(recorded, instance)| {
                let mut instance = Instance {
                    quick_exits: recorded.quick_exits,
                    started_before: recorded.pid != 0 || recorded.quick_exits != 0,
                    ..Instance::new(recorded.index, instance)
                };

                // One that was not to be started again still is not.

                if let Some(left) = recorded.left.filter(|_| recorded.pid == 0) {
                    found.push(Adopted::Left(left));

                    return Instance {
                        left: Some(left),
                        ..instance
                    };
                }

                // A process under a relay is the relay's to report on: one
                // that ended while no daemon looked has the status the
                // relay recorded, and its exit counts as `check` counts
                // one, the run since its recorded start deciding whether
                // the waits start over.

                if let Some(relay) = spec.relay.as_ref().filter(|_| recorded.relay_pid != 0) {
                    let mut relayed = Relayed::adopt(relay, recorded);
                    let running = relayed.relay_running().unwrap_or(false);

                    if !running {
                        let exit = relayed.ended();
                        let ran = now.saturating_duration_since(since(recorded));
                        instance.quick_exits = policy.count(instance.quick_exits, ran);

                        let wait = match policy.restart_after(&exit, instance.quick_exits) {
                            Verdict::Restart(wait) => {
                                instance.due = Some(policy.due(now, wait));
                                Some(wait)
                            }
                            Verdict::Leave(left) => {
                                instance.left = Some(left);
                                None
                            }
                            Verdict::GiveUp => {
                                instance.left = Some(Left::Failed);
                                None
                            }
                        };

                        found.push(Adopted::Ended { exit, wait });
                        return instance;
                    }

                    found.push(Adopted::Kept(recorded.pid));

                    return Instance {
                        process: Some(Process::Relayed(Box::new(relayed))),
                        started: since(recorded),
                        started_unix_ms: recorded.started_unix_ms,
                        ..instance
                    };
                }

                if still_running(recorded.pid, recorded.start_time) {
                    found.push(Adopted::Kept(recorded.pid));

                    Instance {
                        process: Some(Process::Adopted {
                            pid: recorded.pid,
                            start_time: recorded.start_time,
                        }),
                        started: since(recorded),
                        started_unix_ms: recorded.started_unix_ms,
                        ..instance
                    }
                } else {
                    found.push(Adopted::Gone);

                    Instance {
                        due: Some(now),
                        ..instance
                    }
                }
            })
            .collect();

        Ok(Self {
            spec,
            policy,
            instances,
            adopted: found,
        })
    }

    /// Start one instance's process, under its relay when the spec has
    /// one.
    async fn spawn(&mut self, position: usize) -> anyhow::Result<()> {
        // What is decided at each start is asked for before anything is
        // touched, so a start that has none leaves things as they were.

        let fresh = match &self.spec.start_env {
            Some(source) => (source.0)().await.map_err(StartEnvError)?,
            None => Vec::new(),
        };

        let instance = &self.instances[position];

        // An instance that crashed leaves its files behind, a socket it
        // bound above all, which the next one could not start beside.

        instance.clear_stale();

        let arguments = &instance.spec.command;
        let program = Path::new(&arguments[0]);

        // A relative path with a directory in it is taken from the
        // working directory, which is what an operator writing
        // `.venv/bin/gunicorn` means; a bare name is found on PATH.

        let program = if program.is_relative() && program.components().count() > 1 {
            self.spec.cwd.join(program)
        } else {
            program.to_path_buf()
        };

        if let Some(relay) = self.spec.relay.clone() {
            let process = self
                .spawn_relayed(position, &relay, &program, fresh)
                .await?;
            let instance = &mut self.instances[position];
            instance.process = Some(Process::Relayed(Box::new(process)));
            instance.started = Instant::now();
            instance.started_unix_ms = crate::model::now_unix_ms();
            instance.due = None;
            instance.left = None;
            instance.started_before = true;
            return Ok(());
        }

        // Without a relay, output goes to the log file itself, not
        // through this process, unless whoever supervises takes the
        // lines, when each stream is a pipe read here.

        let mut command = Command::new(&program);

        if self.spec.sink.is_some() {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
        } else {
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.spec.log)
                .with_context(|| format!("opening {}", self.spec.log.display()))?;
            command.stdout(log.try_clone()?).stderr(log);
        }

        command
            .args(&arguments[1..])
            .current_dir(&self.spec.cwd)
            .stdin(Stdio::null())
            .env_clear()
            .envs(self.spec.env.iter().cloned())
            .envs(instance.spec.env.iter().cloned())
            .envs(fresh)
            .envs(crate::instance::variables());
        crate::host::own_session(&mut command, self.spec.identity);
        crate::host::raise_oom_score(command.as_std_mut());
        let mut child = command
            .spawn()
            .with_context(|| format!("starting {}", program.display()))?;
        let pid = child
            .id()
            .with_context(|| format!("{} started with no pid", program.display()))?;

        // Each stream is read to its end on a task of its own, which
        // ends when the last process holding the pipe has gone.

        if let Some(sink) = &self.spec.sink {
            let index = instance.index;

            if let Some(out) = child.stdout.take() {
                tokio::spawn(read_lines(out, index, false, sink.clone()));
            }

            if let Some(error) = child.stderr.take() {
                tokio::spawn(read_lines(error, index, true, sink.clone()));
            }
        }

        let instance = &mut self.instances[position];
        instance.process = Some(Process::Child {
            child,
            pid,
            start_time: start_time(pid).unwrap_or(0),
        });
        instance.started = Instant::now();
        instance.started_unix_ms = crate::model::now_unix_ms();
        instance.due = None;
        instance.left = None;
        instance.started_before = true;
        Ok(())
    }

    /// Start the relay of the instance at `position`, which starts the
    /// instance's `program`, and wait for it to say how that went. The
    /// relay runs in a session of its own, as whom the instance runs as,
    /// with the instance's environment and working directory, and its own
    /// failure to start goes to the log. `fresh` is what this start's
    /// environment has over the shared one and the instance's own.
    async fn spawn_relayed(
        &self,
        position: usize,
        relay: &RelaySpec,
        program: &Path,
        fresh: Vec<(String, String)>,
    ) -> anyhow::Result<Relayed> {
        let instance = &self.instances[position];
        let index = instance.index;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.spec.log)
            .with_context(|| format!("opening {}", self.spec.log.display()))?;
        let record = relay.record(index);
        let _ = std::fs::remove_file(&record);

        let mut command = Command::new(&relay.executable);
        command
            .arg("relay")
            .arg("run")
            .arg("--control")
            .arg(relay.control(index))
            .arg("--record")
            .arg(&record)
            .arg("--log-file")
            .arg(&self.spec.log)
            .arg("--queue")
            .arg(relay.settings.queue.to_string())
            .arg("--on-overflow")
            .arg(relay.settings.overflow.as_str())
            .arg("--release")
            .arg(&relay.release)
            .arg("--tag")
            .arg(format!("muru.{}[{index}]: ", relay.kind))
            .arg("--stdout-tag")
            .arg(format!("muru.{}[{index}].stdout: ", relay.kind))
            .arg("--name")
            .arg(format!("{} {index}", relay.kind))
            .arg("--stop-signal")
            .arg(self.spec.stop_signal.to_string());

        if self.spec.stop_group {
            command.arg("--stop-group");
        }

        command
            .arg("--")
            .arg(program)
            .args(&instance.spec.command[1..])
            .current_dir(&self.spec.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log)
            .env_clear()
            .envs(self.spec.env.iter().cloned())
            .envs(instance.spec.env.iter().cloned())
            .envs(fresh)
            .envs(crate::instance::variables());
        crate::host::own_session(&mut command, self.spec.identity);

        let mut child = command.spawn().context("running muructl relay")?;
        let relay_pid = child.id().unwrap_or(0);

        // The relay says, in one line, what it started or why it could
        // not; a relay that says nothing in time is killed.

        let mut line = String::new();

        let said = match child.stdout.take() {
            Some(out) => {
                let mut out = tokio::io::BufReader::new(out);
                tokio::time::timeout(RELAY_START_WAIT, out.read_line(&mut line)).await
            }
            None => Ok(Ok(0)),
        };

        let started = match said {
            Ok(Ok(_)) => serde_json::from_str::<ProcessRecord>(line.trim_end()).ok(),
            _ => None,
        };

        let Some(started) = started.filter(|started| started.error.is_none() && started.pid != 0)
        else {
            let _ = child.start_kill();
            let _ = child.wait().await;
            anyhow::bail!(
                "{}",
                serde_json::from_str::<ProcessRecord>(line.trim_end())
                    .ok()
                    .and_then(|started| started.error)
                    .unwrap_or_else(|| format!(
                        "starting {}: its log relay did not start it",
                        program.display()
                    ))
            );
        };

        let reopens = tokio::sync::watch::channel(0).0;
        let reports = watch_relay(relay, index, started.pid, &reopens);

        Ok(Relayed {
            relay: RelayProcess::Child(child),
            relay_pid,
            relay_start_time: started.relay_start_time,
            pid: started.pid,
            start_time: started.start_time,
            record,
            reopens,
            reports,
        })
    }

    /// Whether the process of the instance at `position` has exited,
    /// without waiting, and how. An instance with no process has not.
    pub fn try_exited(&mut self, position: usize) -> std::io::Result<Option<Exit>> {
        match &mut self.instances[position].process {
            Some(process) => process.try_exited(),
            None => Ok(None),
        }
    }

    /// Reap instances that exited and start again those whose wait has
    /// passed, with what happened for the event stream. An exit the
    /// policy does not follow with a start leaves the instance as it is.
    ///
    /// An instance is not started beside what the one before it left
    /// running. Processes still in the group of an instance that exited
    /// are sent the stop signal when the exit is seen, and have the wait
    /// before the next start to go in, or the policy's first wait when
    /// there is no start to come. Any still there when the wait ends are
    /// killed, and the start is put off to the next check.
    pub async fn check(&mut self) -> Vec<Report> {
        let now = Instant::now();
        let mut reports = Vec::new();

        for position in 0..self.instances.len() {
            // A process asked to stop for a restart that is still there
            // when its time is up is killed, once; the exit is seen by
            // this check or the next.

            let instance = &mut self.instances[position];

            if let (Some(asked), Some(process)) = (&mut instance.asked, &instance.process)
                && !asked.killed
                && asked.kill_at <= now
            {
                process.force();
                asked.killed = true;
            }

            if let Some(exit) = self.try_exited(position).ok().flatten() {
                let instance = &mut self.instances[position];
                let left_behind = instance
                    .process
                    .take()
                    .and_then(|process| process.left_behind());

                if let Some(group) = left_behind {
                    signal_group(group, self.spec.stop_signal);
                }

                // An exit that was asked for is no judgement on the
                // program: it counts as no quick exit and the policy is
                // not asked, unless the stop was itself for a failure.

                match instance.asked.take() {
                    None => reports.extend(self.exited(position, exit, left_behind, now, None)),
                    Some(Asked {
                        why: Why::Fail(failure),
                        ..
                    }) => reports.extend(self.exited(
                        position,
                        exit,
                        left_behind,
                        now,
                        Some(&failure),
                    )),
                    Some(asked) => {
                        reports.extend(self.stopped(position, exit, left_behind, now, &asked));
                    }
                }
            }

            let instance = &mut self.instances[position];

            if instance.process.is_some() {
                continue;
            }

            // A group that has emptied is forgotten at once: its id may
            // be given to another group from then on.

            if instance
                .leftover
                .as_ref()
                .is_some_and(|leftover| !signal_group(leftover.group, 0))
            {
                instance.leftover = None;
            }

            let waited = match &instance.leftover {
                Some(leftover) if instance.due.is_none() => leftover.kill_at <= now,
                _ => instance.due.is_some_and(|due| due <= now),
            };

            if !waited {
                continue;
            }

            // What is left after the wait is killed, once, and the start
            // waits for the next check, by when it has gone.

            if let Some(leftover) = &mut instance.leftover
                && !leftover.killed
            {
                signal_group(leftover.group, libc::SIGKILL);
                leftover.killed = true;
                tracing::warn!(
                    instance = instance.index,
                    group = leftover.group,
                    "processes an instance left behind did not stop and were killed"
                );
                continue;
            }

            instance.leftover = None;

            if instance.due.is_none() {
                continue;
            }

            let index = instance.index;
            let again = instance.started_before;
            let by_hand = std::mem::take(&mut instance.by_hand);
            let after_exit = again && !by_hand;

            match self.spawn(position).await {
                Ok(()) => reports.push(
                    Report::new(
                        self.spec.events.started,
                        "info",
                        format!(
                            "instance {index} started{} (pid {})",
                            if again { " again" } else { "" },
                            self.instances[position].pid().unwrap_or(0)
                        ),
                    )
                    .of(index, Change::Started { again: after_exit }),
                ),
                Err(error) => {
                    // A start that fails counts as a quick exit does.

                    let instance = &mut self.instances[position];
                    instance.quick_exits = instance.quick_exits.saturating_add(1);
                    let verdict = self.policy.again(instance.quick_exits);

                    let what = match verdict {
                        Verdict::Restart(wait) => {
                            instance.due = Some(self.policy.due(now, wait));
                            format!("trying again in {}", muru_config::format_duration(wait))
                        }
                        Verdict::Leave(_) | Verdict::GiveUp => {
                            instance.due = None;
                            instance.left = Some(Left::Failed);
                            "it is not tried again".to_owned()
                        }
                    };

                    let said = format!("could not be started: {error:#}");
                    reports.push(
                        Report::new(
                            self.spec.events.failed,
                            "error",
                            format!("instance {index} {said}; {what}"),
                        )
                        .of(index, Change::None),
                    );
                    reports.extend(self.loop_report(position, verdict, &said));
                }
            }
        }

        // An instance that was to be forgotten is, once nothing of it is
        // left to stop.

        self.instances
            .retain(|instance| !(instance.removed && instance.leftover.is_none()));
        reports
    }

    /// The process of the instance at `position` has gone as it was
    /// asked to, for a restart, a stop or its removal: the instance is
    /// due at once, or stays stopped, and no quick exit is counted.
    fn stopped(
        &mut self,
        position: usize,
        exit: Exit,
        left_behind: Option<u32>,
        now: Instant,
        asked: &Asked,
    ) -> Vec<Report> {
        let instance = &mut self.instances[position];
        let index = instance.index;

        // What it left behind has the policy's first wait to go in, as
        // after an exit of its own.

        let cleared = match left_behind {
            Some(_) => now + self.policy.delay,
            None => now,
        };

        instance.quick_exits = 0;
        instance.leftover = left_behind.map(|group| Leftover {
            group,
            killed: false,
            kill_at: cleared,
        });

        let mut reports = Vec::new();

        if let Why::Restart = asked.why {
            instance.due = Some(cleared);
            instance.by_hand = true;
            reports.push(
                Report::new(
                    self.spec.events.exited,
                    "info",
                    format!("instance {index} stopped for a restart ({exit})"),
                )
                .of(index, Change::None),
            );
            return reports;
        }

        instance.due = None;
        instance.left = Some(Left::Stopped);
        instance.removed = matches!(asked.why, Why::Remove);

        if asked.killed {
            reports.push(
                Report::new(
                    self.spec.events.killed,
                    "warning",
                    match asked.at_once {
                        true => format!("instance {index} was killed, as was asked"),
                        false => format!(
                            "instance {index} did not stop in the time it had and was killed"
                        ),
                    },
                )
                .of(index, Change::None),
            );
        }

        reports.push(
            Report::new(
                self.spec.events.stopped,
                "info",
                format!("instance {index} stopped ({exit})"),
            )
            .of(index, Change::None),
        );
        reports
    }

    /// Judge an exit of its own of the instance at `position`, whose
    /// process has been taken from it: count it, ask the policy, and set
    /// the instance to wait for its next start or leave it as it is.
    /// Gives the report of the exit, and the one that makes a crash loop
    /// loud where there is one.
    ///
    /// With `failure`, the process was stopped for a failure it did not
    /// show by exiting, such as not being ready in time: the exit is a
    /// failure whatever its status, a quick one however long the run
    /// unless it was for memory (issue 1014), and the report says what
    /// the failure was.
    fn exited(
        &mut self,
        position: usize,
        exit: Exit,
        left_behind: Option<u32>,
        now: Instant,
        failure: Option<&Failure>,
    ) -> Vec<Report> {
        let instance = &mut self.instances[position];
        let index = instance.index;
        let ran = now.saturating_duration_since(instance.started);
        let clean = failure.is_none() && self.policy.clean(&exit);

        instance.quick_exits = match failure {
            Some(failure) if failure.always_quick => instance.quick_exits.saturating_add(1),
            Some(_) | None => self.policy.count(instance.quick_exits, ran),
        };

        // A program that put itself in the background: its leader left
        // cleanly and at once, and what it started runs on. Starting it
        // again would only start another beside what the last one left.

        if self.policy.foreground
            && clean
            && left_behind.is_some()
            && ran < self.policy.stable_after
        {
            instance.left = Some(Left::Failed);
            instance.leftover = left_behind.map(|group| Leftover {
                group,
                killed: false,
                kill_at: now + self.policy.delay,
            });

            return vec![Report {
                kind: self.spec.events.daemonised,
                level: "error",
                message: format!(
                    "instance {index} put itself in the background: it {exit} at once and \
                         left processes running, which are being stopped; it is not started \
                         again, and has to be run in the foreground"
                ),
                outcome: Some(Outcome::Failed),
                index: Some(index),
                change: Change::Exited(ran),
            }];
        }

        let verdict = match failure {
            Some(_) if self.policy.mode == RestartMode::Never => Verdict::Leave(Left::Failed),
            Some(_) => self.policy.again(instance.quick_exits),
            None => self.policy.restart_after(&exit, instance.quick_exits),
        };

        let outcome = if clean {
            Outcome::Clean
        } else {
            Outcome::Failed
        };

        let (level, what) = match verdict {
            Verdict::Restart(wait) => {
                instance.due = Some(self.policy.due(now, wait));
                (
                    "warning",
                    format!(
                        "starting it again in {}",
                        muru_config::format_duration(wait)
                    ),
                )
            }
            Verdict::Leave(left) => {
                instance.left = Some(left);
                (
                    match left {
                        Left::Exited | Left::Stopped => "info",
                        Left::Failed => "error",
                    },
                    format!(
                        "it is not started again (restart policy {})",
                        self.policy.mode
                    ),
                )
            }
            Verdict::GiveUp => {
                instance.left = Some(Left::Failed);
                ("error", "it is not started again".to_owned())
            }
        };

        instance.leftover = left_behind.map(|group| Leftover {
            group,
            killed: false,
            kill_at: instance.due.unwrap_or(now + self.policy.delay),
        });

        let said = match failure {
            Some(failure) => format!("{} and was stopped ({exit})", failure.what),
            None => exit.to_string(),
        };

        let mut reports = vec![Report {
            kind: self.spec.events.exited,
            level,
            message: format!(
                "instance {index} {said}{}; {what}",
                if left_behind.is_some() {
                    ", leaving processes behind that are being stopped"
                } else {
                    ""
                },
            ),
            outcome: Some(outcome),
            index: Some(index),
            change: Change::Exited(ran),
        }];
        reports.extend(self.loop_report(position, verdict, &said));
        reports
    }

    /// Restart the instance at `position` by hand. Its process is asked
    /// to stop, as a stop of the whole asks it, and killed with its
    /// group if it is still there at `kill_at`; the check that sees it
    /// gone starts it again, without the wait an exit of its own has
    /// and without counting one. An instance with no process, waiting
    /// for a start or left by the policy, is due at once and starts
    /// with its count of quick exits cleared, which is how one the
    /// policy gave up on is started again.
    pub fn restart(&mut self, position: usize, kill_at: Instant) {
        let instance = &mut self.instances[position];

        match &instance.process {
            Some(process) => {
                // With no time to stop in, the stop signal is skipped:
                // a process that takes it quickly would otherwise have
                // stopped by itself before it was killed.

                let at_once = kill_at <= Instant::now();

                if at_once {
                    process.force();
                } else {
                    process.stop(self.spec.stop_signal, self.spec.stop_group);
                }

                instance.asked = Some(Asked {
                    kill_at,
                    killed: at_once,
                    at_once,
                    why: Why::Restart,
                });
            }
            None => {
                instance.left = None;
                instance.quick_exits = 0;
                instance.due = Some(Instant::now());
                instance.by_hand = true;
            }
        }
    }

    /// Start the instance at `position` now, if it has no process: one
    /// that waits for a start, and one that is stopped or was left by
    /// the policy, with its count of quick exits cleared. Says whether
    /// there was anything to start.
    pub fn start_instance(&mut self, position: usize) -> bool {
        let instance = &mut self.instances[position];

        if instance.process.is_some() {
            return false;
        }

        instance.left = None;
        instance.quick_exits = 0;
        instance.due = Some(Instant::now());
        instance.by_hand = true;
        true
    }

    /// Ask the process of the instance at `position` to stop, for
    /// `why`, to be killed with its group at `kill_at` if it is still
    /// there. An instance with no process is stopped already: a start
    /// that was due is no longer.
    fn ask(&mut self, position: usize, kill_at: Instant, why: Why) {
        let instance = &mut self.instances[position];

        match &instance.process {
            Some(process) => {
                // A stop already asked for keeps the earlier of the two
                // times, and takes the later reason.

                // With no time to stop in, the stop signal is skipped and
                // the process killed at once.

                let at_once = kill_at <= Instant::now();
                let already = instance.asked.as_ref().is_some_and(|asked| asked.killed);

                let kill_at = match &instance.asked {
                    Some(asked) => asked.kill_at.min(kill_at),
                    None if at_once => kill_at,
                    None => {
                        process.stop(self.spec.stop_signal, self.spec.stop_group);
                        kill_at
                    }
                };

                if at_once && !already {
                    process.force();
                }

                instance.asked = Some(Asked {
                    kill_at,
                    killed: already || at_once,
                    at_once: at_once && !already,
                    why,
                });
            }
            None => {
                instance.due = None;
                instance.quick_exits = 0;
                instance.removed = matches!(why, Why::Remove);

                if !matches!(why, Why::Fail(_)) {
                    instance.left = Some(Left::Stopped);
                }
            }
        }
    }

    /// Stop the instance at `position` by hand: its process is asked to
    /// stop and killed with its group at `kill_at`, and the instance
    /// stays stopped until it is started by hand.
    pub fn stop(&mut self, position: usize, kill_at: Instant) {
        self.ask(position, kill_at, Why::Stop);
    }

    /// Stop the process of the instance at `position` for a failure it
    /// did not show by exiting, which `failure` names as what the
    /// instance did ("was not ready within 60s"): once it has gone the
    /// policy judges a failure and a quick exit.
    pub fn fail(&mut self, position: usize, kill_at: Instant, failure: String) {
        if self.instances[position].process.is_some() {
            let failure = Failure {
                what: failure,
                always_quick: true,
            };
            self.ask(position, kill_at, Why::Fail(failure));
        }
    }

    /// Stop the process of the instance at `position` for its memory, as
    /// `fail` does, with `failure` naming what it held (issue 1014): the
    /// policy judges a failure, which counts as a quick exit only as any
    /// exit does, within `stable_after` of the start, so one that leaks
    /// slowly is started again after the first wait.
    pub fn fail_for_memory(&mut self, position: usize, kill_at: Instant, failure: String) {
        if self.instances[position].process.is_some() {
            let failure = Failure {
                what: failure,
                always_quick: false,
            };
            self.ask(position, kill_at, Why::Fail(failure));
        }
    }

    /// Add an instance after the last, to be started by the next check.
    pub fn add(&mut self, spec: InstanceSpec) {
        let index = self
            .instances
            .last()
            .map_or(0, |instance| instance.index + 1);
        let mut instance = Instance::new(index, spec);
        instance.due = Some(Instant::now());
        self.instances.push(instance);
    }

    /// Stop the last instance, as `stop` does, and forget it once it has
    /// gone. Says whether there was one that is not already going.
    pub fn remove_last(&mut self, kill_at: Instant) -> bool {
        // One already asked to go is passed over, so that a second call
        // takes the one before it.

        let going = |instance: &Instance| {
            instance.removed
                || matches!(
                    instance.asked,
                    Some(Asked {
                        why: Why::Remove,
                        ..
                    })
                )
        };

        let Some(position) = self.instances.iter().rposition(|instance| !going(instance)) else {
            return false;
        };

        self.ask(position, kill_at, Why::Remove);
        true
    }

    /// Give the instance at `position` what its next process starts
    /// with: the one it has, if any, runs on as it was started.
    pub fn respecify(&mut self, position: usize, spec: InstanceSpec) {
        if let Some(instance) = self.instances.get_mut(position) {
            instance.spec = spec;
        }
    }

    /// Give every instance the environment its next process starts
    /// from, apart from its own variables.
    pub fn set_env(&mut self, env: Vec<(String, String)>) {
        self.spec.env = env;
    }

    /// Follow another policy from now on: the exits to come are judged
    /// by it, and the waits already under way are left as they are.
    pub fn set_policy(&mut self, policy: RestartPolicy) {
        self.policy = policy;
    }

    /// Send a signal to the process of the instance at `position`, and
    /// give its pid when it was sent. The process is checked to be the
    /// instance's own first, by its pid and start time.
    pub fn signal(&self, position: usize, signal: i32) -> Option<u32> {
        let process = self.instances.get(position)?.process.as_ref()?;
        let pid = process.own_pid()?;
        signal_process(pid, signal).then_some(pid)
    }

    /// Supervise `instances`, indexed from 0, with none of them started:
    /// each is stopped until `start_instance` is called for it.
    pub fn idle(spec: Spec, policy: RestartPolicy, instances: Vec<InstanceSpec>) -> Self {
        let instances = (spec.first_index..)
            .zip(instances)
            .map(|(index, instance)| Instance {
                left: Some(Left::Stopped),
                ..Instance::new(index, instance)
            })
            .collect();

        Self {
            spec,
            policy,
            instances,
            adopted: Vec::new(),
        }
    }

    /// What makes a crash loop loud, after the quick exit or failed start
    /// that `verdict` was given for, which `last` says as the exit's
    /// report does: that the instance is crash looping, once, when its
    /// quick exits in a row reach `CRASH_LOOP_AFTER` and it is still to
    /// be started again, or that it has been given up on. Either names
    /// the last exit, so that one stopped for memory or for not
    /// answering says so there too (issue 1014).
    fn loop_report(&self, position: usize, verdict: Verdict, last: &str) -> Option<Report> {
        let instance = &self.instances[position];
        let within = muru_config::format_duration(self.policy.stable_after);

        match verdict {
            Verdict::Restart(_) if instance.quick_exits == CRASH_LOOP_AFTER => Some(Report::new(
                self.spec.events.crash_looping,
                "error",
                format!(
                    "instance {} is crash looping: it has exited or failed to start {} times in \
                     a row, each within {within} of starting, the last time because it {last}; it \
                     is started again after waits of up to {}{}",
                    instance.index,
                    instance.quick_exits,
                    muru_config::format_duration(self.policy.max_delay),
                    match self.policy.give_up_after {
                        Some(limit) => format!(", and left failed after {limit} in a row"),
                        None => " until it stays up".to_owned(),
                    }
                ),
            )),
            Verdict::GiveUp => Some(Report::new(
                self.spec.events.gave_up,
                "error",
                format!(
                    "instance {} is left failed after exiting or failing to start {} times in a \
                     row, each within {within} of starting (give_up_after = {}), the last time \
                     because it {last}; a restart by hand starts it again",
                    instance.index,
                    instance.quick_exits,
                    self.policy.give_up_after.unwrap_or(instance.quick_exits)
                ),
            )),
            Verdict::Restart(_) | Verdict::Leave(_) => None,
        }
    }

    /// What adoption found of each instance, in order; empty when this
    /// daemon started them.
    pub fn adopted(&self) -> &[Adopted] {
        &self.adopted
    }

    /// The instances, in the order they were started in.
    pub fn instances(&self) -> impl Iterator<Item = &Instance> {
        self.instances.iter()
    }

    /// How many instances have a process right now.
    pub fn running(&self) -> usize {
        self.instances
            .iter()
            .filter(|instance| instance.process.is_some())
            .count()
    }

    /// Have every instance's relay open its log again by name; gives, for
    /// each relay told, what changes once it says it has.
    pub fn reopen(&self) -> Vec<tokio::sync::watch::Receiver<u64>> {
        self.instances
            .iter()
            .filter_map(|instance| match &instance.process {
                Some(Process::Relayed(relayed)) => relayed.reopen(),
                _ => None,
            })
            .collect()
    }

    /// The instances as a record for the next daemon.
    pub fn record(&self) -> Record {
        Record {
            instances: self.instances.iter().map(Instance::record).collect(),
        }
    }

    /// Stop every instance. Each is sent the stop signal, and one still
    /// there at `kill_at` is killed with everything in its process
    /// group. Processes an instance left in its group when it exited are
    /// sent the stop signal too and killed at `kill_at`, or a moment
    /// after it when it has all but passed. What the instances left
    /// behind in files is removed.
    pub async fn stop_until(mut self, kill_at: Instant) {
        let stop_signal = self.spec.stop_signal;

        for instance in &self.instances {
            if let Some(process) = &instance.process {
                process.stop(stop_signal, self.spec.stop_group);
            }
        }

        let stops = self.instances.iter_mut().map(|instance| async move {
            if let Some(process) = instance.process.take() {
                process.finish(kill_at, stop_signal).await;
            }

            // An instance that was waiting to be started may have left
            // processes behind when it exited.

            if let Some(leftover) = instance.leftover.take() {
                clear_group(leftover.group, kill_at, stop_signal).await;
            }

            instance.clear_stale();
        });
        futures::future::join_all(stops).await;
    }

    /// Kill every instance's process and group, without waiting for
    /// them to go, for instances no record will name.
    pub fn kill_all(&self) {
        for instance in &self.instances {
            if let Some(process) = &instance.process {
                process.force();
            }
        }
    }

    /// Leave the instances running and forget them, for a daemon that
    /// detaches. What an instance that exited left running is killed
    /// here: the record has no place for it, so the next daemon would
    /// start the instance beside it.
    pub fn release(self) {
        for instance in self.instances {
            match instance.process {
                // A child must not be killed when its handle drops.
                Some(Process::Child { mut child, .. }) => {
                    let _ = child.try_wait();
                    std::mem::forget(child);
                }
                Some(Process::Relayed(mut relayed)) => {
                    if let RelayProcess::Child(child) = &mut relayed.relay {
                        let _ = child.try_wait();
                    }

                    let relay = std::mem::replace(&mut relayed.relay, RelayProcess::Adopted);

                    if let RelayProcess::Child(child) = relay {
                        std::mem::forget(child);
                    }
                }
                _ => {}
            }

            if let Some(leftover) = instance.leftover {
                signal_group(leftover.group, libc::SIGKILL);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a start that fails gives the instances it started to stop in.
    const STOP_WITHIN: Duration = Duration::from_secs(5);

    const EVENTS: EventNames = EventNames {
        exited: "thing.exited",
        started: "thing.started",
        failed: "thing.failed",
        crash_looping: "thing.crash_looping",
        gave_up: "thing.gave_up",
        stopped: "thing.stopped",
        killed: "thing.killed",
        daemonised: "thing.daemonised",
    };

    /// A specification whose instances run in `dir`.
    fn spec(dir: &Path) -> Spec {
        Spec {
            cwd: dir.to_path_buf(),
            env: vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
            identity: None,
            log: dir.join("output.log"),
            relay: None,
            sink: None,
            stop_signal: libc::SIGTERM,
            stop_group: false,
            events: EVENTS,
            start_env: None,
            first_index: 0,
        }
    }

    fn instance(command: &[&str]) -> InstanceSpec {
        InstanceSpec {
            command: command.iter().map(|word| (*word).to_owned()).collect(),
            env: Vec::new(),
            stale: Vec::new(),
        }
    }

    /// Wait, in real time, for something that depends on a process, which
    /// no clock of tokio's governs.
    fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);

        loop {
            if let Some(value) = ready() {
                return value;
            }

            assert!(std::time::Instant::now() < deadline, "{what} never came");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Check, in real time, until there is something to report.
    async fn reports(supervisor: &mut Supervisor) -> Vec<String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);

        loop {
            let reports = supervisor.check().await;

            if !reports.is_empty() {
                return reports
                    .into_iter()
                    .map(|report| format!("{} {}: {}", report.kind, report.level, report.message))
                    .collect();
            }

            assert!(std::time::Instant::now() < deadline, "a report never came");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pids(supervisor: &Supervisor) -> Vec<u32> {
        supervisor
            .instances()
            .map(|instance| instance.pid().unwrap_or(0))
            .collect()
    }

    /// Kill a process a test's supervisor started.
    fn kill(pid: u32) {
        assert!(signal_process(pid, libc::SIGKILL));
    }

    /// Whether a process is there, without reaping it as `alive` would.
    fn exists(pid: u32) -> bool {
        signal_process(pid, 0)
    }

    /// Whether anything is left of the process group a test's instance
    /// led.
    fn group_exists(pid: u32) -> bool {
        assert_ne!(pid, 0);
        signal_group(pid, 0)
    }

    /// Start one instance that is a shell running `script`, and wait
    /// for the script to say it is set up by writing the file `ready`.
    async fn start_script(dir: &Path, spec: Spec, script: &str) -> (Supervisor, u32) {
        let supervisor = Supervisor::start(
            spec,
            RestartPolicy::default(),
            vec![instance(&["/bin/sh", "-c", script])],
            STOP_WITHIN,
        )
        .await
        .unwrap();
        let pid = pids(&supervisor)[0];
        wait_for("the script to be set up", || {
            dir.join("ready").exists().then_some(())
        });
        (supervisor, pid)
    }

    /// The pids of the processes whose command line holds the text: a
    /// path under a test's own directory, which names them alone.
    fn running_under(text: &str) -> Vec<u32> {
        let listing = std::process::Command::new("ps")
            .args(["-ax", "-o", "pid=,command="])
            .output()
            .unwrap();
        String::from_utf8_lossy(&listing.stdout)
            .lines()
            .filter(|line| line.contains(text))
            .filter_map(|line| line.split_whitespace().next()?.parse().ok())
            .collect()
    }

    #[tokio::test]
    async fn a_start_that_fails_part_way_stops_the_instances_it_started() {
        // The first instance runs a program from the test's directory,
        // so its command line names it, and the second has no program.

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::os::unix::fs::symlink("/bin/sleep", dir.path().join("bin/sleep")).unwrap();
        let program = dir.path().join("bin/sleep").display().to_string();
        let started = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![
                instance(&["bin/sleep", "600"]),
                instance(&["bin/missing", "600"]),
            ],
            STOP_WITHIN,
        )
        .await;
        let error = started.err().expect("the second instance cannot start");
        assert!(error.to_string().starts_with("starting "), "{error}");

        // Nothing is left of the first. Whatever is found is killed
        // before the test fails, so that the test leaves nothing either.

        let left = running_under(&program);

        for pid in &left {
            kill(*pid);
        }

        assert!(left.is_empty(), "left running: {left:?}");
    }

    #[test]
    fn the_wait_doubles_to_the_longest() {
        let policy = RestartPolicy::default();
        assert_eq!(policy.backoff(1), Duration::from_secs(1));
        assert_eq!(policy.backoff(2), Duration::from_secs(2));
        assert_eq!(policy.backoff(4), Duration::from_secs(8));
        assert_eq!(policy.backoff(5), Duration::from_secs(16));
        assert_eq!(policy.backoff(0), Duration::from_secs(1));
        assert_eq!(policy.backoff(6), Duration::from_secs(32));
        assert_eq!(policy.backoff(7), Duration::from_secs(60));
        assert_eq!(policy.backoff(9), Duration::from_secs(60));
        assert_eq!(policy.backoff(500), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn an_instance_that_exits_is_started_again_after_a_wait_that_doubles() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sh", "-c", "exit 3"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        for wait in [1, 2, 4, 8] {
            let exited = reports(&mut supervisor).await;
            assert_eq!(
                exited[0],
                format!(
                    "thing.exited warning: instance 0 exited with exit status: 3; \
                     starting it again in {wait}s"
                )
            );

            // The third quick exit in a row is a crash loop, said once.

            match wait {
                4 => assert_eq!(
                    exited[1..],
                    [
                        "thing.crash_looping error: instance 0 is crash looping: it has exited \
                      or failed to start 3 times in a row, each within 60s of starting, the \
                      last time because it exited with exit status: 3; it is started again \
                      after waits of up to 60s until it stays up"
                    ]
                ),
                _ => assert_eq!(exited.len(), 1, "{exited:?}"),
            }

            assert_eq!(supervisor.running(), 0);
            let instance = supervisor.instances().next().unwrap();
            assert_eq!(
                instance.state(),
                State::Backoff {
                    wait: Duration::from_secs(wait)
                }
            );

            // Nothing happens until the whole wait has passed.

            tokio::time::advance(Duration::from_secs(wait) - Duration::from_millis(1)).await;
            assert!(supervisor.check().await.is_empty());
            tokio::time::advance(Duration::from_millis(1)).await;
            let started = reports(&mut supervisor).await;
            assert_eq!(
                started,
                [format!(
                    "thing.started info: instance 0 started again (pid {})",
                    pids(&supervisor)[0]
                )]
            );
            let instance = supervisor.instances().next().unwrap();
            assert_eq!(instance.state(), State::Running);
        }

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_lasted_starts_the_waits_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        // Two exits in a row double the wait.

        for wait in [1, 2] {
            kill(pids(&supervisor)[0]);
            let exited = reports(&mut supervisor).await;
            assert!(
                exited[0].ends_with(&format!("starting it again in {wait}s")),
                "{exited:?}"
            );
            tokio::time::advance(Duration::from_secs(wait)).await;
            assert!(reports(&mut supervisor).await[0].starts_with("thing.started"));
        }

        // A run of a minute is a recovery, and the exit after it waits
        // as the first did.

        tokio::time::advance(Duration::from_secs(60)).await;
        kill(pids(&supervisor)[0]);
        let exited = reports(&mut supervisor).await;
        assert!(exited[0].ends_with("starting it again in 1s"), "{exited:?}");

        // That exit was not a quick one, so the first quick exit after
        // it waits as long, and the one after that twice as long.

        for (waited, wait) in [(1, 1), (1, 2)] {
            tokio::time::advance(Duration::from_secs(waited)).await;
            assert!(reports(&mut supervisor).await[0].starts_with("thing.started"));
            kill(pids(&supervisor)[0]);
            let exited = reports(&mut supervisor).await;
            assert!(
                exited[0].ends_with(&format!("starting it again in {wait}s")),
                "{exited:?}"
            );
        }

        supervisor.stop_until(Instant::now()).await;
    }

    /// A policy other than the default one.
    fn policy(mode: RestartMode, success_exit_codes: &[i32]) -> RestartPolicy {
        RestartPolicy {
            mode,
            success_exit_codes: success_exit_codes.to_vec(),
            ..RestartPolicy::default()
        }
    }

    #[test]
    fn an_exit_is_judged_by_the_policy_and_the_statuses_it_counts_as_clean() {
        use std::os::unix::process::ExitStatusExt as _;

        let status = |code: i32| Exit::Status(ExitStatus::from_raw(code << 8));
        let killed = Exit::Status(ExitStatus::from_raw(libc::SIGKILL));
        let again = Verdict::Restart(Duration::from_secs(1));

        // `always` starts the instance again whatever the exit.

        let always = RestartPolicy::default();

        for exit in [status(0), status(1), killed, Exit::Gone, Exit::RelayLost] {
            assert_eq!(always.restart_after(&exit, 1), again, "{exit}");
        }

        // `on-failure` leaves a clean exit alone. A status not named, a
        // signal, a process that is gone and a lost relay are failures.

        let on_failure = policy(RestartMode::OnFailure, &[0, 3]);

        for exit in [status(0), status(3)] {
            assert_eq!(
                on_failure.restart_after(&exit, 1),
                Verdict::Leave(Left::Exited),
                "{exit}"
            );
        }

        for exit in [status(1), killed, Exit::Gone, Exit::RelayLost] {
            assert_eq!(on_failure.restart_after(&exit, 1), again, "{exit}");
        }

        // `never` starts nothing again, and says which kind of exit it was.

        let never = policy(RestartMode::Never, &[0]);
        assert_eq!(
            never.restart_after(&status(0), 1),
            Verdict::Leave(Left::Exited)
        );

        for exit in [status(3), killed, Exit::Gone, Exit::RelayLost] {
            assert_eq!(
                never.restart_after(&exit, 1),
                Verdict::Leave(Left::Failed),
                "{exit}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_exit_the_policy_does_not_follow_with_a_start_leaves_the_instance() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            policy(RestartMode::OnFailure, &[0, 3]),
            vec![
                instance(&["/bin/sh", "-c", "exit 3"]),
                instance(&["/bin/sh", "-c", "exit 1"]),
            ],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        // Both exits may be seen by one check or by two.

        let mut seen = Vec::new();

        while seen.len() < 2 {
            seen.extend(reports(&mut supervisor).await);
        }

        seen.sort();
        assert_eq!(
            seen,
            [
                "thing.exited info: instance 0 exited with exit status: 3; \
                 it is not started again (restart policy on-failure)",
                "thing.exited warning: instance 1 exited with exit status: 1; \
                 starting it again in 1s",
            ]
        );

        // The failure is started again; the clean exit never is, and the
        // record says how it was left, for the next daemon.

        tokio::time::advance(Duration::from_secs(1)).await;
        let started = reports(&mut supervisor).await;
        assert!(
            started[0].starts_with("thing.started info: instance 1 "),
            "{started:?}"
        );
        let record = supervisor.record();
        assert_eq!(record.instances[0].left, Some(Left::Exited));
        assert_eq!(record.instances[0].pid, 0);
        assert_eq!(record.instances[1].left, None);

        // The next daemon leaves it so too.

        let stopped = supervisor.record();
        supervisor.stop_until(Instant::now()).await;
        let mut adopted = Supervisor::adopt(
            spec(dir.path()),
            policy(RestartMode::OnFailure, &[0, 3]),
            vec![
                instance(&["/bin/sh", "-c", "exit 3"]),
                instance(&["/bin/sleep", "600"]),
            ],
            &stopped,
        )
        .unwrap();
        assert_eq!(adopted.adopted()[0], Adopted::Left(Left::Exited));
        tokio::time::advance(Duration::from_secs(600)).await;
        let later = reports(&mut adopted).await;
        assert!(
            later.iter().all(|report| report.contains("instance 1 ")),
            "{later:?}"
        );
        assert_eq!(adopted.record().instances[0].left, Some(Left::Exited));
        adopted.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_under_never_leaves_the_instance_failed() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            policy(RestartMode::Never, &[0]),
            vec![instance(&["/bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        kill(pids(&supervisor)[0]);
        assert_eq!(
            reports(&mut supervisor).await,
            [
                "thing.exited error: instance 0 exited with signal: 9 (SIGKILL); \
              it is not started again (restart policy never)"
            ]
        );
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(supervisor.check().await.is_empty());
        assert_eq!(supervisor.running(), 0);
        assert_eq!(supervisor.record().instances[0].left, Some(Left::Failed));
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_by_hand_stops_an_instance_and_starts_it_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy {
                give_up_after: Some(1),
                ..RestartPolicy::default()
            },
            vec![instance(&["/bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();
        let first = pids(&supervisor)[0];

        // The process is asked to stop, and the start in its place has
        // no wait and counts no quick exit, soon as it was.

        supervisor.restart(0, Instant::now() + STOP_WITHIN);
        assert!(supervisor.instances().next().unwrap().stopping());
        let mut seen = Vec::new();

        while seen.len() < 2 {
            seen.extend(reports(&mut supervisor).await);
        }

        let second = pids(&supervisor)[0];
        assert_ne!(second, first);
        assert_eq!(
            seen,
            [
                "thing.exited info: instance 0 stopped for a restart \
                 (exited with signal: 15 (SIGTERM))"
                    .to_owned(),
                format!("thing.started info: instance 0 started again (pid {second})"),
            ]
        );
        let instance = supervisor.instances().next().unwrap();
        assert_eq!((instance.quick_exits(), instance.stopping()), (0, false));

        // An exit of its own is then the last the policy allows, and a
        // restart by hand starts the instance it gave up on.

        kill(second);
        let exited = reports(&mut supervisor).await;
        assert!(exited[1].starts_with("thing.gave_up error: "), "{exited:?}");
        assert_eq!(
            supervisor.instances().next().unwrap().state(),
            State::Failed
        );
        supervisor.restart(0, Instant::now() + STOP_WITHIN);
        let started = reports(&mut supervisor).await;
        assert!(
            started[0].starts_with("thing.started info: "),
            "{started:?}"
        );
        let instance = supervisor.instances().next().unwrap();
        assert_eq!(
            (instance.state(), instance.quick_exits()),
            (State::Running, 0)
        );
        assert_eq!(supervisor.record().instances[0].left, None);
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_by_hand_kills_an_instance_that_does_not_stop() {
        // The instance ignores the stop signal, as does what it runs.

        let dir = tempfile::tempdir().unwrap();
        let (mut supervisor, first) = start_script(
            dir.path(),
            spec(dir.path()),
            "trap '' TERM; touch ready; while :; do sleep 1; done",
        )
        .await;

        supervisor.restart(0, Instant::now() + Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(200));
        assert!(supervisor.check().await.is_empty());
        assert!(exists(first));

        // When its time is up it is killed with its group, and started.

        tokio::time::advance(Duration::from_secs(5)).await;
        let mut seen = Vec::new();

        while seen.len() < 2 {
            seen.extend(reports(&mut supervisor).await);
            tokio::time::advance(Duration::from_secs(1)).await;
        }

        assert_eq!(
            seen[0],
            "thing.exited info: instance 0 stopped for a restart \
             (exited with signal: 9 (SIGKILL))"
        );
        assert!(seen[1].starts_with("thing.started info: "), "{seen:?}");
        wait_for("the group to go", || (!group_exists(first)).then_some(()));
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_instance_is_started_and_stopped_by_hand_and_stays_as_it_was_put() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::idle(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
        );

        // Nothing runs until it is started.

        assert_eq!(
            supervisor.instances().next().unwrap().state(),
            State::Stopped
        );
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(supervisor.check().await.is_empty());
        assert_eq!(supervisor.record().instances[0].left, Some(Left::Stopped));
        assert!(supervisor.start_instance(0));
        let started = supervisor.check().await;
        let pid = pids(&supervisor)[0];
        assert_eq!(
            started[0].message,
            format!("instance 0 started (pid {pid})")
        );
        assert_eq!(started[0].change, Change::Started { again: false });
        assert!(!supervisor.start_instance(0));

        // A stop is not an exit of its own: nothing is counted and
        // nothing starts in its place, however long it is left.

        supervisor.stop(0, Instant::now() + STOP_WITHIN);
        assert_eq!(
            supervisor.instances().next().unwrap().state(),
            State::Stopping
        );
        assert_eq!(
            reports(&mut supervisor).await,
            ["thing.stopped info: instance 0 stopped (exited with signal: 15 (SIGTERM))"]
        );
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(supervisor.check().await.is_empty());
        let stopped = supervisor.instances().next().unwrap();
        assert_eq!(
            (stopped.state(), stopped.quick_exits()),
            (State::Stopped, 0)
        );

        // Started again by hand, it is under its policy as before.

        assert!(supervisor.start_instance(0));
        let started = supervisor.check().await;
        assert!(
            started[0]
                .message
                .starts_with("instance 0 started again (pid ")
        );
        assert_eq!(started[0].change, Change::Started { again: false });
        kill(pids(&supervisor)[0]);
        let exited = reports(&mut supervisor).await;
        assert!(exited[0].ends_with("starting it again in 1s"), "{exited:?}");
        tokio::time::advance(Duration::from_secs(1)).await;
        let again = supervisor.check().await;
        assert_eq!(again[0].change, Change::Started { again: true });

        // A stop while it waits for a start cancels the start.

        kill(pids(&supervisor)[0]);
        assert!(reports(&mut supervisor).await[0].starts_with("thing.exited"));
        supervisor.stop(0, Instant::now());
        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(supervisor.check().await.is_empty());
        assert_eq!(
            supervisor.instances().next().unwrap().state(),
            State::Stopped
        );
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_instance_that_does_not_stop_when_asked_is_killed_and_said_to_be() {
        let dir = tempfile::tempdir().unwrap();
        let (mut supervisor, pid) = start_script(
            dir.path(),
            spec(dir.path()),
            "trap '' TERM; touch ready; while :; do sleep 1; done",
        )
        .await;

        supervisor.stop(0, Instant::now() + Duration::from_secs(5));
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(
            reports(&mut supervisor).await,
            [
                "thing.killed warning: instance 0 did not stop in the time it had and was killed",
                "thing.stopped info: instance 0 stopped (exited with signal: 9 (SIGKILL))",
            ]
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        let _ = supervisor.check().await;
        wait_for("the group to go", || (!group_exists(pid)).then_some(()));
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test]
    async fn the_lines_of_an_instance_go_to_whoever_takes_them_in_place_of_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let taken = Arc::new(std::sync::Mutex::new(Vec::new()));
        let into = Arc::clone(&taken);
        let mut supervisor = Supervisor::start(
            Spec {
                sink: Some(Sink(Arc::new(move |index, stderr, line| {
                    into.lock().unwrap().push((index, stderr, line));
                }))),
                ..spec(dir.path())
            },
            RestartPolicy::default(),
            vec![instance(&[
                "/bin/sh",
                "-c",
                "echo to out; echo to error >&2; exec sleep 600",
            ])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(20);

        while taken.lock().unwrap().len() < 2 {
            assert!(std::time::Instant::now() < deadline, "the lines never came");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut lines = taken.lock().unwrap().clone();
        lines.sort();
        assert_eq!(
            lines,
            [
                (0, false, "to out".to_owned()),
                (0, true, "to error".to_owned())
            ]
        );
        assert!(!dir.path().join("output.log").exists());
        let _ = supervisor.check().await;
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_or_a_restart_with_no_time_to_stop_in_kills_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![
                instance(&["/bin/sleep", "600"]),
                instance(&["/bin/sleep", "601"]),
            ],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        // The stop signal is not sent first: the processes would stop on
        // it, and are seen to have been killed.

        supervisor.stop(0, Instant::now());
        supervisor.restart(1, Instant::now());
        let mut seen = Vec::new();

        while seen.len() < 4 {
            seen.extend(reports(&mut supervisor).await);
        }

        seen.sort();
        assert_eq!(
            seen[..2],
            [
                "thing.exited info: instance 1 stopped for a restart \
                 (exited with signal: 9 (SIGKILL))",
                "thing.killed warning: instance 0 was killed, as was asked",
            ]
        );
        assert!(seen[2].starts_with("thing.started info: instance 1 started again"));
        assert_eq!(
            seen[3],
            "thing.stopped info: instance 0 stopped (exited with signal: 9 (SIGKILL))"
        );
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_instance_stopped_for_a_failure_is_judged_as_one_that_failed() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        // However long it ran, a failure is a quick exit.

        tokio::time::advance(Duration::from_secs(600)).await;
        supervisor.fail(
            0,
            Instant::now() + STOP_WITHIN,
            "was not ready within 60s".to_owned(),
        );

        let failed = loop {
            let reports = supervisor.check().await;

            if !reports.is_empty() {
                break reports;
            }

            std::thread::sleep(Duration::from_millis(10));
        };

        assert_eq!(
            failed[0].message,
            "instance 0 was not ready within 60s and was stopped \
             (exited with signal: 15 (SIGTERM)); starting it again in 1s"
        );
        assert_eq!(
            (failed[0].kind, failed[0].level, failed[0].outcome),
            ("thing.exited", "warning", Some(Outcome::Failed))
        );
        assert_eq!(supervisor.instances().next().unwrap().quick_exits(), 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            supervisor.check().await[0].change,
            Change::Started { again: true }
        );
        supervisor.stop_until(Instant::now()).await;
    }

    // Issue 1014: a stop for memory is a failure that counts as a quick
    // exit only within stable_after of the start.

    #[tokio::test(start_paused = true)]
    async fn an_instance_stopped_for_memory_is_a_quick_exit_only_when_it_was_quick() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        let failed = async |supervisor: &mut Supervisor| loop {
            let reports = supervisor.check().await;

            if !reports.is_empty() {
                break reports;
            }

            std::thread::sleep(Duration::from_millis(10));
        };

        // One that leaks slowly is started again after the first wait,
        // with no quick exit counted.

        tokio::time::advance(Duration::from_secs(600)).await;
        let failure = "went over its hard limit of 200MB (pss 230MB)";
        supervisor.fail_for_memory(0, Instant::now() + STOP_WITHIN, failure.to_owned());
        let reports = failed(&mut supervisor).await;
        assert_eq!(
            reports[0].message,
            format!(
                "instance 0 {failure} and was stopped (exited with signal: 15 (SIGTERM)); \
                 starting it again in 1s"
            )
        );
        assert_eq!(reports[0].outcome, Some(Outcome::Failed));
        assert_eq!(supervisor.instances().next().unwrap().quick_exits(), 0);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(
            supervisor.check().await[0].change,
            Change::Started { again: true }
        );

        // One that reaches its limit soon after it starts is a quick exit.

        tokio::time::advance(Duration::from_secs(5)).await;
        supervisor.fail_for_memory(0, Instant::now() + STOP_WITHIN, failure.to_owned());
        failed(&mut supervisor).await;
        assert_eq!(supervisor.instances().next().unwrap().quick_exits(), 1);
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn instances_are_added_after_the_last_and_removed_from_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();
        let first = pids(&supervisor)[0];

        supervisor.add(instance(&["/bin/sleep", "601"]));
        supervisor.add(instance(&["/bin/sleep", "602"]));
        let started = supervisor.check().await;
        assert_eq!(started.len(), 2);
        assert!(started[1].message.starts_with("instance 2 started (pid "));
        assert_eq!(supervisor.running(), 3);

        // The highest numbered go first, and the others are untouched.

        assert!(supervisor.remove_last(Instant::now() + STOP_WITHIN));
        assert!(supervisor.remove_last(Instant::now() + STOP_WITHIN));
        let mut seen = Vec::new();

        while seen.len() < 2 {
            seen.extend(reports(&mut supervisor).await);
        }

        seen.sort();
        assert!(
            seen[0].starts_with("thing.stopped info: instance 1 stopped"),
            "{seen:?}"
        );
        assert!(
            seen[1].starts_with("thing.stopped info: instance 2 stopped"),
            "{seen:?}"
        );
        assert_eq!(pids(&supervisor), [first]);
        assert_eq!(supervisor.record().instances.len(), 1);

        // The next one added takes the index after the last that is left.

        supervisor.add(instance(&["/bin/sleep", "603"]));
        assert!(
            supervisor.check().await[0]
                .message
                .starts_with("instance 1 started (pid ")
        );
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_program_that_puts_itself_in_the_background_is_named_and_not_started_again() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("bin");
        std::fs::create_dir(&marker).unwrap();
        std::os::unix::fs::symlink("/bin/sleep", marker.join("sleep")).unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy {
                foreground: true,
                ..RestartPolicy::default()
            },
            vec![instance(&["/bin/sh", "-c", "bin/sleep 600 & exit 0"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();
        let group = pids(&supervisor)[0];

        let said = reports(&mut supervisor).await;
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].starts_with(
                "thing.daemonised error: instance 0 put itself in the background: it exited \
                 with exit status: 0 at once and left processes running"
            ),
            "{said:?}"
        );
        assert_eq!(
            supervisor.instances().next().unwrap().state(),
            State::Failed
        );

        // What it left is stopped, and nothing is started beside it.

        tokio::time::advance(Duration::from_secs(600)).await;
        assert!(supervisor.check().await.is_empty());
        wait_for("the group to go", || (!group_exists(group)).then_some(()));
        assert_eq!(supervisor.running(), 0);
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_is_lengthened_at_random_by_no_more_than_its_part() {
        let policy = RestartPolicy {
            jitter: 0.1,
            ..RestartPolicy::default()
        };
        let now = Instant::now();
        let wait = Duration::from_secs(60);
        let dues: Vec<Duration> = (0..200)
            .map(|_| policy.due(now, wait).duration_since(now))
            .collect();

        assert!(
            dues.iter()
                .all(|due| *due >= wait && *due <= wait.mul_f32(1.1))
        );
        assert!(dues.iter().any(|due| *due != dues[0]));
        assert_eq!(RestartPolicy::default().due(now, wait), now + wait);
    }

    #[test]
    fn a_start_that_failed_is_tried_again_as_the_policy_says() {
        let waits = |policy: &RestartPolicy| {
            (1..=8)
                .map(|failed| policy.retry_after(failed).map(|wait| wait.as_secs()))
                .collect::<Vec<_>>()
        };

        // Without end by default, the wait doubling to a minute.

        assert_eq!(
            waits(&RestartPolicy::default()),
            [1, 2, 4, 8, 16, 32, 60, 60].map(Some)
        );

        // To the count the policy gives up at, and never under `never`.

        let gives_up = RestartPolicy {
            give_up_after: Some(3),
            ..RestartPolicy::default()
        };
        assert_eq!(waits(&gives_up)[..4], [Some(1), Some(2), None, None]);
        assert_eq!(waits(&policy(RestartMode::Never, &[0])), [None; 8]);
        assert_eq!(waits(&policy(RestartMode::OnFailure, &[0]))[0], Some(1));
    }

    #[tokio::test(start_paused = true)]
    async fn an_instance_that_keeps_exiting_is_given_up_on_when_the_policy_says() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy {
                give_up_after: Some(2),
                ..RestartPolicy::default()
            },
            vec![instance(&["/bin/sh", "-c", "exit 3"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        let exited = reports(&mut supervisor).await;
        assert!(exited[0].ends_with("starting it again in 1s"), "{exited:?}");
        assert_eq!(exited[0].split(' ').nth(1), Some("warning:"));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(reports(&mut supervisor).await[0].starts_with("thing.started"));

        // The second quick exit in a row is the last: the exit counts as
        // a failure, and the instance is left failed for good.

        let exited: Vec<Report> = loop {
            let reports = supervisor.check().await;

            if !reports.is_empty() {
                break reports;
            }

            std::thread::sleep(Duration::from_millis(10));
        };

        assert_eq!(exited[0].outcome, Some(Outcome::Failed));
        assert_eq!(
            exited
                .iter()
                .map(|report| format!("{} {}: {}", report.kind, report.level, report.message))
                .collect::<Vec<_>>(),
            [
                "thing.exited error: instance 0 exited with exit status: 3; \
                 it is not started again",
                "thing.gave_up error: instance 0 is left failed after exiting or failing to \
                 start 2 times in a row, each within 60s of starting (give_up_after = 2), the \
                 last time because it exited with exit status: 3; a restart by hand starts it \
                 again",
            ]
        );
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert!(supervisor.check().await.is_empty());
        let instance = supervisor.instances().next().unwrap();
        assert_eq!(instance.state(), State::Failed);
        assert_eq!(instance.quick_exits(), 2);
        assert_eq!(supervisor.record().instances[0].left, Some(Left::Failed));
        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_start_that_fails_is_tried_again_after_a_longer_wait() {
        // The program is a relative path, taken from the working
        // directory, so that removing it there makes the next start fail.

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::os::unix::fs::symlink("/bin/sleep", dir.path().join("bin/sleep")).unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["bin/sleep", "600"])],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        std::fs::remove_file(dir.path().join("bin/sleep")).unwrap();
        kill(pids(&supervisor)[0]);
        assert!(reports(&mut supervisor).await[0].starts_with("thing.exited"));
        tokio::time::advance(Duration::from_secs(1)).await;
        let failed = reports(&mut supervisor).await;
        assert!(
            failed[0].starts_with("thing.failed error: instance 0 could not be started: starting "),
            "{failed:?}"
        );
        assert!(failed[0].ends_with("; trying again in 2s"), "{failed:?}");

        // Once the program is back the start goes through.

        std::os::unix::fs::symlink("/bin/sleep", dir.path().join("bin/sleep")).unwrap();
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(reports(&mut supervisor).await[0].starts_with("thing.started"));

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_record_names_each_process_and_none_for_one_that_waits() {
        let dir = tempfile::tempdir().unwrap();
        let mut supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![
                instance(&["/bin/sleep", "600"]),
                instance(&["/bin/sleep", "601"]),
            ],
            STOP_WITHIN,
        )
        .await
        .unwrap();

        let started = pids(&supervisor);
        let record = supervisor.record();
        assert_eq!(
            record
                .instances
                .iter()
                .map(|instance| (instance.index, instance.pid))
                .collect::<Vec<_>>(),
            [(0, started[0]), (1, started[1])]
        );
        assert!(
            record
                .instances
                .iter()
                .all(|instance| instance.started_unix_ms > 0)
        );
        assert_eq!(
            record
                .instances
                .iter()
                .map(|instance| Some(instance.start_time))
                .collect::<Vec<_>>(),
            [start_time(started[0]), start_time(started[1])]
        );
        assert_eq!(supervisor.running(), 2);

        // An instance that waits to be started has no pid and no start
        // time, and the other is as it was.

        kill(started[1]);
        reports(&mut supervisor).await;
        let record = supervisor.record();
        assert_eq!(
            (record.instances[0].index, record.instances[0].pid),
            (0, started[0])
        );
        assert_eq!(
            (
                record.instances[1].index,
                record.instances[1].pid,
                record.instances[1].started_unix_ms,
                record.instances[1].start_time
            ),
            (1, 0, 0, 0)
        );
        assert_eq!(supervisor.running(), 1);

        // The record reads back from the form it is written in, and so
        // does one written before the later fields were kept.

        let text = toml::to_string(&record).unwrap();
        let read: Record = toml::from_str(&text).unwrap();
        assert_eq!(read.instances.len(), 2);
        assert_eq!(read.instances[0].pid, started[0]);
        assert_eq!(read.instances[0].start_time, record.instances[0].start_time);
        let older: Record = toml::from_str("[[instances]]\nindex = 0\npid = 7\n").unwrap();
        assert_eq!(
            (
                older.instances[0].start_time,
                older.instances[0].quick_exits
            ),
            (0, 0)
        );

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test]
    async fn stop_lets_an_instance_that_takes_the_signal_exit() {
        let dir = tempfile::tempdir().unwrap();
        let left_behind = dir.path().join("left-behind");
        let supervisor = Supervisor::start(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![InstanceSpec {
                stale: vec![left_behind.clone()],
                ..instance(&["/bin/sleep", "600"])
            }],
            STOP_WITHIN,
        )
        .await
        .unwrap();
        let pid = pids(&supervisor)[0];
        std::fs::write(&left_behind, "").unwrap();

        // The deadline is far off, so the stop returning at all shows
        // the signal was enough.

        tokio::time::timeout(
            Duration::from_secs(60),
            supervisor.stop_until(Instant::now() + Duration::from_secs(3600)),
        )
        .await
        .expect("the instance exits on the stop signal");
        assert!(!exists(pid));
        assert!(!left_behind.exists());
    }

    #[tokio::test]
    async fn stop_kills_the_whole_group_of_an_instance_still_there_at_the_deadline() {
        // The shell ignores TERM and so does the child it waits for, as
        // a master and its worker might.

        let dir = tempfile::tempdir().unwrap();
        let (supervisor, pid) = start_script(
            dir.path(),
            spec(dir.path()),
            "trap '' TERM; /bin/sleep 600 & : > ready; wait",
        )
        .await;

        // The stop takes the whole of the time allowed, since the signal
        // does nothing, and neither the shell nor its child outlives it.

        let grace = Duration::from_millis(300);
        let began = std::time::Instant::now();
        supervisor.stop_until(Instant::now() + grace).await;
        assert!(began.elapsed() >= grace);
        assert!(!exists(pid));
        wait_for("the group to empty", || (!group_exists(pid)).then_some(()));
    }

    #[tokio::test]
    async fn stop_leaves_nothing_behind_an_instance_that_exits() {
        // The shell takes TERM and exits, and the child it started
        // ignores it.

        let dir = tempfile::tempdir().unwrap();
        let (supervisor, pid) = start_script(
            dir.path(),
            spec(dir.path()),
            "(trap '' TERM; : > ready; exec /bin/sleep 600) & wait",
        )
        .await;

        // The child is asked to stop once the shell has gone, and killed
        // when the time allowed ends.

        supervisor
            .stop_until(Instant::now() + Duration::from_millis(300))
            .await;
        assert!(!exists(pid));
        wait_for("the group to empty", || (!group_exists(pid)).then_some(()));
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_instance_leaves_behind_is_gone_before_it_starts_again() {
        // The shell starts a child that ignores TERM, and waits for it.

        let dir = tempfile::tempdir().unwrap();
        let (mut supervisor, pid) = start_script(
            dir.path(),
            spec(dir.path()),
            "(trap '' TERM; : > ready; exec /bin/sleep 600) & wait",
        )
        .await;

        // The shell is killed and its child runs on in its group, which
        // is sent the stop signal.

        kill(pid);
        assert_eq!(
            reports(&mut supervisor).await,
            [
                "thing.exited warning: instance 0 exited with signal: 9 (SIGKILL), \
              leaving processes behind that are being stopped; starting it again in 1s"
            ]
        );
        assert!(group_exists(pid));

        // The child ignored the signal, so when the wait ends it is
        // killed, and the instance is not started beside it.

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(supervisor.check().await.is_empty());
        assert_eq!(supervisor.running(), 0);
        wait_for("the group to empty", || (!group_exists(pid)).then_some(()));

        // With nothing left, the next check starts the instance.

        let started = supervisor.check().await;
        assert_eq!(started.len(), 1);
        assert_eq!(started[0].kind, "thing.started");
        assert_eq!(supervisor.running(), 1);

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_instance_leaves_behind_is_stopped_with_it() {
        // As above, and the stop comes while the instance waits to be
        // started, with its child still running.

        let dir = tempfile::tempdir().unwrap();
        let (mut supervisor, pid) = start_script(
            dir.path(),
            spec(dir.path()),
            "(trap '' TERM; : > ready; exec /bin/sleep 600) & wait",
        )
        .await;
        kill(pid);
        reports(&mut supervisor).await;
        assert!(group_exists(pid));

        supervisor.stop_until(Instant::now()).await;
        wait_for("the group to empty", || (!group_exists(pid)).then_some(()));
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_instance_leaves_behind_does_not_outlive_a_release() {
        // As above, and the daemon lets go of the instances while one
        // waits to be started, with its child still running. The next
        // daemon would know nothing of the child.

        let dir = tempfile::tempdir().unwrap();
        let (mut supervisor, pid) = start_script(
            dir.path(),
            spec(dir.path()),
            "(trap '' TERM; : > ready; exec /bin/sleep 600) & wait",
        )
        .await;
        kill(pid);
        reports(&mut supervisor).await;
        assert!(group_exists(pid));

        // The child is killed as the instances are let go. Should it be
        // found still running, the test kills it before failing.

        supervisor.release();
        let gone = std::time::Instant::now() + Duration::from_secs(10);

        while group_exists(pid) && std::time::Instant::now() < gone {
            std::thread::sleep(Duration::from_millis(10));
        }

        let left = group_exists(pid);

        if left {
            signal_group(pid, libc::SIGKILL);
        }

        assert!(!left);
    }

    #[tokio::test]
    async fn the_stop_signal_goes_to_the_group_when_asked() {
        // The shell lives through TERM, which only interrupts its first
        // wait, and then waits for its child. Only the child's exit lets
        // it go, and the child is signalled only when the group is.
        //
        // The child puts TERM back to its default before it says it is
        // ready: a forked child runs the shell's trap until it execs, so
        // a TERM arriving between the fork and the exec would otherwise
        // be caught, and the sleep then waits out its 600 s.

        let dir = tempfile::tempdir().unwrap();
        let (supervisor, pid) = start_script(
            dir.path(),
            Spec {
                stop_group: true,
                ..spec(dir.path())
            },
            "trap : TERM; (trap - TERM; : > ready; exec /bin/sleep 600) & wait; wait",
        )
        .await;

        // The deadline is far off, so the stop returning at all shows
        // the signal reached the child.

        tokio::time::timeout(
            Duration::from_secs(60),
            supervisor.stop_until(Instant::now() + Duration::from_secs(3600)),
        )
        .await
        .expect("the group exits on the stop signal");
        assert!(!exists(pid));
        wait_for("the group to empty", || (!group_exists(pid)).then_some(()));
    }

    /// A record of processes with these pids, each started a moment ago
    /// with two exits in a row behind it.
    fn recorded(pids: &[u32]) -> Record {
        let now = crate::model::now_unix_ms();

        Record {
            instances: (0..)
                .zip(pids)
                .map(|(index, pid)| InstanceRecord {
                    index,
                    pid: *pid,
                    started_unix_ms: if *pid == 0 { 0 } else { now },
                    quick_exits: 2,
                    left: None,
                    start_time: start_time(*pid).unwrap_or(0),
                    relay_pid: 0,
                    relay_start_time: 0,
                })
                .collect(),
        }
    }

    /// A process that stands in for one a previous daemon started: a
    /// child of the test, which no supervisor of the test started.
    fn previous() -> std::process::Child {
        std::process::Command::new("/bin/sleep")
            .arg("600")
            .spawn()
            .unwrap()
    }

    /// A pid that names no process: that of a child that was reaped.
    fn dead_pid() -> u32 {
        let mut child = previous();
        child.kill().unwrap();
        child.wait().unwrap();
        child.id()
    }

    #[tokio::test(start_paused = true)]
    async fn adoption_takes_over_what_is_there_and_starts_the_rest() {
        // Three instances were recorded: one still runs, one exited
        // while no daemon was there, and one was waiting to be started,
        // which the record shows as pid 0.

        let dir = tempfile::tempdir().unwrap();
        let mut survivor = previous();
        let record = recorded(&[survivor.id(), dead_pid(), 0]);
        let mut supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![
                instance(&["/bin/sleep", "600"]),
                instance(&["/bin/sleep", "601"]),
                instance(&["/bin/sleep", "602"]),
            ],
            &record,
        )
        .unwrap();

        // The survivor is taken over as it was recorded, and the others
        // have no process yet.

        assert_eq!(pids(&supervisor), [survivor.id(), 0, 0]);
        assert_eq!(supervisor.running(), 1);
        assert_eq!(
            supervisor.record().instances[0].started_unix_ms,
            record.instances[0].started_unix_ms
        );

        // The first check starts the two that were not there, and
        // leaves the survivor alone.

        let started = supervisor.check().await;
        let started: Vec<&str> = started
            .iter()
            .map(|report| report.message.as_str())
            .collect();
        let now = pids(&supervisor);
        assert_eq!(
            started,
            [
                format!("instance 1 started again (pid {})", now[1]),
                format!("instance 2 started again (pid {})", now[2]),
            ]
        );
        assert_eq!(now[0], survivor.id());
        assert_eq!(supervisor.running(), 3);

        // The exits in a row carry on from the record: with two behind
        // it, an instance's next exit waits as the third does, and is
        // the one that makes a crash loop.

        kill(now[1]);
        let exited = reports(&mut supervisor).await;
        assert_eq!(
            exited[0],
            "thing.exited warning: instance 1 exited with signal: 9 (SIGKILL); \
             starting it again in 4s"
        );
        assert!(
            exited[1].starts_with("thing.crash_looping error: instance 1 is crash looping: "),
            "{exited:?}"
        );
        assert_eq!(exited.len(), 2);

        // An adopted process that exits is seen to be gone and started
        // again as a child.

        survivor.kill().unwrap();
        survivor.wait().unwrap();
        assert_eq!(
            reports(&mut supervisor).await[0],
            "thing.exited warning: instance 0 is gone; starting it again in 4s"
        );
        tokio::time::advance(Duration::from_secs(4)).await;
        assert_eq!(supervisor.check().await.len(), 2);
        assert_eq!(supervisor.running(), 3);
        assert!(!pids(&supervisor).contains(&survivor.id()));

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_adopted_instance_has_run_since_its_recorded_start() {
        // The record is of a process started two minutes ago, with exits
        // in a row from before that.

        let dir = tempfile::tempdir().unwrap();
        let mut lasting = previous();
        let mut record = recorded(&[lasting.id()]);
        record.instances[0].started_unix_ms -= 120_000;
        let mut supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            &record,
        )
        .unwrap();

        // Its run has lasted, so its exit is a first one, whatever the
        // daemon that sees it has been running for.

        lasting.kill().unwrap();
        lasting.wait().unwrap();
        assert_eq!(
            reports(&mut supervisor).await,
            ["thing.exited warning: instance 0 is gone; starting it again in 1s"]
        );

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn adoption_refuses_only_a_record_with_no_instances() {
        let dir = tempfile::tempdir().unwrap();
        let refused = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            Vec::new(),
            &recorded(&[]),
        );
        assert_eq!(
            refused.err().map(|error| error.to_string()),
            Some("no instances were recorded".to_owned())
        );

        // A record whose every instance is gone is taken over, and its
        // instances are started by the first check.

        let mut supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            &recorded(&[dead_pid()]),
        )
        .unwrap();
        assert_eq!(supervisor.running(), 0);
        assert_eq!(supervisor.check().await.len(), 1);
        assert_eq!(supervisor.running(), 1);

        supervisor.stop_until(Instant::now()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_pid_that_another_process_has_is_not_adopted_and_never_signalled() {
        // The record names a process that is running, a child of the
        // test, with a start time that is not that process's: the pid
        // has passed to it since the record was written.

        let dir = tempfile::tempdir().unwrap();
        let mut bystander = previous();
        let mut record = recorded(&[bystander.id()]);
        assert_ne!(record.instances[0].start_time, 0);
        record.instances[0].start_time += 1;
        let mut supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            &record,
        )
        .unwrap();

        // The instance has no process, and the first check starts one.

        assert_eq!(pids(&supervisor), [0]);
        assert_eq!(supervisor.check().await.len(), 1);
        assert_ne!(pids(&supervisor), [bystander.id()]);

        // Stopping the instance leaves the bystander running.

        supervisor.stop_until(Instant::now()).await;
        assert_eq!(bystander.try_wait().unwrap(), None);
        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_adopted_process_whose_pid_passes_to_another_is_gone() {
        // What the supervisor adopted is described by a pid and a start
        // time. Here they stop matching, as when the adopted process
        // exits and its pid is given out again within a check: the
        // process that has the pid now is a child of the test.

        let dir = tempfile::tempdir().unwrap();
        let mut bystander = previous();
        let record = recorded(&[bystander.id()]);
        let mut supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            &record,
        )
        .unwrap();
        assert_eq!(pids(&supervisor), [bystander.id()]);

        let Some(Process::Adopted { start_time, .. }) = &mut supervisor.instances[0].process else {
            panic!("the instance was adopted");
        };
        *start_time += 1;

        // The instance is seen to be gone, and a stop while it waits
        // signals nothing: the bystander runs on.

        assert_eq!(
            reports(&mut supervisor).await[0],
            "thing.exited warning: instance 0 is gone; starting it again in 4s"
        );
        supervisor.stop_until(Instant::now()).await;
        assert_eq!(bystander.try_wait().unwrap(), None);

        // Nor is it signalled when the stop comes before the check has
        // seen that the instance is gone.

        let mut supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            &record,
        )
        .unwrap();

        if let Some(Process::Adopted { start_time, .. }) = &mut supervisor.instances[0].process {
            *start_time += 1;
        }

        supervisor.stop_until(Instant::now()).await;
        assert_eq!(bystander.try_wait().unwrap(), None);
        bystander.kill().unwrap();
        bystander.wait().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_record_with_no_start_time_is_adopted_on_the_pid_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut running = previous();
        let mut record = recorded(&[running.id()]);
        record.instances[0].start_time = 0;
        let supervisor = Supervisor::adopt(
            spec(dir.path()),
            RestartPolicy::default(),
            vec![instance(&["/bin/sleep", "600"])],
            &record,
        )
        .unwrap();
        assert_eq!(pids(&supervisor), [running.id()]);

        // The process is the one recorded, so the stop is its to take:
        // it is killed. The clock is paused, so the stop does not wait
        // for it to go, which takes a moment of real time.

        supervisor.stop_until(Instant::now()).await;
        wait_for("the process to go", || (!alive(running.id())).then_some(()));
        let _ = running.wait();
    }
}
