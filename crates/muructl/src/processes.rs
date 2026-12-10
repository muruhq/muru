//! `muructl status --processes` (design specification section 13.10):
//! the instance's processes as Muru's supervision tree, with what each is
//! for, what the operating system says of it and the last second's
//! figures, once, or redrawn with `--watch` until interrupted.

use std::io::{IsTerminal as _, Write as _};
use std::time::{Duration, SystemTime};

use clap::Args;
use muru_proto::admin::v1 as pb;

/// What `muructl status` takes for the process view.
#[derive(Args, Clone, Default)]
pub struct ProcessArgs {
    /// Show the instance's processes as a tree: what each is for, its
    /// user, uptime, CPU and memory, and each worker's figures over the
    /// last second.
    #[arg(long)]
    pub processes: bool,

    /// One application: its data directory beside the status, or with
    /// --processes only its processes, or one release's as APP@RELEASE.
    #[arg(long, value_name = "APP[@RELEASE]")]
    pub app: Option<String>,

    /// With --processes, also the processes Muru did not start, such as
    /// those a worker ran, beneath the process they descend from.
    #[arg(long, requires = "processes")]
    pub all: bool,

    /// With --processes, show the view again every second, or at the
    /// interval given, such as 5s, until interrupted: redrawn in place on
    /// a terminal, one frame after another otherwise, and one JSON
    /// document a line with --json.
    #[arg(
        long,
        value_name = "INTERVAL",
        num_args = 0..=1,
        default_missing_value = "1s",
        value_parser = muru_config::parse_duration,
        requires = "processes"
    )]
    pub watch: Option<Duration>,
}

/// The request the arguments make.
pub fn request(args: &ProcessArgs) -> pb::ListProcessesRequest {
    let (app, release) = match args.app.as_deref().map(|app| app.split_once('@')) {
        Some(Some((app, release))) => (app.to_owned(), release.to_owned()),
        Some(None) => (args.app.clone().unwrap_or_default(), String::new()),
        None => (String::new(), String::new()),
    };

    pb::ListProcessesRequest {
        app,
        release,
        all: args.all,
    }
}

/// Show the processes, once or with `--watch` until interrupted.
pub async fn show(
    socket: &muru_controller::client::Endpoint,
    args: &ProcessArgs,
    json: bool,
) -> anyhow::Result<()> {
    let request = request(args);
    let mut client = muru_controller::client::connect(socket).await?;

    let Some(every) = args.watch else {
        let answer = client
            .list_processes(request)
            .await
            .map_err(|status| anyhow::anyhow!("{}", status.message()))?
            .into_inner();

        if json {
            return crate::admin::print_answer(&answer);
        }

        print!("{}", render(&answer, None, terminal_width()));
        return Ok(());
    };

    let redraw = std::io::stdout().is_terminal() && !json;
    let mut ticks = tokio::time::interval(every.max(Duration::from_millis(100)));
    let mut first = true;

    loop {
        ticks.tick().await;
        let answer = client
            .list_processes(request.clone())
            .await
            .map_err(|status| anyhow::anyhow!("{}", status.message()))?
            .into_inner();

        let frame = if json {
            format!("{}\n", serde_json::to_string(&answer)?)
        } else if redraw {
            // Home and clear, then the frame: drawn in place.

            format!(
                "\x1b[H\x1b[2J{}",
                render(&answer, Some(every), terminal_width())
            )
        } else {
            let gap = if first { "" } else { "\n" };
            format!("{gap}{}", render(&answer, Some(every), None))
        };

        // A reader that has gone ends the watch, as it ends `head`.

        let mut out = std::io::stdout().lock();
        out.write_all(frame.as_bytes())
            .and_then(|()| out.flush())
            .inspect_err(muru_common::log::reader_gone)?;
        first = false;
    }
}

/// One row of the table.
struct Row {
    pid: String,
    role: String,
    what: String,
    user: String,
    up: String,
    cpu: String,
    rss: String,
    figures: Option<pb::Figures>,
    /// What the release's default mount runs as, which chooses GIL/LAG.
    interface: String,
}

/// The columns of standard output when it is a terminal, for fitting
/// the view to it (issue 840); none for a pipe or a file.
fn terminal_width() -> Option<usize> {
    if !std::io::stdout().is_terminal() {
        return None;
    }

    terminal_size::terminal_size().map(|(width, _)| usize::from(width.0))
}

/// The narrowest WHAT column fitting the view cuts it to.
const NARROWEST_WHAT: usize = 24;

/// The columns a fitted table never leaves out.
const KEPT_COLUMNS: [&str; 3] = ["PID", "ROLE", "WHAT"];

/// How a table was fitted to a terminal: the spaces between its columns,
/// and the columns left out for want of room.
struct Fitted {
    gap: usize,
    left_out: Vec<String>,
}

impl Default for Fitted {
    fn default() -> Self {
        Self {
            gap: 3,
            left_out: Vec::new(),
        }
    }
}

/// The view as text: with `every`, a line naming the instance, the time
/// and the interval first; then the daemon's state directory and the
/// instance's figures, and the table. With `width`, a terminal's
/// columns, the view is fitted to them.
pub fn render(answer: &pb::Processes, every: Option<Duration>, width: Option<usize>) -> String {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);

    render_at(answer, every, now, width)
}

/// The view as `render` draws it, with `now`, in Unix milliseconds, as
/// the time the uptimes are counted to.
fn render_at(
    answer: &pb::Processes,
    every: Option<Duration>,
    now: u64,
    width: Option<usize>,
) -> String {
    let mut text = String::new();

    if let Some(every) = every {
        let up = uptime(now.saturating_sub(answer.started_unix_ms));
        let sampled = SystemTime::UNIX_EPOCH + Duration::from_millis(answer.sampled_unix_ms);
        let clock = muru_common::log::clock(sampled);
        let clock = clock.split('.').next().unwrap_or_default();
        text.push_str(&format!(
            "muru {} on {}   {} up {up}   {clock}   every {}\n",
            answer.version,
            answer.hostname,
            answer.mode,
            muru_config::format_duration(every)
        ));
    }

    // Issue 840: the daemon's state directory has a line of its own, so
    // its length widens no row.

    if !answer.state_dir.is_empty() {
        text.push_str(&format!("daemon  state {}\n", answer.state_dir));
    }

    if let Some(figures) = &answer.figures {
        let parts = [
            format!("{} req/s", rate(figures.requests_per_second)),
            format!("{} err/s", rate(figures.errors_per_second)),
            format!("p50 {} ms", milliseconds(figures.p50_ms)),
            format!("p95 {} ms", milliseconds(figures.p95_ms)),
            format!("in flight {}", thousands(figures.in_flight)),
            format!("ws {}", thousands(figures.websockets)),
            format!("conns {}", thousands(figures.connections)),
            format!("tls {}/s", rate(figures.tls_handshakes_per_second)),
            format!(
                "in {}/s",
                crate::admin::human_size(figures.received_bytes_per_second as u64)
            ),
            format!(
                "out {}/s",
                crate::admin::human_size(figures.sent_bytes_per_second as u64)
            ),
        ];
        text.push_str(&wrapped("edge  ", &parts, width));
    }

    if !answer.state_dir.is_empty() || answer.figures.is_some() {
        text.push('\n');
    }

    let mut rows = Vec::new();

    if let Some(root) = &answer.root {
        flatten(root, "", "", true, now, &mut rows);
    }

    // The user column is the daemon's: a development run's processes are
    // all its own user's.

    let with_user = answer.mode == "daemon";
    let with_figures = rows.iter().any(|row| row.figures.is_some());
    let mut header = vec!["PID", "ROLE", "WHAT"];

    if with_user {
        header.push("USER");
    }

    header.extend(["UP", "CPU", "RSS"]);

    if with_figures {
        header.extend(["REQ/S", "BUSY", "QUEUE", "P95", "GIL/LAG"]);
    }

    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let mut cells = vec![row.pid.clone(), row.role.clone(), row.what.clone()];

            if with_user {
                cells.push(row.user.clone());
            }

            cells.extend([row.up.clone(), row.cpu.clone(), row.rss.clone()]);

            if with_figures {
                cells.extend(figure_cells(row.figures.as_ref(), &row.interface));
            }

            cells
        })
        .collect();

    let mut header: Vec<String> = header.into_iter().map(str::to_owned).collect();
    let mut table = table;

    let fitted = match width {
        Some(width) => fit(&mut header, &mut table, width),
        None => Fitted::default(),
    };

    let widths = column_widths(&header, &table);
    let gap = " ".repeat(fitted.gap);

    // Text columns are aligned left, figures right.

    let numeric = |name: &str| !matches!(name, "PID" | "ROLE" | "WHAT" | "USER");

    for cells in std::iter::once(&header).chain(&table) {
        let line: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(column, cell)| {
                let pad = widths[column].saturating_sub(cell.chars().count());

                if numeric(&header[column]) && column > 0 {
                    format!("{}{cell}", " ".repeat(pad))
                } else {
                    format!("{cell}{}", " ".repeat(pad))
                }
            })
            .collect();
        let line = line.join(&gap);
        let line = line.trim_end();

        // What still does not fit is cut at the terminal's edge, as ps
        // cuts its lines.

        match width {
            Some(width) if line.chars().count() > width => {
                text.extend(line.chars().take(width));
            }
            _ => text.push_str(line),
        }

        text.push('\n');
    }

    if !fitted.left_out.is_empty() {
        text.push_str(&format!(
            "left out to fit: {}\n",
            crate::and_list(&fitted.left_out)
        ));
    }

    if marked(answer.root.as_ref()) {
        text.push_str("* counts the last second of a worker that has exited and is not listed\n");
    }

    text
}

/// Each column's width: its widest cell, the header's among them.
fn column_widths(header: &[String], table: &[Vec<String>]) -> Vec<usize> {
    (0..header.len())
        .map(|column| {
            std::iter::once(header)
                .chain(table.iter().map(Vec::as_slice))
                .map(|cells| cells[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect()
}

/// Fit the table to a terminal `width` columns wide (issue 840), each
/// step only while it is still too wide: the figure columns empty in
/// every row are left out; the columns close up to two spaces apart;
/// the WHAT column is cut, each cut cell ending in an ellipsis, as far
/// as `NARROWEST_WHAT`; and the last columns are left out, from the
/// right, but never PID, ROLE or WHAT.
fn fit(header: &mut Vec<String>, table: &mut [Vec<String>], width: usize) -> Fitted {
    let figures = ["REQ/S", "BUSY", "QUEUE", "P95", "GIL/LAG"];
    let empty: Vec<usize> = (0..header.len())
        .filter(|column| figures.contains(&header[*column].as_str()))
        .filter(|column| table.iter().all(|cells| cells[*column].is_empty()))
        .collect();

    for column in empty.into_iter().rev() {
        remove_column(header, table, column);
    }

    let mut fitted = Fitted::default();
    let total = |header: &[String], table: &[Vec<String>], gap: usize| {
        let widths = column_widths(header, table);
        widths.iter().sum::<usize>() + gap * widths.len().saturating_sub(1)
    };

    if total(header, table, fitted.gap) <= width {
        return fitted;
    }

    fitted.gap = 2;

    if let Some(what) = header.iter().position(|name| name == "WHAT") {
        let current = total(header, table, fitted.gap);
        let others = current - column_widths(header, table)[what];
        let room = width.saturating_sub(others).max(NARROWEST_WHAT);

        for cells in table.iter_mut() {
            if cells[what].chars().count() > room {
                let kept: String = cells[what].chars().take(room - 1).collect();
                cells[what] = format!("{kept}\u{2026}");
            }
        }
    }

    while total(header, table, fitted.gap) > width
        && header
            .last()
            .is_some_and(|name| !KEPT_COLUMNS.contains(&name.as_str()))
    {
        let last = header.len() - 1;
        fitted.left_out.insert(0, header[last].clone());
        remove_column(header, table, last);
    }

    fitted
}

/// Leave one column out of the header and every row.
fn remove_column(header: &mut Vec<String>, table: &mut [Vec<String>], column: usize) {
    header.remove(column);

    for cells in table.iter_mut() {
        cells.remove(column);
    }
}

/// A line of `parts` after `lead`, two spaces apart, wrapped to `width`
/// columns when there is one, each further line indented under the
/// first part.
fn wrapped(lead: &str, parts: &[String], width: Option<usize>) -> String {
    let indent = " ".repeat(lead.chars().count());
    let mut text = String::new();
    let mut line = lead.to_owned();
    let mut first = true;

    for part in parts {
        let gap = if first { "" } else { "  " };
        let longer = line.chars().count() + gap.len() + part.chars().count();

        if !first && width.is_some_and(|width| longer > width) {
            text.push_str(&line);
            text.push('\n');
            line = format!("{indent}{part}");
        } else {
            line.push_str(gap);
            line.push_str(part);
        }

        first = false;
    }

    text.push_str(&line);
    text.push('\n');
    text
}

/// Whether any row's figures count a worker no longer listed.
fn marked(process: Option<&pb::Process>) -> bool {
    let Some(process) = process else {
        return false;
    };

    process
        .figures
        .as_ref()
        .is_some_and(|figures| figures.departed > 0)
        || process.groups.iter().any(|group| {
            group
                .figures
                .as_ref()
                .is_some_and(|figures| figures.departed > 0)
        })
        || process.children.iter().any(|child| marked(Some(child)))
}

/// The rows of a process and those beneath it, with the tree's lines: a
/// host's groups, when it has several, as rows of their own before its
/// workers.
fn flatten(
    process: &pb::Process,
    lead: &str,
    branch: &str,
    root: bool,
    now: u64,
    rows: &mut Vec<Row>,
) {
    let mut what = process.what.clone();

    if process.readopted {
        what.push_str(&format!(
            " (re-adopted, OS parent {})",
            process.os_parent_pid
        ));
    }

    rows.push(Row {
        pid: process.pid.to_string(),
        role: format!("{lead}{branch}{}", process.role),
        what,
        user: process.user.clone(),
        up: process
            .started_unix_ms
            .map(|started| uptime(now.saturating_sub(started)))
            .unwrap_or_default(),
        cpu: process
            .cpu_percent
            .map(|percent| format!("{percent:.1}%"))
            .unwrap_or_default(),
        rss: process
            .rss_bytes
            .map(crate::admin::human_size)
            .unwrap_or_default(),
        figures: process.figures,
        interface: process.interface.clone(),
    });

    let below = if root {
        String::new()
    } else if branch.starts_with('└') {
        format!("{lead}   ")
    } else {
        format!("{lead}│  ")
    };

    let count = process.children.len();
    let mut shown_group = String::new();

    for (at, child) in process.children.iter().enumerate() {
        let last = at + 1 == count;

        // A group's row before its first worker.

        if child.role == "worker"
            && child.group != shown_group
            && let Some(group) = process
                .groups
                .iter()
                .find(|group| group.group == child.group)
        {
            rows.push(Row {
                pid: String::new(),
                role: format!("{below}├─ group"),
                what: group.group.clone(),
                user: String::new(),
                up: String::new(),
                cpu: String::new(),
                rss: String::new(),
                figures: group.figures,
                interface: process.interface.clone(),
            });
            shown_group.clone_from(&child.group);
        }

        let branch = if last { "└─ " } else { "├─ " };
        flatten(child, &below, branch, false, now, rows);
    }
}

/// The figure columns: requests per second, busy slots of the slots,
/// requests waiting, p95 total time, and under GIL/LAG the p95 of the
/// event loop's lag for a release whose default mount is ASGI and of the
/// GIL wait for any other, either when the host has not said which.
/// Beside a loop's lag, in brackets, the most requests that waited for
/// the loop between the worker's last two reports, when any did (issue
/// 1291).
fn figure_cells(figures: Option<&pb::Figures>, interface: &str) -> Vec<String> {
    let Some(figures) = figures else {
        return vec![String::new(); 5];
    };

    let busy = match (figures.busy, figures.slots) {
        (Some(busy), Some(slots)) => format!("{busy}/{slots}"),
        _ => String::new(),
    };

    let of_the_loop = match interface {
        "asgi" => true,
        "" => figures.gil_wait_p95_ms.is_none(),
        _ => false,
    };

    let waiting = figures
        .loop_waiting
        .filter(|waiting| of_the_loop && *waiting > 0)
        .map(|waiting| format!(" ({waiting})"))
        .unwrap_or_default();

    let wait = if of_the_loop {
        figures.loop_lag_p95_ms
    } else {
        figures.gil_wait_p95_ms
    }
    .map(|ms| format!("{} ms{waiting}", milliseconds(ms)))
    .unwrap_or_default();

    // Issue 613: a mark where the figures count, for a second, a worker
    // that has exited and is no longer listed.

    let mark = if figures.departed > 0 { "*" } else { "" };

    vec![
        figures
            .requests_per_second
            .map(|value| format!("{}{mark}", rate(value)))
            .unwrap_or_default(),
        busy,
        figures
            .queue
            .map(|queue| queue.to_string())
            .unwrap_or_default(),
        figures
            .p95_ms
            .map(|ms| format!("{} ms", milliseconds(ms)))
            .unwrap_or_default(),
        wait,
    ]
}

/// A rate: whole with thousands separated from 10 up, one decimal below.
fn rate(value: f64) -> String {
    if value >= 10.0 {
        thousands(value.round() as u64)
    } else if value == 0.0 {
        "0".to_owned()
    } else {
        format!("{value:.1}")
    }
}

/// Milliseconds, whole from 10 up and to one decimal below.
fn milliseconds(value: f64) -> String {
    if value >= 10.0 {
        thousands(value.round() as u64)
    } else {
        format!("{value:.1}")
    }
}

/// A count with its thousands separated by commas.
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();

    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }

        out.push(digit);
    }

    out
}

/// How long a process has been up, in its two largest units: 3d2h,
/// 5h12m, 12m, 45s.
fn uptime(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3600 % 24, seconds / 60 % 60);

    if days > 0 {
        format!("{days}d{hours}h")
    } else if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn process(pid: u32, role: &str, what: &str, children: Vec<pb::Process>) -> pb::Process {
        pb::Process {
            pid,
            role: role.to_owned(),
            what: what.to_owned(),
            children,
            ..pb::Process::default()
        }
    }

    /// Issue 1291: beside an event loop's lag, the most requests that
    /// waited for the loop between the worker's last two reports.
    #[test]
    fn the_requests_waiting_for_a_loop_are_beside_its_lag() {
        let figures = pb::Figures {
            gil_wait_p95_ms: Some(0.2),
            loop_lag_p95_ms: Some(30.0),
            loop_waiting: Some(14),
            ..pb::Figures::default()
        };
        assert_eq!(figure_cells(Some(&figures), "asgi")[4], "30 ms (14)");
        assert_eq!(figure_cells(Some(&figures), "wsgi")[4], "0.2 ms");

        let none = pb::Figures {
            loop_waiting: Some(0),
            ..figures
        };
        assert_eq!(figure_cells(Some(&none), "asgi")[4], "30 ms");
    }

    #[test]
    fn the_tree_is_drawn_with_its_lines_and_what_differs_from_the_os() {
        let mut host = process(
            4301,
            "host",
            "shop@r42",
            vec![
                process(4302, "relay", "shop@r42 output to shop/r42.log", vec![]),
                process(4310, "worker", "group default, worker 0", vec![]),
            ],
        );
        host.readopted = true;
        host.os_parent_pid = 1;
        host.children[1].figures = Some(pb::Figures {
            requests_per_second: Some(512.4),
            busy: Some(14),
            slots: Some(16),
            p95_ms: Some(40.2),
            gil_wait_p95_ms: Some(1.25),
            ..pb::Figures::default()
        });
        let answer = pb::Processes {
            mode: "daemon".to_owned(),
            root: Some(process(
                4242,
                "daemon",
                "system daemon",
                vec![process(4250, "edge", "listening on :80", vec![]), host],
            )),
            ..pb::Processes::default()
        };

        let text = render(&answer, None, None);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("PID"), "{text}");
        assert!(
            lines[0].contains("USER") && lines[0].contains("GIL/LAG"),
            "{text}"
        );
        assert!(lines[1].starts_with("4242   daemon"), "{text}");
        assert!(lines[2].contains("├─ edge"), "{text}");
        assert!(
            lines[3].contains("└─ host") && lines[3].contains("(re-adopted, OS parent 1)"),
            "{text}"
        );
        assert!(lines[4].contains("   ├─ relay"), "{text}");
        assert!(lines[5].contains("   └─ worker"), "{text}");
        assert!(
            lines[5].contains("512") && lines[5].contains("14/16") && lines[5].contains("40 ms"),
            "{text}"
        );
        assert!(
            lines[5].contains("1.2 ms") || lines[5].contains("1.3 ms"),
            "{text}"
        );
    }

    // The guides' examples of `muructl status --processes` are what the
    // command prints for an instance built here as the daemon and a run
    // build their answers, so they cannot drift from it (issue 601).

    use std::collections::HashMap;

    use muru_controller::processes::{Figures, Known, OsProcess, tree_from, worker_phrase};

    /// When the examples are taken, Unix milliseconds.
    const NOW: u64 = 1_800_000_000_000;

    /// An instance for an example: what is known of each process, what
    /// the operating system says of it, and the live figures.
    #[derive(Default)]
    struct Example {
        known: Vec<Known>,
        os: HashMap<u32, OsProcess>,
        cpu: HashMap<u32, f64>,
        users: HashMap<u32, &'static str>,
        figures: Figures,
    }

    impl Example {
        /// A process, with its operating system parent, its user, how long
        /// it has been up, its CPU percentage and its resident memory.
        fn add(
            &mut self,
            known: Known,
            os_parent: u32,
            user: &'static str,
            up_s: u64,
            cpu: f64,
            rss_mb: f64,
        ) {
            let pid = known.pid;
            self.os.insert(
                pid,
                OsProcess {
                    pid,
                    parent: os_parent,
                    started_unix_ms: Some(NOW - up_s * 1000),
                    rss: Some((rss_mb * 1024.0 * 1024.0) as u64),
                    name: if known.role == "server" {
                        "/srv/blog/.venv/bin/gunicorn --workers 2 blog:app".to_owned()
                    } else {
                        String::new()
                    },
                    ..OsProcess::default()
                },
            );
            self.cpu.insert(pid, cpu);
            self.users.insert(pid, user);
            self.known.push(known);
        }

        /// A process Muru did not start, such as a managed server's
        /// worker, which only the operating system lists.
        fn unknown(
            &mut self,
            pid: u32,
            parent: u32,
            user: &'static str,
            up_s: u64,
            cpu: f64,
            rss_mb: f64,
        ) {
            self.os.insert(
                pid,
                OsProcess {
                    pid,
                    parent,
                    started_unix_ms: Some(NOW - up_s * 1000),
                    rss: Some((rss_mb * 1024.0 * 1024.0) as u64),
                    name: "/srv/blog/.venv/bin/python3.14 /srv/blog/.venv/bin/gunicorn".to_owned(),
                    ..OsProcess::default()
                },
            );
            self.cpu.insert(pid, cpu);
            self.users.insert(pid, user);
        }

        /// A worker's figures over the last second, with its GIL wait and
        /// its loop's lag.
        #[allow(clippy::too_many_arguments)]
        fn worker(
            &mut self,
            pid: u32,
            socket: &str,
            rate: f64,
            busy: u32,
            slots: u32,
            p95: f64,
            wait: (Option<f64>, Option<f64>),
        ) {
            self.figures.workers.insert(
                socket.to_owned(),
                pb::Figures {
                    requests_per_second: Some(rate),
                    busy: Some(busy),
                    slots: Some(slots),
                    p95_ms: Some(p95),
                    ..pb::Figures::default()
                },
            );
            self.figures.signals.insert(pid, wait);
        }

        /// A worker group's figures over the last second.
        #[allow(clippy::too_many_arguments)]
        fn group(
            &mut self,
            app: &str,
            release: &str,
            group: &str,
            rate: f64,
            busy: u32,
            slots: u32,
            queue: u32,
            p95: f64,
            wait: (Option<f64>, Option<f64>),
        ) {
            self.figures.groups.insert(
                (app.to_owned(), release.to_owned(), group.to_owned()),
                pb::Figures {
                    requests_per_second: Some(rate),
                    busy: Some(busy),
                    slots: Some(slots),
                    queue: Some(queue),
                    p95_ms: Some(p95),
                    gil_wait_p95_ms: wait.0,
                    loop_lag_p95_ms: wait.1,
                    departed: 0,
                    loop_waiting: None,
                    contention: None,
                },
            );
        }

        /// Say what an application's default mount runs as, on its host
        /// and workers, as the host announces it.
        fn interface(&mut self, app: &str, interface: &str) {
            for known in &mut self.known {
                if known.app == app && matches!(known.role, "host" | "worker") {
                    known.interface = interface.to_owned();
                }
            }
        }

        /// The answer to ListProcesses for the instance.
        fn answer(self, mode: &str) -> pb::Processes {
            let mut root = tree_from(&self.known, &self.os, &self.cpu, &self.figures);

            fn name_users(node: &mut pb::Process, users: &HashMap<u32, &'static str>) {
                node.user = users.get(&node.pid).copied().unwrap_or_default().to_owned();

                for child in &mut node.children {
                    name_users(child, users);
                }
            }

            if let Some(root) = &mut root {
                name_users(root, &self.users);
            }

            pb::Processes {
                mode: mode.to_owned(),
                root,
                figures: Some(self.figures.instance),
                ..pb::Processes::default()
            }
        }
    }

    fn known(pid: u32, parent: u32, role: &'static str, what: &str) -> Known {
        Known {
            pid,
            parent,
            role,
            what: what.to_owned(),
            ..Known::default()
        }
    }

    /// A worker of a release, as the daemon or a run knows it.
    fn worker(
        pid: u32,
        host: u32,
        app: &str,
        release: &str,
        group: &str,
        index: u32,
        with_group: bool,
    ) -> Known {
        Known {
            app: app.to_owned(),
            release: release.to_owned(),
            group: group.to_owned(),
            index: Some(index),
            socket: Some(format!("{app}/{release}/{group}-{index}.sock")),
            ..known(
                pid,
                host,
                "worker",
                &worker_phrase(group, index, "ready", with_group),
            )
        }
    }

    /// A release's host and its log relay, as the daemon knows them.
    fn host(
        pid: u32,
        daemon: u32,
        app: &str,
        release: &str,
        groups: &[&str],
        (state, phrase): (&str, &str),
    ) -> [Known; 2] {
        let subject = format!("{app}@{release}");

        [
            Known {
                app: app.to_owned(),
                release: release.to_owned(),
                groups: groups.iter().map(|group| (*group).to_owned()).collect(),
                state: state.to_owned(),
                ..known(
                    pid,
                    daemon,
                    "host",
                    &muru_controller::processes::host_phrase(&subject, phrase),
                )
            },
            Known {
                app: app.to_owned(),
                release: release.to_owned(),
                spawned_by: daemon,
                ..known(
                    pid + 1,
                    pid,
                    "relay",
                    &format!("{subject} output to apps/{app}/{release}.log"),
                )
            },
        ]
    }

    /// The daemon guide's example: a daemon with two applications in
    /// worker processes, one with a named group and a release kept warm
    /// after a deploy, and a managed server.
    fn daemon_example() -> pb::Processes {
        let mut example = Example::default();
        let day = 86_400;
        let listening = [
            ("0.0.0.0:80".parse().expect("an address"), false),
            ("0.0.0.0:443".parse().expect("an address"), true),
        ];

        example.add(
            known(
                4242,
                0,
                "daemon",
                &muru_controller::processes::daemon_phrase("system"),
            ),
            1,
            "muru",
            3 * day + 2 * 3600,
            0.3,
            38.0,
        );
        example.add(
            known(
                4250,
                4242,
                "edge",
                &format!(
                    "listening on {}",
                    muru_controller::processes::addresses(&listening)
                ),
            ),
            4242,
            "muru",
            3 * day + 2 * 3600,
            2.1,
            61.0,
        );

        let [shop, relay] = host(
            4301,
            4242,
            "shop",
            "r42",
            &["default", "crawlers"],
            ("serving", "serving"),
        );
        example.add(shop, 4242, "shop", 5 * 3600 + 12 * 60, 0.0, 92.0);
        example.add(relay, 4242, "shop", 5 * 3600 + 12 * 60, 0.1, 7.0);
        example.add(
            worker(4310, 4301, "shop", "r42", "default", 0, true),
            4301,
            "shop",
            5 * 3600 + 12 * 60,
            12.3,
            140.0,
        );
        example.add(
            worker(4311, 4301, "shop", "r42", "default", 1, true),
            4301,
            "shop",
            2 * 3600 + 3 * 60,
            11.8,
            138.0,
        );
        example.add(
            worker(4320, 4301, "shop", "r42", "crawlers", 0, true),
            4301,
            "shop",
            5 * 3600 + 12 * 60,
            1.0,
            120.0,
        );
        example.worker(
            4310,
            "shop/r42/default-0.sock",
            512.0,
            14,
            16,
            40.2,
            (Some(2.0), None),
        );
        example.worker(
            4311,
            "shop/r42/default-1.sock",
            508.0,
            13,
            16,
            42.0,
            (Some(2.2), None),
        );
        example.worker(
            4320,
            "shop/r42/crawlers-0.sock",
            61.0,
            4,
            8,
            120.0,
            (Some(0.4), None),
        );
        example.group(
            "shop",
            "r42",
            "default",
            1020.0,
            27,
            32,
            3,
            41.0,
            (Some(2.1), None),
        );
        example.group(
            "shop",
            "r42",
            "crawlers",
            61.0,
            4,
            8,
            0,
            120.0,
            (Some(0.4), None),
        );

        // The release the last deploy replaced, kept warm with one worker
        // in each group for a rollback.

        let [kept, relay] = host(
            4290,
            4242,
            "shop",
            "r41",
            &["default", "crawlers"],
            ("retained", "retained until 07:40 UTC"),
        );
        example.add(kept, 4242, "shop", 5 * 3600 + 13 * 60, 0.0, 91.0);
        example.add(relay, 4242, "shop", 5 * 3600 + 13 * 60, 0.0, 7.0);
        example.add(
            worker(4292, 4290, "shop", "r41", "default", 0, true),
            4290,
            "shop",
            5 * 3600 + 13 * 60,
            0.0,
            131.0,
        );
        example.add(
            worker(4293, 4290, "shop", "r41", "crawlers", 0, true),
            4290,
            "shop",
            5 * 3600 + 13 * 60,
            0.0,
            118.0,
        );

        let [api, relay] = host(
            4330,
            4242,
            "api",
            "r7",
            &["default"],
            ("serving", "serving"),
        );
        example.add(api, 4242, "api", day + 4 * 3600, 0.0, 88.0);
        example.add(relay, 4242, "api", day + 4 * 3600, 0.0, 7.0);
        example.add(
            worker(4340, 4330, "api", "r7", "default", 0, true),
            4330,
            "api",
            day + 4 * 3600,
            4.2,
            131.0,
        );
        example.worker(
            4340,
            "api/r7/default-0.sock",
            203.0,
            6,
            64,
            12.0,
            (Some(0.1), Some(48.0)),
        );
        example.group(
            "api",
            "r7",
            "default",
            203.0,
            6,
            64,
            0,
            12.0,
            (Some(0.1), Some(48.0)),
        );
        example.interface("api", "asgi");
        example.interface("shop", "wsgi");

        example.add(
            Known {
                app: "blog".to_owned(),
                release: "r3".to_owned(),
                ..known(4400, 4242, "relay", "blog@r3 output to apps/blog/r3.log")
            },
            4242,
            "blog",
            day,
            0.0,
            7.0,
        );
        example.add(
            Known {
                app: "blog".to_owned(),
                release: "r3".to_owned(),
                index: Some(0),
                program: "gunicorn".to_owned(),
                ..known(4401, 4400, "server", "blog@r3 instance 0")
            },
            4400,
            "blog",
            day,
            0.8,
            74.0,
        );
        example.unknown(4402, 4401, "blog", day, 2.4, 96.0);
        example.unknown(4403, 4401, "blog", day, 2.2, 95.0);

        example.figures.instance = pb::InstanceFigures {
            requests_per_second: 1284.0,
            errors_per_second: 3.0,
            p50_ms: 4.0,
            p95_ms: 38.0,
            in_flight: 41,
            websockets: 212,
            connections: 1903,
            tls_handshakes_per_second: 12.0,
            received_bytes_per_second: 2.1 * 1024.0 * 1024.0,
            sent_bytes_per_second: 46.4 * 1024.0 * 1024.0,
        };

        let mut answer = example.answer("daemon");
        answer.state_dir = "/var/lib/muru".to_owned();
        answer
    }

    /// The architecture page's example: a development run of one
    /// application with two workers.
    fn run_example() -> pb::Processes {
        let mut example = Example::default();

        example.add(
            known(4100, 0, "run", "controller and edge, :8080"),
            4000,
            "you",
            12 * 60,
            1.1,
            24.0,
        );
        example.add(
            Known {
                app: "app".to_owned(),
                release: "r1".to_owned(),
                ..known(4105, 4100, "host", "app:application (r1)")
            },
            4100,
            "you",
            12 * 60,
            0.0,
            71.0,
        );
        example.add(
            Known {
                app: "app".to_owned(),
                release: "r1".to_owned(),
                spawned_by: 4100,
                ..known(4106, 4105, "relay", "output to muructl")
            },
            4100,
            "you",
            12 * 60,
            0.0,
            7.0,
        );
        example.add(
            worker(4107, 4105, "app", "r1", "default", 0, false),
            4105,
            "you",
            12 * 60,
            3.0,
            96.0,
        );
        example.add(
            worker(4108, 4105, "app", "r1", "default", 1, false),
            4105,
            "you",
            12 * 60,
            2.8,
            95.0,
        );
        example.worker(
            4107,
            "app/r1/default-0.sock",
            0.3,
            0,
            4,
            9.4,
            (Some(0.1), None),
        );
        example.worker(
            4108,
            "app/r1/default-1.sock",
            0.2,
            0,
            4,
            8.8,
            (Some(0.1), None),
        );
        example.group("app", "r1", "default", 0.5, 0, 8, 0, 9.4, (Some(0.1), None));
        example.interface("app", "wsgi");
        example.figures.instance = pb::InstanceFigures {
            requests_per_second: 0.5,
            p50_ms: 3.1,
            p95_ms: 9.4,
            connections: 1,
            sent_bytes_per_second: 118.0,
            ..pb::InstanceFigures::default()
        };

        example.answer("run")
    }

    /// The example in a page: the block that follows the command line.
    fn shown(page: &str) -> String {
        let marker = "```console\n$ muructl status --processes\n";
        let start = page.find(marker).expect("the page has the example") + marker.len();
        let end = start + page[start..].find("```").expect("the example ends");
        page[start..end].to_owned()
    }

    /// With `MURU_WRITE_EXAMPLES=1` the test writes what the command
    /// prints into the pages instead, for a change to the view.
    #[test]
    fn the_guides_examples_are_what_the_command_prints() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let pages = [
            ("docs/howto/daemon.md", daemon_example()),
            ("docs/how-it-works/index.md", run_example()),
        ];
        let write = std::env::var_os("MURU_WRITE_EXAMPLES").is_some();

        for (name, answer) in pages {
            let path = root.join(name);
            let page = std::fs::read_to_string(&path).expect("the page");
            let printed = render_at(&answer, None, NOW, None);
            let example = shown(&page);

            if write {
                std::fs::write(&path, page.replacen(&example, &printed, 1)).expect("the page");
                continue;
            }

            assert_eq!(
                example, printed,
                "{name}: the example is not what the command prints; \
                 MURU_WRITE_EXAMPLES=1 writes it"
            );
        }
    }

    #[test]
    fn figures_counting_a_worker_that_has_gone_are_marked_and_explained() {
        let mut answer = daemon_example();
        let shown = render_at(&answer, None, NOW, None);
        assert!(!shown.contains("* counts"), "{shown}");

        let host = answer
            .root
            .as_mut()
            .and_then(|root| root.children.iter_mut().find(|child| child.role == "host"))
            .expect("a host");

        if let Some(figures) = host.figures.as_mut() {
            figures.departed = 1;
        }

        let shown = render_at(&answer, None, NOW, None);
        assert!(
            shown.ends_with(
                "* counts the last second of a worker that has exited and is not listed\n"
            ),
            "{shown}"
        );
        assert!(shown.contains("203*"), "{shown}");
    }

    #[test]
    fn on_a_terminal_the_view_is_fitted_to_its_width() {
        let mut answer = daemon_example();
        answer.state_dir = "~/workshops/deploying-without-downtime/work/muru/state".to_owned();

        if let Some(root) = answer.root.as_mut() {
            root.children[0].what = format!("listening on {}", ["127.0.0.1:8080"; 6].join(", "));
        }

        let piped = render_at(&answer, None, NOW, None);
        assert!(
            piped.lines().any(|line| line.chars().count() > 80),
            "{piped}"
        );

        // Issue 840: every line fits, the daemon's state directory is on
        // a line of its own, whole, the edge's figures wrap under their
        // first, and WHAT is cut with an ellipsis.

        let fitted = render_at(&answer, None, NOW, Some(80));

        for line in fitted.lines() {
            assert!(line.chars().count() <= 80, "{line:?} in\n{fitted}");
        }

        let lines: Vec<&str> = fitted.lines().collect();
        assert_eq!(
            lines[0],
            "daemon  state ~/workshops/deploying-without-downtime/work/muru/state"
        );
        assert!(lines[1].starts_with("edge  1,284 req/s"), "{fitted}");
        assert!(lines[2].starts_with("      "), "{fitted}");
        assert!(
            fitted.contains("listening on 127.0.0.1:\u{2026}"),
            "{fitted}"
        );
        assert!(
            fitted.contains("4242  daemon                  system daemon "),
            "{fitted}"
        );

        // The columns with no room are left out whole, and named.

        assert!(lines[4].ends_with("UP    CPU"), "{fitted}");
        assert!(
            fitted.ends_with("left out to fit: RSS, REQ/S, BUSY, QUEUE, P95 and GIL/LAG\n"),
            "{fitted}"
        );
    }

    #[test]
    fn on_a_terminal_figure_columns_empty_in_every_row_are_left_out() {
        fn clear(process: &mut pb::Process) {
            if let Some(figures) = process.figures.as_mut() {
                *figures = pb::Figures {
                    busy: figures.busy,
                    slots: figures.slots,
                    ..pb::Figures::default()
                };
            }

            for group in &mut process.groups {
                group.figures = None;
            }

            process.children.iter_mut().for_each(clear);
        }

        let mut answer = run_example();

        if let Some(root) = answer.root.as_mut() {
            clear(root);
        }

        let header = |text: &str| {
            text.lines()
                .find(|line| line.starts_with("PID"))
                .map(str::to_owned)
        };
        let piped = header(&render_at(&answer, None, NOW, None)).expect("a header");
        let fitted = header(&render_at(&answer, None, NOW, Some(200))).expect("a header");
        assert!(
            piped.contains("REQ/S") && piped.contains("QUEUE"),
            "{piped}"
        );
        assert!(fitted.contains("BUSY"), "{fitted}");

        for left_out in ["REQ/S", "QUEUE", "P95", "GIL/LAG"] {
            assert!(!fitted.contains(left_out), "{fitted}");
        }
    }

    #[test]
    fn figures_read_as_a_person_would_say_them() {
        assert_eq!(thousands(1_903), "1,903");
        assert_eq!(thousands(12), "12");
        assert_eq!(rate(1284.4), "1,284");
        assert_eq!(rate(0.5), "0.5");
        assert_eq!(uptime(3 * 86_400_000 + 2 * 3_600_000), "3d2h");
        assert_eq!(uptime(5 * 3_600_000 + 12 * 60_000), "5h12m");
        assert_eq!(uptime(45_000), "45s");
    }

    #[test]
    fn an_application_and_a_release_are_named_together() {
        let args = ProcessArgs {
            processes: true,
            app: Some("shop@r42".to_owned()),
            ..ProcessArgs::default()
        };
        let asked = request(&args);
        assert_eq!(
            (asked.app.as_str(), asked.release.as_str()),
            ("shop", "r42")
        );
    }
}
