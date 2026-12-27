//! Lines the host and its workers wrote, kept for the dashboard, and the
//! log files a daemon tails for `muructl logs` (section 11.2).

use std::collections::VecDeque;
use std::io::SeekFrom;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// How many lines are kept.
const CAPACITY: usize = 2000;

/// A bounded ring of recent log lines, shared between the relay tasks that
/// fill it and the dashboard that reads it.
#[derive(Clone)]
pub struct Logs {
    lines: Arc<Mutex<VecDeque<String>>>,
    /// Each line as it arrives, for a follower such as `muructl logs`
    /// under a development run (section 13.1).
    live: tokio::sync::broadcast::Sender<String>,
}

impl Default for Logs {
    fn default() -> Self {
        Self {
            lines: Arc::default(),
            live: tokio::sync::broadcast::channel(CAPACITY).0,
        }
    }
}

impl Logs {
    /// Keep a line that arrived at `time`, dropping the oldest when full.
    /// It is kept as a log file holds it, the full time in front (section
    /// 11.8), so readers show or hide the time as they would a file's.
    pub fn push(&self, time: SystemTime, line: &str) {
        let line = format!("{} {line}", muru_common::log::full(time));
        let mut lines = self.lines.lock().expect("logs poisoned");

        if lines.len() == CAPACITY {
            lines.pop_front();
        }

        if self.live.receiver_count() > 0 {
            let _ = self.live.send(line.clone());
        }

        lines.push_back(line);
    }

    /// Every line from now on, for a follower; one that falls behind by
    /// more than the ring holds skips the lines it missed.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.live.subscribe()
    }

    /// The most recent lines, oldest first.
    pub fn recent(&self, limit: usize) -> Vec<String> {
        let lines = self.lines.lock().expect("logs poisoned");
        lines.iter().rev().take(limit).rev().cloned().collect()
    }
}

/// How many bytes of a file's end are read for the first lines shown.
const TAIL_BYTES: u64 = 256 * 1024;

/// How often a followed file is checked for new lines.
const POLL: Duration = Duration::from_millis(200);

/// Open a log file again on this process's standard output and error,
/// by its path, appending: once something has renamed it away, the lines
/// belong in a new file there. Whatever standard output has buffered is
/// written first, to the file it was meant for. The daemon does this for
/// `daemon.log` and the edge for `edge.log` (section 11.3).
pub fn reopen_standard_streams(path: &Path) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::io::AsRawFd as _;

    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let _ = std::io::stdout().flush();

    // SAFETY: dup2 of an open file onto the standard descriptors, which
    // stay valid; `log` closes its own descriptor when it drops.

    let replaced =
        unsafe { libc::dup2(log.as_raw_fd(), 1) >= 0 && libc::dup2(log.as_raw_fd(), 2) >= 0 };

    if replaced {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// What to say when a log file asked for is not there. The daemon's own
/// log is written only by a daemon started in the background.
pub fn missing(path: &Path) -> String {
    if path.file_name().is_some_and(|name| name == "daemon.log") {
        return format!(
            "no log file at {}: the daemon writes daemon.log only when started with muructl \
             daemon start",
            path.display()
        );
    }

    format!("no log file at {}", path.display())
}

/// How much of a followed file is read at a time. A line is sent whole
/// while what is held of it is shorter than this, and a longer one in
/// pieces of under twice this size.
const READ_BYTES: usize = 1024 * 1024;

/// How far behind the end of its file a follower may be. One further
/// behind is moved ahead to the last `TAIL_BYTES` of the file and told
/// so (issue 1413): its reader takes lines more slowly than they are
/// written, and what it would be sent would only grow older.
const BEHIND_BYTES: u64 = 16 * 1024 * 1024;

/// What a followed log file gives its reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tailed {
    /// A line of the file, without its newline.
    Line(String),
    /// The reader fell behind, and this many bytes of the file were
    /// passed over to bring it to the file's last lines.
    Skipped(u64),
}

impl Tailed {
    /// This as the admin API's log line, of an application and a
    /// release.
    pub fn into_message(self, app: &str, release: &str) -> muru_proto::admin::v1::LogLine {
        let (line, skipped_bytes) = match self {
            Self::Line(line) => (line, 0),
            Self::Skipped(bytes) => (String::new(), bytes),
        };

        muru_proto::admin::v1::LogLine {
            app: app.to_owned(),
            release: release.to_owned(),
            line,
            skipped_bytes,
        }
    }
}

/// What a reader of followed lines is shown in place of the lines a
/// follower passed over.
pub fn skipped_notice(bytes: u64) -> String {
    format!(
        "muru: lines were written faster than they were read: {bytes} bytes of the log were \
         skipped to catch up"
    )
}

/// How a file is followed: `READ_BYTES` and `BEHIND_BYTES`, and how much
/// of the file's end a follower moved ahead starts from, which the tests
/// make small.
#[derive(Debug, Clone, Copy)]
struct Following {
    read: usize,
    behind: u64,
    resume: u64,
}

impl Default for Following {
    fn default() -> Self {
        Self {
            read: READ_BYTES,
            behind: BEHIND_BYTES,
            resume: TAIL_BYTES,
        }
    }
}

/// The last `lines` lines of a log file, then, with `follow`, every line
/// appended to it, as a stream. A file renamed away and created again,
/// which is what an external rotation does, is followed from the start of
/// the new one, and a missing file is waited for. A follower whose reader
/// falls more than `BEHIND_BYTES` behind the end of the file is moved
/// ahead to its last lines, and the stream says how much was skipped.
/// The stream ends when the reader drops it, or after the last line when
/// not following.
pub fn tail(path: PathBuf, lines: usize, follow: bool) -> ReceiverStream<Tailed> {
    let (sender, receiver) = mpsc::channel(256);
    tokio::spawn(tail_into(path, lines, follow, sender, Following::default()));
    ReceiverStream::new(receiver)
}

async fn tail_into(
    path: PathBuf,
    lines: usize,
    follow: bool,
    sender: mpsc::Sender<Tailed>,
    following: Following,
) {
    let mut position = 0;
    let mut inode = None;

    // The end of the file as it is now, line by line from the back.

    if let Ok(metadata) = tokio::fs::metadata(&path).await {
        for line in last_lines(&path, lines).await {
            if sender.send(Tailed::Line(line)).await.is_err() {
                return;
            }
        }

        position = metadata.len();
        inode = Some(metadata.ino());
    }

    if !follow {
        return;
    }

    // The file is read a piece at a time, so that neither the memory
    // held nor the work of a poll follows how much was appended (issue
    // 1413). `partial` is the unfinished line at the end of the last
    // piece, `resuming` is set while the line a follower was moved into
    // the middle of is passed over, and `waiting` while there is nothing
    // further to read until the next poll.

    let mut partial: Vec<u8> = Vec::new();
    let mut resuming = false;
    let mut waiting = true;

    loop {
        if waiting {
            tokio::time::sleep(POLL).await;
        }

        if sender.is_closed() {
            return;
        }

        waiting = true;

        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            continue;
        };

        // A new inode or a shorter file is a rotated or truncated log,
        // read from its start.

        if inode != Some(metadata.ino()) || metadata.len() < position {
            position = 0;
            inode = Some(metadata.ino());
            partial.clear();
            resuming = false;
        }

        let behind = metadata.len() - position;

        if behind == 0 {
            continue;
        }

        // A follower too far behind starts again near the end, in the
        // middle of a line, whose rest is passed over.

        if behind > following.behind {
            let resume = metadata.len().saturating_sub(following.resume);
            let skipped = resume - position + partial.len() as u64;
            position = resume;
            partial.clear();
            resuming = true;

            if sender.send(Tailed::Skipped(skipped)).await.is_err() {
                return;
            }
        }

        let wanted = (metadata.len() - position).min(following.read as u64) as usize;

        let Ok(piece) = read_piece(&path, position, wanted).await else {
            continue;
        };

        if piece.is_empty() {
            continue;
        }

        position += piece.len() as u64;
        waiting = position >= metadata.len();

        // One pass over the piece: each finished line is sent, and what
        // follows the last newline is kept for the next piece.

        for part in piece.split_inclusive(|byte| *byte == b'\n') {
            let finished = part.last() == Some(&b'\n');

            if resuming {
                resuming = !finished;
                continue;
            }

            partial.extend_from_slice(part);

            if finished {
                partial.pop();
            } else if partial.len() < following.read {
                continue;
            }

            let line = String::from_utf8_lossy(&partial).into_owned();
            partial.clear();

            if sender.send(Tailed::Line(line)).await.is_err() {
                return;
            }
        }
    }
}

/// Up to `wanted` bytes of a file from `position`.
async fn read_piece(path: &Path, position: u64, wanted: usize) -> std::io::Result<Vec<u8>> {
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(SeekFrom::Start(position)).await?;
    let mut bytes = Vec::with_capacity(wanted);
    file.take(wanted as u64).read_to_end(&mut bytes).await?;
    Ok(bytes)
}

/// The last `lines` lines of a file, oldest first, from its last
/// `TAIL_BYTES`; none for a file that cannot be read.
pub async fn last_lines(path: &Path, lines: usize) -> Vec<String> {
    let Ok(metadata) = tokio::fs::metadata(path).await else {
        return Vec::new();
    };

    let start = metadata.len().saturating_sub(TAIL_BYTES);

    let Ok((text, _)) = read_from(path, start).await else {
        return Vec::new();
    };

    let mut recent: Vec<&str> = text.lines().collect();

    // A read that started mid-file begins with a partial line.

    if start > 0 && !recent.is_empty() {
        recent.remove(0);
    }

    let skip = recent.len().saturating_sub(lines);
    recent.into_iter().skip(skip).map(str::to_owned).collect()
}

/// How long a reason taken from a log may be.
const REASON_CHARS: usize = 400;

/// Why a host that did not get its workers ready failed, from what it
/// wrote to its log after `position`: the host's own line saying it could
/// not load the application or cannot start it, a worker's saying it
/// failed to start, or the last line of a traceback. None when the log says nothing of the kind.
pub async fn start_failure(path: &Path, position: u64) -> Option<String> {
    let (text, _) = read_from(path, position).await.ok()?;
    let lines: Vec<&str> = text.lines().collect();

    failure_line(&lines).map(|line| line.chars().take(REASON_CHARS).collect())
}

/// The line of `lines` that says why a start failed, as in `start_failure`.
fn failure_line<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let after = |marker: &str, keep: bool| {
        lines.iter().rev().find_map(|line| {
            line.find(marker).map(|at| {
                if keep {
                    &line[at..]
                } else {
                    &line[at + marker.len()..]
                }
            })
        })
    };

    after("cannot load ", true)
        .or_else(|| after("cannot start: ", false))
        .or_else(|| after("failed to start: ", false))
        .or_else(|| lines.iter().rev().find_map(|line| exception(line)))
}

/// The exception a traceback's last line names, from its class onwards,
/// past anything written in front of it, a tag such as `muru.host[PID]: `
/// included; none for any other line.
fn exception(line: &str) -> Option<&str> {
    let mut ends = line
        .match_indices(": ")
        .map(|(at, _)| at)
        .chain(std::iter::once(line.len()));

    ends.find_map(|class_end| {
        let class_start = line[..class_end]
            .rfind(char::is_whitespace)
            .map_or(0, |at| at + 1);
        let class = &line[class_start..class_end];

        (class.ends_with("Error") || class.ends_with("Exception")).then(|| &line[class_start..])
    })
}

/// The file from `position` to its end as text, and how many bytes that was.
async fn read_from(path: &Path, position: u64) -> std::io::Result<(String, u64)> {
    let mut file = tokio::fs::File::open(path).await?;
    file.seek(SeekFrom::Start(position)).await?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).await?;
    Ok((
        String::from_utf8_lossy(&bytes).into_owned(),
        bytes.len() as u64,
    ))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::{Following, Tailed, failure_line, tail_into};

    /// Issue 1413: a followed file's lines arrive whole and in order
    /// however they fall across the pieces it is read in, a line longer
    /// than a piece in pieces.
    #[tokio::test]
    async fn a_followed_file_is_split_into_lines_across_the_pieces_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("followed.log");
        std::fs::write(&path, "before\n").unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(256);
        let following = Following {
            read: 8,
            behind: 1 << 20,
            resume: 0,
        };
        tokio::spawn(tail_into(path.clone(), 1, true, sender, following));
        assert_eq!(receiver.recv().await, Some(Tailed::Line("before".into())));

        // A line in two writes, short lines, an empty line, and a line
        // of twenty bytes, which is sent in two once what is held of it
        // reaches a piece's eight.

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"one t").unwrap();
        tokio::time::sleep(super::POLL * 2).await;
        file.write_all("wo\n\u{e9}t\u{e9}\n\n0123456789abcdefghij\nlast\n".as_bytes())
            .unwrap();

        let mut lines = Vec::new();

        while lines.last().map(String::as_str) != Some("last") {
            match receiver.recv().await.unwrap() {
                Tailed::Line(line) => lines.push(line),
                Tailed::Skipped(bytes) => panic!("skipped {bytes} bytes"),
            }
        }

        assert_eq!(
            lines,
            [
                "one two",
                "\u{e9}t\u{e9}",
                "",
                "0123456789abcd",
                "efghij",
                "last"
            ]
        );
    }

    /// Issue 1413: a follower too far behind the end of its file is told
    /// how much was skipped, and goes on from whole lines near the end.
    #[tokio::test]
    async fn a_follower_too_far_behind_is_moved_to_the_end_and_told() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fast.log");
        std::fs::write(&path, "start\n").unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let following = Following {
            read: 64,
            behind: 1_000,
            resume: 25,
        };
        tokio::spawn(tail_into(path.clone(), 1, true, sender, following));
        assert_eq!(receiver.recv().await, Some(Tailed::Line("start".into())));

        // A thousand lines of ten bytes between two polls, which is ten
        // times what the follower may be behind. It is moved to the last
        // 25 bytes, in the middle of the line before the last two, and
        // passes over the rest of that line.

        let written: String = (0..1_000)
            .map(|number| format!("line {number:04}\n"))
            .collect();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(written.as_bytes()).unwrap();

        let mut seen = Vec::new();

        for _ in 0..3 {
            seen.push(receiver.recv().await.unwrap());
        }

        assert_eq!(
            seen,
            [
                Tailed::Skipped(9_975),
                Tailed::Line("line 0998".into()),
                Tailed::Line("line 0999".into())
            ]
        );
    }

    #[test]
    fn a_failed_start_is_explained_by_the_line_that_says_why() {
        assert_eq!(
            failure_line(&[
                "2026-01-01T10:00:00Z muru.host[1]: cannot load app:application: KeyError: 'GREETING'",
                "muru.host[1]: stopped",
            ]),
            Some("cannot load app:application: KeyError: 'GREETING'"),
        );
        assert_eq!(
            failure_line(&[
                "muru.host[1]: app:application is served as ASGI",
                "muru.host[1]: cannot start: loop = \"uvloop\" needs the uvloop package",
            ]),
            Some("loop = \"uvloop\" needs the uvloop package"),
        );
        assert_eq!(
            failure_line(&["worker 0 failed to start: ImportError: no such module"]),
            Some("ImportError: no such module"),
        );
        assert_eq!(
            failure_line(&[
                "Traceback (most recent call last):",
                "  File \"app.py\", line 1, in <module>",
                "10:00:00 ModuleNotFoundError: No module named 'markdown'",
            ]),
            Some("ModuleNotFoundError: No module named 'markdown'"),
        );
        assert_eq!(
            failure_line(&[
                "muru.host[1]: Traceback (most recent call last):",
                "muru.host[1]: RuntimeError: deliberate failure",
            ]),
            Some("RuntimeError: deliberate failure"),
        );
        assert_eq!(failure_line(&["muru.host[1]: starting"]), None);
    }
}
