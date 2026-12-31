//! Configuration schema types, TOML parsing, validation, precedence merge and JSON Schema output.
//!
//! Every user-visible setting is defined once, here, and the command line,
//! configuration files and later the admin API all map onto these types
//! (design specification sections 3.3 and 14.4): the daemon's file and
//! applied files ([`Document`]), the `[tool.muru]` table ([`ToolMuru`]),
//! muru.local.toml and the `muructl serve` file. [`schema`] generates the
//! JSON Schema and the configuration reference from these types.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub mod condition;
pub mod cron;
pub mod named;
pub mod places;
pub mod schema;
pub mod templates;
pub mod vars;

pub use muru_common::durations::{
    format_duration, format_switch_interval, parse_duration, parse_switch_interval,
};
pub use muru_common::listen;

/// The interface an entrypoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Interface {
    /// Detect from the callable: a coroutine function or an object with an
    /// `async def __call__` is ASGI, anything else WSGI.
    Auto,
    /// PEP 3333.
    Wsgi,
    /// ASGI 3.
    Asgi,
    /// gRPC services: the entrypoint is a registration function given a
    /// server to add grpcio servicers to (section 6.13).
    Grpc,
}

/// The interface a release's or a mount's requests may be handed to
/// (section 6.14): ASGI from a WSGI application, WSGI from an ASGI one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Handoff {
    /// Continue the request as an ASGI application on the event loop.
    Asgi,
    /// Continue the request as a WSGI callable on the thread pool.
    Wsgi,
}

/// Whether the application is imported in the host before forking (section 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Preload {
    /// Preload when the import check passes, otherwise import per worker.
    Auto,
    /// Preload, and fail the release when the import check does not pass.
    True,
    /// Import in every worker.
    False,
}

/// The event loop a worker runs ASGI and gRPC applications on (section 6.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EventLoop {
    /// Python's own.
    #[default]
    Asyncio,
    /// uvloop's, which the project's environment must have installed, or
    /// the release fails.
    Uvloop,
}

/// How a worker's memory is measured (section 7.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    /// Unique set size: pages no other process shares, the default,
    /// since preloaded pages are shared copy-on-write.
    Uss,
    /// Proportional set size: shared pages counted in proportion.
    Pss,
    /// Resident set size: every resident page.
    Rss,
}

/// When a factory entrypoint is called (section 6.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FactoryPhase {
    /// In each worker, after the post_fork hook.
    Worker,
    /// Once in the host, during preload.
    Host,
}

macro_rules! words {
    ($type:ident { $($variant:ident => $word:literal),+ $(,)? }) => {
        impl $type {
            /// The setting's value as it is written.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)+
                }
            }

            /// Every accepted value.
            pub const ALL: &'static [&'static str] = &[$($word),+];
        }

        impl fmt::Display for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $type {
            type Err = ParseError;

            fn from_str(text: &str) -> Result<Self, ParseError> {
                match text {
                    $($word => Ok(Self::$variant),)+
                    _ => Err(ParseError {
                        setting: stringify!($type),
                        value: text.to_owned(),
                        accepted: Self::ALL,
                    }),
                }
            }
        }
    };
}

words!(Interface { Auto => "auto", Wsgi => "wsgi", Asgi => "asgi", Grpc => "grpc" });
words!(Preload { Auto => "auto", True => "true", False => "false" });
words!(EventLoop { Asyncio => "asyncio", Uvloop => "uvloop" });
words!(Measure { Uss => "uss", Pss => "pss", Rss => "rss" });
words!(FactoryPhase { Worker => "worker", Host => "host" });
words!(Handoff { Asgi => "asgi", Wsgi => "wsgi" });

/// What a release runs (section 9.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseKind {
    /// Muru's own workers, from an entrypoint.
    Workers,
    /// An HTTP server Muru starts and supervises, from a command.
    Http,
}

/// The server a managed HTTP release runs (section 9.9), which fixes
/// how it binds and how it is stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServerProfile {
    /// gunicorn: `--bind unix:PATH` or `--bind HOST:PORT`, stopped by TERM.
    Gunicorn,
    /// uvicorn: `--uds PATH` or `--host HOST --port PORT`, stopped by TERM.
    Uvicorn,
    /// Granian: `--uds PATH` or `--host HOST --port PORT`, stopped by TERM.
    Granian,
    /// mod_wsgi-express: `--host HOST --port PORT`, stopped by TERM.
    #[serde(rename = "mod_wsgi-express")]
    ModWsgiExpress,
    /// uWSGI: `--http-socket PATH` or `--http-socket HOST:PORT`, with
    /// `--master` and a hook that makes TERM a graceful stop, which in
    /// uWSGI 2.0 would otherwise reload.
    Uwsgi,
    /// Any server: the command binds through `${server:bind}` and
    /// `stop_signal` says how it is stopped.
    Generic,
}

/// How a managed HTTP release's instances bind (section 9.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServerBind {
    /// A Unix socket per instance under the release's run directory.
    Unix,
    /// A free loopback port per instance.
    Port,
}

words!(ReleaseKind { Workers => "workers", Http => "http" });
words!(ServerProfile {
    Gunicorn => "gunicorn",
    Uvicorn => "uvicorn",
    Granian => "granian",
    ModWsgiExpress => "mod_wsgi-express",
    Uwsgi => "uwsgi",
    Generic => "generic",
});
words!(ServerBind { Unix => "unix", Port => "port" });
words!(ServiceSwitch { StopFirst => "stop-first", StartFirst => "start-first" });
words!(ServiceIdle { Run => "run", Stop => "stop" });
words!(RestartMode {
    Always => "always",
    OnFailure => "on-failure",
    Never => "never",
});

/// The signals a `stop_signal` may name.
pub const STOP_SIGNALS: [&str; 7] = ["TERM", "INT", "QUIT", "HUP", "USR1", "USR2", "WINCH"];

/// When a supervised process that exited is started again (section
/// 9.9).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RestartMode {
    /// After any exit.
    #[default]
    Always,
    /// After a failure; a clean exit is left alone.
    OnFailure,
    /// Never.
    Never,
}

/// The wait before a process that exited is started again, when the
/// `restart` table gives none.
pub const DEFAULT_RESTART_DELAY: Duration = Duration::from_secs(1);

/// The longest wait before a start, when the `restart` table gives none.
pub const DEFAULT_RESTART_MAX_DELAY: Duration = Duration::from_secs(60);

/// How long a run lasts to count as a recovery, when the `restart` table
/// does not say.
pub const DEFAULT_RESTART_STABLE_AFTER: Duration = Duration::from_secs(60);

/// The `restart` table of a managed HTTP release (section 9.9): what
/// happens when an instance exits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Restart {
    /// When an instance that exited is started again: `always`, after
    /// any exit; `on-failure`, after a failure, with a clean exit left
    /// alone; or `never`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "always"))]
    pub policy: Option<RestartMode>,
    /// The exit statuses that count as a clean exit. Any other status,
    /// and death by a signal, is a failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = [0]))]
    pub success_exit_codes: Option<Vec<u8>>,
    /// The wait before the next start after a run that lasted, and after
    /// the first quick exit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1s"))]
    pub delay: Option<String>,
    /// The longest wait: the wait doubles with each quick exit in a row
    /// up to this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1m"))]
    pub max_delay: Option<String>,
    /// A run this long was not a quick exit, and clears the count of
    /// them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1m"))]
    pub stable_after: Option<String>,
    /// Quick exits in a row after which the instance is left failed
    /// until it is restarted by hand. Without it the instance is started
    /// again every `max_delay`, without end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub give_up_after: Option<u32>,
}

/// Check a `restart` table: waits that are longer than nothing, a
/// longest wait no shorter than the first, at least one clean status and
/// a count of at least one.
pub fn check_restart(table: &Restart) -> Result<(), String> {
    let wait = |key: &str, text: &Option<String>, default: Duration| match text {
        Some(text) => {
            let duration =
                parse_duration(text).map_err(|error| format!("restart.{key}: {error}"))?;

            if duration.is_zero() {
                return Err(format!("restart.{key} must be longer than nothing"));
            }

            Ok(duration)
        }
        None => Ok(default),
    };

    let delay = wait("delay", &table.delay, DEFAULT_RESTART_DELAY)?;
    let max_delay = wait("max_delay", &table.max_delay, DEFAULT_RESTART_MAX_DELAY)?;
    wait(
        "stable_after",
        &table.stable_after,
        DEFAULT_RESTART_STABLE_AFTER,
    )?;

    if max_delay < delay {
        return Err(format!(
            "restart.max_delay ({}) must not be shorter than restart.delay ({})",
            format_duration(max_delay),
            format_duration(delay)
        ));
    }

    if table.success_exit_codes.as_ref().is_some_and(Vec::is_empty) {
        return Err(
            "restart.success_exit_codes must name at least one exit status; \
             policy = 'always' starts an instance again whatever its status"
                .to_owned(),
        );
    }

    if table.give_up_after == Some(0) {
        return Err("restart.give_up_after must be at least 1".to_owned());
    }

    Ok(())
}

/// The `readiness` table of a managed HTTP release (section 9.9): how
/// an instance is known to be ready.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Readiness {
    /// The path probed with a GET until it answers 2xx or 3xx; without
    /// it, any HTTP response makes the instance ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How long the instances get to become ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "60s"))]
    pub timeout: Option<String>,
}

/// The `liveness` table of a managed HTTP release (section 9.9): a
/// check made of each instance for as long as it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Liveness {
    /// The path asked for with a GET, which passes with a 2xx or 3xx
    /// answer: the readiness `path` when absent, and without either any
    /// HTTP response passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How often an instance is asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub interval: Option<String>,
    /// How long one answer may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2s"))]
    pub timeout: Option<String>,
    /// How many failures in a row stop the instance; at least 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 3))]
    pub failures: Option<u32>,
}

/// A Python logging level (section 11.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "UPPERCASE")]
pub enum LogLevel {
    /// Everything.
    Debug,
    /// Informational messages and above.
    Info,
    /// Python's default: warnings and above.
    Warning,
    /// Errors and above.
    Error,
    /// Only critical messages.
    Critical,
}

words!(LogLevel {
    Debug => "DEBUG",
    Info => "INFO",
    Warning => "WARNING",
    Error => "ERROR",
    Critical => "CRITICAL",
});

/// A value that is not one of a setting's accepted words.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is not a {setting}: expected one of {}", accepted.join(", "))]
pub struct ParseError {
    /// The setting's type.
    pub setting: &'static str,
    /// What was given.
    pub value: String,
    /// What is accepted.
    pub accepted: &'static [&'static str],
}

/// Section 6.13: check the origins gRPC-Web is answered with CORS for:
/// `*`, or an http or https scheme with a host and an optional port, and
/// nothing after.
pub fn check_origins(origins: &[String]) -> Result<(), String> {
    for origin in origins {
        if origin == "*" {
            continue;
        }

        let rest = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
            .ok_or_else(|| {
                format!("grpc_web_origins: {origin:?} is not * or http(s)://HOST[:PORT]")
            })?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);

        if rest.is_empty() || rest.contains(['/', '?', '#', '@', ' ']) {
            return Err(format!(
                "grpc_web_origins: {origin:?} is not * or http(s)://HOST[:PORT]"
            ));
        }
    }

    Ok(())
}

/// Parse a size such as 10MB, 512KB, 1GB or a plain number of bytes.
/// KB, MB and GB are powers of 1024, as mod_wsgi counts them (ADR 0008);
/// case does not matter and a lone K, M or G is accepted.
pub fn parse_size(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let upper = text.to_ascii_uppercase();
    let (number, scale) = if let Some(number) = upper.strip_suffix("GB").or(upper.strip_suffix('G'))
    {
        (number, 1024u64 * 1024 * 1024)
    } else if let Some(number) = upper.strip_suffix("MB").or(upper.strip_suffix('M')) {
        (number, 1024 * 1024)
    } else if let Some(number) = upper.strip_suffix("KB").or(upper.strip_suffix('K')) {
        (number, 1024)
    } else if let Some(number) = upper.strip_suffix('B') {
        (number, 1)
    } else {
        (upper.as_str(), 1)
    };
    let value: u64 = number
        .trim()
        .parse()
        .map_err(|_| format!("{text:?} is not a size such as 10MB or 512KB"))?;
    value
        .checked_mul(scale)
        .ok_or_else(|| format!("{text:?} is too large"))
}

/// Write a size the way the configuration accepts it: the largest unit
/// that divides it exactly, else bytes.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1 << 30, "GB"), (1 << 20, "MB"), (1 << 10, "KB")];

    for (scale, unit) in UNITS {
        if bytes != 0 && bytes.is_multiple_of(scale) {
            return format!("{}{unit}", bytes / scale);
        }
    }

    bytes.to_string()
}

/// Write a size for a reader, rounded to the largest unit that keeps a
/// digit: 1.5GB, 800MB, 12KB.
pub fn format_size_approx(bytes: u64) -> String {
    let mut value = bytes as f64;

    for unit in ["B", "KB", "MB", "GB"] {
        if value < 1024.0 || unit == "GB" {
            return if unit == "B" || value >= 10.0 {
                format!("{value:.0}{unit}")
            } else {
                format!("{value:.1}{unit}")
            };
        }

        value /= 1024.0;
    }

    bytes.to_string()
}

/// A mount, the `[app.NAME.release.ID.mounts.NAME]` or
/// `[tool.muru.mounts.NAME]` table (section 6.7): a path served by another
/// entrypoint in the same workers. The release's own entrypoint is the
/// default mount at /. What a mount's requests may do, their body size
/// and deadlines, is set by a `[[tool.muru.requests]]` rule for its
/// path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Mount {
    /// The path prefix; the longest wins, on segment boundaries. A gRPC
    /// mount has none: its calls are matched by service name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// The application as module:callable.
    pub entrypoint: String,
    /// The interface, when declared rather than detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub interface: Option<Interface>,
    /// Reachable only through internal redirects (section 4.10): a client's
    /// request for its path is answered 404.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub internal: Option<bool>,
    /// Other applications whose internal redirects may reach the mount
    /// when it is internal; the release's own always may.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_redirects_from: Vec<String>,
    /// Treat an `X-Accel-Redirect` response header from the mount as an
    /// internal redirect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub accel_redirect: Option<bool>,
    /// Treat a 200 response with a `Location` starting with `/` and no body
    /// as an internal redirect, the CGI convention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub cgi_local_redirect: Option<bool>,
    /// Directories a path in an `X-Muru-Sendfile` response header must
    /// lie in for the file to be served (section 4.9); the release's
    /// when absent, and an empty list refuses every hint. `source:SUBDIR`,
    /// or a relative path, is taken from the release's source directory,
    /// and `media:SUBDIR` from the media part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub sendfile_roots: Option<Vec<String>>,
    /// A second response header honored as `X-Muru-Sendfile` is, such as
    /// `X-Sendfile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub sendfile_header: Option<String>,
    /// Threads of the mount's own, for a WSGI or gRPC mount; it shares
    /// the worker's pool when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<MountThreads>,
    /// Requests an ASGI mount runs at once on each worker, slots of its
    /// own at the edge; it shares the event loop's concurrency when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<usize>,
    /// Open WebSockets an ASGI mount holds at once on each worker, apart
    /// from the requests it runs; each holds a request slot when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<usize>,
    /// The interface the mount's requests may be handed to (section
    /// 6.14); none when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Handoff>,
    /// Wrap the mount's application in wrapture's request middleware when
    /// tracing is on, so each request records as one tree. For an
    /// application no framework instrumentation records requests for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub tracing_middleware: Option<bool>,
}

/// Check a name against section 3.2: lowercase letters, digits and
/// hyphens, up to 63 characters.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Whether a string is an environment variable name: letters, digits and
/// underscores, not starting with a digit.
pub fn valid_env_name(name: &str) -> bool {
    let mut characters = name.chars();

    match characters.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }

    characters.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Section 6.7: check a mount's name, a name as section 3.2 has it.
pub fn check_mount_name(name: &str) -> Result<(), String> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a valid mount name: lowercase letters, digits and hyphens, up to 63 characters"
        ))
    }
}

/// Section 7.1: check a worker group's name, a name as section 3.2 has
/// it and not `default`, the release's own group.
pub fn check_group_name(name: &str) -> Result<(), String> {
    if valid_name(name) && name != "default" {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a valid worker group name: lowercase letters, digits and hyphens, up to 63 characters, and not default"
        ))
    }
}

/// Section 10.8: check the name of an environment variable a release
/// sets.
pub fn check_env_name(name: &str) -> Result<(), String> {
    if valid_env_name(name) {
        Ok(())
    } else {
        Err(format!(
            "env: {name:?} is not a variable name: letters, digits and underscores, not starting with a digit"
        ))
    }
}

/// Section 13.1: the variables of a `.env` file, in the file's order.
/// Blank lines and lines starting with `#` are skipped. A line is
/// `NAME=VALUE`, optionally after `export`, and the value is taken as it
/// stands: an unquoted one ends at the end of the line or at a `#` with
/// space before it, a single-quoted one is literal, and a double-quoted
/// one takes the escapes `\"`, `\\`, `\$`, `\n`, `\r` and `\t`. Nothing is
/// expanded. A line it cannot read is refused by its number, and the
/// message never repeats the line, which may hold a secret.
pub fn parse_env_file(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut variables = Vec::new();

    for (index, line) in text.lines().enumerate() {
        let line = line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let variable =
            parse_env_line(line).map_err(|error| format!("line {}: {error}", index + 1))?;
        variables.push(variable);
    }

    Ok(variables)
}

/// One `NAME=VALUE` line of a `.env` file.
fn parse_env_line(line: &str) -> Result<(String, String), String> {
    let line = line
        .strip_prefix("export")
        .filter(|rest| rest.starts_with([' ', '\t']))
        .map_or(line, str::trim_start);

    let Some((name, value)) = line.split_once('=') else {
        return Err("expected NAME=VALUE".to_owned());
    };
    let name = name.trim_end();

    if !valid_env_name(name) {
        return Err(
            "the name before = is not a variable name: letters, digits and underscores, \
             not starting with a digit"
                .to_owned(),
        );
    }

    Ok((name.to_owned(), parse_env_value(value)?))
}

/// The value of a `.env` line, from just after the `=`.
fn parse_env_value(value: &str) -> Result<String, String> {
    let trimmed = value.trim_start();

    let (parsed, rest) = match trimmed.chars().next() {
        Some('\'') => {
            let body = &trimmed[1..];
            let close = body
                .find('\'')
                .ok_or_else(|| "the single quote is not closed on this line".to_owned())?;

            (body[..close].to_owned(), &body[close + 1..])
        }
        Some('"') => double_quoted(&trimmed[1..])?,
        _ => return Ok(unquoted(value)),
    };

    let rest = rest.trim_start();

    if rest.is_empty() || rest.starts_with('#') {
        Ok(parsed)
    } else {
        Err("only a comment may follow the closing quote".to_owned())
    }
}

/// An unquoted value: up to a `#` with space before it, trimmed.
fn unquoted(value: &str) -> String {
    let end = value
        .char_indices()
        .find(|(index, character)| {
            *character == '#'
                && value[..*index]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
        })
        .map_or(value.len(), |(index, _)| index);

    value[..end].trim().to_owned()
}

/// A double-quoted value, from just after its opening quote: the value
/// and what follows the closing quote.
fn double_quoted(body: &str) -> Result<(String, &str), String> {
    let mut parsed = String::new();
    let mut characters = body.char_indices();

    while let Some((index, character)) = characters.next() {
        match character {
            '"' => return Ok((parsed, &body[index + 1..])),
            '\\' => match characters.next().map(|(_, next)| next) {
                Some('n') => parsed.push('\n'),
                Some('r') => parsed.push('\r'),
                Some('t') => parsed.push('\t'),
                Some(next @ ('"' | '\\' | '$')) => parsed.push(next),
                Some(next) => {
                    parsed.push('\\');
                    parsed.push(next);
                }
                None => parsed.push('\\'),
            },
            other => parsed.push(other),
        }
    }

    Err("the double quote is not closed on this line".to_owned())
}

/// Section 6.14: check a handoff against the interface it hands from. A
/// gRPC application takes none, and an application declared with the
/// interface it names would hand a request to itself.
pub fn check_handoff(handoff: Option<Handoff>, interface: Option<Interface>) -> Result<(), String> {
    let Some(handoff) = handoff else {
        return Ok(());
    };

    match (handoff, interface) {
        (_, Some(Interface::Grpc)) => {
            Err("handoff: a gRPC application takes no handoff".to_owned())
        }
        (Handoff::Asgi, Some(Interface::Asgi)) | (Handoff::Wsgi, Some(Interface::Wsgi)) => {
            Err(format!(
                "handoff: an application declared interface = '{handoff}' cannot hand requests to \
             '{handoff}'; a WSGI application hands to 'asgi', an ASGI one to 'wsgi'"
            ))
        }
        _ => Ok(()),
    }
}

/// Section 6.7: check an ASGI mount's own limits. Both size the mount's
/// place on the event loop, so a mount declared WSGI or gRPC takes
/// neither; a mount whose interface is left to be detected takes them,
/// and its worker refuses them when it detects anything but ASGI. Each
/// is at least one. Threads beside them are those an ASGI mount hands
/// requests to, with `handoff = 'wsgi'` (section 6.14), since no other
/// mount has both threads and a place on the loop.
pub fn check_mount_limits(
    concurrency: Option<usize>,
    max_connections: Option<usize>,
    interface: Option<Interface>,
    threads: Option<MountThreads>,
    handoff: Option<Handoff>,
) -> Result<(), String> {
    for (name, value) in [
        ("concurrency", concurrency),
        ("max_connections", max_connections),
    ] {
        let Some(value) = value else {
            continue;
        };

        if let Some(interface @ (Interface::Wsgi | Interface::Grpc)) = interface {
            return Err(format!(
                "{name}: only an ASGI mount takes it, and this one is declared interface = \
                 '{interface}'"
            ));
        }

        if value == 0 {
            return Err(format!("{name}: must be at least 1"));
        }

        if threads.is_some() && handoff != Some(Handoff::Wsgi) {
            return Err(format!(
                "{name}: a mount has threads or {name}, not both: threads are a WSGI mount's and \
                 {name} an ASGI mount's, whose threads are only for the requests it hands to \
                 WSGI, with handoff = 'wsgi'"
            ));
        }
    }

    Ok(())
}

/// Whether a virtual host makes one of its own redirects (section 4.3),
/// and whether a client may remember it: `true`, `"temporary"` or
/// `"permanent"`. Both keep the method and the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum HostRedirect {
    /// `true` redirects with 307, as `"temporary"` does; `false` does
    /// not redirect.
    Flag(bool),
    /// Redirect, with the status the word names.
    Lasting(RedirectLasting),
}

/// How long a client may remember a redirect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RedirectLasting {
    /// Asked again each time: 307, or 302 where the method becomes GET.
    Temporary,
    /// Remembered by the client: 308, or 301 where the method becomes
    /// GET.
    Permanent,
}

impl Default for HostRedirect {
    fn default() -> Self {
        HostRedirect::Flag(false)
    }
}

impl HostRedirect {
    /// Whether the host does not redirect.
    pub fn is_off(&self) -> bool {
        matches!(self, HostRedirect::Flag(false))
    }

    /// Whether the host redirects.
    pub fn is_on(&self) -> bool {
        !self.is_off()
    }

    /// Whether the redirect is the permanent one, 308.
    pub fn is_permanent(&self) -> bool {
        matches!(self, HostRedirect::Lasting(RedirectLasting::Permanent))
    }
}

/// A mount's own threads (section 6.7): a fixed pool, `threads = 4`, or a
/// reserved minimum that borrows threads of the shared pool up to a
/// maximum, `threads = { reserved = 2, max = 6 }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum MountThreads {
    /// A pool of this many threads, used by the mount alone.
    Fixed(usize),
    /// Reserved threads, and shared ones borrowed up to a maximum.
    Borrowing(BorrowedThreads),
}

/// The table form of a mount's threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BorrowedThreads {
    /// Threads only the mount uses.
    pub reserved: usize,
    /// The most requests the mount runs at once, on its reserved threads
    /// and borrowed ones together.
    pub max: usize,
}

impl MountThreads {
    /// Threads only the mount uses.
    pub fn reserved(self) -> usize {
        match self {
            Self::Fixed(threads) => threads,
            Self::Borrowing(threads) => threads.reserved,
        }
    }

    /// The most requests the mount runs at once.
    pub fn max(self) -> usize {
        match self {
            Self::Fixed(threads) => threads,
            Self::Borrowing(threads) => threads.max,
        }
    }

    /// As written in a table: `4`, or `{ reserved = 2, max = 6 }`.
    pub fn describe(self) -> String {
        match self {
            Self::Fixed(threads) => threads.to_string(),
            Self::Borrowing(threads) => format!(
                "{{ reserved = {}, max = {} }}",
                threads.reserved, threads.max
            ),
        }
    }
}

/// Section 6.7: check a mount's own threads against its interface. A
/// fixed pool has at least one thread; a borrowing one may reserve none
/// and has a maximum of at least one and no less than it reserves. An
/// ASGI mount runs on the event loop and has no threads, and a gRPC
/// mount's threads are a fixed pool for its handlers.
pub fn check_mount_threads(
    threads: Option<MountThreads>,
    interface: Option<Interface>,
    handoff: Option<Handoff>,
) -> Result<(), String> {
    let Some(threads) = threads else {
        return Ok(());
    };

    // Section 6.14: an ASGI mount's threads run the requests it hands to
    // WSGI.

    let hands_to_wsgi = handoff == Some(Handoff::Wsgi);

    match (threads, interface) {
        (MountThreads::Borrowing(_), Some(Interface::Asgi)) if hands_to_wsgi => Err(
            "threads: an ASGI mount's threads are a fixed pool, a number, not reserved and max"
                .to_owned(),
        ),
        (_, Some(Interface::Asgi)) if !hands_to_wsgi => Err(
            "threads: an ASGI mount runs on the event loop and has threads only for the \
             requests it hands to WSGI, with handoff = 'wsgi'"
                .to_owned(),
        ),
        (MountThreads::Borrowing(_), Some(Interface::Grpc)) => Err(
            "threads: a gRPC mount's threads are a fixed pool, a number, not reserved and max"
                .to_owned(),
        ),
        (MountThreads::Fixed(0), _) => Err("threads: a mount's pool needs a thread".to_owned()),
        (MountThreads::Borrowing(limits), _) if limits.max == 0 || limits.max < limits.reserved => {
            Err(format!(
                "threads: max {} must be at least 1 and no less than reserved {}",
                limits.max, limits.reserved
            ))
        }
        _ => Ok(()),
    }
}

/// A worker group, the `[app.NAME.release.ID.groups.NAME]` or
/// `[tool.muru.groups.NAME]` table (section 7.1): the paths it serves
/// and its own sizes. Paths not claimed by a group go to the default
/// group, which is the release's own settings. What a group's requests
/// may do, their body size and deadlines, is set by a
/// `[[tool.muru.requests]]` rule with the same `paths` and `match`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Group {
    /// Path patterns: each a prefix on segment boundaries, in which `*`
    /// stands for exactly one segment, so `/reports` covers `/reports`
    /// and every path under it. Across all groups the path with more
    /// segments wins, and between two of a length the one with a
    /// literal segment where the other first has `*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// The named mounts (section 6.7) the group's workers serve, beside
    /// the default mount, which every worker serves; every mount when
    /// absent (ADR 0033). The group's paths must lie within them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
    /// What the group asks of a request beside its path (ADR 0033): the
    /// client classes (section 4.14), hosts and methods it takes, each
    /// list any of its entries; a group asking more comes before one
    /// asking less, and a group with lists and no `paths` takes every
    /// path.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<GroupMatch>,
    /// Whether the release is ready without the group's workers (ADR 0033):
    /// its requests wait until one listens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub optional: Option<bool>,
    /// The group's worker processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's, or `scaling.min_workers` when higher"))]
    pub processes: Option<usize>,
    /// Application threads per worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub threads: Option<usize>,
    /// Threads for synchronous code called from an ASGI application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub sync_threads: Option<usize>,
    /// The event loop a worker runs its ASGI and gRPC applications on
    /// (section 6.6). It does nothing in a worker that serves only WSGI.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub event_loop: Option<EventLoop>,
    /// Requests an ASGI worker's event loop takes at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub concurrency: Option<usize>,
    /// How many requests may wait for one of the group's workers at once
    /// (section 4.18), which the edge enforces: one more is answered 503.
    /// 0 for no limit but the application's and the edge's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub max_queued_requests: Option<usize>,
    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms, as `sys.setswitchinterval` takes
    /// it (section 6.4). A value the application's own code sets holds
    /// over it, and it does nothing in a worker without a GIL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub switch_interval: Option<String>,
    /// How the group is scaled (sections 7.2 and 7.4); static when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<Scaling>,
    /// The group's own timeouts (section 7.6), each the release's when
    /// absent: those about a worker, `soft_timeout`, `hard_timeout`,
    /// `hard_drain_grace`, `start_timeout` and the stall timeouts, and
    /// `queue_timeout`, how long a request waits for one of the group's
    /// workers. No other key of the table is a group's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeouts: Option<Timeouts>,
    /// The group's own memory policy (section 7.7), each key the
    /// release's when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    /// Requests a worker of the group serves before it is replaced, with
    /// jitter (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub max_requests: Option<u64>,
    /// How long a worker of the group lives before it is replaced, for
    /// example 1h, with jitter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub max_lifetime: Option<String>,
    /// How many workers the group may run over its count while workers
    /// are swapped (section 7.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub max_surge: Option<u32>,
    /// How many workers the group may run under its count while workers
    /// are swapped (section 7.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub max_unavailable: Option<u32>,
}

/// How many workers a group may run over its count while workers are
/// swapped, when nothing sets `max_surge` (section 7.8).
pub const DEFAULT_MAX_SURGE: u32 = 1;

/// How many workers a group may run under its count while workers are
/// swapped, when nothing sets `max_unavailable` (section 7.8).
pub const DEFAULT_MAX_UNAVAILABLE: u32 = 0;

/// Check a resolved `max_surge` and `max_unavailable` (section 7.8):
/// with both 0 no worker could be swapped.
pub fn check_swap(max_surge: u32, max_unavailable: u32) -> Result<(), String> {
    if max_surge == 0 && max_unavailable == 0 {
        return Err(
            "max_surge and max_unavailable are both 0, so no worker could be replaced; \
             set max_unavailable = 1 to stop a worker before its replacement starts"
                .to_owned(),
        );
    }

    Ok(())
}

/// Check a worker group's `match` table (ADR 0033): it must ask
/// something, and its classes are named as a class is.
pub fn check_group_match(matches: Option<&GroupMatch>) -> Result<(), String> {
    let Some(matches) = matches else {
        return Ok(());
    };

    if matches.client_class.is_empty() && matches.host.is_empty() && matches.method.is_empty() {
        return Err("match names no client_class, host or method".to_owned());
    }

    for class in &matches.client_class {
        check_policy_name("match.client_class", class)?;
    }

    Ok(())
}

/// Check a worker group's `timeouts` table (section 7.1): the stop
/// budget is the release's, so a group may not set its parts.
pub fn check_group_timeouts(timeouts: Option<&Timeouts>) -> Result<(), String> {
    let Some(timeouts) = timeouts else {
        return Ok(());
    };

    if timeouts.shutdown_timeout.is_some() {
        return Err("timeouts.shutdown_timeout applies to the whole release".to_owned());
    }

    if timeouts.websocket_drain_grace.is_some() {
        return Err("timeouts.websocket_drain_grace applies to the whole release".to_owned());
    }

    if timeouts.exit_grace.is_some() {
        return Err("timeouts.exit_grace applies to the whole release".to_owned());
    }

    // Issue 1154: the timeouts of a request are no keys of a group,
    // whichever processes serve it; the queue is the group's own.

    for (key, given) in [
        ("request_deadline", timeouts.request_deadline.is_some()),
        ("body_idle_timeout", timeouts.body_idle_timeout.is_some()),
        (
            "response_idle_timeout",
            timeouts.response_idle_timeout.is_some(),
        ),
    ] {
        if given {
            return Err(format!("timeouts: unknown key {key}"));
        }
    }

    Ok(())
}

/// A rule for some of a release's requests, one of the
/// `[[tool.muru.requests]]` or `[[app.NAME.release.ID.requests]]`
/// entries (section 4.6): which requests it is for, selected as a worker
/// group selects its own, and what those requests may do. A request
/// takes each key from the rule that ranks first among those that match
/// it and set the key, then from the release's own table. A rule asking
/// with more `match` lists ranks before one asking with fewer; among
/// rules asking as much, the path with more segments does, and between
/// two of a length the one with a literal segment where the other first
/// has `*`. A rule without `paths` ranks as `/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestRule {
    /// Path patterns, matched against the path the release sees: each a
    /// prefix on segment boundaries, in which `*` stands for exactly one
    /// segment, so `/reports` covers `/reports` and every path under it
    /// and `/sites/*/deploys` covers `/sites/a/deploys`. Every path when
    /// absent, and then `match` is needed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// What the rule asks of a request beside its path: the client
    /// classes (section 4.14), hosts and methods it takes, each list any
    /// of its entries.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<GroupMatch>,
    /// Whether each of `paths` covers that path alone, and not the paths
    /// under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub exact: Option<bool>,
    /// The largest body of a request the rule covers, for example 100MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub max_body_size: Option<String>,
    /// The largest WebSocket message a client may send on a socket the
    /// rule covers, for example 16MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's"))]
    pub websocket_max_message_size: Option<String>,
    /// The timeouts of a request the rule covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeouts: Option<RequestTimeouts>,
    /// Have the edge receive the upload before the application is asked
    /// (section 4.11): `multipart` for a form's files, or `raw` for a
    /// body that is one file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<String>,
    /// Ask the application with the request's headers alone before the
    /// body is read. Needs `upload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub precheck: Option<bool>,
    /// The largest file of an upload, for example 10MB, where that is
    /// less than the body may be; a file is bounded by `max_body_size`
    /// when absent. Needs `upload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_size: Option<String>,
    /// The most files of one request. Needs `upload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 100))]
    pub max_files: Option<u32>,
    /// The digests computed while a file arrives: `sha256`, `sha384`,
    /// `sha512` or `sha1`. Needs `upload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = ["sha256"]))]
    pub hash: Option<Vec<String>>,
    /// What becomes of a request body sent without a length, a chunked
    /// one (section 4.6): `reject` answers 411, and `stream` passes it to
    /// the application as it arrives, with no `CONTENT_LENGTH`, to be
    /// read to its end. Not with `upload`, which receives such a body
    /// itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "reject"))]
    pub chunked_body: Option<String>,
    /// What becomes of a request body with a `Content-Encoding` (section
    /// 4.6): `reject` answers 415; `decode` has the edge decode gzip,
    /// zstd or br, with `max_body_size` bounding the decoded body, which
    /// the application reads to its end with no `CONTENT_LENGTH`, or
    /// which an `upload` stores; `pass` gives the application the body
    /// and the header as the client sent them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "reject"))]
    pub request_encoding: Option<String>,
    /// How the responses are compressed (section 4.17), each key over
    /// the same key of the level beneath. It applies to the release's
    /// own static files as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// Headers removed from, set on and added to the responses (section
    /// 4.7). It applies to the release's own static files as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<ResponseHeaders>,
}

/// A rule's settings as numbers, as `check_request_rules` resolves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRuleSettings {
    /// The path patterns, as written without a trailing slash.
    pub paths: Vec<String>,
    /// Each path covers that path alone.
    pub exact: bool,
    /// The client classes, hosts in lower case and methods in upper case
    /// it takes.
    pub matches: GroupMatch,
    /// The limits it sets.
    pub limits: RequestLimitSettings,
    /// How uploads are received, when it says.
    pub upload: Option<UploadSettings>,
    /// What becomes of a body without a length, when it says: `reject`
    /// or `stream`.
    pub chunked_body: Option<String>,
    /// What becomes of a body with a content coding, when it says:
    /// `reject`, `decode` or `pass`.
    pub request_encoding: Option<String>,
}

/// A rewrite rule (section 4.23), one of the `[[tool.muru.rewrite]]`
/// entries of a project, of a declared release's `rewrite`, or of a
/// route's `rewrite`: a request whose whole path matches `from` is
/// served as `to`, with its method and body kept, or with `redirect` is
/// answered with a redirect there. A list's rules are tried in the order
/// written and the first that matches is used; the path it gives is not
/// tried against the list again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RewriteRule {
    /// The path the rule is for, whole: `{name}` stands for exactly one
    /// segment and a last `{name...}` for the rest of the path, so
    /// `/p/{id}` matches `/p/7` and not `/p/7/edit`. A project's rule
    /// matches the path the release sees, a route's the path the client
    /// sent.
    pub from: String,
    /// Where the request goes: a path with the captures of `from` in
    /// it, or for a redirect an `http://` or `https://` URL as well. A
    /// project's path is within the application.
    pub to: String,
    /// What becomes of the client's query string: `keep` (the
    /// default), `drop`, or `merge`, which adds it to the one `to`
    /// carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub query: Option<RewriteQuery>,
    /// Answer a redirect to `to` in place of serving it: `temporary` or
    /// `permanent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<RedirectLasting>,
    /// For a redirect: `keep` (the default) has the client repeat its
    /// method and body, with 307 or 308; `get` has it ask again with a
    /// GET, with 302 or 301.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub method: Option<RewriteMethod>,
}

/// What a rewrite rule does with the client's query string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RewriteQuery {
    /// The client's query string goes with the request.
    Keep,
    /// It is left off, and the one `to` carries, if any, is used.
    Drop,
    /// It follows the one `to` carries.
    Merge,
}

impl RewriteQuery {
    /// The word as the configuration writes it.
    pub fn name(self) -> &'static str {
        match self {
            RewriteQuery::Keep => "keep",
            RewriteQuery::Drop => "drop",
            RewriteQuery::Merge => "merge",
        }
    }
}

/// Whether a redirect has the client repeat its method and body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RewriteMethod {
    /// The method and the body are sent again to the new place.
    Keep,
    /// The client asks the new place with a GET.
    Get,
}

/// A route's `rewrite`: one rule as a table, or a list of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RouteRewrite {
    /// One rule.
    One(RewriteRule),
    /// Rules in the order they are tried.
    Many(Vec<RewriteRule>),
}

impl RouteRewrite {
    /// The rules, in order.
    pub fn rules(&self) -> &[RewriteRule] {
        match self {
            RouteRewrite::One(rule) => std::slice::from_ref(rule),
            RouteRewrite::Many(rules) => rules,
        }
    }
}

impl RewriteRule {
    /// The status of the rule's redirect; none for an internal rewrite.
    pub fn status(&self) -> Option<u16> {
        let get = self.method == Some(RewriteMethod::Get);

        self.redirect.map(|lasting| match (lasting, get) {
            (RedirectLasting::Temporary, false) => 307,
            (RedirectLasting::Temporary, true) => 302,
            (RedirectLasting::Permanent, false) => 308,
            (RedirectLasting::Permanent, true) => 301,
        })
    }

    /// The rule as reports name it: its `from`.
    pub fn name(&self) -> &str {
        &self.from
    }

    /// What the rule does, as reports say it.
    pub fn describe(&self) -> String {
        let query = match self.query {
            None | Some(RewriteQuery::Keep) => String::new(),
            Some(query) => format!(", query {}", query.name()),
        };

        match self.status() {
            Some(status) => format!("{} redirects {status} to {}{query}", self.from, self.to),
            None => format!("{} is served as {}{query}", self.from, self.to),
        }
    }
}

/// Check rewrite rules (section 4.23): each template can be read, `to`
/// uses only what `from` captures, `method` belongs to a redirect, only
/// a redirect names a URL, and a `to` with a query string of its own
/// says what becomes of the client's.
pub fn check_rewrite_rules(rules: &[RewriteRule]) -> Result<(), String> {
    for rule in rules {
        let from = muru_common::rewrite::Template::parse(&rule.from)
            .map_err(|error| format!("rewrite: from {error}"))?;
        let to = muru_common::rewrite::Target::parse(&rule.to, &from)
            .map_err(|error| format!("rewrite {}: to {error}", rule.from))?;

        if rule.redirect.is_none() {
            if rule.method.is_some() {
                return Err(format!(
                    "rewrite {}: method is for a redirect; set redirect, or leave method out",
                    rule.from
                ));
            }

            if to.is_url() {
                return Err(format!(
                    "rewrite {}: to is a URL, which only a redirect can go to; set redirect",
                    rule.from
                ));
            }
        }

        if to.has_query() && matches!(rule.query, None | Some(RewriteQuery::Keep)) {
            return Err(format!(
                "rewrite {}: to carries a query string; set query to \"merge\" to add the client's to it, or \"drop\" to leave the client's off",
                rule.from
            ));
        }
    }

    Ok(())
}

/// Check the rules for some of a release's requests (section 4.6), and
/// resolve what each selects and its limits and upload keys. A rule
/// needs `paths` or `match`, its paths are patterns, it sets something,
/// and no two rules ask the same of the same path, since nothing would
/// rank them.
pub fn check_request_rules(rules: &[RequestRule]) -> Result<Vec<RequestRuleSettings>, String> {
    let mut resolved: Vec<RequestRuleSettings> = Vec::new();

    for (index, rule) in rules.iter().enumerate() {
        let named = if rule.paths.is_empty() {
            format!("requests rule {}", index + 1)
        } else {
            format!("requests rule for {}", rule.paths.join(", "))
        };
        let fail = |error: String| format!("{named}: {error}");

        if rule.paths.is_empty() && rule.matches.is_none() {
            return Err(fail(
                "a rule needs paths, match or both to say which requests it is for".to_owned(),
            ));
        }

        check_group_match(rule.matches.as_ref()).map_err(fail)?;

        if rule.exact == Some(true) && rule.paths.is_empty() {
            return Err(fail("exact needs paths".to_owned()));
        }

        let mut paths = Vec::new();

        for path in &rule.paths {
            muru_common::paths::check_text(path)
                .map_err(|error| fail(format!("paths: {error}")))?;

            let pattern = muru_common::patterns::Pattern::parse(path)
                .map_err(|error| fail(format!("paths: {error}")))?
                .text();

            if paths.contains(&pattern) {
                return Err(fail(format!("paths names {pattern} twice")));
            }

            paths.push(pattern);
        }

        let limits = check_request_limits(
            rule.max_body_size.as_deref(),
            rule.timeouts.as_ref(),
            rule.websocket_max_message_size.as_deref(),
        )
        .map_err(fail)?;

        let upload = check_upload(&Route {
            upload: rule.upload.clone(),
            precheck: rule.precheck,
            max_file_size: rule.max_file_size.clone(),
            max_files: rule.max_files,
            hash: rule.hash.clone(),
            ..Default::default()
        })
        .map_err(fail)?;

        check_chunked_body(rule.chunked_body.as_deref(), upload.is_some()).map_err(fail)?;
        check_request_encoding(rule.request_encoding.as_deref()).map_err(fail)?;

        if let Some(table) = &rule.response_headers {
            check_response_headers(table).map_err(fail)?;
        }

        let sets = !limits.is_empty()
            || upload.is_some()
            || rule.chunked_body.is_some()
            || rule.request_encoding.is_some()
            || rule.compression.is_some()
            || rule
                .response_headers
                .as_ref()
                .is_some_and(|table| *table != ResponseHeaders::default());

        if !sets {
            return Err(fail("the rule sets nothing".to_owned()));
        }

        let matches = rule.matches.clone().unwrap_or_default();

        let matches = GroupMatch {
            client_class: matches.client_class,
            host: matches
                .host
                .iter()
                .map(|host| host.to_ascii_lowercase())
                .collect(),
            method: matches
                .method
                .iter()
                .map(|method| method.to_ascii_uppercase())
                .collect(),
        };

        let settings = RequestRuleSettings {
            paths,
            exact: rule.exact.unwrap_or(false),
            matches,
            limits,
            upload,
            chunked_body: rule.chunked_body.clone(),
            request_encoding: rule.request_encoding.clone(),
        };

        // Two rules that ask the same of the same path could not be
        // ranked. Lists that share no entry never take the same request.

        let overlap = |mine: &[String], theirs: &[String]| {
            (mine.is_empty() && theirs.is_empty())
                || mine.iter().any(|value| theirs.contains(value))
        };
        let root = ["/".to_owned()];

        let paths_of = |settings: &RequestRuleSettings| -> Vec<String> {
            if settings.paths.is_empty() {
                root.to_vec()
            } else {
                settings.paths.clone()
            }
        };

        for other in &resolved {
            let shared = paths_of(&settings)
                .into_iter()
                .find(|path| paths_of(other).contains(path));

            if let Some(path) = shared
                && settings.exact == other.exact
                && overlap(&settings.matches.client_class, &other.matches.client_class)
                && overlap(&settings.matches.host, &other.matches.host)
                && overlap(&settings.matches.method, &other.matches.method)
            {
                return Err(fail(format!(
                    "another rule asks the same of {path}; put their keys in one rule"
                )));
            }
        }

        resolved.push(settings);
    }

    Ok(resolved)
}

/// Check a worker group's `paths` (section 7.1): each a pattern, as a
/// rule's are.
pub fn check_group_paths(paths: &[String]) -> Result<(), String> {
    for path in paths {
        muru_common::paths::check_text(path).map_err(|error| format!("paths: {error}"))?;
        muru_common::patterns::Pattern::parse(path).map_err(|error| format!("paths: {error}"))?;
    }

    Ok(())
}

/// A release definition, the `[app.NAME.release.ID]` table (appendix C):
/// the keys a deploy takes, which `muructl apply` reads. What a table
/// leaves out comes from the `[tool.muru]` table of its source.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Release {
    /// What the release runs (section 9.9): `workers` from an entrypoint,
    /// the default, or `http`, an HTTP server started from `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "workers"))]
    pub kind: Option<ReleaseKind>,
    /// The server an `http` release runs: gunicorn, uvicorn, granian,
    /// mod_wsgi-express, uwsgi or generic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ServerProfile>,
    /// The command an `http` release runs. Each argument is a template:
    /// `${server:bind}` is the address an instance listens on in the
    /// server's own form, `${server:socket}` its socket's path,
    /// `${server:port}` its port and `${server:index}` its index, beside
    /// `${place:NAME}` and `${env:NAME}`; `$$` is a `$`. A command that
    /// names none of the first three has the profile's own flags added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// The directory an `http` release's command runs in; `source` when
    /// absent, and one of the two is required. A relative path is taken
    /// from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`source`"))]
    pub cwd: Option<String>,
    /// How an `http` release's instances bind: `unix` (the default) or
    /// `port`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "unix"))]
    pub bind: Option<ServerBind>,
    /// How many instances of the command an `http` release runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub instances: Option<u32>,
    /// How an `http` release's instances are known to be ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<Readiness>,
    /// What happens when an `http` release's instance exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<Restart>,
    /// A check that each running instance of an `http` release still
    /// answers; one that fails it is stopped and started again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<Liveness>,
    /// The signal that stops an `http` release's instance gracefully:
    /// TERM, INT, QUIT, HUP, USR1, USR2 or WINCH. Required by the generic
    /// profile; the other profiles know their server's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the profile's, `TERM`"))]
    pub stop_signal: Option<String>,
    /// The source: a directory, where a relative path is taken from
    /// the file's directory, or `{ stored = "sha256:..." }`, a source
    /// the daemon holds for the application, by its digest. Required by
    /// `muructl apply` for a `workers` release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// The application as module:callable, else from the source's
    /// `[tool.muru]` table.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[schemars(extend("x-default" = "the source's `[tool.muru]`"))]
    pub entrypoint: String,
    /// The interface, when declared rather than detected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub interface: Option<Interface>,
    /// Serve gRPC server reflection for the services the release's gRPC
    /// mounts register (section 6.13, default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub reflection: Option<bool>,
    /// The interface the default mount's requests may be handed to
    /// (section 6.14); none when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Handoff>,
    /// The origins whose pages may call the release's gRPC methods
    /// through gRPC-Web, answered with CORS (section 6.13): scheme, host
    /// and port, or `*`; none when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grpc_web_origins: Vec<String>,
    /// Whether the entrypoint is a factory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub factory: Option<bool>,
    /// When a factory is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "worker"))]
    pub factory_phase: Option<FactoryPhase>,
    /// The interpreter: a path, or a request in uv's syntax (section 8.1).
    /// A relative path with a directory in it, such as
    /// `.venv/bin/python`, is taken from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "found at start"))]
    pub python: Option<String>,
    /// When and how the environment is built on the node (section 8.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    /// Where compiled bytecode goes (section 8.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "redirect"))]
    pub bytecode: Option<Bytecode>,
    /// The default group's worker processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub processes: Option<usize>,
    /// Application threads per worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 4))]
    pub threads: Option<usize>,
    /// Threads for synchronous code called from an ASGI application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 8))]
    pub sync_threads: Option<usize>,
    /// The event loop a worker runs its ASGI and gRPC applications on
    /// (section 6.6). It does nothing in a worker that serves only WSGI.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "asyncio"))]
    pub event_loop: Option<EventLoop>,
    /// Requests an ASGI worker's event loop takes at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1000))]
    pub concurrency: Option<usize>,
    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms, as `sys.setswitchinterval` takes
    /// it (section 6.4). A value the application's own code sets holds
    /// over it, and it does nothing in a worker without a GIL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "Python's own, 5ms"))]
    pub switch_interval: Option<String>,
    /// How the default group is scaled (sections 7.2 and 7.4); static
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<Scaling>,
    /// Whether the application is imported once, in the host, before the
    /// workers are forked from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub preload: Option<Preload>,
    /// The module holding the lifecycle hooks, as a Python module name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<String>,
    /// Modules the host imports after the entrypoint and the mounts, so
    /// they are loaded once before the fork (section 6.1); when given,
    /// they replace the list in the source's `[tool.muru]` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preload_modules: Option<Vec<String>>,
    /// The instrumentation modules, in order (section 6.15); when given,
    /// they replace the list in the source's `[tool.muru]` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrumentation: Option<Vec<Instrumentation>>,
    /// Defer imports with unwrapt (section 6.17); when given, it takes
    /// the place of the source's `lazy_imports`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's"))]
    pub lazy_imports: Option<bool>,
    /// Record the host's imports for `muructl debug imports` (section
    /// 6.18); when given, it takes the place of the source's
    /// `import_report`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's"))]
    pub import_report: Option<bool>,
    /// Worker groups by name (section 7.1).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, Group>,
    /// Mounts by name (section 6.7).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<String, Mount>,
    /// The application's own static directories (section 4.9), served
    /// by the edge from the release's source, which is the project
    /// directory under `muructl run`.
    #[serde(rename = "static", default, skip_serializing_if = "Vec::is_empty")]
    pub static_dirs: Vec<StaticDir>,
    /// Rules for some of the release's requests (section 4.6): what
    /// they may do, their body size, timeouts, uploads, compression and
    /// response headers. The release's own keys are for every request
    /// no rule covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<RequestRule>,
    /// Rewrite rules (section 4.23): paths of the application served
    /// as other paths of it, or redirected, tried in the order written
    /// against the path the release sees.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewrite: Vec<RewriteRule>,
    /// How Python logging is set up in the workers (section 11.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logging: Option<Logging>,
    /// Requests a worker serves before it is replaced (section 7.7),
    /// with jitter; off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u64>,
    /// How long a worker lives before it is replaced (section 7.7), for
    /// example 1h, with jitter; off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime: Option<String>,
    /// How many workers a group may run over its count while workers are
    /// swapped: recycled, or restarted on request (section 7.8). A
    /// replacement is started before the old worker stops while the
    /// group is within it; with 0 the old worker stops first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub max_surge: Option<u32>,
    /// How many workers a group may run under its count while workers
    /// are swapped (section 7.8). Both this and `max_surge` 0 is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_unavailable: Option<u32>,
    /// The timeouts the host enforces on its workers (section 7.6), and
    /// those of a request the release serves, which the edge enforces
    /// (section 4.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeouts: Option<Timeouts>,
    /// How many requests may wait for a worker at once, in each worker
    /// group (section 4.18), which the edge enforces: one more is answered
    /// 503. 0 for no limit but the application's and the edge's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_queued_requests: Option<usize>,
    /// The largest body of a request the release serves, for example
    /// 50MB (section 4.6), which the edge enforces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10MB"))]
    pub max_body_size: Option<String>,
    /// The largest WebSocket message a client may send to the release,
    /// for example 16MB (section 4.18), which the edge enforces, closing
    /// the socket with 1009 for more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1MB"))]
    pub websocket_max_message_size: Option<String>,
    /// The memory policy for the workers (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    /// Environment variables for the workers (section 10.8): a value, a
    /// secret reference resolved when the release starts, a place, whose
    /// absolute path the variable is given, or a template built from
    /// places and other variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// Treat an `X-Accel-Redirect` response header as an internal redirect
    /// (section 4.10), for the default mount and any mount that does not say
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub accel_redirect: Option<bool>,
    /// Treat a 200 response with a `Location` starting with `/` and no body
    /// as an internal redirect, the CGI convention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub cgi_local_redirect: Option<bool>,
    /// Directories a path in an `X-Muru-Sendfile` response header must
    /// lie in for the file to be served (section 4.9), for the default
    /// mount and any mount that does not say otherwise; with none every
    /// hint is refused. `source:SUBDIR`, or a relative path, is taken
    /// from the release's `source`, and `media:SUBDIR` from the media
    /// part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sendfile_roots: Vec<String>,
    /// A second response header honored as `X-Muru-Sendfile` is, such
    /// as `X-Sendfile` for the frameworks that send that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sendfile_header: Option<String>,
    /// Custom error pages (section 4.12), by status or status:reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_pages: BTreeMap<String, ErrorPage>,
    /// Replace the application's own error responses with error pages
    /// (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_override: Option<ErrorOverride>,
    /// What maintenance mode lets through (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<Maintenance>,
    /// Commands the application declares (section 9.12), by name: run
    /// with the release on request, with inputs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, CommandTable>,
    /// Services the application declares (section 9.17), by name:
    /// commands kept running beside the release while it serves, in
    /// place of the source's own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, Service>,
    /// What the deploy recorded about where the release's code came from
    /// (section 9.14): string keys to string values, `commit`, `ref`,
    /// `url`, `description` and `dirty` among them, which the release
    /// keeps and never gives the application. At most 32 keys.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// The most keys a release's metadata holds (section 9.14).
pub const METADATA_MAX_KEYS: usize = 32;

/// The longest key of a release's metadata, in bytes.
pub const METADATA_MAX_KEY: usize = 63;

/// The longest value of a release's metadata, in bytes.
pub const METADATA_MAX_VALUE: usize = 1024;

/// The most bytes a release's metadata holds, its keys and values
/// together.
pub const METADATA_MAX_TOTAL: usize = 8 * 1024;

/// The metadata keys Muru's own views show by name (section 9.14), in
/// the order they show them.
pub const METADATA_KEYS: [&str; 5] = ["commit", "ref", "dirty", "url", "description"];

/// Check a release's metadata against the limits of section 9.14 and
/// give it as kept: a key with an empty value is left out. The error
/// names the key at fault.
pub fn check_metadata(
    metadata: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let kept: BTreeMap<String, String> = metadata
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();

    if kept.len() > METADATA_MAX_KEYS {
        return Err(format!(
            "metadata has {} keys, more than the {METADATA_MAX_KEYS} a release keeps",
            kept.len()
        ));
    }

    let mut total = 0;

    for (key, value) in &kept {
        let lead = key.bytes().next();
        let allowed = |byte: u8| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-/".contains(&byte)
        };

        if key.len() > METADATA_MAX_KEY
            || !lead.is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            || !key.bytes().all(allowed)
        {
            return Err(format!(
                "metadata key {key:?} must be 1 to {METADATA_MAX_KEY} lowercase letters, digits, \
                 '.', '_', '-' or '/', starting with a letter or digit"
            ));
        }

        if value.len() > METADATA_MAX_VALUE {
            return Err(format!(
                "metadata {key}: the value is {} bytes, more than {METADATA_MAX_VALUE}",
                value.len()
            ));
        }

        if value
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
        {
            return Err(format!(
                "metadata {key}: the value holds a control character other than a newline or tab"
            ));
        }

        if key == "url" && !(value.starts_with("https://") || value.starts_with("http://")) {
            return Err(format!(
                "metadata url {value:?} must be an absolute http or https URL"
            ));
        }

        total += key.len() + value.len();
    }

    if total > METADATA_MAX_TOTAL {
        return Err(format!(
            "metadata holds {total} bytes, more than the {METADATA_MAX_TOTAL} a release keeps"
        ));
    }

    Ok(kept)
}

/// A commit as Muru's views show it: a git commit of 40 or 64
/// hexadecimal digits shortened to 12, anything else as given.
pub fn short_commit(commit: &str) -> &str {
    let hex = commit.bytes().all(|byte| byte.is_ascii_hexdigit());

    if hex && (commit.len() == 40 || commit.len() == 64) {
        &commit[..12]
    } else {
        commit
    }
}

/// A ref as Muru's views show it: a branch or tag without its
/// `refs/heads/` or `refs/tags/`, anything else as given.
pub fn short_ref(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .unwrap_or(name)
}

/// The commit a release's metadata names as a list shows it: shortened,
/// followed by `+` when its checkout had changes; none without one.
pub fn commit_label(metadata: &BTreeMap<String, String>) -> Option<String> {
    let commit = short_commit(metadata.get("commit")?);

    if metadata.get("dirty").map(String::as_str) == Some("true") {
        Some(format!("{commit}+"))
    } else {
        Some(commit.to_owned())
    }
}

/// Where a release's code came from, in words, from its metadata:
/// `commit 4f2a9c1e0b3d of main`, with `, uncommitted changes` when it
/// was dirty; none when the metadata names no commit or ref.
pub fn metadata_origin(metadata: &BTreeMap<String, String>) -> Option<String> {
    let commit = metadata.get("commit").map(|commit| short_commit(commit));
    let name = metadata.get("ref").map(|name| short_ref(name));

    let origin = match (commit, name) {
        (Some(commit), Some(name)) => format!("commit {commit} of {name}"),
        (Some(commit), None) => format!("commit {commit}"),
        (None, Some(name)) => format!("ref {name}"),
        (None, None) => return None,
    };

    if metadata.get("dirty").map(String::as_str) == Some("true") {
        Some(format!("{origin}, uncommitted changes"))
    } else {
        Some(origin)
    }
}

/// How a worker group is scaled (section 7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScalingMode {
    /// A fixed worker count, the default.
    Static,
    /// Keep between min_spare and max_spare idle workers, Apache-style.
    Spare,
    /// Track a slot utilization and a queue wait target.
    Target,
}

impl ScalingMode {
    /// The mode as the configuration spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Spare => "spare",
            Self::Target => "target",
        }
    }
}

/// The `scaling` table of a release, a worker group or a `[tool.muru]`
/// table (sections 7.2 and 7.4): the mode, the bounds, and the windows
/// and budgets that keep the autoscaler from churning. The release's
/// own table is the default group's.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scaling {
    /// How the group is scaled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "static"))]
    pub mode: Option<ScalingMode>,
    /// The fewest workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub min_workers: Option<usize>,
    /// The most workers; required by the spare and target modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<usize>,
    /// Spare mode: scale out when fewer idle workers than this remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub min_spare: Option<usize>,
    /// Spare mode: scale in while more idle workers than this remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the larger of 3 and a quarter of `max_workers`"))]
    pub max_spare: Option<usize>,
    /// Target mode: the share of slots to keep busy, between 0 and 1. For
    /// a group with an event loop, also the share of a core each worker is
    /// to use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0.7))]
    pub slot_utilization: Option<f64>,
    /// Spare and target modes: scale out while the p95 of the requests'
    /// waits is over this, for example 100ms, and do not scale in. The
    /// waits are those in the edge's queue for a worker, and those for a
    /// worker's event loop. Off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_p95: Option<String>,
    /// How long a scale-out condition must hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5s"))]
    pub scale_out_window: Option<String>,
    /// How long every scale-in condition must hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10m"))]
    pub scale_in_window: Option<String>,
    /// No scale-in this long after a scale-out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5m"))]
    pub hold_after_growth: Option<String>,
    /// At most one worker reaped per this interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "60s"))]
    pub reap_interval: Option<String>,
    /// A group wholly idle this long scales in without waiting for the
    /// scale-in window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10m"))]
    pub idle_reap_after: Option<String>,
    /// No worker younger than this is reaped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the larger of 15m and 30 times the time to ready"))]
    pub min_lifetime: Option<String>,
    /// The most workers one scale-out adds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 4))]
    pub max_step_up: Option<usize>,
    /// Reaps allowed per hour per worker group before its scale-in is
    /// suspended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 6))]
    pub churn_budget: Option<usize>,
    /// Decide and report without acting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub advisory: Option<bool>,
    /// How long the release's host stays once every group has scaled to
    /// zero, after which it stops too and the next request starts it
    /// again; it stays while the release runs when omitted. In the
    /// release's own scaling table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_idle_timeout: Option<String>,
}

/// The `[memory]` table of a release or a `[tool.muru]` table (section
/// 7.7): the limits a worker's memory is held to. A managed HTTP release
/// (`kind = 'http'`) takes `soft_limit`, `soft_for` and `hard_limit`
/// alone, which hold each instance's process group to them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Memory {
    /// What is measured: uss (the default), pss or rss.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "uss"))]
    pub measure: Option<Measure>,
    /// Over this for soft_for, the worker reclaims and then recycles,
    /// for example 800MB; off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_limit: Option<String>,
    /// How long the worker may stay over the soft limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2m"))]
    pub soft_for: Option<String>,
    /// Whether to collect garbage and trim the heap before recycling over the
    /// soft limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub reclaim_first: Option<bool>,
    /// Over this the worker leaves routing at once and is replaced,
    /// for example 1200MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "off; under `muructl serve` with a memory limit, a share of it"))]
    pub hard_limit: Option<String>,
    /// How often memory is measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5s"))]
    pub check_interval: Option<String>,
}

/// A release's `source` (section 8.9): the directory it runs from, or a
/// source the daemon holds, uploaded to it before the release is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Source {
    /// A directory on the node.
    Dir(String),
    /// A source in the daemon's source store.
    Stored(StoredSource),
}

/// A source the daemon holds for the application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoredSource {
    /// Its digest, as `sha256:` and 64 hexadecimal digits: what
    /// `muructl source pack` reports of the archive it was stored from.
    pub stored: String,
}

impl Source {
    /// The directory, when the source is one.
    pub fn dir(&self) -> Option<&str> {
        match self {
            Source::Dir(dir) => Some(dir),
            Source::Stored(_) => None,
        }
    }

    /// The digest, when the source is one the daemon holds.
    pub fn stored(&self) -> Option<&str> {
        match self {
            Source::Dir(_) => None,
            Source::Stored(stored) => Some(&stored.stored),
        }
    }
}

impl From<String> for Source {
    fn from(dir: String) -> Self {
        Source::Dir(dir)
    }
}

impl From<&str> for Source {
    fn from(dir: &str) -> Self {
        Source::Dir(dir.to_owned())
    }
}

/// A value in an `[env]` table (sections 8.7 and 10.8): the text
/// itself, a reference to a secret in a store, delivered as the variable
/// or, with `as = 'file'`, as a file whose path is in `NAME_FILE`, the
/// path of a place (issue 1030), a template built from places and other
/// variables (issue 1031) or, in a command's table alone, the value of
/// one of its inputs (issue 1039). Each table form is a struct of its
/// own with its own key, so another form is added as another variant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum EnvValue {
    /// The value as written.
    Plain(String),
    /// A secret reference.
    Secret(SecretValue),
    /// The absolute path of a place.
    Place(PlaceValue),
    /// A value built from places and other variables.
    Template(TemplateValue),
    /// The value of an input of the command whose table this is.
    Input(InputValue),
}

impl EnvValue {
    /// The places the value names, each as written, `NAME` or
    /// `NAME:SUBDIR`: a place value's own, and those of a template.
    pub fn places(&self) -> Vec<String> {
        match self {
            EnvValue::Place(value) => vec![value.place.clone()],
            EnvValue::Template(value) => templates::places_in(&value.template),
            EnvValue::Plain(_) | EnvValue::Secret(_) | EnvValue::Input(_) => Vec::new(),
        }
    }

    /// The vars the value names (issue 1042): those of a template.
    pub fn vars(&self) -> Vec<String> {
        match self {
            EnvValue::Template(value) => templates::vars_in(&value.template),
            _ => Vec::new(),
        }
    }
}

/// A template in an `[env]` table: the variable is given the text with
/// its references replaced, each time a process starts. A value written
/// as a string is never a template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateValue {
    /// The text, in which `${place:NAME}` is a place's absolute path,
    /// `${env:NAME}` is the value of another variable the process
    /// starts with, `${var:NAME}` is a value `[tool.muru.vars]` declares,
    /// `${app:NAME}` is the application the process belongs to
    /// (`${app:name}`, `${app:release}`, `${app:revision}`, the commit
    /// the release came from, empty when none is known, and
    /// `${app:deployment}`) and `$$` is a `$`. Any other `$` is refused. A reference to the variable's own name is the value
    /// it has without this entry; one to a variable that is not set, or
    /// to a secret, is refused. A command's table takes `${input:NAME}`
    /// too, and a service's `${service:index}` and `${service:run_dir}`.
    pub template: String,
}

/// An input in the `env` table of a command: the variable is given the
/// value the run has for the input, which may be a secret one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InputValue {
    /// The input's name, one the command declares.
    pub input: String,
}

/// Why `input = ...` is refused as the value of the variable `name` of
/// an `env` table that is no command's.
pub fn input_elsewhere(name: &str) -> String {
    format!(
        "env {name}: input = ... is a value of a command's env, which gives the variable one \
         of the command's inputs"
    )
}

/// Check the `template` of an `env` value of a table in `scope`, and
/// answer with it read into its parts.
pub fn check_env_template(
    scope: templates::Scope,
    name: &str,
    template: &str,
) -> Result<templates::Template, String> {
    templates::Template::read(scope, &templates::subject(name), template)
}

/// A place in an `[env]` table: the variable is given the absolute path
/// of the place's directory, or of a directory in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaceValue {
    /// The place, as `NAME` or `NAME:SUBDIR`: one the project declares or
    /// a binding defines, or `data`, `media`, `uploads`, `static` or
    /// `source`.
    pub place: String,
}

/// Check the `place` of an `env` value: a place's name, with or without
/// a directory inside it after a colon.
pub fn check_env_place(name: &str, place: &str) -> Result<(), String> {
    let reference = places::env_place_reference(place);

    match places::reference(&reference) {
        Some((kind, _)) if kind != "header" && kind != "unix" => {
            places::Place::parse_any(&reference, None)
                .map(|_| ())
                .map_err(|error| format!("env {name}: {error}"))
        }
        _ => Err(format!(
            "env {name}: place = {place:?} names no place; write a place's name, or NAME:SUBDIR \
             for a directory in it"
        )),
    }
}

/// A secret reference in an `[env]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretValue {
    /// Which secret. In a project's settings, the name the project gives
    /// it, such as `db_password`: lowercase letters, digits and
    /// underscores. Each way of running the application binds the name
    /// to where the value comes from. In an operator's file, a name or
    /// a table with the `store` and the `key`.
    pub secret: SecretSource,
    /// How the value is delivered: `env` as the variable, or `file` as a
    /// file only the release's user can read, whose path is in `NAME_FILE`.
    #[serde(rename = "as", default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "env"))]
    pub deliver: Option<String>,
}

/// Which secret an `env` value is (ADR 0123): the name a project gives
/// it, which each mode binds, or a store and key, which only an
/// operator's file may write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SecretSource {
    /// The secret's name.
    Named(String),
    /// A store and a key in it.
    Stored(SecretRef),
}

/// Check a secret's name: a lower-case identifier, as a place's is.
pub fn check_secret_name(name: &str) -> Result<(), String> {
    if named::identifier(name) {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a secret's name: lowercase letters, digits and underscores, \
             starting with a letter"
        ))
    }
}

/// Where a secret's value comes from under `muructl run` and `muructl
/// serve`, an entry of `[secrets]` in muru.local.toml, muru.serve.toml
/// or the serve file: another variable's value, or a file's contents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretBinding {
    /// The environment variable whose value is the secret's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// The file whose contents are the secret's. A relative path is
    /// taken from the directory of the file that names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

impl SecretBinding {
    /// A binding as an option or a variable gives it: `env:VARIABLE` or
    /// `file:PATH`.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.split_once(':') {
            Some(("env", variable)) if valid_env_name(variable) => Ok(Self {
                env: Some(variable.to_owned()),
                file: None,
            }),
            Some(("file", path)) if !path.is_empty() => Ok(Self {
                env: None,
                file: Some(path.to_owned()),
            }),
            _ => Err(format!(
                "{text:?} is not env:VARIABLE or file:PATH, the variable or the file the \
                 secret's value comes from"
            )),
        }
    }

    /// The binding as it is shown: the variable, or the file.
    pub fn describe(&self) -> String {
        match (&self.env, &self.file) {
            (Some(variable), _) => format!("the variable {variable}"),
            (None, Some(file)) => format!("the file {file}"),
            (None, None) => "nothing".to_owned(),
        }
    }
}

/// Check a `[secrets]` table of muru.local.toml or a serve file: each
/// name a secret's, each binding a variable or a file and not both.
pub fn check_secret_bindings(bindings: &BTreeMap<String, SecretBinding>) -> Result<(), String> {
    for (name, binding) in bindings {
        check_secret_name(name)?;

        match (&binding.env, &binding.file) {
            (Some(variable), None) if valid_env_name(variable) => {}
            (Some(variable), None) => {
                return Err(format!("{name}: env = {variable:?} is not a variable name"));
            }
            (None, Some(file)) if !file.is_empty() => {}
            _ => {
                return Err(format!(
                    "{name}: a secret is bound to a variable, env = \"NAME\", or to a file, \
                     file = \"PATH\", and to one of them"
                ));
            }
        }
    }

    Ok(())
}

/// Why a project's settings cannot hold `secret = { store, key }` for
/// the variable `name` of the table `table` (ADR 0123): a store and a
/// key are facts about one node, and the operator decides which key an
/// application reaches.
fn stored_in_project(table: &str, name: &str) -> String {
    format!(
        "{table} {name}: a project names a secret and does not say where it is kept: write \
         {name} = {{ secret = \"NAME\" }}, with a name of lowercase letters, digits and \
         underscores such as {}, and bind the name where the application runs: [secrets] in \
         {LOCAL_FILE} for muructl run, in muru.serve.toml or the serve file for muructl \
         serve, and [app.NAME.secrets] in muru.deploy.toml or an applied file for a daemon",
        name.to_ascii_lowercase()
    )
}

/// Check the secrets a project's settings name (ADR 0123): each a name,
/// never a store and key, in the application's `env`, a command's and a
/// service's.
pub fn check_project_secrets(table: &ToolMuru) -> Result<(), String> {
    let tables =
        std::iter::once(("[tool.muru.env]".to_owned(), &table.env))
            .chain(
                table.commands.iter().map(|(name, command)| {
                    (format!("[tool.muru.commands.{name}.env]"), &command.env)
                }),
            )
            .chain(
                table.services.iter().map(|(name, service)| {
                    (format!("[tool.muru.services.{name}.env]"), &service.env)
                }),
            );

    for (label, env) in tables {
        for (name, value) in env {
            match value {
                EnvValue::Secret(SecretValue {
                    secret: SecretSource::Stored(_),
                    ..
                }) => return Err(stored_in_project(&label, name)),
                EnvValue::Secret(SecretValue {
                    secret: SecretSource::Named(secret),
                    ..
                }) => {
                    check_secret_name(secret).map_err(|error| format!("{label} {name}: {error}"))?
                }
                _ => {}
            }
        }
    }

    Ok(())
}

/// The secrets a project's settings name, each with the variables it is
/// the value of, in the application's `env`, a command's and a
/// service's.
pub fn project_secrets(table: &ToolMuru) -> BTreeMap<String, Vec<String>> {
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let tables = std::iter::once(&table.env)
        .chain(table.commands.values().map(|command| &command.env))
        .chain(table.services.values().map(|service| &service.env));

    for env in tables {
        for (variable, value) in env {
            if let EnvValue::Secret(SecretValue {
                secret: SecretSource::Named(secret),
                ..
            }) = value
            {
                let variables = names.entry(secret.clone()).or_default();

                if !variables.contains(variable) {
                    variables.push(variable.clone());
                }
            }
        }
    }

    names
}

/// The `[secrets.default]` table of the daemon's file (ADR 0123): where
/// a secret an application names is found when nothing binds it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretDefault {
    /// The store, one of `[secrets.store.NAME]`.
    pub store: String,
    /// The key in the store, a template in which `${app:name}` is the
    /// application's name, `${secret:name}` the secret's and `$$` a `$`:
    /// `${app:name}/${secret:name}` is `shop/db_password`. It must hold
    /// `${secret:name}`.
    pub key: String,
}

impl SecretDefault {
    /// The key read as the template it is (issue 1245), which takes the
    /// application's name and the secret's and nothing else.
    fn template(&self) -> Result<templates::Template, String> {
        templates::Template::read(
            templates::Scope::SECRET_KEY,
            "[secrets.default] key",
            &self.key,
        )
    }

    /// The key for the secret `name` of the application `app`.
    pub fn key_for(&self, app: &str, name: &str) -> Result<String, String> {
        self.template()?.value(|part| match part {
            templates::Part::App(_) => Ok(app.to_owned()),
            templates::Part::Own(templates::Kind::Secret, _) => Ok(name.to_owned()),
            _ => Err(format!(
                "[secrets.default] key {:?} has a reference a key does not take",
                self.key
            )),
        })
    }

    /// The secret of the application `app` whose key is `key`, when the
    /// template makes that key for one: what a listing says of a value
    /// no release names yet (issue 1228).
    pub fn secret_of(&self, app: &str, key: &str) -> Option<String> {
        // The mark stands where the secret's name goes. No key holds
        // it, so the text either side of it is the template's own.

        const MARK: &str = "\0";
        let filled = self.key_for(app, MARK).ok()?;
        let (before, after) = filled.split_once(MARK)?;
        let name = key.strip_prefix(before)?.strip_suffix(after)?;

        (check_secret_name(name).is_ok() && self.key_for(app, name).ok()?.as_str() == key)
            .then(|| name.to_owned())
    }

    /// Check the table: a store, and a key that is a template of the
    /// application's name and the secret's and that names the secret.
    pub fn check(&self) -> Result<(), String> {
        if self.store.is_empty() {
            return Err("[secrets.default] store names no store".to_owned());
        }

        let named = self
            .template()?
            .own()
            .any(|(kind, _)| kind == templates::Kind::Secret);

        if !named {
            return Err(
                "[secrets.default] key needs ${secret:name}, the secret's name, so that two \
                 secrets are two keys"
                    .to_owned(),
            );
        }

        Ok(())
    }
}

/// Which secret: a store declared in the daemon's file, and a key in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRef {
    /// The store's name.
    pub store: String,
    /// The key within the store.
    pub key: String,
}

/// The `[logs]` table of the daemon's file (section 11.3): how the
/// daemon rotates the log files it and its processes write, which
/// records the access log writes (section 11.2), and whether its
/// standard streams carry the time (section 11.8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    /// `built-in` (the default) or `external`, for logrotate. With
    /// `external` the daemon rotates and removes nothing, and `size`,
    /// `every`, `keep`, `max_age` and `compress` are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "built-in"))]
    pub rotate: Option<String>,
    /// Rotate a file that reaches this size, for example 100MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// Rotate by the clock: `off`, `hourly`, `daily` (the default) or
    /// `weekly`, at the period's start in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "daily"))]
    pub every: Option<String>,
    /// The most archives kept per log, the newest. An archive beyond
    /// them is removed, as is one older than `max_age`, whichever
    /// removes it first. 14 when neither `keep` nor `max_age` is set;
    /// with `max_age` alone, there is no limit by count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "14, or no limit when `max_age` is set"))]
    pub keep: Option<usize>,
    /// Remove an archive last written longer ago than this, as a
    /// duration such as `7d` or `36h`. The daemon checks after each
    /// rotation, when it starts and once an hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "archives are kept whatever their age"))]
    pub max_age: Option<String>,
    /// How archives are compressed: `zstd` (the default), `gzip` or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "zstd"))]
    pub compress: Option<String>,
    /// Notice that something has renamed a log file away, such as
    /// logrotate, and have its writer open it again by name, checking
    /// every few seconds, so no `postrotate` command is needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub reopen_on_rename: Option<bool>,
    /// What happens when a worker's output queue is full: `drop_oldest`
    /// (the default) drops its oldest lines to make room, and writes a
    /// line saying how many where they were; `block` makes that worker
    /// wait on its own output until there is room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "drop_oldest"))]
    pub on_overflow: Option<String>,
    /// How much of a worker's output, or the host's, may wait to be
    /// written, for example 1MB, at least 64KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1MB"))]
    pub output_queue: Option<String>,
    /// Put the full UTC time in front of every line the daemon writes to
    /// standard output and standard error, as `--timestamps` does, for a
    /// supervisor that stamps nothing (section 11.8). Files always carry
    /// the time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub timestamps: Option<bool>,
    /// Which requests the access log writes: those that match one of
    /// these request filters at least, as one name or a list. `errors`
    /// is 4xx and 5xx responses but 404 and 499 (the client left before
    /// the response) and WebSockets that closed badly,
    /// `http-errors` every 4xx and 5xx response, `http-errors:5xx` those
    /// of one kind, `http-errors:404` those with one status, `slow` a
    /// request of a second or more, `slow:500ms` one of at least that
    /// time and `path:/api` a path and what is under it; `all` (the
    /// default) and `none` stand alone. Requests not written are still
    /// counted in the metrics and shown on the dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "all"))]
    pub access_log: Option<FilterNames>,
    /// The requests the access log leaves out: those that match one of
    /// these request filters, for example `path:/healthz`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_log_exclude: Vec<String>,
    /// How the access log's records are written: `json` (the default),
    /// one object a line, or `combined`, the combined log format of
    /// Apache and nginx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "json"))]
    pub access_log_format: Option<String>,
    /// What the access log's records keep of each request's query
    /// string, in the target and the internal redirects, in either
    /// format: `keep` (the default) writes it as it came, `mask` writes
    /// the values of secret parameters, such as `token` or `password`,
    /// as `***`, and `drop` writes the path alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub access_log_query: Option<String>,
}

/// Check an `access_log_format`: `json` or `combined`.
pub fn check_access_log_format(format: Option<&str>) -> Result<(), String> {
    match format {
        None | Some("json" | "combined") => Ok(()),
        Some(other) => Err(format!(
            "access_log_format = {other:?} is not json or combined"
        )),
    }
}

/// Check an `access_log_query`: `keep`, `mask` or `drop`.
pub fn check_access_log_query(query: Option<&str>) -> Result<(), String> {
    match query {
        None | Some("keep" | "mask" | "drop") => Ok(()),
        Some(other) => Err(format!(
            "access_log_query = {other:?} is not keep, mask or drop"
        )),
    }
}

/// Check a virtual host's `access_log_file`: the name of a file in the
/// daemon's log directory, and not one of the daemon's own.
pub fn check_access_log_file(name: &str) -> Result<(), String> {
    let plain = !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));

    if !plain {
        return Err(format!(
            "access_log_file = {name:?} is not a file name of letters, digits, dots, hyphens and underscores"
        ));
    }

    if ["access.log", "edge.log", "daemon.log"].contains(&name) {
        return Err(format!(
            "access_log_file = {name:?} is a file the daemon writes itself"
        ));
    }

    Ok(())
}

/// A list of request filters (section 11.2), of which one alone may be
/// written as a string.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum FilterNames {
    /// One entry.
    One(String),
    /// Entries, any of which a request may match.
    Many(Vec<String>),
}

impl FilterNames {
    /// The entries.
    pub fn list(&self) -> &[String] {
        match self {
            Self::One(entry) => std::slice::from_ref(entry),
            Self::Many(entries) => entries,
        }
    }
}

/// Two are equal when they ask for the same, however each is written.
impl PartialEq for FilterNames {
    fn eq(&self, other: &Self) -> bool {
        self.list() == other.list()
    }
}

impl Eq for FilterNames {}

impl From<Vec<String>> for FilterNames {
    fn from(entries: Vec<String>) -> Self {
        match <[String; 1]>::try_from(entries) {
            Ok([entry]) => Self::One(entry),
            Err(entries) => Self::Many(entries),
        }
    }
}

/// A status a request filter matches: a number, a range such as
/// `500-503` or a class such as `4xx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum FilterStatus {
    /// One status.
    Number(u16),
    /// A range or a class of them, or one written as text.
    Text(String),
}

/// The statuses a request filter matches, of which one alone may be
/// written without a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum FilterStatuses {
    /// One status, range or class.
    One(FilterStatus),
    /// Several, any of which a response may have.
    Many(Vec<FilterStatus>),
}

impl FilterStatuses {
    fn list(&self) -> &[FilterStatus] {
        match self {
            Self::One(status) => std::slice::from_ref(status),
            Self::Many(statuses) => statuses,
        }
    }
}

/// A `[[request_filter]]` table (section 11.2, ADR 0148): a name for
/// some requests, which the access log's lists, the lists of
/// `muructl requests --follow` and other filters choose them by. A
/// request matches when every key given holds, and a key with several
/// entries holds when any of them does, except `all_of` and `none_of`.
/// A filter only says which requests are seen, and changes nothing for
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestFilter {
    /// The filter's name: lowercase letters, digits and hyphens, up to
    /// 63 characters. `errors`, `http-errors`, `websocket-errors` and
    /// `slow` are Muru's own filters, and `all`, `none` and `path` are
    /// entries of a list, so no filter may have one of these names.
    pub name: String,
    /// Path patterns, one of which covers the request's path: each a
    /// prefix on segment boundaries, in which `*` stands for exactly one
    /// segment, so `/healthz` covers `/healthz` and every path under it.
    /// A filter for every application compares the path the client sent;
    /// one that names an application, or that an application or a
    /// project defines, the path the application sees.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Whether each of `paths` covers that path alone, and not the paths
    /// under it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub exact: Option<bool>,
    /// The client classes (section 4.14), hosts and methods of the
    /// requests, each list any of its entries.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<GroupMatch>,
    /// The application the request is for, or a list of them. A key of a
    /// filter for the whole node alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<FilterNames>,
    /// The virtual host that took the request, by its name in the
    /// configuration, or a list of them. A key of a filter for the whole
    /// node alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_host: Option<FilterNames>,
    /// The worker group that served the request, or a list of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<FilterNames>,
    /// The response's status: a number such as 404, a range such as
    /// `500-503`, a class such as `4xx`, or a list of these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<FilterStatuses>,
    /// The least total time, for example 500ms. The record of a
    /// WebSocket closing never matches, since its time is how long the
    /// socket was open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slower_than: Option<String>,
    /// Muru's reason for a response it made itself, such as
    /// `queue_timeout`, or a list of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<FilterNames>,
    /// How a WebSocket closed, on the record of it closing: `normal`,
    /// `going_away`, `idle_timeout`, `drained`, `abnormal`, `too_large`,
    /// `protocol_error`, `server_error` or `other`, or a list of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket_close: Option<FilterNames>,
    /// Request filters, at least one of which has to match: names,
    /// `http-errors:STATUS`, `slow:DURATION` and `path:PATTERN`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any_of: Option<FilterNames>,
    /// Request filters that all have to match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_of: Option<FilterNames>,
    /// Request filters none of which may match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub none_of: Option<FilterNames>,
}

/// Read a `[[request_filter]]` table defined at `level`: what is wrong in
/// it itself. A name in it that nothing defines is no mistake.
pub fn read_request_filter(
    filter: &RequestFilter,
    level: muru_common::filters::Level,
) -> Result<muru_common::filters::Filter, String> {
    use muru_common::filters::{CLOSES, Entry, Kind, Level, check_name, parse_list, parse_status};

    check_name(&filter.name).map_err(|error| format!("request_filter: {error}"))?;

    let fail = |error: String| format!("request_filter {}: {error}", filter.name);

    // The names a key gives, each of the form `is` takes.

    let names = |key: &str,
                 given: &Option<FilterNames>,
                 is: &dyn Fn(&str) -> bool,
                 what: &str|
     -> Result<Vec<String>, String> {
        let Some(given) = given else {
            return Ok(Vec::new());
        };

        if given.list().is_empty() {
            return Err(fail(format!("{key} has nothing in it")));
        }

        match given.list().iter().find(|name| !is(name)) {
            Some(name) => Err(fail(format!("{key}: {name:?} is not {what}"))),
            None => Ok(given.list().to_vec()),
        }
    };

    let entries =
        |key: &str, given: &Option<FilterNames>, kind: Kind| -> Result<Vec<Entry>, String> {
            let Some(given) = given else {
                return Ok(Vec::new());
            };

            if given.list().is_empty() {
                return Err(fail(format!("{key} has nothing in it")));
            }

            parse_list(given.list(), kind).map_err(|error| fail(format!("{key}: {error}")))
        };

    if level != Level::Operator {
        for (key, given) in [
            ("app", filter.app.is_some()),
            ("virtual_host", filter.virtual_host.is_some()),
        ] {
            if given {
                return Err(fail(format!(
                    "{key} is for a filter of the whole node; this one matches the requests of \
                     its own application alone"
                )));
            }
        }
    }

    check_group_match(filter.matches.as_ref()).map_err(fail)?;

    if filter.exact == Some(true) && filter.paths.is_empty() {
        return Err(fail("exact needs paths".to_owned()));
    }

    let paths = filter
        .paths
        .iter()
        .map(|path| {
            muru_common::paths::check_text(path)?;
            muru_common::patterns::Pattern::parse(&muru_common::paths::of_text(path))
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|error| fail(format!("paths: {error}")))?;

    let statuses = filter.status.as_ref().map(FilterStatuses::list);

    if statuses.is_some_and(<[FilterStatus]>::is_empty) {
        return Err(fail("status has nothing in it".to_owned()));
    }

    let status = statuses
        .unwrap_or_default()
        .iter()
        .map(|status| match status {
            FilterStatus::Number(number) => parse_status(&number.to_string()),
            FilterStatus::Text(text) => parse_status(text),
        })
        .collect::<Result<Vec<_>, String>>()
        .map_err(|error| fail(format!("status: {error}")))?;

    let slower_than = filter
        .slower_than
        .as_deref()
        .map(parse_duration)
        .transpose()
        .map_err(|error| fail(format!("slower_than: {error}")))?;

    let is_reason = |reason: &str| {
        !reason.is_empty()
            && reason
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    };

    let matches = filter.matches.clone().unwrap_or_default();

    let read = muru_common::filters::Filter {
        name: filter.name.clone(),
        paths,
        exact: filter.exact.unwrap_or(false),
        methods: matches
            .method
            .iter()
            .map(|method| method.to_ascii_uppercase())
            .collect(),
        hosts: matches
            .host
            .iter()
            .map(|host| host.to_ascii_lowercase())
            .collect(),
        client_classes: matches.client_class,
        apps: names("app", &filter.app, &valid_name, "an application's name")?,
        virtual_hosts: names(
            "virtual_host",
            &filter.virtual_host,
            &|name| !name.is_empty(),
            "a virtual host's name",
        )?,
        groups: names(
            "group",
            &filter.group,
            &|name| !name.is_empty(),
            "a worker group's name",
        )?,
        status,
        slower_than,
        reasons: names(
            "reason",
            &filter.reason,
            &is_reason,
            "a reason such as queue_timeout",
        )?,
        websocket_close: names(
            "websocket_close",
            &filter.websocket_close,
            &|name| CLOSES.contains(&name),
            &format!("one of {}", CLOSES.join(", ")),
        )?,
        any_of: entries("any_of", &filter.any_of, Kind::Include)?,
        all_of: entries("all_of", &filter.all_of, Kind::Other)?,
        none_of: entries("none_of", &filter.none_of, Kind::Other)?,
    };

    let says_nothing = muru_common::filters::Filter {
        name: read.name.clone(),
        ..Default::default()
    };

    if read == says_nothing {
        return Err(fail(
            "it says nothing of the requests it matches".to_owned(),
        ));
    }

    Ok(read)
}

/// Read the `[[request_filter]]` tables one file gives at `level`: each
/// name once, and no circle of names among them.
pub fn read_request_filters(
    filters: &[RequestFilter],
    level: muru_common::filters::Level,
) -> Result<Vec<muru_common::filters::Filter>, String> {
    let mut read: Vec<muru_common::filters::Filter> = Vec::new();

    for filter in filters {
        let filter = read_request_filter(filter, level)?;

        if read.iter().any(|earlier| earlier.name == filter.name) {
            return Err(format!("request_filter {} is declared twice", filter.name));
        }

        read.push(filter);
    }

    let set = muru_common::filters::Set::new(&[(level, &read)]);

    match set.circular().as_slice() {
        [] => Ok(read),
        [one] => Err(format!("request_filter {one} names itself")),
        several => Err(format!(
            "the request filters {} name each other in a circle",
            several.join(", ")
        )),
    }
}

/// Check the two lists that say what the access log writes (section
/// 11.2), which a table gives as `access_log` and `access_log_exclude`:
/// what is wrong in an entry itself. A name that nothing defines is no
/// mistake here.
pub fn check_access_log(include: Option<&[String]>, exclude: &[String]) -> Result<(), String> {
    use muru_common::filters::{Kind, parse_list};

    if let Some(include) = include {
        if include.is_empty() {
            return Err(
                "access_log has nothing in it; 'all' is every request and 'none' is no request"
                    .to_owned(),
            );
        }

        parse_list(include, Kind::Include).map_err(|error| format!("access_log: {error}"))?;
    }

    parse_list(exclude, Kind::Other).map_err(|error| format!("access_log_exclude: {error}"))?;

    Ok(())
}

/// The `[shutdown]` table of the daemon's file (section 13.3): what
/// SIGTERM and SIGINT mean to the daemon, and how a shutdown runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Shutdown {
    /// `shutdown`, which drains and stops every release and the edge
    /// before the daemon exits, or `detach`, which leaves them serving
    /// for the next daemon; shutdown when the daemon is a container's
    /// main process, detach otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`shutdown` as a container's main process, else `detach`"))]
    pub on_sigterm: Option<String>,
    /// How long the edge keeps accepting after the signal, closing each
    /// connection after its response so clients reconnect elsewhere, for
    /// example 5s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0s"))]
    pub delay: Option<String>,
    /// How long the whole shutdown may take, the delay, the drain, the
    /// workers and the edge together; what has not finished by then is
    /// killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "8s"))]
    pub budget: Option<String>,
}

/// The `[daemon]` table of the daemon's file: how the daemon itself runs
/// (ADR 0026).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Daemon {
    /// The service user: whom a daemon that runs as root starts the edge, and
    /// the applications that name no user of their own, as. Never root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "muru"))]
    pub user: Option<String>,
    /// Allow `muructl debug exec`, which runs code in a worker (section
    /// 11.7); off unless set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub debug_exec: Option<bool>,
    /// Let `muructl detour run` put a development run behind this
    /// daemon's edge as a release of an application (section 9.13); off
    /// unless set, read when the daemon starts, and refused by a system
    /// daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub detours: Option<bool>,
    /// Which services this node runs (section 9.17): `all`, those of
    /// applied files and those its applications' projects declare;
    /// `node`, only those of applied files; or `none`. What is not run
    /// is refused when it is applied or deployed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "all"))]
    pub services: Option<ServicesAccepted>,
    /// The node's budget across every application (section 7.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    /// Variables of the daemon's own environment passed to a release's
    /// host, workers, commands and managed servers, beside `PATH`, `HOME`,
    /// `USER`, `LOGNAME`, `LANG`, `LC_*`, `TZ` and `TMPDIR`. Each is a name,
    /// or a name with a `*` suffix such as `AWS_*`. A release's own
    /// variables override them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_env: Vec<String>,
    /// How many runs of each of an application's commands are kept, with
    /// their output, once they have ended; at least 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 20))]
    pub keep_command_runs: Option<u32>,
    /// How many of an application's releases are kept beside the one
    /// that serves and the one a rollback restores, for every
    /// application that sets no `keep_releases` of its own. After a
    /// release takes all of an application's traffic the daemon removes
    /// the older ones, as `muructl release prune --keep` does, with
    /// their logs. Unset, nothing is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "every release is kept"))]
    pub keep_releases: Option<u32>,
    /// Whether the daemon removes from its cache the runtime libraries
    /// of other versions of Muru and the downloaded Pythons that no
    /// release uses, as `muructl cache prune daemon` does. It does so
    /// when it starts as another version of Muru than the daemon that
    /// last ran on its state directory, and after releases are
    /// removed. What a release uses is never removed. A prune that
    /// removes something raises the event `cache.pruned`, and one that
    /// fails `cache.prune_failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub prune_cache: Option<bool>,
    /// How the uv caches the daemon builds environments with are kept
    /// within bounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_cache: Option<UvCache>,
    /// The largest source archive the daemon stores, and the most one
    /// may unpack to, as a size such as `500MB` or `2GB`. A source
    /// larger than this is refused as it arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1GB"))]
    pub max_source_size: Option<String>,
    /// Whether a user daemon answers `APP.localhost` and
    /// `*.APP.localhost` for every application that serves, on each
    /// listener bound to a loopback address, as a host of that name
    /// with a route at `/` to the application would. A name a declared
    /// host claims goes to that host. The system daemon answers no such
    /// names. Read when the daemon starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub local_names: Option<bool>,
    /// The room a file system that the daemon writes to must have left,
    /// as a share of its size such as `10%`, which holds for its inodes
    /// too, or as a size such as `1GB`. The daemon checks once a
    /// minute: a file system that goes under it raises the event
    /// `disk.low`, and one that rises a tenth above it again raises
    /// `disk.recovered`. `muructl status` marks a file system under it
    /// as low, and `muructl doctor` warns of one. `0%` turns the
    /// warning off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10%"))]
    pub disk_warning: Option<String>,
}

/// The `[daemon.uv_cache]` table of the daemon's file (section 8.2): how
/// the uv caches the daemon builds environments with, one for each user
/// releases run as, are kept within bounds. A cache is never cleaned
/// while a build uses it. A clean that gave space back raises the event
/// `cache.pruned`, and one that fails `cache.prune_failed`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UvCache {
    /// What happens to a cache between builds. `keep`: it persists, and
    /// only `max_size` and `max_age` clean it. `prune`: after releases
    /// are removed, each package that a removed release was built with,
    /// at a version no release still kept on the cache was built with,
    /// is cleaned from it with `uv cache clean`, and then `uv cache
    /// prune` is run. `per-build`: each build has a cache of its own,
    /// removed when the build ends, so every build downloads
    /// everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub mode: Option<UvCacheMode>,
    /// Clean a whole cache when the files only it holds, those no
    /// environment shares through a hard link, come to more than this,
    /// as a size such as `1GB`. The daemon checks after each build and
    /// after releases are removed. Refused with `per-build`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "no limit"))]
    pub max_size: Option<String>,
    /// Clean a whole cache when it was last cleaned whole longer ago
    /// than this, as a duration such as `30d`. A cache never cleaned
    /// counts from when the daemon first has the setting. The daemon
    /// checks when it starts and once an hour. Refused with
    /// `per-build`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "no limit"))]
    pub max_age: Option<String>,
}

/// What happens to a uv cache of the daemon's between builds: the
/// `mode` of `[daemon.uv_cache]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UvCacheMode {
    /// The cache persists.
    #[default]
    Keep,
    /// Packages no kept release was built with are cleaned after
    /// releases are removed.
    Prune,
    /// Each build has a cache of its own.
    PerBuild,
}

impl UvCacheMode {
    /// The mode as it is written.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Prune => "prune",
            Self::PerBuild => "per-build",
        }
    }
}

/// The `[tools]` table of the daemon's file (section 8.4): uv, and how
/// interpreters are installed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    /// The uv to run, in place of the lookup order (`MURU_UV`, a uv
    /// beside muructl, uv on PATH). A relative path with a directory in
    /// it is taken from the file's directory; a name alone is looked up
    /// on PATH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv: Option<String>,
    /// The uv versions accepted, as a specifier such as `>=0.9`; the
    /// daemon reports what an older one cannot do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_version: Option<String>,
    /// A `uv.toml` passed to builds as their configuration file, for
    /// mirrors and TLS settings; the project's own `[tool.uv]` still
    /// applies. A relative path is taken from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_config: Option<String>,
    /// Whether a Python the node lacks is downloaded for a release that
    /// requests it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "automatic"))]
    pub python_downloads: Option<PythonDownloads>,
    /// Where managed interpreters go; a shared read-only directory for
    /// several daemons. A relative path is taken from the file's
    /// directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`python` in the state directory"))]
    pub python_install_dir: Option<String>,
    /// No network at all: nothing is downloaded, so a build installs only
    /// what the daemon's uv cache already holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub offline: Option<bool>,
    /// A local directory of wheels for the runtime library. A relative
    /// path is taken from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`MURU_WHEEL_DIR`, when set"))]
    pub wheel_dir: Option<String>,
}

/// Whether interpreters may be downloaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PythonDownloads {
    /// Download a Python a release requests and the node lacks.
    Automatic,
    /// Never download; a request the node cannot satisfy fails the release.
    Never,
}

/// The `[daemon.budget]` table (section 7.4): what the releases on the
/// node may hold between them. A limit left out is off, except that
/// memory and cpu default to the daemon's own cgroup's limits when it has
/// them (issue 384).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    /// Worker processes and managed server instances; off when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<u32>,
    /// Memory for the hosts, the workers, managed server instances and
    /// services, as a size such as 12GB. Omitted,
    /// it is the daemon's cgroup's memory.max less a headroom of 10% (at
    /// least 128MB), read at each decision, and off without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// CPU cores the workers use, as measured. Omitted, it is the quota of
    /// the daemon's cgroup's cpu.max, read at each decision, and off
    /// without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<f64>,
}

/// The `[secrets]` table of the daemon's file (section 10.8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Secrets {
    /// Stores by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub store: BTreeMap<String, SecretStore>,
    /// Where a secret an application names is found when neither its
    /// table nor a flag binds it: a store and a key template. Without
    /// it, every secret an application names needs a binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<SecretDefault>,
}

/// One `[secrets.store.NAME]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretStore {
    /// `file`, `env` or `exec`.
    #[serde(default)]
    pub kind: String,
    /// For a file store, the directory; the daemon's secrets directory
    /// under the store's name otherwise. A relative path is taken from
    /// the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`secrets/NAME` in the state directory"))]
    pub path: Option<String>,
    /// For an exec store, the command and arguments, with `${store:key}`
    /// where the key goes; `$$` is a `$`, and any other `$` is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// For an exec store, how long the command may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5s"))]
    pub timeout: Option<String>,
}

/// The `[timeouts]` table of a release or a `[tool.muru]` table (section
/// 7.6): the timeouts the host enforces on its workers, and the four the
/// edge enforces on a request the release serves (section 4.6), which
/// are otherwise the virtual host's or the daemon's `[limits]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Timeouts {
    /// How long a request may run in a worker before it is interrupted
    /// by raising `muru.RequestTimeout` in its thread, for example 30s;
    /// off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_timeout: Option<String>,
    /// How long a request may run in a worker before the worker is
    /// replaced, for example 60s; off when absent. Must exceed the soft
    /// timeout by at least 5s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_timeout: Option<String>,
    /// How long a worker being replaced is given to finish its other requests
    /// before it is told to stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub hard_drain_grace: Option<String>,
    /// How long a worker told to stop is given before it is killed, counted
    /// from when its WebSockets are closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5s"))]
    pub shutdown_timeout: Option<String>,
    /// How long a worker told to stop keeps its open WebSockets before it
    /// closes them with 1001.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0s"))]
    pub websocket_drain_grace: Option<String>,
    /// How long a worker has for its shutdown work (lifespan shutdown, the
    /// `on_exit` hook and `atexit` callbacks) after its requests have had
    /// `websocket_drain_grace` and `shutdown_timeout`, before it is killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2s"))]
    pub exit_grace: Option<String>,
    /// How long an ASGI worker's event loop may go without running before the
    /// worker is replaced as for the hard timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub loop_stall_timeout: Option<String>,
    /// How long a worker may go with no thread running Python, or with no
    /// report to its host, before it is replaced as for the hard timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "30s"))]
    pub gil_stall_timeout: Option<String>,
    /// How long a start may take, at least 1s: the host loading the
    /// application, and each worker from its fork to its first report to
    /// its host, after which the worker's stacks are logged and it is
    /// killed as a failed start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "120s"))]
    pub start_timeout: Option<String>,
    /// Time a request served here may wait for a worker, which the edge
    /// enforces (section 4.6); the virtual host's when absent, or else
    /// the daemon's `[limits]` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the host's, else `queue_timeout` in `[limits]`"))]
    pub queue_timeout: Option<String>,
    /// Time a request served here may take to produce its response head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the host's, else `request_deadline` in `[limits]`"))]
    pub request_deadline: Option<String>,
    /// Time a client may pause while sending a body to what is served
    /// here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the host's, else `body_idle_timeout` in `[limits]`"))]
    pub body_idle_timeout: Option<String>,
    /// Time a worker here may pause mid-response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the host's, else `response_idle_timeout` in `[limits]`"))]
    pub response_idle_timeout: Option<String>,
}

impl Timeouts {
    /// The timeouts of one request the table sets (section 4.6), which
    /// the edge enforces, apart from those the host does.
    pub fn request(&self) -> RequestTimeouts {
        RequestTimeouts {
            queue_timeout: self.queue_timeout.clone(),
            request_deadline: self.request_deadline.clone(),
            body_idle_timeout: self.body_idle_timeout.clone(),
            response_idle_timeout: self.response_idle_timeout.clone(),
        }
    }
}

/// Check and parse the limits a release, a worker group or a mount sets
/// on the requests it serves (section 4.6): its `max_body_size`, and the
/// request timeouts of its `timeouts` table.
pub fn check_served_limits(
    max_body_size: Option<&str>,
    timeouts: Option<&Timeouts>,
    websocket_max_message_size: Option<&str>,
) -> Result<RequestLimitSettings, String> {
    let request = timeouts.map(Timeouts::request);
    check_request_limits(max_body_size, request.as_ref(), websocket_max_message_size)
}

/// The `[logging.python]` table (section 11.4): what loggers without
/// handlers of their own do, set before the application is imported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PythonLogging {
    /// The root logger's level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "WARNING"))]
    pub level: Option<LogLevel>,
    /// The format of the platform handler: standard, json, or a logging
    /// format string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`standard`; `json` under `muructl serve --log-format json`"))]
    pub format: Option<String>,
    /// Whether warnings.warn goes through the py.warnings logger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub capture_warnings: Option<bool>,
    /// Levels for named loggers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub loggers: BTreeMap<String, LogLevel>,
    /// Warnings filters in the syntax of Python's -W option,
    /// `action:message:category:module:lineno`, applied in order with
    /// `warnings.filterwarnings` before the application is imported, so a
    /// later one takes precedence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl PythonLogging {
    /// This table with `over`, a more specific layer's, laid over it key
    /// by key (sections 3.3 and 11.4): a key `over` sets wins, `loggers`
    /// merge by name with `over`'s level winning, and `warnings` add up,
    /// `over`'s after this table's so that they take precedence.
    pub fn layered(&self, over: &PythonLogging) -> PythonLogging {
        let mut loggers = self.loggers.clone();
        loggers.extend(
            over.loggers
                .iter()
                .map(|(name, level)| (name.clone(), *level)),
        );

        PythonLogging {
            level: over.level.or(self.level),
            format: over.format.clone().or_else(|| self.format.clone()),
            capture_warnings: over.capture_warnings.or(self.capture_warnings),
            loggers,
            warnings: self
                .warnings
                .iter()
                .chain(&over.warnings)
                .cloned()
                .collect(),
        }
    }

    /// Check the table's warnings filters, naming the first that is not
    /// one.
    pub fn check(&self) -> Result<(), String> {
        for filter in &self.warnings {
            check_warnings_filter(filter)
                .map_err(|why| format!("warnings: {filter:?} is not a warnings filter: {why}"))?;
        }

        Ok(())
    }
}

/// The actions a warnings filter may take, as Python's -W option accepts
/// them, a unique prefix of one included.
const WARNING_ACTIONS: [&str; 7] = [
    "default", "always", "all", "ignore", "module", "once", "error",
];

/// Check a warnings filter in the syntax of Python's -W option:
/// `action:message:category:module:lineno`, every field after the action
/// optional. The category is checked to be a name, which the host imports
/// when it applies the filter.
pub fn check_warnings_filter(filter: &str) -> Result<(), String> {
    let fields: Vec<&str> = filter.split(':').map(str::trim).collect();

    if fields.len() > 5 {
        return Err("it has more than five fields".to_owned());
    }

    let action = fields[0];

    if !action.is_empty()
        && !WARNING_ACTIONS
            .iter()
            .any(|known| known.starts_with(action))
    {
        return Err(format!(
            "{action:?} is not an action: default, always, ignore, module, once or error"
        ));
    }

    if let Some(category) = fields.get(2).filter(|category| !category.is_empty()) {
        let named = category.split('.').all(|part| {
            part.chars()
                .next()
                .is_some_and(|first| first.is_alphabetic() || first == '_')
                && part.chars().all(|c| c.is_alphanumeric() || c == '_')
        });

        if !named {
            return Err(format!(
                "{category:?} is not the name of a warning category"
            ));
        }
    }

    if let Some(line) = fields.get(4).filter(|line| !line.is_empty())
        && line.parse::<u32>().is_err()
    {
        return Err(format!("{line:?} is not a line number"));
    }

    Ok(())
}

/// The `[logging]` table: how Python logging is set up in the workers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Logging {
    /// Python logging defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<PythonLogging>,
}

/// The `[dashboard]` table (section 10.7): where the daemon serves its
/// dashboard and JSON gateway, which show and never change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dashboard {
    /// The loopback address the dashboard is served on, such as
    /// 127.0.0.1:8090; not served when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
}

/// A named condition over Muru's own signals (section 9.10): when it fires
/// and when it resolves, evaluated by the daemon every second. Nothing
/// acts on a condition but what names it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    /// The expression that fires the condition, such as
    /// `error_rate{app='shop'} > 0.2`.
    pub when: String,
    /// How long `when` must hold at every evaluation before the condition
    /// fires, such as `1m`.
    #[serde(default, rename = "for", skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0s"))]
    pub for_: Option<String>,
    /// The expression that resolves it; without one, it resolves when
    /// `when` has not held for `clear_for`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_when: Option<String>,
    /// How long the condition must be clear at every evaluation before it
    /// resolves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0s"))]
    pub clear_for: Option<String>,
    /// The requests a share, error rate or latency needs in its window to
    /// be a figure; fewer leave the term unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 100))]
    pub min_requests: Option<u64>,
}

/// The `[overlay_webhook]` table (section 9.10): where the daemon takes
/// signed requests from monitoring and alerting systems to activate and
/// end the overlays that declare the external trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlayWebhook {
    /// The address served, such as 0.0.0.0:9466.
    pub listen: String,
    /// The key requests are signed with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// A file holding the key, in place of `secret`. A relative path
    /// is taken from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_file: Option<String>,
}

/// An `[[events.sink]]` entry (section 11.5): a webhook that receives
/// events as signed CloudEvents requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventSink {
    /// The sink's name.
    pub name: String,
    /// The kind of sink; only webhook for now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "webhook"))]
    pub kind: Option<SinkKind>,
    /// Where deliveries go, an http:// or https:// URL.
    pub url: String,
    /// The key deliveries are signed with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// A file holding the key, instead of `secret`. A relative path is
    /// taken from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_file: Option<String>,
    /// Event types delivered, as patterns such as `release.*`; every
    /// type when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// The least serious level delivered: events of it and of the more
    /// serious levels are, and every event without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<EventLevel>,
}

/// How serious an event is (section 11.5), the least serious first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EventLevel {
    /// Something happened as it should.
    Info,
    /// Something an operator may want to know of.
    Notice,
    /// Something may need attention.
    Warning,
    /// Something failed.
    Error,
}

impl EventLevel {
    /// The level's name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Notice => "notice",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// The kind of an event sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SinkKind {
    /// Signed HTTP deliveries.
    Webhook,
}

words!(SinkKind { Webhook => "webhook" });

/// The `[events]` table (section 11.5): how long the daemon keeps its
/// events, and the sinks they are pushed to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Events {
    /// How long events are kept, as a duration such as `7d` or `36h`.
    /// The daemon removes older ones once a minute, oldest first. The
    /// newest event is always kept, and events a webhook sink has yet
    /// to deliver are kept past this, up to `max_count`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "7d"))]
    pub keep: Option<String>,
    /// The most events kept, at least 1. Past it the oldest are removed
    /// as each new one is recorded, whatever their age and whether or
    /// not a sink has delivered them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 100_000))]
    pub max_count: Option<u64>,
    /// The sinks, each an `[[events.sink]]` entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sink: Vec<EventSink>,
}

/// The `[limits]` table (appendix C): sizes and durations as the
/// configuration writes them. Its `max_body_size`, `queue_timeout`,
/// `request_deadline`, `body_idle_timeout` and `response_idle_timeout`
/// are the node's caps on what an application may ask for a request
/// (section 4.6, ADR 0110): nothing served goes above them, and an
/// application that asks nothing has the built-in default (10MB, 5s,
/// 60s, 60s and 60s), lowered to the cap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// The largest request body an application may ask for, for example
    /// 100MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "100MB"))]
    pub max_body_size: Option<String>,
    /// The largest WebSocket message an application may ask for, for
    /// example 64MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "64MB"))]
    pub websocket_max_message_size: Option<String>,
    /// Largest request head, for example 64KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "64KB"))]
    pub max_header_bytes: Option<String>,
    /// Most headers in a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 100))]
    pub max_headers: Option<usize>,
    /// Time allowed for a complete request head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "30s"))]
    pub header_read_timeout: Option<String>,
    /// The longest an application may ask for a request to wait for a
    /// worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "30s"))]
    pub queue_timeout: Option<String>,
    /// The longest an application may ask for a request to take to
    /// produce its response head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10m"))]
    pub request_deadline: Option<String>,
    /// The longest an application may ask for a client to pause while
    /// sending a body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5m"))]
    pub body_idle_timeout: Option<String>,
    /// The longest an application may ask for a worker to pause
    /// mid-response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5m"))]
    pub response_idle_timeout: Option<String>,
    /// Open connections per listener (section 4.18).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 65536))]
    pub max_connections: Option<usize>,
    /// Open connections per client address; 0 disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 256))]
    pub max_connections_per_client: Option<usize>,
    /// Requests that may wait for a worker at once, every application's
    /// together (section 4.18): one more is answered 503. 0 for no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 2500))]
    pub max_queued_requests: Option<usize>,
    /// Idle time before a keep-alive connection is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "20s"))]
    pub keep_alive_timeout: Option<String>,
    /// The same for connections from trusted proxies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "75s"))]
    pub keep_alive_timeout_proxy: Option<String>,
    /// Requests served on one connection before it is closed; 0 for no
    /// limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_requests_per_connection: Option<u64>,
    /// HTTP/2 settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http2: Option<Http2Limits>,
    /// What stored uploads may hold at once across every application
    /// (section 4.11); no limit without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_quota: Option<String>,
}

/// The `[limits.http2]` table (section 4.18).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Http2Limits {
    /// Concurrent streams per connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 128))]
    pub max_concurrent_streams: Option<u32>,
}

/// The `[compression]` table (section 4.17): how the edge compresses
/// responses. Every key is optional. A virtual host and a route take the
/// same table, where a key left out is the level beneath's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Compression {
    /// Whether responses are compressed at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub enabled: Option<bool>,
    /// The encodings offered in preference order: br, zstd and gzip. An
    /// empty list is refused; `enabled = false` turns compression off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = ["br", "zstd", "gzip"]))]
    pub encodings: Option<Vec<String>>,
    /// The smallest body worth compressing, for example 1KB; at least 1
    /// byte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1KB"))]
    pub min_size: Option<String>,
    /// The content types compressed: exact types or a family as text/*.
    /// An empty list is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = ["text/*", "application/json", "application/javascript", "application/xml", "image/svg+xml"]))]
    pub types: Option<Vec<String>>,
    /// How hard to compress: fast, default or best.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "default"))]
    pub level: Option<String>,
}

/// A listener, one of the `[[listener]]` entries (appendix C), in the
/// daemon's own file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Listener {
    /// The address, as IP:PORT, or a Unix socket as `unix:/absolute/path`
    /// or `unix:NAME`. A bare name, 1 to 29 characters of a to z, 0 to 9,
    /// `.`, `_` and `-` not starting with a dot, is a socket in the
    /// directory `l` of the daemon's runtime directory. A Unix socket's
    /// peers are `unix` in `trusted` and `h2c`. Every listener has an
    /// address or a `tunnel`, and not both.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub address: String,
    /// In place of an address, a named Cloudflare Tunnel (section
    /// 13.18): the daemon runs the tunnel's agent and makes a Unix
    /// socket for its requests, which the agent's user alone connects
    /// to. Of the other keys a tunnel listener takes `limits` alone:
    /// what it trusts of its agent is fixed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<ListenerTunnel>,
    /// The user that owns a Unix socket, as a name or a number. Setting
    /// another user's needs a daemon running as root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the service user, or the daemon's own user when it is not root"))]
    pub owner: Option<String>,
    /// The group of a Unix socket, as a name or a number: the group a
    /// front proxy's user is in, to let it connect. A daemon that is not
    /// root can set a group it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the owner's group"))]
    pub group: Option<String>,
    /// The mode of a Unix socket, in octal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0660"))]
    pub mode: Option<String>,
    /// Whether TLS is terminated on it, with the certificates of the
    /// virtual hosts it serves, chosen by SNI. In place of `true`, a
    /// certificate of the listener's own, as `"certs:NAME"`, an entry
    /// of the daemon's certificate store, or a `{ certificate, key }`
    /// table of PEM files: TLS is on, and that certificate is served to
    /// a connection no host with a certificate of its own claims.
    #[serde(default, skip_serializing_if = "ListenerTls::is_off")]
    #[schemars(extend("default" = false))]
    pub tls: ListenerTls,
    /// Section 6.13: on a listener without TLS, the clients that may
    /// speak HTTP/2 in cleartext (h2c), as addresses, ranges, loopback,
    /// private or, for the peers of a Unix socket, unix; every client
    /// when omitted, none when empty. The others are served HTTP/1.1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "every client"))]
    pub h2c: Option<Vec<String>>,
    /// The listener's own limits on its connections and on reading a
    /// request's head (sections 4.6 and 4.18), each replacing the
    /// `[limits]` value for the connections it accepts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<ListenerLimits>,
    /// The listener's own trusted proxies and header types (section
    /// 4.7), in place of the whole `[proxy]` table for the connections
    /// it accepts. An empty table trusts nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Proxy>,
}

impl Listener {
    /// The listener's address as written, with the keys that go with its
    /// kind checked (section 4.2): `owner`, `group` and `mode` are a
    /// Unix socket's, and `tls` is not. A bare name is resolved, and the
    /// path's length checked, by whoever knows the runtime directory.
    pub fn written(&self) -> Result<listen::Written, String> {
        let address = &self.address;

        if address.is_empty() {
            return Err(
                "a listener has an address, as IP:PORT or unix: and a socket, or a tunnel table"
                    .to_owned(),
            );
        }

        let written = listen::Written::parse(address)
            .map_err(|error| format!("listener address {address:?} {error}"))?;

        if !written.is_unix() {
            let stated = [
                ("owner", &self.owner),
                ("group", &self.group),
                ("mode", &self.mode),
            ];

            if let Some((key, _)) = stated.iter().find(|(_, value)| value.is_some()) {
                return Err(format!(
                    "listener {address}: {key} is for a Unix socket listener, one whose address \
                     is unix: and a path, and this one is a TCP address"
                ));
            }

            return Ok(written);
        }

        if self.tls.on() {
            return Err(format!(
                "listener {address}: tls is not for a Unix socket listener, whose clients are \
                 on the same host: the front proxy that connects to it terminates TLS"
            ));
        }

        if let Some(mode) = &self.mode {
            listen::parse_mode(mode)
                .map_err(|error| format!("listener {address}: mode = {error}"))?;
        }

        Ok(written)
    }

    /// What the listener is called in a message about its keys: its
    /// address as written, or `tunnel` and its tunnel's name.
    pub fn label(&self) -> String {
        match &self.tunnel {
            Some(tunnel) => format!("tunnel {}", tunnel.name()),
            None => self.address.clone(),
        }
    }

    /// The tunnel of a tunnel listener, checked with the keys that go
    /// with one (section 13.18): it has no address, and none of the keys
    /// of a socket's file, of TLS, of cleartext HTTP/2 or of trusted
    /// proxies, since its socket, its one peer and what is trusted of
    /// that peer are Muru's. None for a listener with an address.
    pub fn tunneled(&self) -> Result<Option<&ListenerTunnel>, String> {
        let Some(tunnel) = &self.tunnel else {
            return Ok(None);
        };

        let label = self.label();

        if !self.address.is_empty() {
            return Err(format!(
                "listener {}: a listener has an address or a tunnel, and this one has both; \
                 a tunnel's requests arrive on a socket Muru makes for it",
                self.address
            ));
        }

        let stated = [
            ("owner", self.owner.is_some()),
            ("group", self.group.is_some()),
            ("mode", self.mode.is_some()),
            ("tls", self.tls.on()),
            ("h2c", self.h2c.is_some()),
            ("proxy", self.proxy.is_some()),
        ];

        if let Some((key, _)) = stated.iter().find(|(_, stated)| *stated) {
            return Err(format!(
                "listener {label}: {key} is not for a tunnel listener, whose socket and whose \
                 trust in its agent are Muru's; it takes limits alone"
            ));
        }

        tunnel
            .check()
            .map_err(|error| format!("listener {label}: {error}"))?;

        Ok(Some(tunnel))
    }

    /// The mode of a Unix socket listener's file: the one stated, which
    /// [`Listener::written`] has checked, else 0660.
    pub fn socket_mode(&self) -> u32 {
        self.mode
            .as_deref()
            .and_then(|mode| listen::parse_mode(mode).ok())
            .unwrap_or(listen::DEFAULT_MODE)
    }
}

/// A listener's `limits` table (sections 4.6 and 4.18): the keys of
/// `[limits]` that bound a connection and the reading of a request's
/// head, each replacing the node's for the connections the listener
/// accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListenerLimits {
    /// Largest request head, for example 64KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`max_header_bytes` in `[limits]`"))]
    pub max_header_bytes: Option<String>,
    /// Most headers in a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`max_headers` in `[limits]`"))]
    pub max_headers: Option<usize>,
    /// Time allowed for a complete request head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`header_read_timeout` in `[limits]`"))]
    pub header_read_timeout: Option<String>,
    /// Open connections on the listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`max_connections` in `[limits]`"))]
    pub max_connections: Option<usize>,
    /// Open connections per client address; 0 disables it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`max_connections_per_client` in `[limits]`"))]
    pub max_connections_per_client: Option<usize>,
    /// Idle time before a keep-alive connection is closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`keep_alive_timeout` in `[limits]`"))]
    pub keep_alive_timeout: Option<String>,
    /// The same for connections from trusted proxies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`keep_alive_timeout_proxy` in `[limits]`"))]
    pub keep_alive_timeout_proxy: Option<String>,
    /// Requests served on one connection before it is closed; 0 for no
    /// limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`max_requests_per_connection` in `[limits]`"))]
    pub max_requests_per_connection: Option<u64>,
    /// HTTP/2 settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http2: Option<Http2Limits>,
}

/// How forwarding headers are left after they have been applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ForwardedHeaders {
    /// The configured headers stay for the application, other forwarding
    /// headers are removed.
    Keep,
    /// Every forwarding header is removed; the application sees only the
    /// resolved values.
    Consume,
}

words!(ForwardedHeaders { Keep => "keep", Consume => "consume" });

/// The `[proxy]` table (section 4.7): which peers are trusted to speak
/// for the client, and through which headers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proxy {
    /// Addresses, CIDR ranges, or the words loopback, private and unix:
    /// unix is the peers of Unix socket listeners, which loopback does
    /// not cover. Nothing is trusted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted: Vec<String>,
    /// The header types applied from trusted peers: forwarded,
    /// x-forwarded-for, x-forwarded-proto, x-forwarded-host,
    /// x-forwarded-port, x-forwarded-prefix, x-real-ip, cf-connecting-ip
    /// and true-client-ip. The first four when omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(extend("default" = ["forwarded", "x-forwarded-for", "x-forwarded-proto", "x-forwarded-host"]))]
    pub headers: Vec<String>,
    /// Walk a chain of addresses from the right past trusted proxies to
    /// the first untrusted one, rather than take the rightmost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub recursive: Option<bool>,
    /// What becomes of the forwarding headers once applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub forwarded_headers: Option<ForwardedHeaders>,
}

/// The header types applied when `[proxy]` names none.
pub const DEFAULT_PROXY_HEADERS: [&str; 4] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
];

/// Every header type `[proxy]` accepts.
pub const PROXY_HEADERS: [&str; 9] = [
    "forwarded",
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-real-ip",
    "cf-connecting-ip",
    "true-client-ip",
];

/// A virtual host, the `[host.NAME]` table (section 4.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The names it answers to: exact names, or `*.example.com` for one
    /// label. Compared case-insensitively, without a port or trailing dot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// The listener addresses it answers on; every listener when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<String>,
    /// Its certificate, for TLS listeners: `"certs:NAME"`, the entry
    /// `NAME` of the daemon's certificate store, or a `{ certificate,
    /// key }` table of PEM files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<Certificate>,
    /// The name the host is known by, for `use_canonical_name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical: Option<String>,
    /// Redirect plain HTTP requests to HTTPS: `true` or `"temporary"`
    /// answers 307, `"permanent"` answers 308, which a client remembers.
    #[serde(default, skip_serializing_if = "HostRedirect::is_off")]
    #[schemars(extend("default" = false))]
    pub https_redirect: HostRedirect,
    /// Give the application the canonical name as SERVER_NAME rather than
    /// the name matched.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(extend("default" = false))]
    pub use_canonical_name: bool,
    /// Answer requests whose host matches no virtual host, which are
    /// otherwise refused with 421.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(extend("default" = false))]
    pub default: bool,
    /// Custom error pages (section 4.12), by status or status:reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_pages: BTreeMap<String, ErrorPage>,
    /// Replace the application's own error responses with error pages
    /// (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_override: Option<ErrorOverride>,
    /// The `[rate_limit.NAME]` tables applied to every request for the
    /// host (section 4.15), before a route's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rate_limits: Vec<String>,
    /// Redirect requests for the host's other names to the canonical
    /// name: `true` or `"temporary"` answers 307, `"permanent"` answers
    /// 308, which a client remembers.
    #[serde(default, skip_serializing_if = "HostRedirect::is_off")]
    #[schemars(extend("default" = false))]
    pub canonical_redirect: HostRedirect,
    /// The most an application reached through the host may have for a
    /// request (section 4.6): caps on what it asks, within the daemon's
    /// `[limits]`. An application's own `limits` and a route's are used
    /// in their place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<RequestCaps>,
    /// Which of the host's requests the access log writes: those that
    /// match one of these request filters, in place of the `[logs]`
    /// table's (section 11.2). An application's own replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`access_log` in `[logs]`"))]
    pub access_log: Option<FilterNames>,
    /// The requests the access log leaves out, by request filter, besides
    /// those the `[logs]` table leaves out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_log_exclude: Vec<String>,
    /// How the host's records are written: `json` or `combined`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`access_log_format` in `[logs]`"))]
    pub access_log_format: Option<String>,
    /// What the host's records keep of the query string: `keep`, `mask`
    /// or `drop`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`access_log_query` in `[logs]`"))]
    pub access_log_query: Option<String>,
    /// A file in the daemon's log directory that takes the host's
    /// records in place of `access.log`, for example `shop.log`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_log_file: Option<String>,
    /// How responses to the host's requests are compressed (section
    /// 4.17), each key replacing the daemon's `[compression]` value. A
    /// route's own replace them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// Headers removed from, and set on, the host's requests before
    /// anything is asked to serve them (section 4.7). A route's own are
    /// applied after them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<RequestHeaders>,
    /// Headers removed from, set on and added to every response to the
    /// host's requests (section 4.7). A route's own are applied after
    /// them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<ResponseHeaders>,
    /// What the host's maintenance mode lets through (section 4.12),
    /// while `muructl maintenance on --host` has it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<Maintenance>,
}

/// What a virtual host or a route does to the headers of a request
/// before anything is asked to serve it (section 4.7): the
/// `request_headers` table. The names are removed first, then the
/// headers set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestHeaders {
    /// Headers removed from the request, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
    /// Headers set on the request, by name, each replacing any the
    /// client sent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
}

/// What a virtual host or a route does to the headers of a response
/// (section 4.7): the `response_headers` table. The names are removed
/// first, then the headers set, then those added.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResponseHeaders {
    /// Headers removed from the response, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
    /// Headers set on the response, by name, each replacing any the
    /// response has.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
    /// Headers added to the response beside any it has, by name: a value,
    /// or a list of values for a header sent more than once.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub add: BTreeMap<String, HeaderValues>,
}

/// One value of a header, or several for a header sent more than once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum HeaderValues {
    /// One value.
    One(String),
    /// A value for each time the header is sent.
    Many(Vec<String>),
}

impl HeaderValues {
    /// The values, in order.
    pub fn values(&self) -> &[String] {
        match self {
            Self::One(value) => std::slice::from_ref(value),
            Self::Many(values) => values,
        }
    }
}

/// The headers a `request_headers` or `response_headers` table may not
/// name: those that describe one connection, the ones the edge reads the
/// message's framing and host from, and Muru's own.
const PROTECTED_HEADERS: [&str; 11] = [
    "connection",
    "content-length",
    "host",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Check a header name a table names: a token, and not one of the
/// protected headers.
fn check_header_name(key: &str, name: &str) -> Result<(), String> {
    let token = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));

    if !token {
        return Err(format!("{key}: {name:?} is not a header name"));
    }

    let lower = name.to_ascii_lowercase();

    if PROTECTED_HEADERS.contains(&lower.as_str()) || lower.starts_with("x-muru-") {
        return Err(format!(
            "{key}: {name} cannot be set or removed; the edge handles it"
        ));
    }

    Ok(())
}

/// Check a header value a table gives: printable ASCII, with no space at
/// either end.
fn check_header_value(key: &str, name: &str, value: &str) -> Result<(), String> {
    let printable = value
        .bytes()
        .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte));

    if !printable || value.trim() != value {
        return Err(format!(
            "{key}.{name}: {value:?} is not a header value: printable ASCII with no space at either end"
        ));
    }

    Ok(())
}

/// Check the names of one part of a header table, and that none is
/// given twice in different case.
fn check_header_names<'a>(
    key: &str,
    names: impl Iterator<Item = &'a String>,
) -> Result<(), String> {
    let mut seen: Vec<String> = Vec::new();

    for name in names {
        check_header_name(key, name)?;
        let lower = name.to_ascii_lowercase();

        if seen.contains(&lower) {
            return Err(format!("{key}: {name} is named twice"));
        }

        seen.push(lower);
    }

    Ok(())
}

/// Check a `request_headers` table (section 4.7). A header set has no
/// underscore in its name, since the edge passes none on.
pub fn check_request_headers(table: &RequestHeaders) -> Result<(), String> {
    check_header_names("request_headers.remove", table.remove.iter())?;
    check_header_names("request_headers.set", table.set.keys())?;

    for (name, value) in &table.set {
        if name.contains('_') {
            return Err(format!(
                "request_headers.set: {name} has an underscore; the edge passes no such header on"
            ));
        }

        check_header_value("request_headers.set", name, value)?;
    }

    Ok(())
}

/// Check a `response_headers` table (section 4.7).
pub fn check_response_headers(table: &ResponseHeaders) -> Result<(), String> {
    check_header_names("response_headers.remove", table.remove.iter())?;
    check_header_names("response_headers.set", table.set.keys())?;
    check_header_names("response_headers.add", table.add.keys())?;

    for (name, value) in &table.set {
        check_header_value("response_headers.set", name, value)?;
    }

    for (name, values) in &table.add {
        if values.values().is_empty() {
            return Err(format!("response_headers.add.{name} gives no value"));
        }

        for value in values.values() {
            check_header_value("response_headers.add", name, value)?;
        }
    }

    Ok(())
}

/// Check the header tables of a virtual host, a route or an overlay's
/// change to a route.
pub fn check_header_tables(
    request: Option<&RequestHeaders>,
    response: Option<&ResponseHeaders>,
) -> Result<(), String> {
    if let Some(table) = request {
        check_request_headers(table)?;
    }

    if let Some(table) = response {
        check_response_headers(table)?;
    }

    Ok(())
}

/// The timeouts of one request (section 4.6) that an application asks
/// for, in the `timeouts` table of a requests rule. Each is lowered to
/// the operator's cap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestTimeouts {
    /// Time a request may wait for a worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's, else 5s"))]
    pub queue_timeout: Option<String>,
    /// Time a request may take to produce its response head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's, else 60s"))]
    pub request_deadline: Option<String>,
    /// Time a client may pause while sending a body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's, else 60s"))]
    pub body_idle_timeout: Option<String>,
    /// Time a worker may pause mid-response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the release's, else 60s"))]
    pub response_idle_timeout: Option<String>,
}

/// The operator's caps on the limits an application may ask for a
/// request (section 4.6, ADR 0110): a `limits` table of a virtual host,
/// an application or a route, `[serve.limits]` in the serve file and
/// `[run.limits]` in muru.local.toml. A cap is the most an application
/// may have: it lowers what the application asks, or the built-in
/// default where it asks nothing, and never raises or supplies a value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestCaps {
    /// The largest request body, for example 100MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 100MB"))]
    pub max_body_size: Option<String>,
    /// The longest a request may wait for a worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 30s"))]
    pub queue_timeout: Option<String>,
    /// The longest a request may take to produce its response head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 10m"))]
    pub request_deadline: Option<String>,
    /// The longest a client may pause while sending a body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 5m"))]
    pub body_idle_timeout: Option<String>,
    /// The longest a worker may pause mid-response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 5m"))]
    pub response_idle_timeout: Option<String>,
    /// The largest WebSocket message a client may send, for example
    /// 64MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 64MB"))]
    pub websocket_max_message_size: Option<String>,
}

impl RequestCaps {
    /// Whether the table sets nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The keys set, each with its value as written, in the order of
    /// the table.
    pub fn entries(&self) -> Vec<(&'static str, &str)> {
        [
            ("max_body_size", &self.max_body_size),
            ("queue_timeout", &self.queue_timeout),
            ("request_deadline", &self.request_deadline),
            ("body_idle_timeout", &self.body_idle_timeout),
            ("response_idle_timeout", &self.response_idle_timeout),
            (
                "websocket_max_message_size",
                &self.websocket_max_message_size,
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.as_deref().map(|value| (key, value)))
        .collect()
    }
}

/// An application's `limits` table: the operator's caps on what it may
/// ask for a request (section 4.6), and how many of its requests may wait
/// for a worker (section 4.18).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppLimits {
    /// The largest request body, for example 100MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 100MB"))]
    pub max_body_size: Option<String>,
    /// The longest a request may wait for a worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 30s"))]
    pub queue_timeout: Option<String>,
    /// The longest a request may take to produce its response head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 10m"))]
    pub request_deadline: Option<String>,
    /// The longest a client may pause while sending a body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 5m"))]
    pub body_idle_timeout: Option<String>,
    /// The longest a worker may pause mid-response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 5m"))]
    pub response_idle_timeout: Option<String>,
    /// The largest WebSocket message a client may send, for example
    /// 64MB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the wider cap, else 64MB"))]
    pub websocket_max_message_size: Option<String>,
    /// How many of the application's requests may wait for a worker at
    /// once, those of all its worker groups together (section 4.18): one
    /// more is answered 503. 0 for no limit but the edge's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_queued_requests: Option<u64>,
}

impl AppLimits {
    /// The caps on what the application may ask for a request.
    pub fn caps(&self) -> RequestCaps {
        RequestCaps {
            max_body_size: self.max_body_size.clone(),
            queue_timeout: self.queue_timeout.clone(),
            request_deadline: self.request_deadline.clone(),
            body_idle_timeout: self.body_idle_timeout.clone(),
            response_idle_timeout: self.response_idle_timeout.clone(),
            websocket_max_message_size: self.websocket_max_message_size.clone(),
        }
    }
}

/// Check and parse a `limits` table of caps: a size of at least a byte
/// and durations of more than nothing.
pub fn check_request_caps(caps: Option<&RequestCaps>) -> Result<RequestLimitSettings, String> {
    let Some(caps) = caps else {
        return Ok(RequestLimitSettings::default());
    };

    check_request_limits(
        caps.max_body_size.as_deref(),
        Some(&RequestTimeouts {
            queue_timeout: caps.queue_timeout.clone(),
            request_deadline: caps.request_deadline.clone(),
            body_idle_timeout: caps.body_idle_timeout.clone(),
            response_idle_timeout: caps.response_idle_timeout.clone(),
        }),
        caps.websocket_max_message_size.as_deref(),
    )
    .map_err(|error| format!("limits: {}", error.trim_start_matches("timeouts.")))
}

/// The limits one level sets on a request (section 4.6), as numbers:
/// the body size in bytes and the timeouts. Each is none where the level
/// says nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestLimitSettings {
    /// The largest request body, in bytes.
    pub max_body_size: Option<u64>,
    /// Time a request may wait for a worker.
    pub queue_timeout: Option<Duration>,
    /// Time a request may take to produce its response head.
    pub request_deadline: Option<Duration>,
    /// Time a client may pause while sending a body.
    pub body_idle_timeout: Option<Duration>,
    /// Time a worker may pause mid-response.
    pub response_idle_timeout: Option<Duration>,
    /// The largest WebSocket message a client may send, in bytes.
    pub websocket_max_message_size: Option<u64>,
}

impl RequestLimitSettings {
    /// Whether the level sets nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The largest `websocket_max_message_size` there can be: what a
/// worker's HELLO can declare (section 5.2).
pub const MAX_WEBSOCKET_MESSAGE_SIZE: u64 = u32::MAX as u64;

/// Check and parse the limits a level sets on a request: `max_body_size`
/// and `websocket_max_message_size` of at least a byte, and timeouts of
/// more than nothing.
pub fn check_request_limits(
    max_body_size: Option<&str>,
    timeouts: Option<&RequestTimeouts>,
    websocket_max_message_size: Option<&str>,
) -> Result<RequestLimitSettings, String> {
    let mut settings = RequestLimitSettings::default();

    if let Some(size) = websocket_max_message_size {
        let bytes =
            parse_size(size).map_err(|error| format!("websocket_max_message_size: {error}"))?;

        if bytes == 0 {
            return Err(
                "websocket_max_message_size must be at least 1 byte; leave it out to say nothing"
                    .to_owned(),
            );
        }

        if bytes > MAX_WEBSOCKET_MESSAGE_SIZE {
            return Err(format!(
                "websocket_max_message_size must be less than 4GB, not {size}"
            ));
        }

        settings.websocket_max_message_size = Some(bytes);
    }

    if let Some(size) = max_body_size {
        let bytes = parse_size(size).map_err(|error| format!("max_body_size: {error}"))?;

        if bytes == 0 {
            return Err(
                "max_body_size must be at least 1 byte; leave it out to say nothing".to_owned(),
            );
        }

        settings.max_body_size = Some(bytes);
    }

    let Some(timeouts) = timeouts else {
        return Ok(settings);
    };

    for (key, value, field) in [
        (
            "queue_timeout",
            &timeouts.queue_timeout,
            &mut settings.queue_timeout,
        ),
        (
            "request_deadline",
            &timeouts.request_deadline,
            &mut settings.request_deadline,
        ),
        (
            "body_idle_timeout",
            &timeouts.body_idle_timeout,
            &mut settings.body_idle_timeout,
        ),
        (
            "response_idle_timeout",
            &timeouts.response_idle_timeout,
            &mut settings.response_idle_timeout,
        ),
    ] {
        let Some(text) = value else {
            continue;
        };

        let duration = parse_duration(text).map_err(|error| format!("timeouts.{key}: {error}"))?;

        if duration.is_zero() {
            return Err(format!(
                "timeouts.{key} must be more than 0; leave it out for the {key} of [limits]"
            ));
        }

        *field = Some(duration);
    }

    Ok(settings)
}

/// The prefix of a reference to an entry of the certificate store.
pub const CERTS_PREFIX: &str = "certs:";

/// The name of the certificate store's entry that is the development
/// certificate, which Muru issues itself.
pub const MANAGED_CERTIFICATE: &str = "localhost";

/// Whether `name` can name an entry of the certificate store: lowercase
/// letters, digits, hyphens and dots, starting with a letter or digit,
/// up to 63 characters, and not ending in `-key`, which is how an
/// entry's key file is named.
pub fn valid_certificate_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
        })
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.ends_with("-key")
}

/// A certificate to serve (section 4.3): an entry of the certificate
/// store, written `"certs:NAME"`, or a chain and a key as PEM files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Certificate {
    /// `"certs:NAME"`: the entry `NAME` of the certificate store, both
    /// files of it.
    Store(String),
    /// A `{ certificate, key }` table of PEM files.
    Files(HostTls),
}

impl Certificate {
    /// The store entry the certificate names, when it names one.
    pub fn entry(&self) -> Option<&str> {
        match self {
            Certificate::Store(reference) => reference.strip_prefix(CERTS_PREFIX),
            Certificate::Files(_) => None,
        }
    }

    /// Whether it names the development certificate.
    pub fn is_managed(&self) -> bool {
        self.entry() == Some(MANAGED_CERTIFICATE)
    }

    /// The certificate as its file gives it: the reference, or the
    /// chain's path.
    pub fn shown(&self) -> &str {
        match self {
            Certificate::Store(reference) => reference,
            Certificate::Files(files) => &files.certificate,
        }
    }

    /// Why the value is not a certificate, if it is not.
    pub fn check(&self) -> Result<(), String> {
        match self {
            Certificate::Files(_) => Ok(()),
            Certificate::Store(reference) => match reference.strip_prefix(CERTS_PREFIX) {
                Some(name) if valid_certificate_name(name) => Ok(()),
                Some(name) => Err(format!(
                    "{name:?} is not the name of a certificate: lowercase letters, digits, \
                     hyphens and dots, not ending in -key"
                )),
                None => Err(format!(
                    "tls = {reference:?} is not a certificate: \"certs:NAME\" names one in the \
                     certificate store, and a {{ certificate, key }} table names PEM files"
                )),
            },
        }
    }
}

/// A listener's `tls` (appendix C): whether TLS is terminated on it, or
/// a certificate of its own, which turns TLS on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ListenerTls {
    /// `true` or `false`.
    Flag(bool),
    /// A certificate served where no host's is.
    Certificate(Certificate),
}

impl Default for ListenerTls {
    fn default() -> Self {
        ListenerTls::Flag(false)
    }
}

impl ListenerTls {
    /// Whether TLS is terminated on the listener.
    pub fn on(&self) -> bool {
        !self.is_off()
    }

    /// Whether the listener is plain.
    pub fn is_off(&self) -> bool {
        matches!(self, ListenerTls::Flag(false))
    }

    /// The listener's own certificate, when it has one.
    pub fn certificate(&self) -> Option<&Certificate> {
        match self {
            ListenerTls::Flag(_) => None,
            ListenerTls::Certificate(certificate) => Some(certificate),
        }
    }
}

/// A certificate chain and private key, as PEM files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostTls {
    /// The certificate chain, leaf first. A relative path is taken from
    /// the file's directory.
    pub certificate: String,
    /// The private key. A relative path is taken from the file's
    /// directory.
    pub key: String,
}

/// A route, one of the `[[route]]` entries (section 4.5): a path prefix
/// of a virtual host to an application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// A name for the route, unique among routes, by which overlays
    /// change it (section 9.10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The virtual host.
    pub host: String,
    /// The path prefix, `/` for everything. The longest prefix wins. It is
    /// written as text, such as `/café`, and matched against the request's
    /// decoded path.
    #[serde(default = "root_path")]
    #[schemars(extend("default" = "/"))]
    pub path: String,
    /// The leading part of `path` that is where the application lives:
    /// `path` itself, or a leading part of it whole segments long, so
    /// `/sub` of `/sub/path` and never `/su` (section 4.5). An
    /// application's release gets it as SCRIPT_NAME, after a trusted
    /// X-Forwarded-Prefix and before a mount's path, and its mounts and
    /// worker groups are matched against the rest of the path. An
    /// upstream, a managed HTTP release or a detour is sent the rest of
    /// the path, with this part appended to X-Forwarded-Prefix. A static
    /// route takes it only with a fallback, which it applies to. Without
    /// it nothing is stripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_prefix: Option<String>,
    /// The client classes (section 4.14) the route takes; every request
    /// without it. Among routes with the same path, one naming the
    /// request's class comes first.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<ClientMatch>,
    /// The application whose serving release takes the requests; empty
    /// for a static or upstream route.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    /// The HTTP upstream (section 4.13) that takes the requests, instead
    /// of an application.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream: String,
    /// The directory served by the edge (section 4.9), instead of an
    /// application. A relative path is taken from the file's directory.
    #[serde(rename = "static", default, skip_serializing_if = "Option::is_none")]
    pub static_dir: Option<String>,
    /// The files tried, in order, when a directory is requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(extend("default" = ["index.html"]))]
    pub index: Vec<String>,
    /// What takes a request no file answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Fallback>,
    /// The cache headers files are sent with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheTable>,
    /// Whether a directory asked for without a trailing slash is redirected
    /// to the slash form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub redirect_slash: Option<bool>,
    /// `strict` (the default), which matches names as they are on disk,
    /// or `insensitive`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "strict"))]
    pub case: Option<String>,
    /// How requests are shared between the application's releases
    /// (section 9.4); without it every request goes to the serving
    /// release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<Traffic>,
    /// Reachable only through internal redirects (section 4.10): a client's
    /// request for the path is answered 404.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub internal: Option<bool>,
    /// Applications other than the route's own (or a static route's
    /// fallback) whose internal redirects may reach the route. A static
    /// route with no fallback needs it for any redirect to reach it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_redirects_from: Vec<String>,
    /// Custom error pages (section 4.12), by status or status:reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_pages: BTreeMap<String, ErrorPage>,
    /// Replace the application's own error responses with error pages
    /// (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_override: Option<ErrorOverride>,
    /// An authorization decision the edge asks an application for before
    /// it serves the route (section 4.16).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    /// Rewrite rules (section 4.23), one table or a list of them:
    /// requests the route takes whose path, as the client sent it,
    /// matches a rule's `from` are served as its `to`, any path of the
    /// route's host, or redirected there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<RouteRewrite>,
    /// The most the route's application may have for a request (section
    /// 4.6): caps on what it asks, in place of the application's and
    /// the host's `limits` and within the daemon's `[limits]`. A cap
    /// lowers what the application asks and never supplies a value. On
    /// a route with no application behind it, an upstream's or a static
    /// directory's, these are the values themselves, within the host's
    /// and the daemon's caps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<RequestCaps>,
    /// How the route's responses are compressed (section 4.17), each key
    /// replacing the host's, or else the daemon's `[compression]` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// Headers removed from, and set on, the route's requests before
    /// anything is asked to serve them (section 4.7), after the host's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<RequestHeaders>,
    /// Headers removed from, set on and added to every response to the
    /// route's requests (section 4.7), after the host's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<ResponseHeaders>,
    /// Section 4.11: `multipart` or `raw` makes the edge receive and store
    /// uploads before the application sees the request; off without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<String>,
    /// The largest uploaded file, for example 512MB; no limit without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_file_size: Option<String>,
    /// The most files in one request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 100))]
    pub max_files: Option<u32>,
    /// The digests computed while receiving: sha256 (the default),
    /// sha384, sha512 or sha1; an empty list for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = ["sha256"]))]
    pub hash: Option<Vec<String>>,
    /// Ask the application with the request's headers alone first, and read
    /// the body only when it answers 2xx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub precheck: Option<bool>,
    /// What the application's stored uploads may hold at once when a request
    /// on the route arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10GB"))]
    pub spool_quota: Option<String>,
    /// What becomes of a request body sent without a length, a chunked
    /// one (section 4.6), in place of what the application's rules say:
    /// `reject` answers 411, and `stream` passes it to the application
    /// as it arrives, with no `CONTENT_LENGTH`. For a route to an
    /// application, and not with `upload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "reject"))]
    pub chunked_body: Option<String>,
    /// What becomes of a request body with a `Content-Encoding` (section
    /// 4.6), in place of what the application's rules say: `reject`
    /// answers 415, `decode` has the edge decode gzip, zstd or br, and
    /// `pass` gives the application the body as the client sent it. For
    /// a route to an application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "reject"))]
    pub request_encoding: Option<String>,
    /// The `[rate_limit.NAME]` tables applied to the route's requests
    /// (section 4.15), after the host's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rate_limits: Vec<String>,
    /// Methods the route refuses (section 4.15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Methods>,
    /// The site mode passed to the application as muru.site_mode, for example
    /// read-only (section 4.15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl Route {
    /// The client classes the route is for, empty for every request.
    pub fn classes(&self) -> &[String] {
        self.matches
            .as_ref()
            .map_or(&[], |matches| matches.client_class.as_slice())
    }

    /// What identifies the route within its host: the path, followed by
    /// the classes it is for, so routes for different classes may share
    /// a path.
    pub fn key(&self) -> String {
        let mut classes = self.classes().to_vec();

        if classes.is_empty() {
            return self.path.clone();
        }

        classes.sort();
        classes.dedup();
        format!("{} client_class={}", self.path, classes.join(","))
    }

    /// Whether the route sends requests to `app`: as its own application,
    /// or as a static route's fallback (`fallback = { app = "APP" }`).
    pub fn serves_app(&self, app: &str) -> bool {
        let fallback = self
            .fallback
            .as_ref()
            .and_then(|fallback| fallback.app.as_deref());

        self.app == app || (self.static_dir.is_some() && fallback == Some(app))
    }
}

/// A route's method restrictions (section 4.15).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Methods {
    /// The methods refused, for example POST, PUT, PATCH and DELETE.
    #[serde(default)]
    pub deny: Vec<String>,
    /// `read_only` (the default) answers 503 read_only;
    /// `method_not_allowed` answers 405 with the methods left in Allow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "read_only"))]
    pub answer: Option<String>,
}

/// The part a route's `strip_prefix` takes off the front of its requests'
/// paths, as the edge strips it: the value without a trailing slash, and
/// empty for none or for `/`, which strips nothing.
pub fn stripped_part(strip_prefix: Option<&str>) -> &str {
    strip_prefix.map_or("", |prefix| prefix.trim_end_matches('/'))
}

/// Check a route's `strip_prefix` (section 4.5): a path that is the
/// route's own `path`, or a leading part of it on segment boundaries, so
/// it can never reach past the route's path into a segment that varies
/// from request to request. A trailing slash on either makes no
/// difference.
pub fn check_strip_prefix(route: &Route) -> Result<(), String> {
    let Some(prefix) = route.strip_prefix.as_deref() else {
        return Ok(());
    };

    if !prefix.starts_with('/') {
        return Err(format!("strip_prefix {prefix} must start with /"));
    }

    muru_common::paths::check_text(prefix).map_err(|error| format!("strip_prefix {error}"))?;

    let stripped = stripped_part(Some(prefix));
    let path = route.path.trim_end_matches('/');

    let leading = stripped.is_empty()
        || path == stripped
        || path
            .strip_prefix(stripped)
            .is_some_and(|rest| rest.starts_with('/'));

    if !leading || prefix.contains("//") {
        return Err(format!(
            "strip_prefix {prefix} is not a leading part of its path on segment boundaries"
        ));
    }

    Ok(())
}

/// Check a route's rate limit names, method restrictions and mode.
/// Whether the rate limits exist is for the daemon to check.
pub fn check_route_policies(route: &Route) -> Result<(), String> {
    for name in &route.rate_limits {
        check_policy_name("rate_limits", name)?;
    }

    check_client_match(route.matches.as_ref())?;
    check_header_tables(
        route.request_headers.as_ref(),
        route.response_headers.as_ref(),
    )?;

    for class in route
        .traffic
        .iter()
        .flat_map(|traffic| traffic.classes.keys())
    {
        check_policy_name("traffic.classes", class)?;
    }

    if let Some(methods) = &route.methods {
        if methods.deny.is_empty() {
            return Err("methods.deny names no method".to_owned());
        }

        for method in &methods.deny {
            if method.is_empty() || !method.bytes().all(|byte| byte.is_ascii_uppercase()) {
                return Err(format!(
                    "methods.deny: {method:?} is not a method such as POST"
                ));
            }
        }

        if let Some(answer) = &methods.answer
            && answer != "read_only"
            && answer != "method_not_allowed"
        {
            return Err(format!(
                "methods.answer must be read_only or method_not_allowed, not {answer:?}"
            ));
        }
    }

    if let Some(mode) = &route.mode
        && (mode.is_empty() || mode.len() > 64 || !mode.bytes().all(|byte| byte.is_ascii_graphic()))
    {
        return Err(format!(
            "mode: {mode:?} must be a short word such as read-only"
        ));
    }

    Ok(())
}

/// Check a route's or worker group's `match`: it names at least one
/// client class, each a valid name. `default` is the class of requests
/// no rule matches, and may be named.
pub fn check_client_match(matches: Option<&ClientMatch>) -> Result<(), String> {
    let Some(matches) = matches else {
        return Ok(());
    };

    if matches.client_class.is_empty() {
        return Err("match.client_class names no class".to_owned());
    }

    for class in &matches.client_class {
        check_policy_name("match.client_class", class)?;
    }

    Ok(())
}

/// A client class or rate limit name, a name as section 3.2 has it, as
/// `ai-crawler` or `crawlers`.
fn check_policy_name(key: &str, name: &str) -> Result<(), String> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(format!(
            "{key}: {name:?} is not a valid name: lowercase letters, digits and hyphens, up to 63 characters"
        ))
    }
}

/// A `[[client_class]]` rule (section 4.14). A request gets the class
/// when every input the rule names matches, each input matching when any
/// of its entries does; rules are tried in order and a request that
/// matches none is class `default`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClientClass {
    /// The class's name, as logs, metrics, rate limits and applications
    /// see it.
    pub name: String,
    /// User-Agent substrings, compared without regard to case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_agent: Vec<String>,
    /// Regular expressions matched against the User-Agent header.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_agent_regex: Vec<String>,
    /// A file of User-Agent substrings, one a line, relative to the
    /// configuration file's directory and read again when it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent_list: Option<String>,
    /// Client addresses and networks, such as 203.0.113.0/24, or the
    /// words loopback, private and unix: unix is the clients that are
    /// the peers of Unix socket listeners, which no address covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<String>,
    /// A file of addresses and networks, one a line, as for
    /// `user_agent_list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address_list: Option<String>,
    /// JA4 fingerprints of the client's TLS ClientHello, or their
    /// beginnings ending in `*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ja4: Vec<String>,
    /// A file of JA4 fingerprints, one a line, as for `user_agent_list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ja4_list: Option<String>,
    /// Request headers by name, each value matched by a regular
    /// expression: a CDN's verdict, say.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Cookies by name, each value matched by a regular expression.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cookies: BTreeMap<String, String>,
    /// `dns` confirms the client's address by reverse and forward lookup
    /// against `verify_domains`; until it is confirmed the rule does not
    /// match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// The domains a verified name must be, or end in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verify_domains: Vec<String>,
}

/// The class a request matching no rule gets.
pub const DEFAULT_CLIENT_CLASS: &str = "default";

/// An `[overlay.NAME]` table (section 9.10): changes to named routes and
/// to applications, applied over the base configuration while the
/// overlay is active, by its schedule or by hand.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Overlay {
    /// Changes to routes, by the route's `name`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, RouteOverlay>,
    /// Changes to applications, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub apps: BTreeMap<String, AppOverlay>,
    /// When the overlay is active on its own; by hand only without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<OverlayTrigger>,
    /// What must hold for the overlay to activate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preconditions: Option<Preconditions>,
    /// Which of two active overlays setting the same field wins: the
    /// higher. Overlays that would conflict must both set one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    /// Once its schedule or its condition activates it, it stays active,
    /// past the window or the condition resolving, until a person ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub latch: Option<bool>,
    /// For an overlay its condition activates: the least it stays active,
    /// however soon the condition resolves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5m"))]
    pub min_active: Option<String>,
    /// For an overlay its condition activates: how long after it ends its
    /// condition cannot activate it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10m"))]
    pub cooldown: Option<String>,
    /// For an overlay its condition activates: the most activations by
    /// its condition in an hour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 4))]
    pub max_per_hour: Option<u32>,
    /// Its schedule only raises overlay.would_activate events; it is
    /// activated by hand only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub advisory: Option<bool>,
    /// What to start ahead of its schedule's windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_up: Option<WarmUp>,
}

/// An overlay's warm-up: for `lead` before each window of its schedule,
/// `start_release` runs, so a switch to it lands on warm workers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WarmUp {
    /// How long before the window, such as 30m.
    pub lead: String,
    /// The release to start, as app@release, or as release when the
    /// overlay changes routes of one application only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_release: Option<String>,
}

/// What an overlay changes on a route.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteOverlay {
    /// The site mode (section 4.15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Methods refused, as the route's `methods.deny`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    /// How refused methods are answered, with the values a route's
    /// `methods.answer` takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "read_only"))]
    pub answer: Option<String>,
    /// The traffic policy: a pin sends every request to one release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<TrafficOverlay>,
    /// What serves the route instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<RouteTarget>,
    /// The rate limits, in place of the route's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limits: Option<Vec<String>>,
    /// Error pages (section 4.12), by status or status:reason, each in
    /// place of the route's page for the same key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_pages: Option<BTreeMap<String, ErrorPage>>,
    /// The headers removed from and set on the route's requests (section
    /// 4.7), in place of the route's `request_headers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<RequestHeaders>,
    /// The headers removed from, set on and added to the route's
    /// responses, in place of the route's `response_headers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<ResponseHeaders>,
    /// Routes for client classes (section 4.14) at the route's host and
    /// path, by class: each a copy of the route with these changes, or the
    /// route for that class already there with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_routes: Option<BTreeMap<String, RouteOverlay>>,
}

/// An overlay's traffic policy for a route.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrafficOverlay {
    /// Send every request to this release of the route's application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// Shares by release, in place of the route's split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<BTreeMap<String, u32>>,
}

/// What serves a route under an overlay: one of an application, a
/// static directory or an upstream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RouteTarget {
    /// An application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// A directory the edge serves (section 4.9). A relative path is
    /// taken from the file's directory.
    #[serde(rename = "static", default, skip_serializing_if = "Option::is_none")]
    pub static_dir: Option<String>,
    /// An HTTP upstream (section 4.13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
}

/// What an overlay changes on an application: its maintenance mode, and
/// its scheduled capacity (section 7.5), for its default worker group or
/// `group`.
/// Capacity does not conflict between overlays: the highest floor and
/// ceiling stand.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppOverlay {
    /// Maintenance mode (section 4.12) while the overlay is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<bool>,
    /// The site mode (section 4.15) on each of the application's routes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Methods refused on each of the application's routes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<String>>,
    /// How refused methods are answered, with the values a route's
    /// `methods.answer` takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "read_only"))]
    pub answer: Option<String>,
    /// The worker group the capacity applies to; the default group
    /// without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "default"))]
    pub group: Option<String>,
    /// The fewest workers, a floor over the group's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_workers: Option<u32>,
    /// The most workers, a ceiling over the group's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<u32>,
    /// At most this many workers, whatever the policy and the autoscaler
    /// choose (issue 712): the lowest across overlays applies, and it wins
    /// over a floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_workers: Option<u32>,
    /// `hold` keeps the group from scaling in; `normal` (the default)
    /// leaves it to the autoscaler's rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "normal"))]
    pub scale_in: Option<String>,
    /// Refuse deploys and rollouts of the application unless overridden
    /// (section 9.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub freeze_deploys: Option<bool>,
}

impl AppOverlay {
    /// Whether it sets any capacity.
    pub fn sets_capacity(&self) -> bool {
        self.sets_bounds() || self.cap_workers.is_some()
    }

    /// Whether it sets a floor, a ceiling or how scale-in behaves, the
    /// capacity a schedule has always set; a cap is apart.
    pub fn sets_bounds(&self) -> bool {
        self.min_workers.is_some() || self.max_workers.is_some() || self.scale_in.is_some()
    }
}

/// An `[[app.NAME.schedule]]` entry (section 7.5): capacity for a window,
/// shorthand for an overlay named `APP.NAME` that sets only the floor,
/// the ceiling, how scale-in behaves and a deploy freeze.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CapacitySchedule {
    /// The schedule's name, unique within the application.
    pub name: String,
    /// A one-off window's start, as for an overlay's schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// A one-off window's end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// A recurring window's start times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// A recurring window's length.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    /// The time zone of local times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the daemon's system time zone"))]
    pub timezone: Option<String>,
    /// The worker group; the default group without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "default"))]
    pub group: Option<String>,
    /// The fewest workers during the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_workers: Option<u32>,
    /// The most workers during the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workers: Option<u32>,
    /// At most this many workers during the window, whatever the policy
    /// and the autoscaler choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_workers: Option<u32>,
    /// How long before each window the floor applies, such as 30m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_up: Option<String>,
    /// `hold` keeps the group from scaling in during the window; `normal`,
    /// the default, leaves it to the autoscaler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "normal"))]
    pub scale_in: Option<String>,
    /// Refuse deploys and rollouts during the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub freeze_deploys: Option<bool>,
}

impl CapacitySchedule {
    /// The overlay the schedule stands for, on application `app`.
    pub fn overlay(&self, app: &str) -> Overlay {
        let change = AppOverlay {
            maintenance: None,
            group: self.group.clone(),
            min_workers: self.min_workers,
            max_workers: self.max_workers,
            cap_workers: self.cap_workers,
            scale_in: self.scale_in.clone(),
            freeze_deploys: self.freeze_deploys,
            ..AppOverlay::default()
        };
        let schedule = OverlaySchedule {
            start: self.start.clone(),
            end: self.end.clone(),
            cron: self.cron.clone(),
            duration: self.duration.clone(),
            timezone: self.timezone.clone(),
        };
        Overlay {
            apps: BTreeMap::from([(app.to_owned(), change)]),
            trigger: Some(OverlayTrigger {
                schedule: Some(schedule),
                ..OverlayTrigger::default()
            }),
            warm_up: self.warm_up.clone().map(|lead| WarmUp {
                lead,
                start_release: None,
            }),
            ..Overlay::default()
        }
    }

    /// The schedule an overlay named `APP.NAME` stands for, as (APP,
    /// schedule), when it is one.
    pub fn from_overlay(name: &str, overlay: &Overlay) -> Option<(String, Self)> {
        let (app, schedule_name) = name.split_once('.')?;
        let change = overlay.apps.get(app)?;
        let schedule = overlay.trigger.as_ref()?.schedule.as_ref()?;
        let found = Self {
            name: schedule_name.to_owned(),
            start: schedule.start.clone(),
            end: schedule.end.clone(),
            cron: schedule.cron.clone(),
            duration: schedule.duration.clone(),
            timezone: schedule.timezone.clone(),
            group: change.group.clone(),
            min_workers: change.min_workers,
            max_workers: change.max_workers,
            cap_workers: change.cap_workers,
            warm_up: overlay.warm_up.as_ref().map(|warm_up| warm_up.lead.clone()),
            scale_in: change.scale_in.clone(),
            freeze_deploys: change.freeze_deploys,
        };
        (found.overlay(app) == *overlay).then(|| (app.to_owned(), found))
    }
}

/// When an overlay is active on its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlayTrigger {
    /// A window in time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<OverlaySchedule>,
    /// Whether the signed webhook of the `[overlay_webhook]` table may
    /// activate and end it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub external: Option<bool>,
    /// A named condition: the overlay is active while it is firing, and
    /// ends once it has resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

/// A window in time: one-off, from `start` until `end` when it has one,
/// or recurring, from each time `cron` names for `duration`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlaySchedule {
    /// When it starts, as a local date and time such as
    /// 2026-11-02T09:00, or with an offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// When it ends; it stays active until ended or promoted without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// When each window starts, as a cron expression such as
    /// '0 2 * * *' (see [`cron::Cron`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// How long each recurring window lasts, such as 1h.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    /// The time zone local times are in, such as Australia/Sydney; the
    /// daemon's own zone without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the daemon's system time zone"))]
    pub timezone: Option<String>,
}

/// What must hold for an overlay to activate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Preconditions {
    /// A release that must be ready, as app@release, or as release when
    /// the overlay changes routes of one application only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_ready: Option<String>,
    /// A path the `release_ready` release must answer with 2xx or 3xx,
    /// asked through the edge, such as /healthz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<String>,
}

/// Check an overlay on its own: its name, the changes, the schedule and
/// the preconditions. Whether the routes, applications, releases and
/// limits it names exist is for the daemon to check.
pub fn check_overlay(name: &str, overlay: &Overlay) -> Result<(), String> {
    if overlay.routes.is_empty() && overlay.apps.is_empty() {
        return Err(format!(
            "overlay {name}: changes no route and no application"
        ));
    }

    for (route, change) in &overlay.routes {
        check_route_overlay(change, true)
            .map_err(|error| format!("overlay {name}: routes.{route}: {error}"))?;
    }

    let schedule = overlay
        .trigger
        .as_ref()
        .and_then(|trigger| trigger.schedule.as_ref());

    if let Some(schedule) = schedule {
        check_schedule(schedule).map_err(|error| format!("overlay {name}: schedule: {error}"))?;
    }

    if let Some(warm_up) = &overlay.warm_up {
        if schedule.is_none() {
            return Err(format!(
                "overlay {name}: warm_up needs a schedule to start ahead of"
            ));
        }

        parse_duration(&warm_up.lead)
            .map_err(|error| format!("overlay {name}: warm_up.lead: {error}"))?;
    }

    for (app, change) in &overlay.apps {
        check_app_overlay(change)
            .map_err(|error| format!("overlay {name}: apps.{app}: {error}"))?;
    }

    let condition = overlay
        .trigger
        .as_ref()
        .and_then(|trigger| trigger.condition.as_deref());

    if let Some(condition) = condition {
        if schedule.is_some() {
            return Err(format!(
                "overlay {name}: a condition and a schedule do not go together; an overlay has one trigger of its own besides external"
            ));
        }

        if !valid_name(condition) {
            return Err(format!(
                "overlay {name}: condition {condition:?} is not a condition's name"
            ));
        }
    }

    if overlay.latch.is_some() && schedule.is_none() && condition.is_none() {
        return Err(format!(
            "overlay {name}: latch applies to a schedule or a condition, and it has neither"
        ));
    }

    if overlay.advisory.is_some() && schedule.is_none() {
        return Err(format!(
            "overlay {name}: advisory applies to a schedule, and it has none; a condition's own events say when it would act"
        ));
    }

    for (key, value) in [
        ("min_active", &overlay.min_active),
        ("cooldown", &overlay.cooldown),
    ] {
        if let Some(text) = value {
            if condition.is_none() {
                return Err(format!(
                    "overlay {name}: {key} applies to an overlay a condition activates"
                ));
            }

            parse_duration(text).map_err(|error| format!("overlay {name}: {key}: {error}"))?;
        }
    }

    if overlay.max_per_hour.is_some() && condition.is_none() {
        return Err(format!(
            "overlay {name}: max_per_hour applies to an overlay a condition activates"
        ));
    }

    if overlay.max_per_hour == Some(0) {
        return Err(format!("overlay {name}: max_per_hour is at least 1"));
    }

    if let Some(preconditions) = &overlay.preconditions
        && let Some(probe) = &preconditions.probe
    {
        if preconditions.release_ready.is_none() {
            return Err(format!(
                "overlay {name}: preconditions.probe needs release_ready, the release it asks"
            ));
        }

        if !probe.starts_with('/') {
            return Err(format!(
                "overlay {name}: preconditions.probe is a path, such as /healthz"
            ));
        }
    }

    Ok(())
}

/// Check what an overlay sets on a route, and on the routes for client
/// classes in `client_routes` when `outer`.
fn check_route_overlay(change: &RouteOverlay, outer: bool) -> Result<(), String> {
    let methods = change.deny.as_ref().map(|deny| Methods {
        deny: deny.clone(),
        answer: change.answer.clone(),
    });
    let probe = Route {
        mode: change.mode.clone(),
        methods,
        rate_limits: change.rate_limits.clone().unwrap_or_default(),
        ..Route::default()
    };
    check_route_policies(&probe)?;

    if change.answer.is_some() && change.deny.is_none() {
        return Err("answer needs deny".to_owned());
    }

    if let Some(pages) = &change.error_pages {
        if pages.is_empty() {
            return Err("error_pages names no page".to_owned());
        }

        check_error_pages(pages, false)?;
    }

    check_header_tables(
        change.request_headers.as_ref(),
        change.response_headers.as_ref(),
    )?;

    if let Some(traffic) = &change.traffic
        && traffic.pin.is_some() == traffic.split.is_some()
    {
        return Err("traffic sets one of pin and split".to_owned());
    }

    if let Some(target) = &change.target {
        let named = usize::from(target.app.is_some())
            + usize::from(target.static_dir.is_some())
            + usize::from(target.upstream.is_some());

        if named != 1 {
            return Err("target names one of app, static and upstream".to_owned());
        }
    }

    let Some(routes) = &change.client_routes else {
        return Ok(());
    };

    if !outer {
        return Err("client_routes is set on a route, not on a client class's".to_owned());
    }

    if routes.is_empty() {
        return Err("client_routes names no class".to_owned());
    }

    for (class, route) in routes {
        check_policy_name("client_routes", class)?;

        if route == &RouteOverlay::default() {
            return Err(format!("client_routes.{class} sets nothing"));
        }

        check_route_overlay(route, false)
            .map_err(|error| format!("client_routes.{class}: {error}"))?;
    }

    Ok(())
}

/// Check what an overlay sets on an application: a floor of at least
/// one, no higher than the ceiling, a cap of at least one, not beside a
/// ceiling and not below the floor, and a known `scale_in`.
fn check_app_overlay(change: &AppOverlay) -> Result<(), String> {
    if change.maintenance.is_none()
        && !change.sets_capacity()
        && change.freeze_deploys.is_none()
        && change.mode.is_none()
        && change.deny.is_none()
    {
        return Err("sets nothing".to_owned());
    }

    // Section 4.15: the site mode and methods, as a route's.

    let probe = Route {
        mode: change.mode.clone(),
        methods: change.deny.as_ref().map(|deny| Methods {
            deny: deny.clone(),
            answer: change.answer.clone(),
        }),
        ..Route::default()
    };
    check_route_policies(&probe)?;

    if change.answer.is_some() && change.deny.is_none() {
        return Err("answer needs deny".to_owned());
    }

    if change.group.is_some() && !change.sets_capacity() {
        return Err("group names where capacity applies, and none is set".to_owned());
    }

    if change.min_workers == Some(0) {
        return Err("min_workers must be at least 1".to_owned());
    }

    if let (Some(min), Some(max)) = (change.min_workers, change.max_workers)
        && max < min
    {
        return Err(format!("max_workers {max} is below min_workers {min}"));
    }

    // Issue 712: a cap lowers the ceiling, where max_workers raises it.

    if change.cap_workers == Some(0) {
        return Err("cap_workers must be at least 1".to_owned());
    }

    if change.cap_workers.is_some() && change.max_workers.is_some() {
        return Err(
            "cap_workers and max_workers do not go together: max_workers raises the ceiling and cap_workers lowers it".to_owned(),
        );
    }

    if let (Some(min), Some(cap)) = (change.min_workers, change.cap_workers)
        && cap < min
    {
        return Err(format!("cap_workers {cap} is below min_workers {min}"));
    }

    if let Some(scale_in) = &change.scale_in
        && !matches!(scale_in.as_str(), "hold" | "normal")
    {
        return Err(format!("scale_in {scale_in:?} is not hold or normal"));
    }

    Ok(())
}

/// Check a schedule: a `start` with an optional `end`, or a `cron` with
/// a `duration`, in a time zone that exists.
pub fn check_schedule(schedule: &OverlaySchedule) -> Result<(), String> {
    let zone = schedule.timezone.as_deref();

    match (&schedule.start, &schedule.cron) {
        (Some(start), None) => {
            if schedule.duration.is_some() {
                return Err("duration goes with cron; a start has an end".to_owned());
            }

            let start = parse_moment(start, zone).map_err(|error| format!("start: {error}"))?;

            if let Some(end) = &schedule.end {
                let end = parse_moment(end, zone).map_err(|error| format!("end: {error}"))?;

                if end <= start {
                    return Err("end must be after its start".to_owned());
                }
            }
        }
        (None, Some(expression)) => {
            if schedule.end.is_some() {
                return Err("end goes with start; cron has a duration".to_owned());
            }

            let Some(duration) = &schedule.duration else {
                return Err("cron needs a duration, such as 1h".to_owned());
            };

            if parse_duration(duration).map_err(|error| format!("duration: {error}"))?
                < Duration::from_secs(60)
            {
                return Err("duration must be at least a minute".to_owned());
            }

            let cron = cron::Cron::parse(expression)?;
            let zone = time_zone(zone)?;

            if cron.next(jiff::Timestamp::now(), &zone).is_none() {
                return Err(format!("cron {expression:?} never occurs"));
            }
        }
        _ => return Err("give one of start and cron".to_owned()),
    }

    Ok(())
}

/// The window of a schedule that `now` falls in, else the next one, as
/// Unix milliseconds: from its start, until its end when it has one. None
/// when no window is to come, or for a schedule that does not parse.
pub fn schedule_window(schedule: &OverlaySchedule, now: i64) -> Option<(i64, Option<i64>)> {
    let zone = schedule.timezone.as_deref();

    if let Some(start) = &schedule.start {
        let start = parse_moment(start, zone).ok()?;

        let end = match &schedule.end {
            Some(end) => Some(parse_moment(end, zone).ok()?),
            None => None,
        };

        return Some((start, end));
    }

    let cron = cron::Cron::parse(schedule.cron.as_deref()?).ok()?;
    let length = parse_duration(schedule.duration.as_deref()?)
        .ok()?
        .as_millis() as i64;
    let zone = time_zone(zone).ok()?;
    let at = jiff::Timestamp::from_millisecond(now).ok()?;

    // The latest start covers now if any does, as each window is as long.

    if let Some(last) = cron.previous(at, &zone) {
        let start = last.as_millisecond();

        if now < start + length {
            return Some((start, Some(start + length)));
        }
    }

    let next = cron.next(at, &zone)?.as_millisecond();
    Some((next, Some(next + length)))
}

/// The first time a cron expression is due after `after_unix_ms`, read in
/// the time zone named, or the system's: Unix milliseconds, or none when
/// the expression or the zone does not read or no time is due.
pub fn cron_next(expression: &str, zone: Option<&str>, after_unix_ms: u64) -> Option<u64> {
    let cron = cron::Cron::parse(expression).ok()?;
    let zone = time_zone(zone).ok()?;
    let after = jiff::Timestamp::from_millisecond(after_unix_ms as i64).ok()?;
    let next = cron.next(after, &zone)?.as_millisecond();
    u64::try_from(next).ok()
}

/// A time zone by its IANA name, or the system's without one.
pub fn time_zone(name: Option<&str>) -> Result<jiff::tz::TimeZone, String> {
    match name {
        Some(name) => jiff::tz::TimeZone::get(name)
            .map_err(|_| format!("{name:?} is not a time zone such as Australia/Sydney")),
        None => Ok(jiff::tz::TimeZone::system()),
    }
}

/// A schedule as the reports show it.
pub fn describe_schedule(schedule: &OverlaySchedule) -> String {
    let when = match (&schedule.start, &schedule.cron) {
        (Some(start), _) => format!(
            "from {start}{}",
            schedule
                .end
                .as_ref()
                .map(|end| format!(" until {end}"))
                .unwrap_or_default()
        ),
        (None, Some(cron)) => format!(
            "cron '{cron}' for {}",
            schedule.duration.as_deref().unwrap_or_default()
        ),
        (None, None) => String::new(),
    };

    match &schedule.timezone {
        Some(zone) => format!("{when} {zone}"),
        None => when,
    }
}

/// A moment as Unix milliseconds: an RFC 3339 time with an offset, or a
/// local date and time (seconds optional) in `timezone`, the system's
/// zone without one. A local time that a daylight saving change skips or
/// repeats takes the later or earlier instant as Temporal's compatible
/// rule does.
pub fn parse_moment(text: &str, timezone: Option<&str>) -> Result<i64, String> {
    let text = text.trim();

    if let Ok(instant) = text.parse::<jiff::Timestamp>() {
        return Ok(instant.as_millisecond());
    }

    let zone = time_zone(timezone)?;

    let civil: jiff::civil::DateTime = text
        .parse()
        .map_err(|_| format!("{text:?} is not a date and time such as 2026-11-02T09:00"))?;
    let zoned = civil
        .to_zoned_datetime(zone)
        .map_err(|error| format!("{text:?}: {error}"))?;
    Ok(zoned.timestamp().as_millisecond())
}

/// Check a `[[client_class]]` rule: a name, at least one input, regular
/// expressions that compile and a verification with its domains. Whether
/// the list files can be read is for the daemon to check.
pub fn check_client_class(class: &ClientClass) -> Result<(), String> {
    check_policy_name("client_class", &class.name)?;

    if class.name == DEFAULT_CLIENT_CLASS {
        return Err("client_class: default is the class of requests no rule matches".to_owned());
    }

    let inputs = !class.user_agent.is_empty()
        || !class.user_agent_regex.is_empty()
        || class.user_agent_list.is_some()
        || !class.addresses.is_empty()
        || class.address_list.is_some()
        || !class.ja4.is_empty()
        || class.ja4_list.is_some()
        || !class.headers.is_empty()
        || !class.cookies.is_empty();

    if !inputs {
        return Err(format!(
            "client_class {}: names nothing to match",
            class.name
        ));
    }

    if let Some(fingerprint) = class
        .ja4
        .iter()
        .find(|fingerprint| fingerprint.is_empty() || fingerprint.contains(char::is_whitespace))
    {
        return Err(format!(
            "client_class {}: {fingerprint:?} is not a JA4 fingerprint",
            class.name
        ));
    }

    for pattern in class
        .user_agent_regex
        .iter()
        .chain(class.headers.values())
        .chain(class.cookies.values())
    {
        regex::Regex::new(pattern).map_err(|error| {
            format!(
                "client_class {}: {pattern:?} is not a regular expression: {error}",
                class.name
            )
        })?;
    }

    match class.verify.as_deref() {
        None if !class.verify_domains.is_empty() => {
            return Err(format!(
                "client_class {}: verify_domains needs verify = 'dns'",
                class.name
            ));
        }
        None => {}
        Some("dns") if class.verify_domains.is_empty() => {
            return Err(format!(
                "client_class {}: verify = 'dns' needs verify_domains",
                class.name
            ));
        }
        Some("dns") => {}
        Some(other) => {
            return Err(format!(
                "client_class {}: verify must be dns, not {other:?}",
                class.name
            ));
        }
    }

    Ok(())
}

/// A `[rate_limit.NAME]` table (section 4.15): a token bucket for each
/// key, which requests of the matching classes draw from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RateLimit {
    /// Which requests draw from the buckets; all of them without it.
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<ClientMatch>,
    /// What a bucket is kept for: `address` (the default),
    /// `client_class`, `header:NAME`, `cookie:NAME`, or a list of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "address"))]
    pub key: Option<RateLimitKey>,
    /// How fast a bucket fills, for example 2/s, 100/m or 1000/h.
    pub rate: String,
    /// How many requests a full bucket allows at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the rate's count"))]
    pub burst: Option<u32>,
    /// `reject` (the default) answers 429, `delay` holds the request up
    /// to `max_delay` first, `log` only counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "reject"))]
    pub action: Option<String>,
    /// The longest a request is held under `delay`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1s"))]
    pub max_delay: Option<String>,
    /// The leading bits of an IPv4 address that make the key (32).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 32))]
    pub ipv4_prefix: Option<u8>,
    /// The leading bits of an IPv6 address that make the key (64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 64))]
    pub ipv6_prefix: Option<u8>,
    /// Send the RateLimit-Policy and RateLimit fields with a 429.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub headers: Option<bool>,
}

/// The requests a rate limit or route applies to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClientMatch {
    /// Client classes (section 4.14).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_class: Vec<String>,
}

/// The requests a worker group takes for its paths (ADR 0033): every
/// list given must name the request's class, host or method.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupMatch {
    /// Client classes (section 4.14).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_class: Vec<String>,
    /// Hosts: a virtual host's name or a name it answers to, or under
    /// `muructl run` the name the request carries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host: Vec<String>,
    /// Methods, compared in upper case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method: Vec<String>,
}

/// One key part or several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RateLimitKey {
    /// A single part.
    One(String),
    /// Parts combined.
    Many(Vec<String>),
}

/// A rate limit with its defaults in place, as `check_rate_limit`
/// resolves it.
#[derive(Debug, Clone, PartialEq)]
pub struct RateLimitSettings {
    /// The classes it applies to; every class when empty.
    pub classes: Vec<String>,
    /// The key's parts.
    pub key: Vec<String>,
    /// Tokens added each second.
    pub per_second: f64,
    /// The bucket's size.
    pub burst: u32,
    /// reject, delay or log.
    pub action: String,
    /// The longest hold under delay.
    pub max_delay: std::time::Duration,
    /// The address prefixes.
    pub ipv4_prefix: u8,
    /// The address prefixes.
    pub ipv6_prefix: u8,
    /// Whether a 429 carries the RateLimit fields.
    pub headers: bool,
}

/// Parse a rate such as 2/s, 100/m or 1000/h into the count and the
/// period's seconds.
pub fn parse_rate(text: &str) -> Result<(u32, u64), String> {
    let (count, period) = text
        .split_once('/')
        .ok_or_else(|| format!("{text:?} is not a rate such as 2/s, 100/m or 1000/h"))?;
    let count: u32 = count
        .trim()
        .parse()
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(|| format!("{text:?} is not a rate such as 2/s, 100/m or 1000/h"))?;

    let seconds = match period.trim() {
        "s" | "second" => 1,
        "m" | "minute" => 60,
        "h" | "hour" => 3600,
        _ => {
            return Err(format!(
                "{text:?} is not a rate such as 2/s, 100/m or 1000/h"
            ));
        }
    };

    Ok((count, seconds))
}

/// Check a `[rate_limit.NAME]` table and resolve it with its defaults.
pub fn check_rate_limit(name: &str, limit: &RateLimit) -> Result<RateLimitSettings, String> {
    check_policy_name("rate_limit", name)?;
    let (count, seconds) =
        parse_rate(&limit.rate).map_err(|error| format!("rate_limit {name}: rate: {error}"))?;

    let key = match &limit.key {
        None => vec!["address".to_owned()],
        Some(RateLimitKey::One(part)) => vec![part.clone()],
        Some(RateLimitKey::Many(parts)) => parts.clone(),
    };

    if key.is_empty() {
        return Err(format!("rate_limit {name}: key names no part"));
    }

    for part in &key {
        let valid = matches!(part.as_str(), "address" | "client_class")
            || part
                .strip_prefix("header:")
                .or_else(|| part.strip_prefix("cookie:"))
                .is_some_and(|rest| !rest.is_empty());

        if !valid {
            return Err(format!(
                "rate_limit {name}: key {part:?} must be address, client_class, header:NAME or cookie:NAME"
            ));
        }
    }

    let action = limit.action.clone().unwrap_or_else(|| "reject".to_owned());

    if !matches!(action.as_str(), "reject" | "delay" | "log") {
        return Err(format!(
            "rate_limit {name}: action must be reject, delay or log, not {action:?}"
        ));
    }

    let max_delay = match &limit.max_delay {
        Some(_) if action != "delay" => {
            return Err(format!(
                "rate_limit {name}: max_delay needs action = 'delay'"
            ));
        }
        Some(text) => parse_duration(text)
            .map_err(|error| format!("rate_limit {name}: max_delay: {error}"))?,
        None => std::time::Duration::from_secs(1),
    };

    let ipv4_prefix = limit.ipv4_prefix.unwrap_or(32);
    let ipv6_prefix = limit.ipv6_prefix.unwrap_or(64);

    if ipv4_prefix == 0 || ipv4_prefix > 32 || ipv6_prefix == 0 || ipv6_prefix > 128 {
        return Err(format!(
            "rate_limit {name}: ipv4_prefix is 1 to 32 and ipv6_prefix 1 to 128"
        ));
    }

    let classes = limit
        .matches
        .as_ref()
        .map(|matches| matches.client_class.clone())
        .unwrap_or_default();

    for class in &classes {
        check_policy_name("match.client_class", class)?;
    }

    Ok(RateLimitSettings {
        classes,
        key,
        per_second: f64::from(count) / seconds as f64,
        burst: limit.burst.unwrap_or(count).max(1),
        action,
        max_delay,
        ipv4_prefix,
        ipv6_prefix,
        headers: limit.headers.unwrap_or(false),
    })
}

/// The upload settings of a route with their defaults in place (section
/// 4.11), as `check_upload` resolves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadSettings {
    /// `multipart` or `raw`.
    pub mode: String,
    /// Bytes per file; no limit when none.
    pub max_file_size: Option<u64>,
    /// Files per request.
    pub max_files: u32,
    /// Digest algorithms, in the order given.
    pub hash: Vec<String>,
    /// Ask the application first.
    pub precheck: bool,
    /// Bytes the application's stored uploads may hold at once.
    pub spool_quota: u64,
}

/// The digest algorithms an upload route may ask for.
pub const UPLOAD_HASHES: [&str; 4] = ["sha256", "sha384", "sha512", "sha1"];

/// Files per upload request unless the route says otherwise.
pub const DEFAULT_MAX_FILES: u32 = 100;

/// What an application's stored uploads may hold unless the route says
/// otherwise.
pub const DEFAULT_SPOOL_QUOTA: u64 = 10 * 1024 * 1024 * 1024;

/// Check a route's body limit and upload keys, and resolve the upload
/// settings with their defaults: none when the route takes no uploads.
/// The upload keys other than `upload` need it, and `max_files` stays
/// within what one request can pass to a worker.
pub fn check_upload(route: &Route) -> Result<Option<UploadSettings>, String> {
    check_request_caps(route.limits.as_ref())?;

    let Some(mode) = &route.upload else {
        let stray = [
            ("max_file_size", route.max_file_size.is_some()),
            ("max_files", route.max_files.is_some()),
            ("hash", route.hash.is_some()),
            ("precheck", route.precheck.is_some()),
            ("spool_quota", route.spool_quota.is_some()),
        ];

        return match stray.iter().find(|(_, set)| *set) {
            Some((key, _)) => Err(format!("{key} needs upload = 'multipart' or 'raw'")),
            None => Ok(None),
        };
    };

    if mode != "multipart" && mode != "raw" {
        return Err(format!("upload must be multipart or raw, not {mode:?}"));
    }

    let max_file_size = route
        .max_file_size
        .as_deref()
        .map(parse_size)
        .transpose()
        .map_err(|error| format!("max_file_size: {error}"))?;
    let max_files = route.max_files.unwrap_or(DEFAULT_MAX_FILES);

    if max_files == 0 || max_files > MAX_UPLOAD_FILES {
        return Err(format!(
            "max_files must be from 1 to {MAX_UPLOAD_FILES}, not {max_files}"
        ));
    }

    let hash = route
        .hash
        .clone()
        .unwrap_or_else(|| vec!["sha256".to_owned()]);

    for name in &hash {
        if !UPLOAD_HASHES.contains(&name.as_str()) {
            return Err(format!(
                "hash: {name:?} is not one of {}",
                UPLOAD_HASHES.join(", ")
            ));
        }
    }

    let spool_quota = match &route.spool_quota {
        Some(size) => parse_size(size).map_err(|error| format!("spool_quota: {error}"))?,
        None => DEFAULT_SPOOL_QUOTA,
    };

    Ok(Some(UploadSettings {
        mode: mode.clone(),
        max_file_size,
        max_files,
        hash,
        precheck: route.precheck.unwrap_or(false),
        spool_quota,
    }))
}

/// The most files one request may carry to a worker.
pub const MAX_UPLOAD_FILES: u32 = 500;

/// What `chunked_body` may be (section 4.6): what becomes of a request
/// body sent without a length.
pub const CHUNKED_BODY: [&str; 2] = ["reject", "stream"];

/// Check a rule's or a route's `chunked_body`: one of `reject` and
/// `stream`, and not beside `upload`, which receives a body without a
/// length into the spool whatever this says.
pub fn check_chunked_body(value: Option<&str>, upload: bool) -> Result<(), String> {
    let Some(value) = value else {
        return Ok(());
    };

    if !CHUNKED_BODY.contains(&value) {
        return Err(format!(
            "chunked_body must be reject or stream, not {value:?}"
        ));
    }

    if upload {
        return Err(
            "chunked_body goes with no upload: an upload takes a body without a length as it is"
                .to_owned(),
        );
    }

    Ok(())
}

/// What `request_encoding` may be (section 4.6): what becomes of a
/// request body with a content coding.
pub const REQUEST_ENCODING: [&str; 3] = ["reject", "decode", "pass"];

/// The content codings the edge decodes for `request_encoding =
/// 'decode'`, as it names them to a client it refuses.
pub const DECODED_ENCODINGS: [&str; 3] = ["gzip", "zstd", "br"];

/// Check a rule's or a route's `request_encoding`: one of `reject`,
/// `decode` and `pass`.
pub fn check_request_encoding(value: Option<&str>) -> Result<(), String> {
    match value {
        Some(value) if !REQUEST_ENCODING.contains(&value) => Err(format!(
            "request_encoding must be reject, decode or pass, not {value:?}"
        )),
        _ => Ok(()),
    }
}

/// A route's authentication sub-request (section 4.16): the edge sends a
/// bodiless GET to an application path and serves the route only when
/// that answers 2xx.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// The application that decides; empty when an upstream does.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    /// The HTTP upstream (section 4.13) that decides, instead of an
    /// application.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upstream: String,
    /// The path asked, usually of an internal mount or route.
    pub path: String,
    /// How long the handler has, queueing included, for example 2s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2s"))]
    pub timeout: Option<String>,
    /// Response headers of an allowing answer added to the request as
    /// trusted headers; a client's own copies are always removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copy_headers: Vec<String>,
    /// Remember allowing decisions for a while (off without it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<AuthCache>,
}

/// How long and by what an allowing decision is remembered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthCache {
    /// How long a decision stands, for example 30s.
    pub ttl: String,
    /// What a decision is keyed by: `cookie:NAME` and `header:NAME`
    /// entries. A request with none of them present is never served
    /// from the cache.
    pub key: Vec<String>,
}

/// A route's traffic policy (section 9.4): the share of requests each
/// release takes, the key requests are bucketed by, and stickiness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Traffic {
    /// Percent of requests to each release, by id; the application's
    /// serving release takes the rest. A release at 0 is reached only by
    /// preview or by a sticky cookie.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub split: BTreeMap<String, u32>,
    /// What a request is bucketed by: `cookie` (the default, an anonymous
    /// id cookie the edge issues), `header:NAME`, `cookie:NAME`, or
    /// `client` (the client address). A missing header or cookie falls
    /// back to the client address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cookie"))]
    pub hash_key: Option<String>,
    /// Mixed into the hash, so two routes split the same users differently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the route's host and path"))]
    pub salt: Option<String>,
    /// Whether a client keeps the release it first got, through a cookie.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub sticky: Option<bool>,
    /// How long sticky clients keep a release that is leaving the route
    /// alive, for example 10m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10m"))]
    pub sticky_grace: Option<String>,
    /// The release, by id, or `upstream:NAME`, that takes every request
    /// of a client class (section 4.14), ahead of stickiness and the
    /// split.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub classes: BTreeMap<String, String>,
}

/// A static route's fallback (section 4.9): an application, or a file
/// within the directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    /// The application that takes requests no file answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The HTTP upstream (section 4.13) that takes them instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// The file served for paths with no file of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// A directory of an application's own files, an entry of the
/// `[[tool.muru.static]]` or `[[app.NAME.release.ID.static]]` array
/// (section 4.9): a path prefix the edge serves from a directory under
/// the release's source, with the application taking what no file
/// answers. Served by `muructl run` and the daemon alike, from the
/// release the request was routed to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StaticDir {
    /// The path prefix, such as `/static/`; the longest wins, on segment
    /// boundaries, and `/` is not allowed, since every path would then
    /// be looked up as a file first.
    pub path: String,
    /// The directory: `source:` for the release's source directory,
    /// `static:` for the release's built static files or `media:` for
    /// the application's media part, each with an optional directory
    /// inside it after the colon; or a path, absolute, or relative to the
    /// source directory as `source:` is.
    pub dir: String,
    /// The files tried, in order, when a directory is requested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(extend("default" = ["index.html"]))]
    pub index: Vec<String>,
    /// The file served for paths with no file of their own, for a
    /// single-page application under the prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    /// The cache headers files are sent with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheTable>,
    /// Whether a directory asked for without a trailing slash is redirected
    /// to the slash form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub redirect_slash: Option<bool>,
    /// `strict` (the default), which matches names as they are on disk,
    /// or `insensitive`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "strict"))]
    pub case: Option<String>,
}

/// One instrumentation module of a release (section 6.15): a tool such
/// as an import timer or an APM agent, imported before the application
/// and set up apart from it, with settings that only it is given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Instrumentation {
    /// The module, as a dotted Python module name.
    pub module: String,
    /// The settings its `configure` function is given, as a table of any
    /// values.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, serde_json::Value>,
}

/// Whether `name` is a dotted Python module name.
fn dotted(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|part| {
            let mut chars = part.chars();

            chars
                .next()
                .is_some_and(|first| first.is_alphabetic() || first == '_')
                && chars.all(|rest| rest.is_alphanumeric() || rest == '_')
        })
}

/// Check a release's `preload_modules` (section 6.1): every module a
/// dotted Python name, and none named twice.
pub fn check_preload_modules(modules: &[String]) -> Result<(), String> {
    for (index, module) in modules.iter().enumerate() {
        if !dotted(module) {
            return Err(format!(
                "preload_modules: {module:?} is not a dotted Python module name"
            ));
        }

        if modules[..index].contains(module) {
            return Err(format!("preload_modules: {module} is listed twice"));
        }
    }

    Ok(())
}

/// Check a release's instrumentation list (section 6.15): every module a
/// dotted Python name, and none named twice.
pub fn check_instrumentation(entries: &[Instrumentation]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::new();

    for entry in entries {
        if !dotted(&entry.module) {
            return Err(format!(
                "instrumentation module {:?} is not a dotted Python module name",
                entry.module
            ));
        }

        if seen.contains(&entry.module.as_str()) {
            return Err(format!(
                "instrumentation module {} is listed twice",
                entry.module
            ));
        }

        seen.push(&entry.module);
    }

    Ok(())
}

/// The module that sets tracing up (section 11.6), put at the head of a
/// release's instrumentation list when tracing is on.
pub const TRACING_MODULE: &str = "muru._tracing";

/// Whether and how a release is traced with wrapture (section 11.6):
/// `tracing = true`, or a `[tracing]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum Tracing {
    /// `true` to trace with the configuration wrapture finds itself:
    /// `WRAPTURE_CONFIG`, else `wrapture.toml`, else a `[tool.wrapture]`
    /// table in `pyproject.toml`, in the project's directory.
    Enabled(bool),
    /// Tracing on, with its settings.
    Settings(TracingSettings),
}

/// Tracing turned on with its settings, in place of `tracing = true`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TracingSettings {
    /// The wrapture configuration: a `wrapture.toml`, or a
    /// `pyproject.toml` with a `[tool.wrapture]` table, relative to the
    /// project's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "found by wrapture"))]
    pub config: Option<String>,
}

impl Tracing {
    /// Whether tracing is on.
    pub fn enabled(&self) -> bool {
        !matches!(self, Tracing::Enabled(false))
    }
}

impl<'de> Deserialize<'de> for Tracing {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Tracing;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("true, false or a table")
            }

            fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Tracing, E> {
                Ok(Tracing::Enabled(value))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Tracing, A::Error> {
                let settings = TracingSettings::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;

                Ok(Tracing::Settings(settings))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// The instrumentation entry that sets tracing up (section 11.6), or
/// None when tracing is off. Its settings carry the configuration file
/// and which entry points are wrapped in the request middleware: the
/// entrypoint when `entrypoint_middleware` says so, and each mount whose
/// `tracing_middleware` does. With tracing off the middleware keys are
/// unused, so a project can say which entry points to wrap and leave
/// tracing to a developer's muru.local.toml. The module listed by hand
/// is refused.
pub fn tracing_instrumentation(
    tracing: Option<&Tracing>,
    entrypoint_middleware: Option<bool>,
    mounts: &BTreeMap<String, Mount>,
    listed: &[Instrumentation],
) -> Result<Option<Instrumentation>, String> {
    if listed.iter().any(|entry| entry.module == TRACING_MODULE) {
        return Err(format!(
            "instrumentation module {TRACING_MODULE} is set up by the tracing key, not listed"
        ));
    }

    let wrapped_mounts: Vec<&String> = mounts
        .iter()
        .filter(|(_, mount)| mount.tracing_middleware == Some(true))
        .map(|(name, _)| name)
        .collect();
    let wrapped_entrypoint = entrypoint_middleware == Some(true);

    let Some(tracing) = tracing.filter(|tracing| tracing.enabled()) else {
        return Ok(None);
    };

    let mut settings = BTreeMap::new();

    if let Tracing::Settings(TracingSettings {
        config: Some(config),
    }) = tracing
    {
        settings.insert("config".to_owned(), serde_json::json!(config));
    }

    settings.insert(
        "middleware".to_owned(),
        serde_json::json!({
            "entrypoint": wrapped_entrypoint,
            "mounts": wrapped_mounts,
        }),
    );

    Ok(Some(Instrumentation {
        module: TRACING_MODULE.to_owned(),
        settings,
    }))
}

/// The module that defers imports with unwrapt and records the import
/// report (sections 6.17 and 6.18), put at the head of a release's
/// instrumentation list, ahead of tracing's, when `lazy_imports` or
/// `import_report` is on.
pub const LAZY_IMPORTS_MODULE: &str = "muru._lazy_imports";

/// The instrumentation entry that defers imports and records the import
/// report (sections 6.17 and 6.18), or None when both keys are off. The
/// module listed by hand is refused.
pub fn lazy_imports_instrumentation(
    lazy_imports: Option<bool>,
    import_report: Option<bool>,
    workers: usize,
    listed: &[Instrumentation],
) -> Result<Option<Instrumentation>, String> {
    if listed
        .iter()
        .any(|entry| entry.module == LAZY_IMPORTS_MODULE)
    {
        return Err(format!(
            "instrumentation module {LAZY_IMPORTS_MODULE} is set up by the lazy_imports and import_report keys, not listed"
        ));
    }

    Ok(lazy_imports_entry(
        lazy_imports == Some(true),
        import_report == Some(true),
        workers,
        "",
    ))
}

/// The instrumentation entry of the module that defers imports and
/// records the import report (sections 6.17 and 6.18), or None when it
/// does neither. Its settings say which it does, and how many workers the
/// release starts with, for the report's analysis; unwrapt finds its own
/// configuration. `lazy_from` names where `lazy_imports` was set, a file
/// name or "the release's settings", empty when it was not set, for the
/// report's advice on an import declared deferred that nothing deferred
/// (issue 786).
pub fn lazy_imports_entry(
    defer: bool,
    report: bool,
    workers: usize,
    lazy_from: &str,
) -> Option<Instrumentation> {
    if !defer && !report {
        return None;
    }

    let mut settings = BTreeMap::new();
    settings.insert("defer".to_owned(), serde_json::json!(defer));
    settings.insert("report".to_owned(), serde_json::json!(report));
    settings.insert("workers".to_owned(), serde_json::json!(workers));

    if report && !lazy_from.is_empty() {
        settings.insert("lazy_imports_from".to_owned(), serde_json::json!(lazy_from));
    }

    Some(Instrumentation {
        module: LAZY_IMPORTS_MODULE.to_owned(),
        settings,
    })
}

/// The unwrapt configuration file a host running in `dir` finds (section
/// 6.17), as unwrapt looks for it: the path in `UNWRAPT_CONFIG`, given as
/// `variable`, relative to `dir`, whether or not it exists; else
/// `unwrapt.toml` in `dir`; else `pyproject.toml` in `dir` when it has a
/// `[tool.unwrapt]` table. None when there is none.
pub fn find_unwrapt_config(dir: &Path, variable: Option<&str>) -> Option<PathBuf> {
    if let Some(named) = variable.filter(|named| !named.is_empty()) {
        return Some(dir.join(named));
    }

    let own = dir.join("unwrapt.toml");

    if own.is_file() {
        return Some(own);
    }

    let pyproject = dir.join("pyproject.toml");
    let text = std::fs::read_to_string(&pyproject).ok()?;
    let document: toml::Table = toml::from_str(&text).ok()?;

    document
        .get("tool")
        .and_then(|tool| tool.get("unwrapt"))
        .is_some_and(toml::Value::is_table)
        .then_some(pyproject)
}

/// Check an application's static directories (section 4.9): each path
/// is a prefix below `/`, no two share one, each names a directory, and
/// the settings parse.
pub fn check_static(entries: &[StaticDir]) -> Result<(), String> {
    check_static_from(entries, None)
}

/// [`check_static`] for a release whose source is known: a relative
/// directory that leaves the source is refused naming it (issue 1027).
pub fn check_release_static(entries: &[StaticDir], source: &std::path::Path) -> Result<(), String> {
    check_static_from(entries, Some(source))
}

/// [`check_static`] for entries that are one machine's (issue 1158): a
/// `--static` option or `MURU_SERVE_STATIC` of `muructl run` and `muructl
/// serve`, or `[[static]]` in a muru.local.toml or a serve file. A `dir`
/// may be an absolute path there, which a table committed with the
/// project and a release may not have.
pub fn check_machine_static(entries: &[StaticDir]) -> Result<(), String> {
    check_static_with(entries, None, true)
}

fn check_static_from(
    entries: &[StaticDir],
    source: Option<&std::path::Path>,
) -> Result<(), String> {
    check_static_with(entries, source, false)
}

fn check_static_with(
    entries: &[StaticDir],
    source: Option<&std::path::Path>,
    machine: bool,
) -> Result<(), String> {
    for (index, entry) in entries.iter().enumerate() {
        let label = format!("static {:?}", entry.path);

        if !entry.path.starts_with('/') {
            return Err(format!("{label}: the path must start with /"));
        }

        muru_common::paths::check_text(&entry.path).map_err(|error| format!("static {error}"))?;

        if entry.path.trim_end_matches('/').is_empty() {
            return Err(format!(
                "{label}: / cannot be a static prefix; name the directory's own prefix, such as /static/"
            ));
        }

        if entry.dir.is_empty() {
            return Err(format!("{label}: dir names the directory served"));
        }

        if machine {
            places::Place::parse_machine(&entry.dir)
        } else {
            places::Place::parse_in(&entry.dir, source)
        }
        .map_err(|error| format!("{label}: {error}"))?;

        if let Some(other) = entries[..index]
            .iter()
            .find(|other| other.path.trim_end_matches('/') == entry.path.trim_end_matches('/'))
        {
            return Err(format!(
                "{label}: the same prefix as static {:?}",
                other.path
            ));
        }

        if let Some(case) = &entry.case
            && case != "strict"
            && case != "insensitive"
        {
            return Err(format!(
                "{label}: case is strict or insensitive, not {case:?}"
            ));
        }

        if let Some(max_age) = entry
            .cache
            .as_ref()
            .and_then(|cache| cache.max_age.as_deref())
        {
            parse_duration(max_age).map_err(|error| format!("{label}: cache.max_age: {error}"))?;
        }
    }

    Ok(())
}

/// A static route's cache headers (section 4.9).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CacheTable {
    /// How long clients may keep a file, for example 1y or 1h.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<String>,
    /// Whether files are marked immutable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub immutable: Option<bool>,
    /// Files that get no-cache instead, by pattern on their path within
    /// the route.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except: Vec<String>,
}

fn root_path() -> String {
    "/".to_owned()
}

/// A custom error page (section 4.12): one entry of an `error_pages`
/// table, keyed by status (`404`) or status and reason
/// (`"503:maintenance"`). Exactly one of `file`, `template` and `path`
/// is given.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ErrorPage {
    /// A file sent as the body, with the content type its name implies.
    /// A relative path is taken from the source directory for a
    /// release's own page (in `[tool.muru]`, `muru.toml` or the
    /// release's table), and from the file's directory for any other
    /// page in a file `muructl apply` reads, the daemon's own file
    /// included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// A MiniJinja template the edge renders for each error, such as
    /// `<h1>{{ status }} {{ title }}</h1>`. Its values are `status`,
    /// `title`, `reason`, `description`, `request_id`, `retry_after`,
    /// `host`, `path`, `method`, `scheme`, `query`, `url`, `app` and
    /// `release`. It is checked when the configuration is applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// An application path the edge asks for the page, as an internal
    /// sub-request that sees `muru.original_status` and `muru.error_reason`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The content type of a template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "text/html; charset=utf-8"))]
    pub content_type: Option<String>,
}

/// Replacing an application's own error responses with error pages
/// (section 4.12), the `error_override` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ErrorOverride {
    /// The statuses whose responses are replaced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses: Vec<u16>,
    /// When a listed response is replaced: `all` (the default),
    /// `empty_body`, `not_json` or `html_only`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "all"))]
    pub when: Option<String>,
}

/// What maintenance mode lets through (section 4.12), the `maintenance`
/// table of a release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    /// Path prefixes served as usual while the application is in
    /// maintenance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_paths: Vec<String>,
    /// Client addresses, or ranges in CIDR form, served as usual, or
    /// the words loopback, private and unix: unix is the clients that
    /// are the peers of Unix socket listeners, which no address covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exempt_addresses: Vec<String>,
    /// A `name=value` cookie that lets a client through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass_cookie: Option<String>,
    /// The `Retry-After` the maintenance page carries, for example 5m.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "60s"))]
    pub retry_after: Option<String>,
}

/// Check an `error_pages` table: the keys name a status, with a reason
/// after a colon or not, and each page is exactly one of a file, a
/// template or a path, a template being one that compiles (ADR 0100),
/// by the function the edge compiles it with. With `relative_files` a
/// file may be a relative path, which a release resolves against its
/// source.
pub fn check_error_pages(
    pages: &BTreeMap<String, ErrorPage>,
    relative_files: bool,
) -> Result<(), String> {
    for (key, page) in pages {
        let (status, reason) = match key.split_once(':') {
            Some((status, reason)) => (status, Some(reason)),
            None => (key.as_str(), None),
        };

        let status: u16 = status.parse().unwrap_or(0);

        if !(400..=599).contains(&status) {
            return Err(format!(
                "error_pages: {key:?} is not a status from 400 to 599, or STATUS:reason"
            ));
        }

        if reason.is_some_and(|reason| {
            reason.is_empty()
                || !reason
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
        }) {
            return Err(format!(
                "error_pages: {key:?} does not name a reason such as no_route"
            ));
        }

        let given = [
            page.file.is_some(),
            page.template.is_some(),
            page.path.is_some(),
        ]
        .into_iter()
        .filter(|given| *given)
        .count();

        if given != 1 {
            return Err(format!(
                "error_pages: {key} needs exactly one of file, template and path"
            ));
        }

        if let Some(path) = &page.path
            && !path.starts_with('/')
        {
            return Err(format!("error_pages: {key}: path must start with /"));
        }

        if let Some(path) = &page.path {
            muru_common::paths::check_text(path.split('?').next().unwrap_or(path))
                .map_err(|error| format!("error_pages: {key}: path {error}"))?;
        }

        if let Some(file) = &page.file
            && !relative_files
            && !file.starts_with('/')
        {
            return Err(format!(
                "error_pages: {key}: file must be an absolute path here"
            ));
        }

        if page.content_type.is_some() && page.template.is_none() {
            return Err(format!(
                "error_pages: {key}: content_type goes with a template"
            ));
        }

        if let Some(template) = &page.template {
            let content_type = page
                .content_type
                .as_deref()
                .unwrap_or(muru_common::pages::DEFAULT_CONTENT_TYPE);

            muru_common::pages::Template::compile(
                template,
                muru_common::pages::is_html(content_type),
            )
            .map_err(|error| format!("error_pages: {key}: template: {error}"))?;
        }
    }

    Ok(())
}

/// Check an `error_override` table: statuses from 400 to 599, and a
/// known `when`.
pub fn check_error_override(table: &ErrorOverride) -> Result<(), String> {
    if table.statuses.is_empty() {
        return Err("error_override: statuses names nothing".to_owned());
    }

    if let Some(status) = table
        .statuses
        .iter()
        .find(|status| !(400..=599).contains(*status))
    {
        return Err(format!(
            "error_override: {status} is not a status from 400 to 599"
        ));
    }

    if let Some(when) = table.when.as_deref()
        && !matches!(when, "all" | "empty_body" | "not_json" | "html_only")
    {
        return Err(format!(
            "error_override: when must be all, empty_body, not_json or html_only, not {when:?}"
        ));
    }

    Ok(())
}

/// Check a route's `auth` table: the application and path, the timeout,
/// the header names and the cache.
pub fn check_auth(table: &Auth) -> Result<(), String> {
    if table.app.is_empty() && table.upstream.is_empty() {
        return Err("auth: app names no application".to_owned());
    }

    if !table.app.is_empty() && !table.upstream.is_empty() {
        return Err("auth: names both an application and an upstream".to_owned());
    }

    if !table.path.starts_with('/') {
        return Err(format!("auth: path {:?} must start with /", table.path));
    }

    muru_common::paths::check_text(table.path.split('?').next().unwrap_or(&table.path))
        .map_err(|error| format!("auth: path {error}"))?;

    if let Some(text) = &table.timeout
        && let Err(error) = parse_duration(text)
    {
        return Err(format!("auth: timeout: {error}"));
    }

    if let Some(name) = table.copy_headers.iter().find(|name| {
        name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) {
        return Err(format!("auth: copy_headers: {name:?} is not a header name"));
    }

    if let Some(name) = table
        .copy_headers
        .iter()
        .find(|name| name.to_ascii_lowercase().starts_with("x-muru-"))
    {
        return Err(format!(
            "auth: copy_headers: {name:?} starts with X-Muru-, which the edge keeps for itself"
        ));
    }

    if let Some(cache) = &table.cache {
        if let Err(error) = parse_duration(&cache.ttl) {
            return Err(format!("auth: cache.ttl: {error}"));
        }

        if cache.key.is_empty() {
            return Err("auth: cache.key names nothing".to_owned());
        }

        if let Some(key) = cache.key.iter().find(|key| {
            !matches!(
                key.split_once(':'),
                Some(("cookie" | "header", name)) if !name.is_empty()
            )
        }) {
            return Err(format!(
                "auth: cache.key: {key:?} must be cookie:NAME or header:NAME"
            ));
        }
    }

    Ok(())
}

/// Check a `maintenance` table: paths, addresses, the cookie and the
/// retry period.
pub fn check_maintenance(table: &Maintenance) -> Result<(), String> {
    if let Some(path) = table
        .exempt_paths
        .iter()
        .find(|path| !path.starts_with('/'))
    {
        return Err(format!(
            "maintenance: exempt_paths: {path:?} must start with /"
        ));
    }

    for path in &table.exempt_paths {
        muru_common::paths::check_text(path)
            .map_err(|error| format!("maintenance: exempt_paths: {error}"))?;
    }

    // The entries are what the edge reads them as (`trusted` takes the
    // same): an address, a range, or a word, `unix` being the peers of
    // Unix socket listeners, which no address matches (issue 1337).

    for address in table.exempt_addresses.iter().map(|address| address.trim()) {
        if matches!(address, "loopback" | "private" | "unix") {
            continue;
        }

        if address.starts_with("unix:") {
            return Err(format!(
                "maintenance: exempt_addresses: {address:?} is not a client: write \"unix\", with \
                 no colon, for the peers of Unix socket listeners"
            ));
        }

        let (network, prefix) = match address.split_once('/') {
            Some((network, prefix)) => (network, Some(prefix)),
            None => (address, None),
        };

        let parsed: Option<std::net::IpAddr> = network.parse().ok();
        let bits = parsed.map_or(0, |address| if address.is_ipv4() { 32 } else { 128 });
        let prefix_ok = prefix.is_none_or(|prefix| prefix.parse::<u8>().is_ok_and(|n| n <= bits));

        if parsed.is_none() || !prefix_ok {
            return Err(format!(
                "maintenance: exempt_addresses: {address:?} is not an address, a CIDR range, \
                 loopback, private or unix"
            ));
        }
    }

    if let Some(cookie) = &table.bypass_cookie
        && !matches!(cookie.split_once('='), Some((name, value)) if !name.is_empty() && !value.is_empty())
    {
        return Err("maintenance: bypass_cookie must be name=value".to_owned());
    }

    // Retry-After counts whole seconds, so a shorter wait could only be
    // sent as another.

    if let Some(text) = &table.retry_after {
        let wait =
            parse_duration(text).map_err(|error| format!("maintenance: retry_after: {error}"))?;

        if wait < Duration::from_secs(1) {
            return Err("maintenance: retry_after must be at least 1s".to_owned());
        }
    }

    Ok(())
}

/// A service (section 9.17), one of the `[service.NAME]` tables: a named
/// command the daemon keeps running, which takes no requests from the
/// edge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// One line shown by `muructl service list` and `status`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The program and its arguments, run without a shell. A bare name
    /// is found on `PATH`, and a relative path with a directory in it is
    /// taken from `cwd`. Each argument is a template:
    /// `${service:index}` is the instance's index and
    /// `${service:run_dir}` its own directory under the runtime
    /// directory, beside `${place:NAME}` and `${env:NAME}`; `$$` is a
    /// `$`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// The directory the command runs in. A relative path is taken from
    /// the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "a directory of the service's own under the state directory"))]
    pub cwd: Option<String>,
    /// Environment variables: a value, a secret reference resolved each
    /// time an instance starts, a place or a template, which takes
    /// `${service:index}` and `${service:run_dir}` as `command` does.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// The user the instances run as, when the daemon runs as root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the service user"))]
    pub user: Option<String>,
    /// The group the instances run as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the user's primary group"))]
    pub group: Option<String>,
    /// The umask of the instances, in octal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the daemon's"))]
    pub umask: Option<String>,
    /// Whether the service starts with the daemon. With `false` it is
    /// defined and listed, and runs only between `muructl service start`
    /// and a stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub autostart: Option<bool>,
    /// How many copies of the command run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub instances: Option<u32>,
    /// What happens when an instance exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<Restart>,
    /// How an instance is known to be up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<ServiceReadiness>,
    /// A check that an instance still answers, made for as long as it
    /// runs; one that fails it is stopped and started again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<ServiceLiveness>,
    /// What an instance's process group may hold in memory; one over a
    /// limit is stopped and started again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<InstanceMemory>,
    /// The signal that asks an instance to stop: TERM, INT, QUIT, HUP,
    /// USR1, USR2 or WINCH.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "TERM"))]
    pub stop_signal: Option<String>,
    /// How long an instance asked to stop has before it is killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub stop_timeout: Option<String>,
    /// Send the stop signal to the instance's whole process group, not
    /// its leader alone. The kill after `stop_timeout` always goes to
    /// the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub stop_group: Option<bool>,
    /// The signal `muructl service signal NAME reload` sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload_signal: Option<String>,
    /// For a project's service, what happens when another release takes
    /// over: `stop-first` stops the old release's instances before the
    /// new release's are started, and `start-first` starts the new and
    /// stops the old once the new are ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "stop-first"))]
    pub switch: Option<ServiceSwitch>,
    /// For a project's service, whether it runs on while the
    /// application's host is stopped for idleness (`run`) or stops with
    /// it and starts when a request wakes it (`stop`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "run"))]
    pub on_idle: Option<ServiceIdle>,
    /// For a project's service under `muructl serve`: the container is
    /// not ready while the service is not running, and muructl exits
    /// when it has failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub required: Option<bool>,
}

impl Service {
    /// Every text of the table that is resolved as an argument of a
    /// command line is (section 8.7.2), with the key it is under and
    /// what it is: the arguments of its command, and the addresses and
    /// the commands its readiness and liveness probe with.
    pub fn texts(&self) -> Vec<(&'static str, &'static str, &str)> {
        let mut texts: Vec<(&'static str, &'static str, &str)> = self
            .command
            .iter()
            .map(|argument| ("command", "the argument", argument.as_str()))
            .collect();

        let readiness = self.readiness.as_ref().map(|given| {
            (
                ["readiness.tcp", "readiness.unix", "readiness.http"],
                [&given.tcp, &given.unix, &given.http],
                ("readiness.command", &given.command),
            )
        });
        let liveness = self.liveness.as_ref().map(|given| {
            (
                ["liveness.tcp", "liveness.unix", "liveness.http"],
                [&given.tcp, &given.unix, &given.http],
                ("liveness.command", &given.command),
            )
        });

        for (keys, addresses, (key, command)) in readiness.into_iter().chain(liveness) {
            for (key, address) in keys.into_iter().zip(addresses) {
                texts.extend(
                    address
                        .iter()
                        .map(|address| (key, "the address", address.as_str())),
                );
            }

            texts.extend(
                command
                    .iter()
                    .flatten()
                    .map(|argument| (key, "the argument", argument.as_str())),
            );
        }

        texts
    }
}

/// Which services a node runs: the daemon's `services` setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServicesAccepted {
    /// The node's own and those its applications' projects declare.
    #[default]
    All,
    /// Only the node's own, from `[service.NAME]` in applied files.
    Node,
    /// None.
    None,
}

impl ServicesAccepted {
    /// The setting as it is written.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Node => "node",
            Self::None => "none",
        }
    }
}

/// How a project's service changes over when another release takes over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceSwitch {
    /// The old release's instances stop before the new release's start.
    #[default]
    StopFirst,
    /// The new release's instances are ready before the old ones stop.
    StartFirst,
}

/// What a project's service does while its application's host is stopped
/// for idleness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServiceIdle {
    /// It runs on.
    #[default]
    Run,
    /// It stops with the host and starts when a request wakes it.
    Stop,
}

/// Check a node's `[service.NAME]` table: as [`check_service`], and none
/// of the keys that are for a project's service.
pub fn check_node_service(table: &Service) -> Result<(), String> {
    for (key, set) in [
        ("switch", table.switch.is_some()),
        ("on_idle", table.on_idle.is_some()),
        ("required", table.required.is_some()),
    ] {
        if set {
            return Err(format!(
                "{key} is for a service a project declares, which follows its releases"
            ));
        }
    }

    check_service(table)?;

    // Issue 1246: a node's service belongs to no application, so its
    // templates name none.

    let templated = table.env.iter().filter_map(|(name, value)| match value {
        EnvValue::Template(value) => Some((format!("env {name}"), value.template.as_str())),
        _ => None,
    });
    let texts = table
        .texts()
        .into_iter()
        .map(|(key, _, text)| (key.to_owned(), text));

    for (key, text) in templated.chain(texts) {
        if let Some(name) = templates::app_in(text).first() {
            return Err(format!(
                "{key}: {text:?} has ${{app:{name}}}, which belongs in a template that is filled \
                 for one application; a node's service belongs to none"
            ));
        }
    }

    Ok(())
}

/// Check a project's service, `[tool.muru.services.NAME]` or a declared
/// release's: as [`check_service`], with no user of its own, since it
/// runs as its application does, and a `cwd` inside the release's source.
pub fn check_project_service(table: &Service) -> Result<(), String> {
    for (key, set) in [
        ("user", table.user.is_some()),
        ("group", table.group.is_some()),
        ("umask", table.umask.is_some()),
    ] {
        if set {
            return Err(format!(
                "{key} is not set on a project's service, which runs as its application does"
            ));
        }
    }

    if let Some(cwd) = &table.cwd
        && (Path::new(cwd).is_absolute()
            || Path::new(cwd)
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir)))
    {
        return Err(format!(
            "cwd {cwd:?} must be a path inside the release's source directory"
        ));
    }

    check_service(table)
}

/// The `readiness` table of a service: how an instance is known to be
/// up. One of `after`, `tcp`, `unix`, `http` and `command` says how;
/// `after = '1s'` when none does.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceReadiness {
    /// Ready once the process has stayed up this long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// Ready once a TCP connection to this `host:port` is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<String>,
    /// Ready once a connection to this Unix socket is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unix: Option<String>,
    /// Ready once a GET of this `http://` URL answers 2xx or 3xx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<String>,
    /// Ready once this command, run as the service's user with its
    /// environment, exits 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// How long an instance has to be ready before it is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "60s"))]
    pub timeout: Option<String>,
    /// How often a form that probes tries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "500ms"))]
    pub interval: Option<String>,
}

/// The `memory` table of a service (section 9.17): the limits an
/// instance's memory is held to, as a worker's are, measured as the
/// proportional set size of its process group. Over one, the instance is
/// stopped as a stop stops it and the restart policy judges the exit as a
/// failure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstanceMemory {
    /// Over this for soft_for, the instance is stopped and started again,
    /// for example 800MB; off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_limit: Option<String>,
    /// How long an instance may stay over the soft limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2m"))]
    pub soft_for: Option<String>,
    /// Over this the instance is stopped at once and started again, for
    /// example 1200MB; off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_limit: Option<String>,
}

/// Check the memory limits of a service's or a managed HTTP release's
/// instances (issue 1014): sizes and a duration that parse, and a hard
/// limit no lower than the soft one.
pub fn check_instance_memory(
    soft_limit: Option<&String>,
    soft_for: Option<&String>,
    hard_limit: Option<&String>,
) -> Result<(), String> {
    let size = |key: &str, text: Option<&String>| {
        text.map(|text| parse_size(text).map_err(|error| format!("memory.{key}: {error}")))
            .transpose()
    };

    let soft = size("soft_limit", soft_limit)?;
    let hard = size("hard_limit", hard_limit)?;

    if [soft, hard].contains(&Some(0)) {
        return Err("memory: a limit must be more than nothing".to_owned());
    }

    if let (Some(soft), Some(hard)) = (soft, hard)
        && hard < soft
    {
        return Err("memory.hard_limit must not be below memory.soft_limit".to_owned());
    }

    if let Some(text) = soft_for {
        let duration = parse_duration(text).map_err(|error| format!("memory.soft_for: {error}"))?;

        if duration.is_zero() {
            return Err("memory.soft_for must be longer than nothing".to_owned());
        }
    }

    Ok(())
}

/// The `liveness` table of a service: a check that a running instance
/// still answers. One of `tcp`, `unix`, `http` and `command` says how.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceLiveness {
    /// Alive while a TCP connection to this `host:port` is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp: Option<String>,
    /// Alive while a connection to this Unix socket is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unix: Option<String>,
    /// Alive while a GET of this `http://` URL answers 2xx or 3xx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<String>,
    /// Alive while this command, run as the service's user with its
    /// environment, exits 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
    /// How often the check is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub interval: Option<String>,
    /// How long one check may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2s"))]
    pub timeout: Option<String>,
    /// How many checks in a row fail before the instance is stopped; at
    /// least 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 3))]
    pub failures: Option<u32>,
}

/// How often liveness is checked, when the table does not say.
pub const DEFAULT_LIVENESS_INTERVAL: Duration = Duration::from_secs(10);

/// How long one liveness check may take, when the table does not say.
pub const DEFAULT_LIVENESS_TIMEOUT: Duration = Duration::from_secs(2);

/// How many liveness checks in a row fail before an instance is
/// stopped, when the table does not say.
pub const DEFAULT_LIVENESS_FAILURES: u32 = 3;

/// How long a service's instance asked to stop has, when its table does
/// not say.
pub const DEFAULT_SERVICE_STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a service's instance has to be ready, when its table does
/// not say.
pub const DEFAULT_SERVICE_READINESS_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a service's readiness is probed, when its table does not
/// say.
pub const DEFAULT_SERVICE_READINESS_INTERVAL: Duration = Duration::from_millis(500);

/// How long a service's process stays up to be ready, when its table
/// names no readiness.
pub const DEFAULT_SERVICE_READY_AFTER: Duration = Duration::from_secs(1);

/// What a template of a service's table comes to when the instance's
/// own values are all it names, with an index of 0 and a directory of
/// `/run`, for what can be checked of an address before a service
/// starts; none when it names a place or a variable.
fn service_text_known(template: &templates::Template) -> Option<String> {
    use templates::Part;

    template
        .value(|part| match part {
            Part::Own(_, name) if name == "index" => Ok("0".to_owned()),
            Part::Own(..) => Ok("/run".to_owned()),
            _ => Err(String::new()),
        })
        .ok()
}

/// Check a `[service.NAME]` table: a command, templates that take what a
/// service's do, a user's keys that go together, a count of at least
/// one, the restart table, one form of readiness, signals that can be
/// sent and waits that are longer than nothing.
pub fn check_service(table: &Service) -> Result<(), String> {
    use templates::Scope;

    if table.command.is_empty() || table.command[0].is_empty() {
        return Err("command: a service needs the command it runs".to_owned());
    }

    templates::check_arguments(Scope::SERVICE, "command", &table.command)?;

    for (name, value) in &table.env {
        if !valid_env_name(name) {
            return Err(format!("env: {name:?} is not a variable name"));
        }

        match value {
            EnvValue::Place(value) => check_env_place(name, &value.place)?,
            EnvValue::Input(_) => return Err(input_elsewhere(name)),
            EnvValue::Plain(_) | EnvValue::Template(_) | EnvValue::Secret(_) => {}
        }
    }

    templates::check(Scope::SERVICE, &templates::declared_of(&table.env))?;

    if table.user.is_none() && table.group.is_some() {
        return Err("group: a group needs the user it goes with".to_owned());
    }

    if let Some(umask) = &table.umask
        && (umask.is_empty() || u32::from_str_radix(umask, 8).map_or(true, |mask| mask > 0o777))
    {
        return Err(format!("umask {umask:?} is not an octal mode such as 027"));
    }

    if table.instances == Some(0) {
        return Err("instances must be at least 1".to_owned());
    }

    if let Some(restart) = &table.restart {
        check_restart(restart)?;
    }

    for (key, signal) in [
        ("stop_signal", &table.stop_signal),
        ("reload_signal", &table.reload_signal),
    ] {
        if let Some(signal) = signal
            && !STOP_SIGNALS.contains(&signal.as_str())
        {
            return Err(format!(
                "{key} must be one of {}, not {signal:?}",
                STOP_SIGNALS.join(", ")
            ));
        }
    }

    let wait = |key: &str, text: &Option<String>| match text {
        Some(text) => {
            let duration = parse_duration(text).map_err(|error| format!("{key}: {error}"))?;

            if duration.is_zero() {
                return Err(format!("{key} must be longer than nothing"));
            }

            Ok(())
        }
        None => Ok(()),
    };

    wait("stop_timeout", &table.stop_timeout)?;

    if let Some(memory) = &table.memory {
        check_instance_memory(
            memory.soft_limit.as_ref(),
            memory.soft_for.as_ref(),
            memory.hard_limit.as_ref(),
        )?;
    }

    // What a probe is made of, for readiness and for liveness.

    let targets = |key: &str,
                   tcp: &Option<String>,
                   unix: &Option<String>,
                   http: &Option<String>,
                   command: &Option<Vec<String>>|
     -> Result<(), String> {
        // An address is a template as an argument is. What it comes to
        // is checked here when the instance's own values are all it
        // names, and when the probe is made otherwise.

        let read = |form: &str, text: &str| {
            templates::Template::read(Scope::SERVICE, &format!("{key}.{form}: the address"), text)
        };

        if let Some(address) = tcp
            && let Some(known) = service_text_known(&read("tcp", address)?)
            && !matches!(parse_upstream_address(&known), Ok(UpstreamAddress::Tcp(..)))
        {
            return Err(format!("{key}.tcp {address:?} is not host:port"));
        }

        if let Some(path) = unix
            && let Some(known) = service_text_known(&read("unix", path)?)
            && !known.starts_with('/')
        {
            return Err(format!(
                "{key}.unix {path:?} must be an absolute path, or start with \
                 ${{service:run_dir}} or a place"
            ));
        }

        if let Some(url) = http {
            let template = read("http", url)?;

            if !url.starts_with("http://") {
                return Err(format!(
                    "{key}.http {url:?} is not a URL such as http://127.0.0.1:9187/metrics"
                ));
            }

            if let Some(known) = service_text_known(&template) {
                let rest = known.strip_prefix("http://").unwrap_or_default();
                let address = rest.split('/').next().unwrap_or_default();

                if !matches!(
                    parse_upstream_address(address),
                    Ok(UpstreamAddress::Tcp(..))
                ) {
                    return Err(format!(
                        "{key}.http {url:?} is not a URL such as http://127.0.0.1:9187/metrics"
                    ));
                }
            }
        }

        if let Some(command) = command {
            if command.is_empty() || command[0].is_empty() {
                return Err(format!("{key}.command: the command is empty"));
            }

            templates::check_arguments(Scope::SERVICE, &format!("{key}.command"), command)?;
        }

        Ok(())
    };

    if let Some(liveness) = &table.liveness {
        let forms: Vec<&str> = [
            ("tcp", liveness.tcp.is_some()),
            ("unix", liveness.unix.is_some()),
            ("http", liveness.http.is_some()),
            ("command", liveness.command.is_some()),
        ]
        .into_iter()
        .filter(|(_, given)| *given)
        .map(|(form, _)| form)
        .collect();

        match forms.len() {
            0 => {
                return Err(
                    "liveness needs the check it makes: tcp, unix, http or command".to_owned(),
                );
            }
            1 => {}
            _ => {
                return Err(format!(
                    "liveness: {} are given, and an instance is checked one way",
                    forms.join(" and ")
                ));
            }
        }

        wait("liveness.interval", &liveness.interval)?;
        wait("liveness.timeout", &liveness.timeout)?;

        if liveness.failures == Some(0) {
            return Err("liveness.failures must be at least 1".to_owned());
        }

        targets(
            "liveness",
            &liveness.tcp,
            &liveness.unix,
            &liveness.http,
            &liveness.command,
        )?;
    }

    let Some(readiness) = &table.readiness else {
        return Ok(());
    };

    let forms: Vec<&str> = [
        ("after", readiness.after.is_some()),
        ("tcp", readiness.tcp.is_some()),
        ("unix", readiness.unix.is_some()),
        ("http", readiness.http.is_some()),
        ("command", readiness.command.is_some()),
    ]
    .into_iter()
    .filter(|(_, given)| *given)
    .map(|(form, _)| form)
    .collect();

    if forms.len() > 1 {
        return Err(format!(
            "readiness: {} are given, and an instance is ready one way",
            forms.join(" and ")
        ));
    }

    wait("readiness.after", &readiness.after)?;
    wait("readiness.timeout", &readiness.timeout)?;
    wait("readiness.interval", &readiness.interval)?;

    if readiness.interval.is_some() && (forms.is_empty() || forms == ["after"]) {
        return Err(
            "readiness.interval is for a form that probes: tcp, unix, http or command".to_owned(),
        );
    }

    targets(
        "readiness",
        &readiness.tcp,
        &readiness.unix,
        &readiness.http,
        &readiness.command,
    )
}

/// An HTTP upstream (section 4.13), one of the `[upstream.NAME]` tables:
/// an unmanaged HTTP server that routes, fallbacks, traffic shares and
/// authentication sub-requests can target.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// Where the server listens: `host:port` entries, or `unix:/path`
    /// for a Unix socket. Requests take the addresses in turn, and one
    /// that fails is set aside for a while.
    pub addresses: Vec<String>,
    /// `http1` (the default), `h2c` (HTTP/2 in the clear, by prior
    /// knowledge) or `h2` (HTTP/2 over TLS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "http1"))]
    pub protocol: Option<String>,
    /// Connect with TLS; `h2` implies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<UpstreamTls>,
    /// Active health checks and passive ejection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<UpstreamHealth>,
    /// Honor X-Muru-Redirect from the upstream, as from an application: its
    /// X-Muru-* response headers are otherwise removed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(extend("default" = false))]
    pub trust_muru_headers: bool,
    /// Directories a path in a trusted `X-Muru-Sendfile` response header
    /// must lie in for the edge to serve the file (section 4.9); with
    /// none every hint is refused. A relative path is taken from the
    /// file's directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sendfile_roots: Vec<String>,
    /// A second response header honored as `X-Muru-Sendfile` is, such
    /// as `X-Sendfile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sendfile_header: Option<String>,
    /// How long a connection may take to open, for example 5s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "5s"))]
    pub connect_timeout: Option<String>,
}

/// How an upstream's TLS connections are made.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpstreamTls {
    /// A PEM file of the certificates trusted; the public roots without
    /// it. A relative path is taken from the file's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca: Option<String>,
    /// The name the certificate must carry, sent as SNI; the address's
    /// host without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the address's host"))]
    pub server_name: Option<String>,
    /// Check the certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub verify: Option<bool>,
}

/// An upstream's health checks (section 4.13): probes of each address,
/// and the ejection of one whose requests fail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpstreamHealth {
    /// The path probed with a GET, healthy on 2xx or 3xx; without it a
    /// connection that opens is healthy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How often each address is probed, for example 10s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub interval: Option<String>,
    /// How long a probe may take, for example 2s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "2s"))]
    pub timeout: Option<String>,
    /// Failed probes in a row before an address is unhealthy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 3))]
    pub unhealthy_after: Option<u32>,
    /// Successful probes in a row before it is healthy again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 2))]
    pub healthy_after: Option<u32>,
    /// Failed requests in a row before an address is ejected; 0 never ejects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 3))]
    pub eject_after: Option<u32>,
    /// How long an ejected address is left out before a request tries it
    /// again, for example 30s; doubled each time the trial fails, up to ten
    /// times as long.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "30s"))]
    pub eject_for: Option<String>,
}

/// An upstream address as written: `host:port`, or `unix:/path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpstreamAddress {
    /// A TCP address, by host name or IP address and port.
    Tcp(String, u16),
    /// A Unix socket, by absolute path.
    Unix(PathBuf),
}

/// Parse an upstream address.
pub fn parse_upstream_address(text: &str) -> Result<UpstreamAddress, String> {
    if let Some(path) = text.strip_prefix("unix:") {
        if !path.starts_with('/') {
            return Err(format!("{text:?}: a Unix socket path must be absolute"));
        }

        return Ok(UpstreamAddress::Unix(PathBuf::from(path)));
    }

    let (host, port) = text
        .rsplit_once(':')
        .ok_or_else(|| format!("{text:?} is not host:port or unix:/path"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port: u16 = port
        .parse()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| format!("{text:?}: the port must be a number from 1 to 65535"))?;

    if host.is_empty() || host.contains('/') || host.contains(char::is_whitespace) {
        return Err(format!("{text:?}: the host must be a name or an address"));
    }

    Ok(UpstreamAddress::Tcp(host.to_owned(), port))
}

/// The protocols an upstream speaks.
pub const UPSTREAM_PROTOCOLS: [&str; 3] = ["http1", "h2c", "h2"];

/// Check a release table's keys against its kind (section 9.9): a
/// managed HTTP release needs its server and command and takes none of
/// the worker settings, and a workers release takes none of the server
/// ones.
pub fn check_release_kind(table: &Release) -> Result<(), String> {
    let server_keys: [(&str, bool); 9] = [
        ("profile", table.profile.is_some()),
        ("command", !table.command.is_empty()),
        ("cwd", table.cwd.is_some()),
        ("bind", table.bind.is_some()),
        ("instances", table.instances.is_some()),
        ("readiness", table.readiness.is_some()),
        ("restart", table.restart.is_some()),
        ("liveness", table.liveness.is_some()),
        ("stop_signal", table.stop_signal.is_some()),
    ];

    if table.kind != Some(ReleaseKind::Http) {
        if let Some((key, _)) = server_keys.iter().find(|(_, set)| *set) {
            return Err(format!(
                "{key} applies to a managed HTTP release (kind = 'http')"
            ));
        }

        return Ok(());
    }

    let timeouts = table.timeouts.as_ref();
    let worker_keys: [(&str, bool); 31] = [
        ("entrypoint", !table.entrypoint.is_empty()),
        ("interface", table.interface.is_some()),
        ("handoff", table.handoff.is_some()),
        ("factory", table.factory.is_some()),
        ("factory_phase", table.factory_phase.is_some()),
        ("python", table.python.is_some()),
        ("processes", table.processes.is_some()),
        ("threads", table.threads.is_some()),
        ("sync_threads", table.sync_threads.is_some()),
        ("loop", table.event_loop.is_some()),
        ("concurrency", table.concurrency.is_some()),
        ("max_queued_requests", table.max_queued_requests.is_some()),
        ("switch_interval", table.switch_interval.is_some()),
        ("scaling", table.scaling.is_some()),
        ("preload", table.preload.is_some()),
        ("hooks", table.hooks.is_some()),
        ("preload_modules", table.preload_modules.is_some()),
        ("instrumentation", table.instrumentation.is_some()),
        ("lazy_imports", table.lazy_imports.is_some()),
        ("import_report", table.import_report.is_some()),
        ("groups", !table.groups.is_empty()),
        ("mounts", !table.mounts.is_empty()),
        ("logging", table.logging.is_some()),
        ("max_requests", table.max_requests.is_some()),
        ("max_lifetime", table.max_lifetime.is_some()),
        ("max_surge", table.max_surge.is_some()),
        ("max_unavailable", table.max_unavailable.is_some()),
        ("accel_redirect", table.accel_redirect.is_some()),
        ("cgi_local_redirect", table.cgi_local_redirect.is_some()),
        ("commands", !table.commands.is_empty()),
        (
            "timeouts",
            timeouts.is_some_and(|timeouts| {
                timeouts.soft_timeout.is_some()
                    || timeouts.hard_timeout.is_some()
                    || timeouts.hard_drain_grace.is_some()
                    || timeouts.websocket_drain_grace.is_some()
                    || timeouts.exit_grace.is_some()
                    || timeouts.loop_stall_timeout.is_some()
                    || timeouts.gil_stall_timeout.is_some()
                    || timeouts.start_timeout.is_some()
            }),
        ),
    ];

    if let Some((key, _)) = worker_keys.iter().find(|(_, set)| *set) {
        return Err(format!(
            "{key} does not apply to a managed HTTP release; only shutdown_timeout of the timeouts does"
        ));
    }

    // Issue 1014: a managed server's instances take the limits of the
    // memory table, measured by their process groups.

    if let Some(memory) = &table.memory {
        let worker_only = [
            ("measure", memory.measure.is_some()),
            ("reclaim_first", memory.reclaim_first.is_some()),
            ("check_interval", memory.check_interval.is_some()),
        ];

        if let Some((key, _)) = worker_only.iter().find(|(_, set)| *set) {
            return Err(format!(
                "memory.{key} does not apply to a managed HTTP release; only soft_limit, \
                 soft_for and hard_limit of the memory table do"
            ));
        }

        check_instance_memory(
            memory.soft_limit.as_ref(),
            memory.soft_for.as_ref(),
            memory.hard_limit.as_ref(),
        )?;
    }

    let Some(profile) = table.profile else {
        return Err(
            "profile: a managed HTTP release names its server: gunicorn, uvicorn, granian, \
             mod_wsgi-express, uwsgi or generic"
                .to_owned(),
        );
    };

    if table.command.is_empty() {
        return Err(
            "command: a managed HTTP release needs the command that runs the server".to_owned(),
        );
    }

    if table.source.is_none() && table.cwd.is_none() {
        return Err(
            "cwd: a managed HTTP release needs the directory its command runs in".to_owned(),
        );
    }

    if table.instances == Some(0) {
        return Err("instances must be at least 1".to_owned());
    }

    let bind = table.bind.unwrap_or(ServerBind::Unix);

    if profile == ServerProfile::ModWsgiExpress && bind == ServerBind::Unix {
        return Err("bind: mod_wsgi-express binds a port only; set bind = 'port'".to_owned());
    }

    // Each argument is a template, and names the address of the kind
    // the instances bind.

    let (other, needs) = match bind {
        ServerBind::Unix => ("port", "port"),
        ServerBind::Port => ("socket", "unix"),
    };

    for template in templates::check_arguments(templates::Scope::SERVER, "command", &table.command)?
    {
        if template.own().any(|(_, name)| name == other) {
            return Err(format!(
                "command: {:?} uses ${{server:{other}}}, which needs bind = '{needs}'",
                template.text()
            ));
        }
    }

    if let Some(readiness) = &table.readiness {
        if let Some(path) = &readiness.path
            && !path.starts_with('/')
        {
            return Err(format!("readiness.path {path:?} must start with /"));
        }

        if let Some(timeout) = &readiness.timeout {
            let duration =
                parse_duration(timeout).map_err(|error| format!("readiness.timeout: {error}"))?;

            if duration.is_zero() {
                return Err("readiness.timeout must be longer than nothing".to_owned());
            }
        }
    }

    if let Some(restart) = &table.restart {
        check_restart(restart)?;
    }

    if let Some(liveness) = &table.liveness {
        if let Some(path) = &liveness.path
            && !path.starts_with('/')
        {
            return Err(format!("liveness.path {path:?} must start with /"));
        }

        for (key, text) in [
            ("interval", &liveness.interval),
            ("timeout", &liveness.timeout),
        ] {
            if let Some(text) = text {
                let duration =
                    parse_duration(text).map_err(|error| format!("liveness.{key}: {error}"))?;

                if duration.is_zero() {
                    return Err(format!("liveness.{key} must be longer than nothing"));
                }
            }
        }

        if liveness.failures == Some(0) {
            return Err("liveness.failures must be at least 1".to_owned());
        }
    }

    match &table.stop_signal {
        Some(signal) if !STOP_SIGNALS.contains(&signal.as_str()) => {
            return Err(format!(
                "stop_signal must be one of {}, not {signal:?}",
                STOP_SIGNALS.join(", ")
            ));
        }
        None if profile == ServerProfile::Generic => {
            return Err(format!(
                "stop_signal: the generic profile needs the signal that stops the server: {}",
                STOP_SIGNALS.join(", ")
            ));
        }
        _ => {}
    }

    Ok(())
}

/// Check a mount's, release's or upstream's file hint keys (section
/// 4.9): roots that name a directory and a header name. A release's
/// relative roots are taken from its source, which
/// [`check_sendfile_dirs`] checks; an upstream's must be absolute.
pub fn check_sendfile(roots: &[String], header: Option<&str>) -> Result<(), String> {
    check_sendfile_from(roots, header, None)
}

/// [`check_sendfile`] and [`check_sendfile_dirs`] for a release whose
/// source is known: a relative root that leaves the source is refused
/// naming it (issue 1027), and one in it must be a directory there.
pub fn check_release_sendfile(
    roots: &[String],
    header: Option<&str>,
    source: &std::path::Path,
) -> Result<(), String> {
    check_sendfile_from(roots, header, Some(source))?;
    check_sendfile_dirs(roots, source)
}

fn check_sendfile_from(
    roots: &[String],
    header: Option<&str>,
    source: Option<&std::path::Path>,
) -> Result<(), String> {
    for root in roots {
        if root.trim().is_empty() || root.contains('\0') {
            return Err(format!("sendfile_roots: {root:?} names no directory"));
        }

        // Issues 849 and 850: media: names the media part; static: is a
        // release's built files, which a static entry serves.

        let place = places::Place::parse_in(root, source)
            .map_err(|error| format!("sendfile_roots: {error}"))?;

        if let places::Place::Static(_) = place {
            return Err(format!(
                "sendfile_roots: {root:?}: static: names the release's built static files, \
                 which a [[tool.muru.static]] entry serves"
            ));
        }
    }

    if let Some(header) = header {
        let token = !header.is_empty()
            && header
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));

        if !token {
            return Err(format!("sendfile_header: {header:?} is not a header name"));
        }

        if header.to_ascii_lowercase().starts_with("x-muru-") {
            return Err(
                "sendfile_header: X-Muru-Sendfile is always honored; name the other header"
                    .to_owned(),
            );
        }
    }

    Ok(())
}

/// Where a release's `sendfile_roots` entry is (section 4.9), with the
/// place Muru provides that it lies in: a relative one or `source:` in
/// the release's source directory (issue 900), `media:` in the
/// application's media part (issue 849) and a named place where it is
/// bound (issue 1030), or why it is nowhere. A named place that leads
/// into the release's built static files is refused as `static:` is.
pub fn resolve_root(
    root: &str,
    source: &std::path::Path,
    provided: &places::Provided<'_>,
) -> Result<(std::path::PathBuf, places::Base), String> {
    let place = places::Place::parse_in(root, Some(source))?;
    let (path, base) = place.resolve_base(source, provided)?;

    if base == places::Base::Static {
        return Err(format!(
            "{root:?} names the release's built static files, which a [[tool.muru.static]] \
             entry serves"
        ));
    }

    Ok((path, base))
}

/// [`resolve_root`], or nowhere for a root that names a place the
/// release does not have.
pub fn sendfile_root(
    root: &str,
    source: &std::path::Path,
    provided: &places::Provided<'_>,
) -> Option<std::path::PathBuf> {
    resolve_root(root, source, provided)
        .ok()
        .map(|(path, _)| path)
}

/// The release's roots as the edge takes them for a managed server:
/// each absolute, a relative one taken from the source, `media:` from
/// the media part and a named place from where it is bound.
pub fn sendfile_root_paths(
    roots: &[String],
    source: &std::path::Path,
    provided: &places::Provided<'_>,
) -> Vec<String> {
    roots
        .iter()
        .filter_map(|root| sendfile_root(root, source, provided))
        .map(|path| path.display().to_string())
        .collect()
}

/// A mount's roots as its workers take them (issue 849): those of
/// [`sendfile_root_paths`], and the media part, a root of every mount by
/// default when the application has one.
pub fn worker_root_paths(
    roots: &[String],
    source: &std::path::Path,
    provided: &places::Provided<'_>,
) -> Vec<String> {
    let mut paths = sendfile_root_paths(roots, source, provided);

    if let Some(dirs) = provided.data {
        let media = dirs.media.display().to_string();

        if !paths.contains(&media) {
            paths.push(media);
        }
    }

    paths
}

/// The roots among `roots` that lie in the media part through a named
/// place (issue 1030), which are marked with the application's user as
/// the media part itself is under a root daemon.
pub fn media_root_paths(
    roots: &[String],
    source: &std::path::Path,
    provided: &places::Provided<'_>,
) -> Vec<String> {
    roots
        .iter()
        .filter_map(|root| resolve_root(root, source, provided).ok())
        .filter(|(_, base)| *base == places::Base::Media)
        .map(|(path, _)| path.display().to_string())
        .collect()
}

/// An upstream's `sendfile_roots` as the edge takes them (issue 1030):
/// an absolute path as it is written, and a reference to one of the
/// daemon's machine-wide places from where it is, or why not.
pub fn upstream_root(
    root: &str,
    shared: &BTreeMap<String, places::Named>,
) -> Result<std::path::PathBuf, String> {
    if places::reference(root).is_none() {
        return Ok(std::path::PathBuf::from(root));
    }

    let provided = places::Provided {
        named: Some(shared),
        ..Default::default()
    };

    match places::Place::parse_in(root, None)? {
        place @ places::Place::Named(..) => place.resolve(std::path::Path::new("/"), &provided),
        _ => Err(format!(
            "{root:?}: an upstream's root is an absolute path or a place of the daemon's \
             [places] table"
        )),
    }
}

/// Check that each relative or `source:` `sendfile_roots` entry is a
/// directory in the release's source (section 4.9), as a static entry's
/// directory must be: a root that travels with the project is part of the
/// release. An absolute root is the operator's, and may be made or
/// mounted later.
pub fn check_sendfile_dirs(roots: &[String], source: &std::path::Path) -> Result<(), String> {
    for (root, within) in roots.iter().filter_map(|root| {
        let within = places::Place::parse(root).ok()?.in_source()?;
        Some((root, within))
    }) {
        let path = source.join(within);

        if !path.is_dir() {
            return Err(format!(
                "sendfile_roots: {root:?} is not a directory in {}",
                source.display()
            ));
        }
    }

    Ok(())
}

/// Check an `[upstream.NAME]` table: the addresses, the protocol, the
/// TLS and health settings and the durations. Whether the CA file is
/// readable is for the daemon to check.
pub fn check_upstream(table: &Upstream) -> Result<(), String> {
    if table.addresses.is_empty() {
        return Err("addresses names nowhere".to_owned());
    }

    // An upstream has no source for a relative root to be in, which is
    // said before a relative one is read as a release's would be.

    // Its roots are the operator's (issue 1030): absolute, or a place
    // of the daemon's machine-wide table, which the daemon resolves.

    for root in &table.sendfile_roots {
        if root.trim().is_empty() || root.contains('\0') {
            return Err(format!("sendfile_roots: {root:?} names no directory"));
        }

        match places::reference(root) {
            Some(_) => {
                let place = places::Place::parse_in(root, None)
                    .map_err(|error| format!("sendfile_roots: {error}"))?;

                if place.named().is_none() {
                    return Err(format!(
                        "sendfile_roots: {root:?}: an upstream belongs to no application, so its \
                         root is an absolute path or a place of the daemon's [places] table"
                    ));
                }
            }
            None if root.starts_with('/') => {}
            None => {
                return Err(format!("sendfile_roots: {root:?} must be an absolute path"));
            }
        }
    }

    check_sendfile(&[], table.sendfile_header.as_deref())?;

    for address in &table.addresses {
        parse_upstream_address(address).map_err(|error| format!("addresses: {error}"))?;
    }

    let protocol = table.protocol.as_deref().unwrap_or("http1");

    if !UPSTREAM_PROTOCOLS.contains(&protocol) {
        return Err(format!(
            "protocol must be http1, h2c or h2, not {protocol:?}"
        ));
    }

    if protocol == "h2c" && table.tls.is_some() {
        return Err("h2c is HTTP/2 in the clear; use h2 with tls".to_owned());
    }

    if let Some(ca) = table.tls.as_ref().and_then(|tls| tls.ca.as_deref())
        && !ca.starts_with('/')
    {
        return Err(format!("tls.ca: {ca:?} must be an absolute path"));
    }

    if let Some(text) = &table.connect_timeout
        && let Err(error) = parse_duration(text)
    {
        return Err(format!("connect_timeout: {error}"));
    }

    if let Some(health) = &table.health {
        if let Some(path) = &health.path
            && !path.starts_with('/')
        {
            return Err(format!("health.path {path:?} must start with /"));
        }

        for (name, text) in [
            ("interval", &health.interval),
            ("timeout", &health.timeout),
            ("eject_for", &health.eject_for),
        ] {
            if let Some(text) = text
                && let Err(error) = parse_duration(text)
            {
                return Err(format!("health.{name}: {error}"));
            }
        }

        for (name, count) in [
            ("unhealthy_after", health.unhealthy_after),
            ("healthy_after", health.healthy_after),
        ] {
            if count == Some(0) {
                return Err(format!("health.{name} must be at least 1"));
            }
        }
    }

    Ok(())
}

/// An application's table and its releases.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Releases by identifier.
    #[serde(default)]
    pub release: BTreeMap<String, Release>,
    /// The release that serves the application's traffic, a declared one
    /// or one the daemon has (section 10.4). The other releases an apply
    /// adds are started held, and naming a release the daemon has
    /// promotes it. An apply that adds more than one release of the
    /// application needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the one release an apply adds, else the one that serves"))]
    pub serving: Option<String>,
    /// Scheduled capacity (section 7.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub schedule: Vec<CapacitySchedule>,
    /// The user the application's hosts and workers run as, when the
    /// daemon runs as root (section 10.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the daemon's own user"))]
    pub user: Option<String>,
    /// The group, else the user's primary group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the user's primary group"))]
    pub group: Option<String>,
    /// The file creation mask, in octal, for example 027.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the daemon's own umask"))]
    pub umask: Option<String>,
    /// Which applications' scale-ups the node's budget admits first, the
    /// highest first (section 7.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub priority: Option<i32>,
    /// The most the application may have for a request (section 4.6):
    /// caps on what its releases ask, in place of its virtual host's
    /// `limits` and within the daemon's `[limits]`. A route's own are
    /// used in their place. They apply to the releases that serve, with
    /// no new release. `max_queued_requests` is the application's own
    /// limit and not a cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AppLimits>,
    /// Which of the application's requests the access log writes: those
    /// that match one of these request filters, in place of its virtual
    /// host's and the `[logs]` table's. A `path:` entry is compared with
    /// the path the application sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "its virtual host's, or the `[logs]` table's"))]
    pub access_log: Option<FilterNames>,
    /// The application's requests the access log leaves out, by request
    /// filter, besides those its virtual host and the `[logs]` table
    /// leave out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_log_exclude: Vec<String>,
    /// The application's data directory, shared by every release, an
    /// absolute path; its media and uploads parts are made in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "STATE/data/APP"))]
    pub data_dir: Option<String>,
    /// The media part, the one part ever served, a relative one taken
    /// from `data_dir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "media"))]
    pub media_dir: Option<String>,
    /// The uploads part, never served, a relative one taken from
    /// `data_dir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "uploads"))]
    pub uploads_dir: Option<String>,
    /// Where the application's named places are on this node, by name,
    /// for every release of it: an absolute path, a path relative to the
    /// file's directory or a place reference, or a table with `path`,
    /// `create` and `mode`. Over the daemon's own `[places]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<String, places::Binding>,
    /// The values of the application's named values on this node, by
    /// name, for every release of it, each in place of the one the
    /// project's `[tool.muru.vars]` declares: text in which
    /// `${place:NAME}` is a place's absolute path, `${var:NAME}` another
    /// named value, `${app:NAME}` the application, by `name`, `release`,
    /// `revision` or `deployment`, and `$$` a `$`. Over the daemon's own
    /// `[vars]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// Environment variables every release deployed after this is
    /// applied takes, over the source's `[tool.muru.env]` and under the
    /// release's own; a secret is given by reference, never by value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// Worker processes for every release, over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else 1"))]
    pub processes: Option<usize>,
    /// Application threads per worker for every release, over the
    /// source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else 4"))]
    pub threads: Option<usize>,
    /// Threads for synchronous code called from an ASGI application, for
    /// every release, over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else 8"))]
    pub sync_threads: Option<usize>,
    /// The event loop a worker runs its ASGI and gRPC applications on, for
    /// every release, over the source's (section 6.6). It does nothing in
    /// a worker that serves only WSGI.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else asyncio"))]
    pub event_loop: Option<EventLoop>,
    /// Requests an ASGI worker's event loop takes at once, for every
    /// release, over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else 1000"))]
    pub concurrency: Option<usize>,
    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms, for every release, over the
    /// source's. A value the application's own code sets holds over it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else Python's own, 5ms"))]
    pub switch_interval: Option<String>,
    /// Requests a worker serves before it is replaced, for every release,
    /// over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else never"))]
    pub max_requests: Option<u64>,
    /// How long a worker lives before it is replaced, for every release,
    /// over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else never"))]
    pub max_lifetime: Option<String>,
    /// How many workers a group may run over its count while workers are
    /// swapped, for every release, over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else 1"))]
    pub max_surge: Option<u32>,
    /// How many workers a group may run under its count while workers
    /// are swapped, for every release, over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the source's, else 0"))]
    pub max_unavailable: Option<u32>,
    /// How many of the application's releases are kept beside the one
    /// that serves and the one a rollback restores. After a release
    /// takes all of the application's traffic the daemon removes the
    /// older ones, as `muructl release prune --keep` does, with their
    /// logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the daemon's keep_releases, else every release is kept"))]
    pub keep_releases: Option<u32>,
    /// The host's timeouts for every release, each over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeouts: Option<HostTimeouts>,
    /// The memory policy for every release, each key over the source's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    /// What this node changes of the services the application's
    /// releases declare (section 9.17), by the service's name: every
    /// release deployed after this is applied takes them over its own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service: BTreeMap<String, ServiceOverride>,
    /// Client classes for this application alone (section 4.14): rules
    /// tried, before the project's own, for a request to it that the
    /// node's rules left `default`. A class here takes the place of the
    /// project's class of the same name. A list file is taken from this
    /// file's directory and read again when it changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_class: Vec<ClientClass>,
    /// Request filters for this application alone: names for some of its
    /// requests, which its `access_log` and `access_log_exclude` and the
    /// lists of `muructl requests APP --follow` choose them by. One here
    /// takes the place of the project's filter of its name, and one the
    /// node defines the place of both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_filter: Vec<RequestFilter>,
    /// Where the secrets the application's project names are kept on
    /// this node, by the secret's name: a store of the daemon's file and
    /// a key in it. Every release deployed after this is applied takes
    /// them. A secret with no entry here is found by the daemon's
    /// `[secrets.default]`, and with neither the release is refused.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, SecretRef>,
}

/// What a node's operator changes of a service a project declares, the
/// `[app.NAME.service.SERVICE]` table: the keys that are the node's to
/// decide. The command is the release's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceOverride {
    /// Whether the service starts with its release on this node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autostart: Option<bool>,
    /// How many copies of the command run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instances: Option<u32>,
    /// What happens when an instance exits, in place of the project's
    /// table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<Restart>,
    /// How long an instance asked to stop has before it is killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_timeout: Option<String>,
    /// Whether the service runs on while the application's host is
    /// stopped for idleness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_idle: Option<ServiceIdle>,
    /// Variables over the service's own, by name: a value, a secret
    /// reference, a place or a template.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
}

/// The keys of a `[app.NAME.service.SERVICE]` table.
pub const SERVICE_OVERRIDE_KEYS: [&str; 6] = [
    "autostart",
    "instances",
    "restart",
    "stop_timeout",
    "on_idle",
    "env",
];

impl ServiceOverride {
    /// Whether nothing is set.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Check what can be refused before a release takes it.
    pub fn check(&self) -> Result<(), String> {
        if self.instances == Some(0) {
            return Err("instances must be at least 1".to_owned());
        }

        if let Some(restart) = &self.restart {
            check_restart(restart)?;
        }

        if let Some(text) = &self.stop_timeout {
            let duration =
                parse_duration(text).map_err(|error| format!("stop_timeout: {error}"))?;

            if duration.is_zero() {
                return Err("stop_timeout must be longer than nothing".to_owned());
            }
        }

        for name in self.env.keys() {
            if !valid_env_name(name) {
                return Err(format!("env: {name:?} is not a variable name"));
            }
        }

        Ok(())
    }

    /// These settings with `over`'s laid on them, a variable by its name.
    pub fn with(&self, over: &Self) -> Self {
        let mut env = self.env.clone();
        env.extend(over.env.clone());

        Self {
            autostart: over.autostart.or(self.autostart),
            instances: over.instances.or(self.instances),
            restart: over.restart.clone().or_else(|| self.restart.clone()),
            stop_timeout: over
                .stop_timeout
                .clone()
                .or_else(|| self.stop_timeout.clone()),
            on_idle: over.on_idle.or(self.on_idle),
            env,
        }
    }

    /// Lay the settings over a service's table, and give the keys that
    /// were set.
    pub fn apply(&self, table: &mut Service) -> Vec<String> {
        let mut given = Vec::new();

        if let Some(autostart) = self.autostart {
            table.autostart = Some(autostart);
            given.push("autostart".to_owned());
        }

        if let Some(instances) = self.instances {
            table.instances = Some(instances);
            given.push("instances".to_owned());
        }

        if let Some(restart) = &self.restart {
            table.restart = Some(restart.clone());
            given.push("restart".to_owned());
        }

        if let Some(stop_timeout) = &self.stop_timeout {
            table.stop_timeout = Some(stop_timeout.clone());
            given.push("stop_timeout".to_owned());
        }

        if let Some(on_idle) = self.on_idle {
            table.on_idle = Some(on_idle);
            given.push("on_idle".to_owned());
        }

        for (name, value) in &self.env {
            table.env.insert(name.clone(), value.clone());
            given.push(format!("env.{name}"));
        }

        given
    }
}

impl App {
    /// Whether the table sets any of the application's own settings:
    /// every key but its releases and its schedules, which add up across
    /// the files of an apply where these are declared in one.
    pub fn sets_own(&self) -> bool {
        // Destructured in full, so that a key added to the table is
        // counted here or this does not compile (issue 925).

        let Self {
            release: _,
            schedule: _,
            serving,
            user,
            group,
            umask,
            priority,
            limits,
            access_log,
            access_log_exclude,
            data_dir,
            media_dir,
            uploads_dir,
            places,
            vars,
            env,
            processes,
            threads,
            sync_threads,
            event_loop,
            concurrency,
            switch_interval,
            max_requests,
            max_lifetime,
            max_surge,
            max_unavailable,
            keep_releases,
            timeouts,
            memory,
            service,
            client_class,
            request_filter,
            secrets,
        } = self;

        serving.is_some()
            || user.is_some()
            || group.is_some()
            || umask.is_some()
            || priority.is_some()
            || limits.is_some()
            || access_log.is_some()
            || !access_log_exclude.is_empty()
            || data_dir.is_some()
            || media_dir.is_some()
            || uploads_dir.is_some()
            || !places.is_empty()
            || !vars.is_empty()
            || !env.is_empty()
            || processes.is_some()
            || threads.is_some()
            || sync_threads.is_some()
            || event_loop.is_some()
            || concurrency.is_some()
            || switch_interval.is_some()
            || max_requests.is_some()
            || max_lifetime.is_some()
            || max_surge.is_some()
            || max_unavailable.is_some()
            || keep_releases.is_some()
            || timeouts.is_some()
            || memory.is_some()
            || !service.is_empty()
            || !client_class.is_empty()
            || !request_filter.is_empty()
            || !secrets.is_empty()
    }

    /// Take another table's own settings in place of this one's, and give
    /// back its releases and its schedules, which the caller adds.
    fn take_own(&mut self, other: Self) -> (BTreeMap<String, Release>, Vec<CapacitySchedule>) {
        let Self {
            release,
            schedule,
            serving,
            user,
            group,
            umask,
            priority,
            limits,
            access_log,
            access_log_exclude,
            data_dir,
            media_dir,
            uploads_dir,
            places,
            vars,
            env,
            processes,
            threads,
            sync_threads,
            event_loop,
            concurrency,
            switch_interval,
            max_requests,
            max_lifetime,
            max_surge,
            max_unavailable,
            keep_releases,
            timeouts,
            memory,
            service,
            client_class,
            request_filter,
            secrets,
        } = other;

        self.serving = serving;
        self.user = user;
        self.group = group;
        self.umask = umask;
        self.priority = priority;
        self.limits = limits;
        self.access_log = access_log;
        self.access_log_exclude = access_log_exclude;
        self.data_dir = data_dir;
        self.media_dir = media_dir;
        self.uploads_dir = uploads_dir;
        self.places = places;
        self.vars = vars;
        self.env = env;
        self.processes = processes;
        self.threads = threads;
        self.sync_threads = sync_threads;
        self.event_loop = event_loop;
        self.concurrency = concurrency;
        self.switch_interval = switch_interval;
        self.max_requests = max_requests;
        self.max_lifetime = max_lifetime;
        self.max_surge = max_surge;
        self.max_unavailable = max_unavailable;
        self.keep_releases = keep_releases;
        self.timeouts = timeouts;
        self.memory = memory;
        self.service = service;
        self.client_class = client_class;
        self.request_filter = request_filter;
        self.secrets = secrets;

        (release, schedule)
    }
}

/// The host's timeouts an application's table sets for its releases:
/// those of a release's `timeouts` table that a deploy flag can set, and
/// not the limits on the requests the edge serves, which belong to a
/// release, a route or a virtual host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HostTimeouts {
    /// How long a request may run in a worker before it is interrupted
    /// by raising `muru.RequestTimeout` in its thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_timeout: Option<String>,
    /// How long a request may run in a worker before the worker is
    /// replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_timeout: Option<String>,
    /// How long a worker being replaced is given to finish its other
    /// requests before it is told to stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_drain_grace: Option<String>,
    /// How long a worker told to stop is given before it is killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutdown_timeout: Option<String>,
    /// How long a worker told to stop keeps its open WebSockets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket_drain_grace: Option<String>,
    /// How long a worker has for its shutdown work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_grace: Option<String>,
    /// How long an ASGI worker's event loop may go without running
    /// before the worker is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_stall_timeout: Option<String>,
    /// How long a worker may go with no thread running Python before it
    /// is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gil_stall_timeout: Option<String>,
    /// How long a start may take: the host loading the application, and
    /// each worker from its fork to its first report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_timeout: Option<String>,
}

/// The `[metrics]` table (section 11.1): where the daemon serves the
/// Prometheus exposition, and what it measures for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Metrics {
    /// The address `/metrics` is served on, an internal one such as
    /// 127.0.0.1:9464; not served when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    /// Whether the CPU time of each request on an application thread is
    /// measured, for the metrics, the access log and the records of
    /// requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub request_cpu: Option<bool>,
}

/// A declarative configuration file as `muructl apply` reads it and
/// `muructl deployment export` writes it (section 10.4): listeners and limits,
/// which belong to the daemon's own file, and applications with their
/// releases.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// The deployment the file's tables belong to: a named set of
    /// applications, hosts, routes and the rest that is applied, pruned
    /// and removed together. Files with the same name are one deployment.
    /// A key of applied files alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "default"))]
    pub deployment: Option<String>,
    /// Whether `muructl deploy` deploys a snapshot of the source: the
    /// project's files packed as `muructl source pack` packs them and
    /// stored by the daemon, which the release runs from, in place of
    /// the source directory itself. `--snapshot` and `--no-snapshot`
    /// say so for one deploy. A key of the `muru.deploy.toml` that
    /// `muructl deploy` reads alone; `muructl apply` does nothing with
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub snapshot: Option<bool>,
    /// How the daemon itself runs (ADR 0026).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon: Option<Daemon>,
    /// uv and interpreter installs (section 8.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Tools>,
    /// Listeners.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listener: Vec<Listener>,
    /// Limits in force everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
    /// Trusted proxies and the headers taken from them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<Proxy>,
    /// How responses are compressed (section 4.17).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// Custom error pages (section 4.12), by status or status:reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_pages: BTreeMap<String, ErrorPage>,
    /// Replace the application's own error responses with error pages
    /// (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_override: Option<ErrorOverride>,
    /// Secret stores (section 10.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<Secrets>,
    /// Named places every application on the node may use, by name,
    /// from the daemon's own file: an absolute path, a path
    /// relative to the file's directory or a reference to another of the
    /// table's places, or a table with `path`, `create` and `mode`. An
    /// application's own `[app.NAME.places]` replaces one of the same
    /// name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<String, places::Binding>,
    /// Named values every application on the node may use, by name,
    /// from the daemon's own file: text in which `${var:NAME}` is
    /// another value of the table, `${place:NAME}` the absolute path of
    /// a place of the `[places]` table, `${app:NAME}` the application
    /// that uses the value, by `name`, `release`, `revision` or
    /// `deployment`, and `$$` a `$`. An application's own
    /// `[app.NAME.vars]` replaces one of the same name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// Log rotation and the access log (sections 11.2 and 11.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<Logs>,
    /// Python logging defaults for every release, under each
    /// application's and release's own (section 11.4), from the daemon's
    /// own file. Read when a host starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logging: Option<Logging>,
    /// What SIGTERM means to the daemon, and how a shutdown runs (section
    /// 13.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shutdown: Option<Shutdown>,
    /// The metrics listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<Metrics>,
    /// How long events are kept, and the event sinks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Events>,
    /// The dashboard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashboard: Option<Dashboard>,
    /// The overlays' external trigger (section 9.10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_webhook: Option<OverlayWebhook>,
    /// Virtual hosts by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub host: BTreeMap<String, Host>,
    /// Client classification rules, in order (section 4.14), from the
    /// daemon's own file or an applied one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_class: Vec<ClientClass>,
    /// Request filters (section 11.2): names for some requests, which
    /// `access_log`, `access_log_exclude` and the lists of `muructl
    /// requests --follow` choose them by, from the daemon's own file or
    /// an applied one. A filter here is for every application, and takes
    /// the place of one of its name that an application or its project
    /// defines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_filter: Vec<RequestFilter>,
    /// Rate limits by name (section 4.15), from the daemon's own file or
    /// an applied one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rate_limit: BTreeMap<String, RateLimit>,
    /// Overlays by name (section 9.10): partial configuration laid over
    /// the routes and applications while active.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overlay: BTreeMap<String, Overlay>,
    /// Named conditions over Muru's own signals (section 9.10), from the
    /// daemon's own file or an applied one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub condition: BTreeMap<String, Condition>,
    /// Routes, in the order written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route: Vec<Route>,
    /// HTTP upstreams by name (section 4.13).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub upstream: BTreeMap<String, Upstream>,
    /// Services by name (section 9.17): commands the daemon keeps
    /// running.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub service: BTreeMap<String, Service>,
    /// Applications by name.
    #[serde(default)]
    pub app: BTreeMap<String, App>,
}

impl Document {
    /// The document as TOML.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    /// Parse a document, with unknown keys and wrong types reported the
    /// way toml reports them, with their line.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|error| error.to_string())
    }

    /// The tables of the daemon's own configuration this document holds,
    /// as a message names them: `[limits]`, `[[listener]]`. An applied
    /// file may hold none (ADR 0079).
    pub fn daemon_tables(&self) -> Vec<&'static str> {
        // Destructured in full, so that a table added to the document is
        // given to one file or the other here, or this does not compile.

        let Self {
            deployment: _,
            snapshot: _,
            daemon,
            tools,
            listener,
            limits,
            proxy,
            compression,
            error_pages,
            error_override,
            secrets,
            places,
            vars,
            logs,
            logging,
            shutdown,
            metrics,
            events,
            dashboard,
            overlay_webhook,
            host: _,
            client_class: _,
            request_filter: _,
            rate_limit: _,
            overlay: _,
            condition: _,
            route: _,
            upstream: _,
            service: _,
            app: _,
        } = self;

        [
            ("[daemon]", daemon.is_some()),
            ("[tools]", tools.is_some()),
            ("[[listener]]", !listener.is_empty()),
            ("[limits]", limits.is_some()),
            ("[proxy]", proxy.is_some()),
            ("[compression]", compression.is_some()),
            ("[error_pages]", !error_pages.is_empty()),
            ("[error_override]", error_override.is_some()),
            ("[secrets]", secrets.is_some()),
            ("[places]", !places.is_empty()),
            ("[vars]", !vars.is_empty()),
            ("[logs]", logs.is_some()),
            ("[logging]", logging.is_some()),
            ("[shutdown]", shutdown.is_some()),
            ("[metrics]", metrics.is_some()),
            ("[events]", events.is_some()),
            ("[dashboard]", dashboard.is_some()),
            ("[overlay_webhook]", overlay_webhook.is_some()),
        ]
        .into_iter()
        .filter_map(|(table, present)| present.then_some(table))
        .collect()
    }

    /// The tables this document holds that say what the daemon serves,
    /// as a message names them: `[app.shop]`, `[[route]]`. The daemon's
    /// own file may hold none (ADR 0079).
    pub fn deployment_tables(&self) -> Vec<String> {
        let mut tables = Vec::new();

        if self.deployment.is_some() {
            tables.push("the deployment key".to_owned());
        }

        tables.extend(self.app.keys().map(|name| format!("[app.{name}]")));
        tables.extend(self.host.keys().map(|name| format!("[host.{name}]")));

        if !self.route.is_empty() {
            tables.push("[[route]]".to_owned());
        }

        tables.extend(
            self.upstream
                .keys()
                .map(|name| format!("[upstream.{name}]")),
        );
        tables.extend(self.service.keys().map(|name| format!("[service.{name}]")));
        tables.extend(self.overlay.keys().map(|name| format!("[overlay.{name}]")));
        tables
    }

    /// Fold another document into this one: its listeners and routes are
    /// appended, its limits replace these when given, and its hosts,
    /// applications and releases are added. A host or a release declared
    /// in both is an error.
    pub fn merge(&mut self, other: Document) -> Result<(), String> {
        // Files are folded together one deployment at a time (ADR 0080),
        // so two names here are a mistake of the caller's.

        match (&self.deployment, &other.deployment) {
            (Some(ours), Some(theirs)) if ours != theirs => {
                return Err(format!(
                    "files of the deployments {ours} and {theirs} cannot be read as one"
                ));
            }
            (None, Some(theirs)) => self.deployment = Some(theirs.clone()),
            _ => {}
        }

        self.listener.extend(other.listener);
        self.route.extend(other.route);
        self.client_class.extend(other.client_class);
        self.request_filter.extend(other.request_filter);

        for (name, limit) in other.rate_limit {
            if self.rate_limit.contains_key(&name) {
                return Err(format!("rate_limit {name} is declared twice"));
            }

            self.rate_limit.insert(name, limit);
        }

        for (name, overlay) in other.overlay {
            if self.overlay.contains_key(&name) {
                return Err(format!("overlay {name} is declared twice"));
            }

            self.overlay.insert(name, overlay);
        }

        for (name, condition) in other.condition {
            if self.condition.contains_key(&name) {
                return Err(format!("condition {name} is declared twice"));
            }

            self.condition.insert(name, condition);
        }

        if other.limits.is_some() {
            self.limits = other.limits;
        }

        if other.daemon.is_some() {
            self.daemon = other.daemon;
        }

        if other.metrics.is_some() {
            self.metrics = other.metrics;
        }

        if other.events.is_some() {
            self.events = other.events;
        }

        if other.dashboard.is_some() {
            self.dashboard = other.dashboard;
        }

        if other.overlay_webhook.is_some() {
            self.overlay_webhook = other.overlay_webhook;
        }

        if other.proxy.is_some() {
            self.proxy = other.proxy;
        }

        if other.compression.is_some() {
            self.compression = other.compression;
        }

        if other.error_override.is_some() {
            self.error_override = other.error_override;
        }

        if other.secrets.is_some() {
            self.secrets = other.secrets;
        }

        if other.logs.is_some() {
            self.logs = other.logs;
        }

        self.error_pages.extend(other.error_pages);

        for (name, host) in other.host {
            if self.host.contains_key(&name) {
                return Err(format!("host {name} is declared twice"));
            }

            self.host.insert(name, host);
        }

        for (name, upstream) in other.upstream {
            if self.upstream.contains_key(&name) {
                return Err(format!("upstream {name} is declared twice"));
            }

            self.upstream.insert(name, upstream);
        }

        for (name, service) in other.service {
            if self.service.contains_key(&name) {
                return Err(format!("service {name} is declared twice"));
            }

            self.service.insert(name, service);
        }

        for (name, app) in other.app {
            let entry = self.app.entry(name.clone()).or_default();

            // An application's own settings are declared in one file
            // (ADR 0082): a second file that sets any of them is refused,
            // as a host declared twice is, where a later file's used to
            // replace an earlier one's in the order of the files' names.

            let sets = app.sets_own();

            if sets && entry.sets_own() {
                return Err(format!(
                    "app {name} has settings declared twice; an application's own settings go \
                     in one file"
                ));
            }

            let (releases, schedules) = if sets {
                entry.take_own(app)
            } else {
                (app.release, app.schedule)
            };

            for (id, release) in releases {
                if entry.release.contains_key(&id) {
                    return Err(format!("release {name}@{id} is declared twice"));
                }

                entry.release.insert(id, release);
            }

            for schedule in schedules {
                if entry.schedule.iter().any(|seen| seen.name == schedule.name) {
                    return Err(format!(
                        "schedule {} of {name} is declared twice",
                        schedule.name
                    ));
                }

                entry.schedule.push(schedule);
            }
        }

        Ok(())
    }
}

/// A port of the run table (section 13.1): a number, or `auto` for a
/// free one, as the `--port` and `--https-port` flags take it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RunPort {
    /// A port number.
    Number(u16),
    /// `auto`, the only word accepted.
    Named(String),
}

impl RunPort {
    /// Whether this is `auto`.
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Named(name) if name.eq_ignore_ascii_case("auto"))
    }
}

/// The `[tool.muru.build]` table (section 8.2): when and how the
/// release's environment is built from the lock. `when` is read by
/// `muructl run` and the daemon alike; the rest describes the deployment
/// flavor, which development ignores.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// When an environment is built: `auto` builds a missing one and
    /// leaves an existing one alone, `always` builds on every start and on
    /// a lock change, `never` builds nothing. `muructl serve` never builds
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`auto`; `never` under `muructl run --public`"))]
    pub when: Option<BuildWhen>,
    /// Extras the deployment environment includes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<String>,
    /// Dependency groups beyond the defaults; dev is never included.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// Allow sdists to be built on the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub source_builds: Option<bool>,
    /// Compile bytecode at build time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub compile_bytecode: Option<bool>,
}

/// Where compiled bytecode goes for a daemon-managed release (section
/// 8.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Bytecode {
    /// A writable directory of the release's own under the state
    /// directory, so nothing lands in the source tree (the default).
    #[default]
    Redirect,
    /// `__pycache__` beside the source, as Python does by default; what a
    /// release with precompiled bytecode uses.
    Source,
    /// No bytecode is written.
    Off,
}

impl Bytecode {
    /// The value as the file spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Bytecode::Redirect => "redirect",
            Bytecode::Source => "source",
            Bytecode::Off => "off",
        }
    }
}

impl std::str::FromStr for Bytecode {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "redirect" => Ok(Bytecode::Redirect),
            "source" => Ok(Bytecode::Source),
            "off" => Ok(Bytecode::Off),
            other => Err(format!(
                "{other} is not a bytecode setting: redirect, source or off"
            )),
        }
    }
}

/// When an environment is built (section 8.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BuildWhen {
    /// Build a missing environment; leave an existing one alone at start,
    /// and under `muructl run` build when the lock changes.
    #[default]
    Auto,
    /// Build before every start too.
    Always,
    /// Build nothing.
    Never,
}

impl BuildWhen {
    /// The value as the file spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            BuildWhen::Auto => "auto",
            BuildWhen::Always => "always",
            BuildWhen::Never => "never",
        }
    }
}

impl std::str::FromStr for BuildWhen {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "auto" => Ok(BuildWhen::Auto),
            "always" => Ok(BuildWhen::Always),
            "never" => Ok(BuildWhen::Never),
            other => Err(format!(
                "{other} is not a build mode: auto, always or never"
            )),
        }
    }
}

/// What muru.local.toml holds (section 13.1): the `[run]` table, and a
/// `[build]` table whose `when` key development reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalFile {
    /// The `[run]` table.
    pub run: RunSettings,
    /// `when` from the `[build]` table, if given.
    pub build_when: Option<BuildWhen>,
    /// The `[[instrumentation]]` entries, which come before the
    /// project's (section 6.15).
    pub instrumentation: Vec<Instrumentation>,
    /// `tracing` (section 11.6), which takes the place of the project's
    /// for this machine's runs.
    pub tracing: Option<Tracing>,
    /// `lazy_imports` (section 6.17), which takes the place of the
    /// project's for this machine's runs.
    pub lazy_imports: Option<bool>,
    /// `import_report` (section 6.18), likewise.
    pub import_report: Option<bool>,
    /// `instance` (section 13.8): the named instance the commands run in
    /// this checkout reach, a fact about this machine alone.
    pub instance: Option<String>,
    /// The `[places]` table (issue 1030): where the project's named
    /// places are on this machine, over the project's run table's.
    pub places: BTreeMap<String, places::Binding>,
    /// The `[vars]` table (issue 1042): the values of the project's
    /// named values on this machine, over the project's run table's.
    pub vars: BTreeMap<String, String>,
    /// The `[[static]]` entries (issue 1158): directories of files this
    /// machine's runs serve, each in place of the project's entry with
    /// the same path prefix or added to them. A `dir` may be an absolute
    /// path, since the file is one machine's.
    pub static_dirs: Vec<StaticDir>,
    /// The `[[client_class]]` rules (issue 1172): classes for this
    /// machine's runs, tried before the project's own, each in place of
    /// the project's class of the same name.
    pub client_class: Vec<ClientClass>,
    /// The `[[request_filter]]` tables (issue 1422), each in place of
    /// the project's filter of the same name.
    pub request_filter: Vec<RequestFilter>,
    /// The `[secrets]` table (issue 1185): where the secrets the project
    /// names come from on this machine, by the secret's name.
    pub secrets: BTreeMap<String, SecretBinding>,
}

/// What `instance` in a project's committed file is told: which daemon a
/// checkout uses belongs to one machine.
const INSTANCE_IS_LOCAL: &str = "instance is a key of muru.local.toml alone, since which \
                                 daemon a checkout reaches is a fact about one machine; move it \
                                 there";

/// The `instance` key of a muru.local.toml in `dir`, read on its own, so
/// that a command which only needs to know where to connect is not
/// stopped by a mistake elsewhere in the file, which `muructl run`
/// reports. None when there is no file or no key.
pub fn local_instance(dir: &Path) -> Result<Option<(PathBuf, String)>, String> {
    let path = dir.join(LOCAL_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let document: toml::Table = toml::from_str(&text)
        .map_err(|error| format!("{}: {}", path.display(), error.message()))?;

    match document.get("instance") {
        None => Ok(None),
        Some(toml::Value::String(name)) => {
            check_instance_name(name).map_err(|error| format!("{}: {error}", path.display()))?;
            Ok(Some((path, name.clone())))
        }
        Some(_) => Err(format!(
            "{}: instance is the name of an instance, a string",
            path.display()
        )),
    }
}

/// Check the name `instance` gives: 1 to 24 lowercase letters, digits
/// and hyphens, starting with a letter, as instance names are.
fn check_instance_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 24
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .chars()
            .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-');

    if valid {
        Ok(())
    } else {
        Err(format!(
            "instance {name:?} is not an instance name: 1 to 24 lowercase letters, digits and \
             hyphens, starting with a letter"
        ))
    }
}

/// The `[tool.muru.run]` table of a pyproject.toml, or `[run]` in a
/// muru.toml and
/// in muru.local.toml (section 13.1): how `muructl run` serves this
/// project, with a key for each flag of the command that describes the
/// serving rather than the application. The daemon ignores it. Lists add
/// across the layers, as a list flag adds to a key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunSettings {
    /// The HTTP port, or `auto`. Not used by a detour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 8080))]
    pub port: Option<RunPort>,
    /// Serve HTTPS beside HTTP. Not used by a detour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub https: Option<bool>,
    /// Serve HTTPS alone, HTTP redirecting to it. Not used by a detour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub https_only: Option<bool>,
    /// The HTTPS port, or `auto`. Not used by a detour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`8443`, or `auto` when `port` is"))]
    pub https_port: Option<RunPort>,
    /// A certificate chain to serve, relative to the project, with
    /// `tls_key`; or `"certs:NAME"`, an entry of the certificate store
    /// in the user state directory, alone. Not used by a detour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_cert: Option<String>,
    /// Its private key, relative to the project. Not used by a detour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_key: Option<String>,
    /// Names the development certificate covers besides localhost. Not
    /// used by a detour, which takes the daemon's host names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
    /// Reload on changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub reload: Option<bool>,
    /// Start the project's services that start automatically beside the
    /// application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub services: Option<bool>,
    /// Directories watched, relative to the project; the project when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload_dirs: Vec<String>,
    /// Patterns watched besides `**/*.py`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload_include: Vec<String>,
    /// Patterns that never trigger a reload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reload_exclude: Vec<String>,
    /// Which requests the access log writes: those that match one of
    /// these request filters, such as `errors`, `slow` or `path:/api`, or
    /// `all` (the default) or `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "all"))]
    pub access_log: Option<FilterNames>,
    /// A file the access log's JSON lines go to in place of the terminal,
    /// relative to the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_log_file: Option<String>,
    /// The requests left out of the access log, by request filter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_log_exclude: Vec<String>,
    /// What the access log keeps of each request's query string: `keep`
    /// (the default), `mask` (secret parameters' values as `***`) or
    /// `drop` (the path alone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub access_log_query: Option<String>,
    /// The dashboard's address, or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`127.0.0.1:8081`; off under `--public`"))]
    pub dashboard: Option<String>,
    /// Whether responses are compressed; `false` is `--no-compression`.
    /// Not used by a detour, whose responses the daemon's edge compresses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub compression: Option<bool>,
    /// Whether the CPU time of each request on an application thread is
    /// measured; `false` is `--no-request-cpu`. Not used by a detour,
    /// whose requests the daemon's edge asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub request_cpu: Option<bool>,
    /// Whether the edge inserts the development toolbar into the run's
    /// HTML pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub toolbar: Option<bool>,
    /// Whether every line on the terminal carries the full UTC time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub timestamps: Option<bool>,
    /// Tracing with wrapture for `muructl run`, as a boolean or a table
    /// with `config`, in place of the project's `tracing`. The daemon and
    /// `muructl serve` take the project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracing: Option<Tracing>,
    /// Whether `muructl run` records the import report of each load, in
    /// place of the project's `import_report`. The daemon and `muructl
    /// serve` take the project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import_report: Option<bool>,
    /// A `.env` file whose variables the run starts with, relative to the
    /// project. Its values override `[tool.muru.env]`. None is read unless
    /// this names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file: Option<String>,
    /// Start the application's host, workers, commands and services from
    /// a clean environment: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`,
    /// `LC_*`, `TZ` and `TMPDIR`, what `pass_env` names, the project's
    /// `env` and what Muru sets, in place of everything `muructl run` was
    /// started with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub clean_env: Option<bool>,
    /// Variables of the environment `muructl run` was started with that
    /// a clean environment lets through. Each is a name, or a name with
    /// a `*` suffix such as `AWS_*`. Applied only with `clean_env`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_env: Vec<String>,
    /// The application's data directory, shared by every run of the
    /// project, a relative one taken from the project; its media and
    /// uploads parts are made in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend(
        "x-default" = "runs/NAME-HASH/data in the user state directory, never in the project"
    ))]
    pub data_dir: Option<String>,
    /// Where the project's named places are for every checkout's run, by
    /// name: a relative path in the project or a place reference, never
    /// an absolute path, or a table with `path`, `create` and `mode`. A
    /// key of the project's own run table; in muru.local.toml the table
    /// is `[places]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<String, places::Binding>,
    /// The values of the project's named values for every checkout's
    /// run, by name, each in place of the one `[tool.muru.vars]`
    /// declares: text in which `${place:NAME}` is a place's absolute
    /// path, `${var:NAME}` another named value, `${app:NAME}` the
    /// application, by `name`, `release`, `revision` or `deployment`,
    /// and `$$` a `$`. A key of the project's own run table; in muru.local.toml the table is
    /// `[vars]`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// The most the application may have for a request on this machine
    /// (section 4.6): caps on what it asks in its own table and its
    /// requests rules, which `--max-body-size` and `--timeout` set for
    /// one run. A table of muru.local.toml alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<RequestCaps>,
    /// The quick tunnel `muructl run --tunnel` starts (section 13.17):
    /// who may use its public address and how its agent is run. The
    /// table configures the tunnel and never starts one, which only the
    /// flag does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<RunTunnel>,
}

/// Who may use the public address of a run's tunnel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TunnelAccess {
    /// Whoever entered by an entry link, and anyone for `open_paths`.
    #[default]
    Link,
    /// Anyone who has the address.
    Open,
}

words!(TunnelAccess { Link => "link", Open => "open" });

/// The agent that makes a tunnel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TunnelProvider {
    /// Cloudflare's `cloudflared`: a quick tunnel for a run, and a named
    /// tunnel, given by its token, for the daemon and `muructl serve`.
    #[default]
    Cloudflared,
}

words!(TunnelProvider { Cloudflared => "cloudflared" });

/// A flag of `cloudflared` that is Muru's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TunnelFlag {
    /// Every name cloudflared takes the flag by, without dashes, the
    /// one it is known by first.
    pub names: &'static [&'static str],
    /// The environment variable cloudflared reads the flag from when it
    /// is not on the command line, when it has one.
    pub variable: Option<&'static str>,
}

/// The flags of `cloudflared` that are Muru's (section 13.17, issues
/// 1333 and 1335). No tunnel's `args` may give one: cloudflared keeps
/// the last value of a flag given twice, and `args` follow Muru's own
/// arguments, so one of these in `args` would replace what Muru chose.
/// And the agent's environment has none of their variables, which
/// would set a flag Muru left off the command line.
///
/// The first four are those Muru writes on every command line, and
/// `config` it writes to keep a configuration file of the machine out.
/// The rest it keeps unset or sets for some tunnels: where requests are
/// sent (`unix-socket`, `hello-world` and `bastion` each replace `url`,
/// and a configuration file's `ingress` does too), and which tunnel the
/// agent is (`name` makes a named tunnel of a quick one, and a token or
/// credentials name another).
pub const TUNNEL_FLAGS_OWNED: &[TunnelFlag] = &[
    TunnelFlag {
        names: &["no-autoupdate"],
        variable: Some("NO_AUTOUPDATE"),
    },
    TunnelFlag {
        names: &["metrics"],
        variable: Some("TUNNEL_METRICS"),
    },
    TunnelFlag {
        names: &["grace-period"],
        variable: Some("TUNNEL_GRACE_PERIOD"),
    },
    TunnelFlag {
        names: &["url"],
        variable: Some("TUNNEL_URL"),
    },
    TunnelFlag {
        names: &["unix-socket"],
        variable: Some("TUNNEL_UNIX_SOCKET"),
    },
    TunnelFlag {
        names: &["hello-world"],
        variable: Some("TUNNEL_HELLO_WORLD"),
    },
    TunnelFlag {
        names: &["bastion"],
        variable: Some("TUNNEL_BASTION"),
    },
    TunnelFlag {
        names: &["config"],
        variable: None,
    },
    TunnelFlag {
        names: &["name", "n"],
        variable: Some("TUNNEL_NAME"),
    },
    TunnelFlag {
        names: &["token"],
        variable: Some("TUNNEL_TOKEN"),
    },
    TunnelFlag {
        names: &["token-file"],
        variable: Some("TUNNEL_TOKEN_FILE"),
    },
    TunnelFlag {
        names: &["credentials-file", "cred-file"],
        variable: Some("TUNNEL_CRED_FILE"),
    },
    TunnelFlag {
        names: &["credentials-contents"],
        variable: Some("TUNNEL_CRED_CONTENTS"),
    },
];

/// The words `cloudflared tunnel` takes as a command. One among a
/// tunnel's `args` would run that command in place of the tunnel.
const TUNNEL_COMMANDS: &[&str] = &[
    "login",
    "create",
    "route",
    "vnet",
    "run",
    "list",
    "ready",
    "info",
    "delete",
    "cleanup",
    "token",
    "diag",
    "ingress",
    "proxy-dns",
    "db-connect",
    "help",
    "h",
];

/// The flag an argument gives, without its dashes or a value joined to
/// it with `=`: cloudflared takes `--flag`, `-flag`, `--flag=value` and
/// `-flag=value` alike. Nothing when the argument is not a flag.
fn tunnel_flag(argument: &str) -> Option<&str> {
    let name = argument
        .strip_prefix("--")
        .or_else(|| argument.strip_prefix('-'))?;
    let name = name.split_once('=').map_or(name, |(name, _)| name);

    (!name.is_empty()).then_some(name)
}

/// Check a tunnel's `args` (section 13.17, issue 1333): every entry is
/// a flag, in any spelling cloudflared takes, or the value of the flag
/// before it, and no flag is one of `TUNNEL_FLAGS_OWNED`.
///
/// An entry that is neither would be taken as a command, as the first
/// word that is no flag is, or would end the flags, and so is refused.
/// So is a value that is also a command's name unless it is joined to
/// its flag, since whether a flag takes a value is cloudflared's to
/// know: after a flag that takes none, the word is the command.
pub fn check_tunnel_args(args: &[String]) -> Result<(), String> {
    let mut before: Option<&str> = None;

    for argument in args {
        let Some(flag) = tunnel_flag(argument) else {
            // Not a flag: the value of the flag before it, when that
            // flag has no value joined to it already.

            let takes = before.filter(|before| !before.contains('='));

            let Some(given) = takes else {
                return Err(format!(
                    "{argument:?} is not a flag or the value of the flag before it"
                ));
            };

            if TUNNEL_COMMANDS.contains(&argument.as_str()) {
                return Err(format!(
                    "{argument:?} after {given} is also a command of cloudflared's: write \
                     {given}={argument}"
                ));
            }

            before = None;
            continue;
        };

        let owned = TUNNEL_FLAGS_OWNED
            .iter()
            .find(|owned| owned.names.contains(&flag));

        if let Some(owned) = owned {
            return Err(format!(
                "{argument:?} sets --{}, which is Muru's to set",
                owned.names[0]
            ));
        }

        before = Some(argument);
    }

    Ok(())
}

/// The `[tool.muru.run.tunnel]` table of a pyproject.toml, or
/// `[run.tunnel]` in a muru.toml and in muru.local.toml (section 13.17):
/// the quick tunnel of `muructl run --tunnel`. It does nothing without
/// the flag.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunTunnel {
    /// Who may use the tunnel's address: `link`, those who entered by an
    /// entry link, or `open`, anyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "link"))]
    pub access: Option<TunnelAccess>,
    /// Path prefixes anyone may request through the tunnel without an
    /// entry link, such as a webhook's. Each covers its own path and
    /// those under it: `/webhooks` covers `/webhooks` and
    /// `/webhooks/stripe`, not `/webhooksx`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_paths: Vec<String>,
    /// The agent's program: a name found on `PATH`, or a path, a
    /// relative one taken from the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub command: Option<String>,
    /// Further arguments for the agent, passed after Muru's own, such
    /// as `["--protocol", "http2"]`. Each is a flag or the value of the
    /// flag before it. A flag Muru sets itself or keeps unset is
    /// refused: where the tunnel sends requests, its configuration
    /// file, its identity, its metrics address, its grace period and
    /// its updates are Muru's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The agent that makes the tunnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub provider: Option<TunnelProvider>,
}

impl RunTunnel {
    /// This table with `over` laid on top: a key `over` sets wins, and
    /// the lists add, this table's entries first.
    pub fn layered(&self, over: &RunTunnel) -> RunTunnel {
        let join = |under: &[String], over: &[String]| {
            under.iter().chain(over).cloned().collect::<Vec<_>>()
        };

        RunTunnel {
            access: over.access.or(self.access),
            open_paths: join(&self.open_paths, &over.open_paths),
            command: over.command.clone().or_else(|| self.command.clone()),
            args: join(&self.args, &over.args),
            provider: over.provider.or(self.provider),
        }
    }

    /// Check the values: each open path is a path, the command is not
    /// empty, and no argument is one Muru refuses.
    pub fn check(&self) -> Result<(), String> {
        for path in &self.open_paths {
            if !path.starts_with('/') {
                return Err(format!("tunnel: open_paths: {path:?} must start with /"));
            }

            muru_common::paths::check_text(path)
                .map_err(|error| format!("tunnel: open_paths: {error}"))?;
        }

        if self
            .command
            .as_ref()
            .is_some_and(|command| command.trim().is_empty())
        {
            return Err("tunnel: command is empty".to_owned());
        }

        check_tunnel_args(&self.args).map_err(|error| format!("tunnel: args: {error}"))?;

        Ok(())
    }
}

/// The name a tunnel listener has when its table gives none, and the
/// name of `muructl serve`'s: the provider's, so that a message which
/// names "tunnel NAME" does not read "tunnel tunnel". A run's quick
/// tunnel is not named by it: its listener is `tunnel`.
pub const TUNNEL_NAME: &str = "cloudflared";

/// Check a tunnel listener's name: 1 to 24 lowercase letters, digits and
/// hyphens, starting with a letter, as an instance's name is. It names
/// the listener wherever a listener is named, and its socket, so it
/// holds nothing an address or a path does.
pub fn check_tunnel_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 24
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .chars()
            .all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '-');

    if valid {
        Ok(())
    } else {
        Err(format!(
            "name {name:?} is not a tunnel's name: 1 to 24 lowercase letters, digits and \
             hyphens, starting with a letter"
        ))
    }
}

/// Check what every tunnel table has of its agent: a command that is
/// not empty, and no argument that is Muru's to set.
fn check_tunnel_agent(command: Option<&str>, args: &[String]) -> Result<(), String> {
    if command.is_some_and(|command| command.trim().is_empty()) {
        return Err("command is empty".to_owned());
    }

    check_tunnel_args(args).map_err(|error| format!("args: {error}"))
}

/// The `tunnel` table of a `[[listener]]` in the daemon's file (section
/// 13.18): a named Cloudflare Tunnel, whose agent the daemon runs and
/// whose requests arrive on a Unix socket the daemon makes for it, in
/// place of an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListenerTunnel {
    /// The agent that makes the tunnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub provider: Option<TunnelProvider>,
    /// The tunnel listener's name, 1 to 24 lowercase letters, digits and
    /// hyphens starting with a letter, unique among the tunnel
    /// listeners. It names the listener in the access log, metrics,
    /// events and status, and its socket, `NAME.sock` in the directory
    /// `t` of the daemon's runtime directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub name: Option<String>,
    /// The tunnel's token, as a store declared in `[secrets.store]` and
    /// a key in it. The agent is given it in its environment, never on
    /// its command line.
    pub token: SecretRef,
    /// The agent's program: a name found on `PATH`, or an absolute path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub command: Option<String>,
    /// Further arguments for the agent, passed after Muru's own, such
    /// as `["--protocol", "http2"]`. Each is a flag or the value of the
    /// flag before it. A flag Muru sets itself or keeps unset is
    /// refused: where the tunnel sends requests, its configuration
    /// file, its identity, its metrics address, its grace period and
    /// its updates are Muru's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl ListenerTunnel {
    /// The listener's name: the one given, else `cloudflared`.
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(TUNNEL_NAME)
    }

    /// Check the values: the name is a tunnel's, the token names a store
    /// and a key, the command is not empty, and no argument is one Muru
    /// refuses.
    pub fn check(&self) -> Result<(), String> {
        check_tunnel_name(self.name())?;

        if self.token.store.is_empty() || self.token.key.is_empty() {
            return Err("token names a store and a key in it, neither empty".to_owned());
        }

        check_tunnel_agent(self.command.as_deref(), &self.args)
    }
}

/// The `[serve.tunnel]` table of the serve file and muru.serve.toml
/// (section 13.18): a named Cloudflare Tunnel whose agent `muructl
/// serve` runs beside the application, each replica its own on the same
/// token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServeTunnel {
    /// The agent that makes the tunnel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub provider: Option<TunnelProvider>,
    /// The tunnel's token: `{ env = "NAME" }`, the variable the
    /// platform gives it in, or `{ file = "PATH" }`, the file it is
    /// mounted as. The agent is given it in its environment, never on
    /// its command line.
    pub token: SecretBinding,
    /// The agent's program: a name found on `PATH`, or a path, a
    /// relative one taken from the working directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "cloudflared"))]
    pub command: Option<String>,
    /// Further arguments for the agent, passed after Muru's own, such
    /// as `["--protocol", "http2"]`. Each is a flag or the value of the
    /// flag before it, and a flag Muru sets itself or keeps unset is
    /// refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Whether the container needs the tunnel: `/readyz` then waits for
    /// it, and an agent that keeps exiting ends the process so the
    /// container is replaced. With `false` the tunnel runs beside the
    /// listen address without holding readiness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub required: Option<bool>,
}

impl ServeTunnel {
    /// Whether the container needs the tunnel, which it does unless the
    /// table says otherwise.
    pub fn required(&self) -> bool {
        self.required.unwrap_or(true)
    }

    /// Check the values: the token is bound to a variable or a file and
    /// to one of them, the command is not empty, and no argument is one
    /// Muru refuses.
    pub fn check(&self) -> Result<(), String> {
        match (&self.token.env, &self.token.file) {
            (Some(variable), None) if valid_env_name(variable) => {}
            (Some(variable), None) => {
                return Err(format!("token: env = {variable:?} is not a variable name"));
            }
            (None, Some(file)) if !file.is_empty() => {}
            _ => {
                return Err(
                    "token is bound to a variable, { env = \"NAME\" }, or to a file, \
                     { file = \"PATH\" }, and to one of them"
                        .to_owned(),
                );
            }
        }

        check_tunnel_agent(self.command.as_deref(), &self.args)
    }
}

impl RunSettings {
    /// This table with `over` laid on top: a key `over` sets wins, and
    /// the lists add, this table's entries first.
    pub fn layered(&self, over: &RunSettings) -> RunSettings {
        let join = |under: &[String], over: &[String]| {
            under.iter().chain(over).cloned().collect::<Vec<_>>()
        };

        RunSettings {
            port: over.port.clone().or_else(|| self.port.clone()),
            https: over.https.or(self.https),
            https_only: over.https_only.or(self.https_only),
            https_port: over.https_port.clone().or_else(|| self.https_port.clone()),
            tls_cert: over.tls_cert.clone().or_else(|| self.tls_cert.clone()),
            tls_key: over.tls_key.clone().or_else(|| self.tls_key.clone()),
            hosts: join(&self.hosts, &over.hosts),
            reload: over.reload.or(self.reload),
            services: over.services.or(self.services),
            reload_dirs: join(&self.reload_dirs, &over.reload_dirs),
            reload_include: join(&self.reload_include, &over.reload_include),
            reload_exclude: join(&self.reload_exclude, &over.reload_exclude),
            access_log: over.access_log.clone().or_else(|| self.access_log.clone()),
            access_log_file: over
                .access_log_file
                .clone()
                .or_else(|| self.access_log_file.clone()),
            access_log_exclude: join(&self.access_log_exclude, &over.access_log_exclude),
            access_log_query: over
                .access_log_query
                .clone()
                .or_else(|| self.access_log_query.clone()),
            dashboard: over.dashboard.clone().or_else(|| self.dashboard.clone()),
            compression: over.compression.or(self.compression),
            request_cpu: over.request_cpu.or(self.request_cpu),
            toolbar: over.toolbar.or(self.toolbar),
            timestamps: over.timestamps.or(self.timestamps),
            tracing: over.tracing.clone().or_else(|| self.tracing.clone()),
            import_report: over.import_report.or(self.import_report),
            env_file: over.env_file.clone().or_else(|| self.env_file.clone()),
            clean_env: over.clean_env.or(self.clean_env),
            pass_env: join(&self.pass_env, &over.pass_env),
            data_dir: over.data_dir.clone().or_else(|| self.data_dir.clone()),
            places: self
                .places
                .iter()
                .chain(&over.places)
                .map(|(name, binding)| (name.clone(), binding.clone()))
                .collect(),
            vars: self
                .vars
                .iter()
                .chain(&over.vars)
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            limits: over.limits.clone().or_else(|| self.limits.clone()),
            tunnel: match (&self.tunnel, &over.tunnel) {
                (Some(under), Some(over)) => Some(under.layered(over)),
                (under, over) => over.clone().or_else(|| under.clone()),
            },
        }
    }

    /// Check the values, as the flags they stand for are checked.
    pub fn check(&self) -> Result<(), String> {
        check_request_caps(self.limits.as_ref())?;

        if let Some(tunnel) = &self.tunnel {
            tunnel.check()?;
        }

        for (key, port) in [("port", &self.port), ("https_port", &self.https_port)] {
            if let Some(RunPort::Named(name)) = port
                && !name.eq_ignore_ascii_case("auto")
            {
                return Err(format!("{key} = {name:?} is not a port number or auto"));
            }
        }

        // A certificate of the store is named once, as certs:NAME, and
        // holds both files.

        match (&self.tls_cert, &self.tls_key) {
            (Some(certificate), key) if certificate.starts_with(CERTS_PREFIX) => {
                Certificate::Store(certificate.clone())
                    .check()
                    .map_err(|error| format!("tls_cert: {error}"))?;

                if key.is_some() {
                    return Err(format!(
                        "tls_key is not given with tls_cert = {certificate:?}, which holds \
                         both files"
                    ));
                }
            }
            (certificate, key) if certificate.is_some() != key.is_some() => {
                return Err("tls_cert and tls_key go together".to_owned());
            }
            _ => {}
        }

        check_access_log(
            self.access_log.as_ref().map(FilterNames::list),
            &self.access_log_exclude,
        )?;
        check_access_log_query(self.access_log_query.as_deref())?;

        if let Some(dashboard) = &self.dashboard
            && dashboard != "off"
            && dashboard.parse::<std::net::SocketAddr>().is_err()
        {
            return Err(format!(
                "dashboard = {dashboard:?} is not an address such as 127.0.0.1:8081, or off"
            ));
        }

        Ok(())
    }
}

/// What a serve table with a `run_dir` key is told (issue 1169).
pub const NO_RUN_DIR_KEY: &str = "run_dir is not a key of the serve table: the run directory is \
     set with --run-dir, MURU_SERVE_RUN_DIR or MURU_RUN_DIR where muructl serve is started";

/// What a serve table with a `runtime_dir` key is told (issue 1169).
pub const NO_RUNTIME_DIR_KEY: &str = "runtime_dir is not a key of the serve table: the runtime \
     directory is set with --runtime-dir or MURU_SERVE_RUNTIME_DIR where muructl serve is \
     started, and is otherwise the one the build record names";

/// What a serve table with a `python` key is told (issue 1158).
pub const NO_PYTHON_KEY: &str = "python is not a key of the serve table: the interpreter is set \
     with --python or MURU_SERVE_PYTHON where muructl serve is started, and the version of \
     Python the project needs is python in the project's own table";

/// What a serve table with a `max_body_size` key is told (issue 1153).
pub const NO_MAX_BODY_SIZE_KEY: &str = "max_body_size is not a key of the serve table: the \
     application asks for a body size as max_body_size in its own table or in a requests rule, \
     and the operator caps it as max_body_size in [serve.limits] of the file muructl serve \
     --config names, with --max-body-size or with MURU_SERVE_MAX_BODY_SIZE";

/// What a serve table with a `websocket_max_message_size` key is told
/// (issue 1171).
pub const NO_WEBSOCKET_MAX_MESSAGE_SIZE_KEY: &str = "websocket_max_message_size is not a key of \
     the serve table: the application asks for a WebSocket message size as \
     websocket_max_message_size in its own table or in a requests rule, and the operator caps \
     it as websocket_max_message_size in [serve.limits] of the file muructl serve --config \
     names, with --websocket-max-message-size or with MURU_SERVE_WEBSOCKET_MAX_MESSAGE_SIZE";

fn no_websocket_max_message_size<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(NO_WEBSOCKET_MAX_MESSAGE_SIZE_KEY))
}

fn no_max_body_size<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(NO_MAX_BODY_SIZE_KEY))
}

fn no_python<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(NO_PYTHON_KEY))
}

fn no_run_dir<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(NO_RUN_DIR_KEY))
}

fn no_runtime_dir<'de, D: serde::Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(NO_RUNTIME_DIR_KEY))
}

/// The `[tool.muru.serve]` table (`[serve]` in muru.toml, and in the
/// file `muructl serve --config` names, which is laid over it): how
/// `muructl serve` runs the application in a container (section 13.9,
/// ADR 0108). A key is a flag of the command in snake case, taking the
/// flag's value; a list key takes the values the flag would be repeated
/// with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServeSettings {
    /// The application as module:callable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    /// Where the application is served: IP:PORT, or `unix:/PATH`, a
    /// Unix socket at an absolute path, for a proxy in the same pod that
    /// mounts the socket's directory too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0.0.0.0:8080"))]
    pub listen: Option<String>,
    /// The mode of the Unix socket `listen` names, in octal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0660"))]
    pub listen_mode: Option<String>,
    /// The group of the Unix socket `listen` names, as a name or a
    /// number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the group of the socket's directory"))]
    pub listen_group: Option<String>,
    /// Where the probes and metrics are served, IP:PORT or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0.0.0.0:9090"))]
    pub admin_listen: Option<String>,
    /// Whether `/status` is served on the admin port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub admin_status: Option<bool>,
    /// The workers ready in every worker group for `/readyz` to pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub min_ready: Option<u32>,
    /// The interface the entrypoint speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub interface: Option<String>,
    /// Whether the entrypoint is a factory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub factory: Option<bool>,
    /// Worker processes, or `auto` for the container's CPU limit, else the
    /// CPU count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub processes: Option<Count>,
    /// Threads per WSGI worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 4))]
    pub threads: Option<u32>,
    /// Threads for synchronous code called from an ASGI application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 8))]
    pub sync_threads: Option<u32>,
    /// The event loop a worker runs its ASGI and gRPC applications on
    /// (section 6.6). It does nothing in a worker that serves only WSGI.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "asyncio"))]
    pub event_loop: Option<EventLoop>,
    /// Requests an ASGI worker's event loop takes at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1000))]
    pub concurrency: Option<u32>,
    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms, as `sys.setswitchinterval` takes
    /// it (section 6.4). A value the application's own code sets holds
    /// over it, and it does nothing in a worker without a GIL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "Python's own, 5ms"))]
    pub switch_interval: Option<String>,
    /// Whether the application is imported before the workers are forked:
    /// `auto`, `true` or `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub preload: Option<String>,
    /// The module providing the lifecycle hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<String>,
    /// The workers' and the connections' timeouts as NAME=DURATION, as
    /// `--timeout` takes them. The four timeouts of a request (`queue`,
    /// `deadline`, `body_idle` and `response_idle`) are not set here:
    /// the application asks for them in its own table, and the operator
    /// caps them in `[serve.limits]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Vec<String>>,
    /// Not a key (issue 1153): the application asks for a body size in
    /// its own table, and the operator caps it.
    #[serde(default, skip_serializing, deserialize_with = "no_max_body_size")]
    #[schemars(skip)]
    pub max_body_size: (),
    /// Not a key (issue 1171): the application asks for a WebSocket
    /// message size in its own table, and the operator caps it.
    #[serde(
        default,
        skip_serializing,
        deserialize_with = "no_websocket_max_message_size"
    )]
    #[schemars(skip)]
    pub websocket_max_message_size: (),
    /// The most the application may have for a request (section 4.6):
    /// caps on what it asks in its own table and its requests rules. A
    /// table of the serve file alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<RequestCaps>,
    /// A named Cloudflare Tunnel whose agent runs beside the application
    /// (section 13.18). A table of the serve file alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<ServeTunnel>,
    /// Requests a worker serves before it is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u64>,
    /// How long a worker lives before it is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime: Option<String>,
    /// How many workers a group may run over its count while workers are
    /// swapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub max_surge: Option<u32>,
    /// How many workers a group may run under its count while workers
    /// are swapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_unavailable: Option<u32>,
    /// The memory policy as KEY=VALUE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Vec<String>>,
    /// Connections open at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 65536))]
    pub max_connections: Option<u64>,
    /// Connections one client may have open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 256))]
    pub max_connections_per_client: Option<u64>,
    /// Requests that may wait for a worker at once; one more is answered
    /// 503. 0 for no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 500))]
    pub max_queued_requests: Option<u64>,
    /// Requests one connection may carry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_requests_per_connection: Option<u64>,
    /// Directories of files the edge serves under `muructl serve`, as
    /// entries with the keys of `[[tool.muru.static]]`, each in place of
    /// the project's entry with the same path prefix, or added to them.
    /// A key of the project's own serve table; in the file `muructl serve
    /// --config` names the entries are `[[static]]`.
    #[serde(default, rename = "static", skip_serializing_if = "Vec::is_empty")]
    pub static_dirs: Vec<StaticDir>,
    /// Whether responses are compressed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub compression: Option<bool>,
    /// Whether the CPU time of each request on an application thread is
    /// measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = true))]
    pub request_cpu: Option<bool>,
    /// Which requests the access log writes: those that match one of
    /// these request filters, such as `errors`, `slow` or `path:/api`, or
    /// `all` (the default) or `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "all"))]
    pub access_log: Option<FilterNames>,
    /// The requests left out of the access log, by request filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_log_exclude: Option<Vec<String>>,
    /// What the access log keeps of each request's query string: `keep`,
    /// `mask` or `drop`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "keep"))]
    pub access_log_query: Option<String>,
    /// The lines on standard output: `text` (the default), or `json` for a
    /// log collector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "text"))]
    pub log_format: Option<String>,
    /// Whether every line carries the full UTC time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub timestamps: Option<bool>,
    /// Not a key (issue 1158): which interpreter one start uses is said
    /// where it is started, as `muructl run` takes it. A file that has
    /// it is told what sets it.
    #[serde(default, skip_serializing, deserialize_with = "no_python")]
    #[schemars(skip)]
    pub python: (),
    /// Not a key (issue 1169): the run and runtime directories are where
    /// one process runs, not what the application is. A file that has
    /// either is told what sets it.
    #[serde(default, skip_serializing, deserialize_with = "no_run_dir")]
    #[schemars(skip)]
    pub run_dir: (),
    /// Not a key, as `run_dir` is not.
    #[serde(default, skip_serializing, deserialize_with = "no_runtime_dir")]
    #[schemars(skip)]
    pub runtime_dir: (),
    /// The application's data directory, normally a mounted volume, which
    /// must exist and be writable; its media and uploads parts are made in
    /// it. With none, the application is given no data directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "none"))]
    pub data_dir: Option<String>,
    /// The media part, the one part ever served, a relative one taken
    /// from the data directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "media"))]
    pub media_dir: Option<String>,
    /// The uploads part, never served, a relative one taken from the data
    /// directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "uploads"))]
    pub uploads_dir: Option<String>,
    /// The directory of built static files, given as `MURU_STATIC_DIR` and
    /// named `static:` in static entries, a relative one taken from the
    /// project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "staticfiles"))]
    pub static_dir: Option<String>,
    /// Where the project's named places are in the container, by name:
    /// an absolute path, a path relative to the project or a place
    /// reference, or a table with `path`, `create` and `mode`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<String, places::Binding>,
    /// The values of the project's named values in the container, by
    /// name, each in place of the one `[tool.muru.vars]` declares: text
    /// in which `${place:NAME}` is a place's absolute path,
    /// `${var:NAME}` another named value, `${app:NAME}` the application,
    /// by `name`, `release`, `revision` or `deployment`, and `$$` a `$`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// Start the application's host, workers, commands and services from
    /// a clean environment: `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`,
    /// `LC_*`, `TZ` and `TMPDIR`, what `pass_env` names, the project's
    /// `env` and what Muru sets, in place of everything the container
    /// has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub clean_env: Option<bool>,
    /// Variables of the container's environment that a clean environment
    /// lets through. Each is a name, or a name with a `*` suffix such as
    /// `AWS_*`. Applied only with `clean_env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_env: Option<Vec<String>>,
    /// How long the listener keeps accepting after SIGTERM, readiness
    /// failing, with every connection closing after its response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "0s"))]
    pub shutdown_delay: Option<String>,
    /// How long the whole stop may take, the delay included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "8s"))]
    pub shutdown_budget: Option<String>,
    /// The most request bodies spooled to disk at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1GB"))]
    pub spool_quota: Option<String>,
    /// The proxies whose forwarding headers are applied: addresses, CIDR
    /// ranges, or loopback, private and unix. A proxy named here also gets
    /// a proxy's share of connections and keep-alive timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "loopback peers, for their forwarding headers alone"))]
    pub trusted_proxy: Option<Vec<String>>,
    /// Which of the project's services run in the container: `all`,
    /// `none`, or their names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`all`: those that start automatically"))]
    pub services: Option<Vec<String>>,
}

/// A count given as a number or as a word such as `auto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Count {
    /// A number.
    Number(u64),
    /// A word.
    Named(String),
}

impl std::fmt::Display for Count {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(number) => write!(formatter, "{number}"),
            Self::Named(name) => formatter.write_str(name),
        }
    }
}

/// The `[tool.muru.pack]` table of a pyproject.toml, or `[pack]` in a
/// muru.toml (section 8.8): what a project adds to and takes from the
/// files `muructl source pack` puts in the archive of its source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pack {
    /// Files to pack although `.gitignore` leaves them out, as globs
    /// against paths relative to the project, such as `staticfiles/**`;
    /// a pattern that matches a directory takes everything in it. What
    /// is never packed stays out: `.git`, virtual environments, bytecode
    /// caches and `muru.local.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Files to leave out, as globs against paths relative to the
    /// project, such as `tests/**` or `*.md`; a pattern that matches a
    /// directory leaves out everything in it. Applied after `include`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

/// The `[tool.muru]` table: defaults an application ships with (section
/// 6.8). Every field is optional; what a command line or a release
/// definition sets takes precedence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ToolMuru {
    /// The application as module:callable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    /// The application the project is, for the commands that take the
    /// project's application when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`[project] name`, else the entrypoint's module"))]
    pub app: Option<String>,
    /// The interface the entrypoint speaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub interface: Option<Interface>,
    /// Serve gRPC server reflection for the registered services.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub reflection: Option<bool>,
    /// The interface the entrypoint's requests may be handed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<Handoff>,
    /// The origins whose pages may call the gRPC methods through
    /// gRPC-Web, or `*`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grpc_web_origins: Vec<String>,
    /// Whether the entrypoint is a factory returning the application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub factory: Option<bool>,
    /// When a factory is called.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "worker"))]
    pub factory_phase: Option<FactoryPhase>,
    /// The default group's worker processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "`1`; under `muructl serve`, the container's CPU limit, else the CPU count"))]
    pub processes: Option<usize>,
    /// Application threads per worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 4))]
    pub threads: Option<usize>,
    /// Threads for synchronous code called from an ASGI application
    /// (section 6.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 8))]
    pub sync_threads: Option<usize>,
    /// The event loop a worker runs its ASGI and gRPC applications on
    /// (section 6.6). It does nothing in a worker that serves only WSGI.
    #[serde(rename = "loop", default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "asyncio"))]
    pub event_loop: Option<EventLoop>,
    /// Requests an ASGI worker's event loop takes at once (section 6.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1000))]
    pub concurrency: Option<usize>,
    /// How long a thread computing in Python keeps the GIL once another
    /// waits for it, for example 2ms, as `sys.setswitchinterval` takes
    /// it (section 6.4). A value the application's own code sets holds
    /// over it, and it does nothing in a worker without a GIL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "Python's own, 5ms"))]
    pub switch_interval: Option<String>,
    /// How the default group is scaled (sections 7.2 and 7.4); static
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaling: Option<Scaling>,
    /// Whether the application is imported once, in the host, before the
    /// workers are forked from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "auto"))]
    pub preload: Option<Preload>,
    /// The module providing the lifecycle hooks (section 6.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<String>,
    /// Modules the host imports after the entrypoint and the mounts, and
    /// before the `on_load` and `pre_fork` hooks (section 6.1), so a
    /// module the application only imports on first use is loaded once
    /// before the fork rather than in every worker. With per-worker
    /// imports each worker imports them as part of its load. A module
    /// that cannot be imported fails the load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preload_modules: Vec<String>,
    /// The instrumentation modules, in order (section 6.15), each with
    /// its settings, imported before anything of the application.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instrumentation: Vec<Instrumentation>,
    /// Trace the application with wrapture (section 11.6): `true` to use
    /// the configuration wrapture finds itself, or a table naming the
    /// file. The project's environment needs the wrapture package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub tracing: Option<Tracing>,
    /// Wrap the entrypoint's application in wrapture's request middleware
    /// when tracing is on, so each request records as one tree. For an
    /// application no framework instrumentation records requests for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub tracing_middleware: Option<bool>,
    /// Defer imports with unwrapt (section 6.17): each module's
    /// `__lazy_modules__` from Python 3.11 to 3.14, and the
    /// `[tool.unwrapt.lazy_modules]` table on every version. The
    /// project's environment needs the unwrapt package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub lazy_imports: Option<bool>,
    /// Record the host's imports with unwrapt's profile recorder as it
    /// loads the application, for `muructl debug imports` (section 6.18),
    /// with or without `lazy_imports`. The project's environment needs
    /// the unwrapt package.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub import_report: Option<bool>,
    /// The interpreter: a path, or a request in uv's syntax such as
    /// "3.13", "3.14t" or ">=3.12" (section 8.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "found at start"))]
    pub python: Option<String>,
    /// Worker groups by name (section 7.1).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, Group>,
    /// Mounts by name (section 6.7).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mounts: BTreeMap<String, Mount>,
    /// The application's own static directories (section 4.9), served
    /// by the edge from the release's source, which is the project
    /// directory under `muructl run`.
    #[serde(rename = "static", default, skip_serializing_if = "Vec::is_empty")]
    pub static_dirs: Vec<StaticDir>,
    /// Rules for some of the release's requests (section 4.6): what
    /// they may do, their body size, timeouts, uploads, compression and
    /// response headers. The release's own keys are for every request
    /// no rule covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<RequestRule>,
    /// Rewrite rules (section 4.23): paths of the application served
    /// as other paths of it, or redirected, tried in the order written
    /// against the path the release sees.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewrite: Vec<RewriteRule>,
    /// The application's own client classes (section 4.14): rules that
    /// name the class of a request to this application that the
    /// operator's rules left `default`, for its worker groups and its
    /// requests rules to match. A class of the same name in this mode's
    /// file for the application, or in the operator's, takes this
    /// one's place. A list file is taken from the project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_class: Vec<ClientClass>,
    /// The project's own request filters: names for some of the
    /// application's requests, which `access_log` and
    /// `access_log_exclude` in the run and serve tables name, and the
    /// lists of `muructl requests APP --follow`. A filter of the same
    /// name that whoever runs the application defines takes this one's
    /// place.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_filter: Vec<RequestFilter>,
    /// How Python logging is set up in the workers (section 11.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logging: Option<Logging>,
    /// Requests a worker serves before it is replaced (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u64>,
    /// How long a worker lives before it is replaced (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime: Option<String>,
    /// How many workers a group may run over its count while workers are
    /// swapped: recycled, or restarted on request (section 7.8). A
    /// replacement is started before the old worker stops while the
    /// group is within it; with 0 the old worker stops first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 1))]
    pub max_surge: Option<u32>,
    /// How many workers a group may run under its count while workers
    /// are swapped (section 7.8). Both this and `max_surge` 0 is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_unavailable: Option<u32>,
    /// The timeouts the host enforces on its workers (section 7.6), and
    /// those of a request the release serves, which the edge enforces
    /// (section 4.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeouts: Option<Timeouts>,
    /// How many requests may wait for a worker at once, in each worker
    /// group (section 4.18), which the edge enforces: one more is answered
    /// 503. 0 for no limit but the application's and the edge's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = 0))]
    pub max_queued_requests: Option<usize>,
    /// The largest body of a request the release serves, for example
    /// 50MB (section 4.6), which the edge enforces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10MB"))]
    pub max_body_size: Option<String>,
    /// The largest WebSocket message a client may send to the release,
    /// for example 16MB (section 4.18), which the edge enforces, closing
    /// the socket with 1009 for more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "1MB"))]
    pub websocket_max_message_size: Option<String>,
    /// The memory policy for the workers (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    /// Environment variables for the workers (section 10.8): a value, a
    /// secret reference resolved when the release starts, a place, whose
    /// absolute path the variable is given, or a template built from
    /// places and other variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// Treat an `X-Accel-Redirect` response header as an internal redirect
    /// (section 4.10), for the default mount and any mount that does not say
    /// otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub accel_redirect: Option<bool>,
    /// Treat a 200 response with a `Location` starting with `/` and no body
    /// as an internal redirect, the CGI convention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub cgi_local_redirect: Option<bool>,
    /// Directories a path in an `X-Muru-Sendfile` response header must
    /// lie in for the file to be served (section 4.9), for the default
    /// mount and any mount that does not say otherwise; with none every
    /// hint is refused. `source:SUBDIR`, or a relative path, is taken
    /// from the project's directory, the release's source, and
    /// `media:SUBDIR` from the media part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sendfile_roots: Vec<String>,
    /// A second response header honored as `X-Muru-Sendfile` is, such
    /// as `X-Sendfile` for the frameworks that send that one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sendfile_header: Option<String>,
    /// The directories the application needs besides its source and its
    /// data directory, by name: a default as a place reference such as
    /// `media:reports` or a relative path in the source, a table with
    /// `default`, `create` and `mode`, or `{}` for a place every way of
    /// running must bind. `NAME:SUBDIR` names one in `sendfile_roots`,
    /// a static entry's `dir` and an `env` value, and the application is
    /// given `MURU_PLACE_NAME`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<String, places::Declaration>,
    /// Values declared once by name, which a template refers to as
    /// `${var:NAME}`: in a `template` value of an `env` table and in
    /// every argument of a command's `run`, a service's `command` and a
    /// managed server's `command`. A value is text in which
    /// `${place:NAME}` is a place's absolute path, `${var:NAME}` another
    /// named value, `${app:NAME}` the application, by `name`, `release`,
    /// `revision` or `deployment`, and `$$` a `$`, a table with
    /// `default`, or `{}` for a
    /// value every way of running must set. A named value is given to no
    /// process as a variable, and holds no secret.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, vars::Declaration>,
    /// Custom error pages (section 4.12), by status or status:reason.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_pages: BTreeMap<String, ErrorPage>,
    /// Replace the application's own error responses with error pages
    /// (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_override: Option<ErrorOverride>,
    /// What maintenance mode lets through (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<Maintenance>,
    /// How `muructl run` serves the project (section 13.1), which the
    /// daemon ignores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunSettings>,
    /// How `muructl serve` runs the project in a container (section
    /// 13.9), which the daemon and `muructl run` ignore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serve: Option<ServeSettings>,
    /// What `muructl source pack` puts in the archive of the project's
    /// source (section 8.8), which the daemon, `muructl run` and
    /// `muructl serve` ignore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<Pack>,
    /// When and how the environment is built (section 8.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<Build>,
    /// Where compiled bytecode goes under the daemon (section 8.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "redirect"))]
    pub bytecode: Option<Bytecode>,
    /// Commands the application declares (section 9.12), by name: run
    /// with the release on request, with inputs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commands: BTreeMap<String, CommandTable>,
    /// Services the application declares (section 9.17), by name:
    /// commands kept running beside the release while it serves.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, Service>,
}

/// A command an application declares, the `[tool.muru.commands.NAME]` or
/// `[app.NAME.release.ID.commands.NAME]` table (section 9.12): a program
/// to run, or a Python callable to call, with the release.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandTable {
    /// What the command does, for `muructl command list`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The program and its arguments, run without a shell; `python` is
    /// the release's interpreter. Each argument is a template:
    /// `${input:NAME}` is an input's value, beside `${place:NAME}` and
    /// `${env:NAME}`; `$$` is a `$`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,
    /// A callable as module:function, called with the inputs as keyword
    /// arguments, instead of `run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    /// Environment variables for this command alone, over the release's.
    /// A value is text, a secret reference, a place or a template, as in
    /// any `env` table, or `{ input = "NAME" }`, an input's value; a
    /// template takes `${input:NAME}` too.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// The values the command takes, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, CommandInput>,
    /// How long it may run before it is stopped, for example 10m; no
    /// limit when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// How long a run that is stopped, at its `timeout`, by a signal or
    /// by what runs it shutting down, has after SIGTERM before it is
    /// killed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = "10s"))]
    pub stop_timeout: Option<String>,
    /// Run one at a time for the application: a run asked for while one is
    /// under way is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub exclusive: Option<bool>,
    /// When the daemon runs the command by itself, with the application's
    /// current release: by a cron expression, when the daemon starts from
    /// nothing, or both. A command with a schedule needs a `timeout`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<CommandSchedule>,
    /// A gate: the release's start runs the command once the host has
    /// preloaded and before it forks workers, and fails if it fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub before_fork: Option<bool>,
    /// A gate: a rollout's or blue/green promotion runs the command just
    /// before it moves all traffic to the release, and stops if it fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub before_promote: Option<bool>,
    /// Run a `before_fork` gate at every start of the release's host,
    /// not only until it has passed once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub every_start: Option<bool>,
}

/// When the daemon runs a command by itself (section 9.12).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandSchedule {
    /// A cron expression, five fields or @daily and the like, as an
    /// overlay schedule's, read in `timezone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// The IANA time zone `cron` is read in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-default" = "the system's"))]
    pub timezone: Option<String>,
    /// Run the command when the daemon starts from nothing: its first
    /// start, after a reboot or after a shutdown, but not when it takes
    /// over what a daemon left running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub at_boot: Option<bool>,
    /// Input values a scheduled run is given, by name; the others take
    /// their defaults.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// Inputs taken from one of the daemon's secret stores, by name, each
    /// as STORE/KEY.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secret_inputs: BTreeMap<String, String>,
}

/// An input a command takes (section 9.12).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandInput {
    /// What the value is, for `muructl command list` and prompts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The command refuses to run without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub required: Option<bool>,
    /// The value when none is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// A regular expression the whole value must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// The value is never shown, logged or put in an event, and may only be
    /// used in `env`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("default" = false))]
    pub secret: Option<bool>,
}

/// Why a project's configuration could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    /// The file exists but could not be read.
    #[error("reading {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The file is not valid TOML, or the table has a wrong or unknown key.
    #[error("{path}: {message}")]
    Invalid {
        /// The file.
        path: PathBuf,
        /// What is wrong, as toml reports it.
        message: String,
    },
}

/// The names of a project's configuration files, in the order they are tried.
pub const PROJECT_FILES: [&str; 2] = ["muru.toml", "pyproject.toml"];

/// Read a project's `[tool.muru]` table from `dir`: muru.toml (the keys at
/// the top level) is tried first, then pyproject.toml. Returns the file
/// read and the table, or None when the project has neither file or a
/// pyproject.toml without the table.
pub fn load_project(dir: &Path) -> Result<Option<(PathBuf, ToolMuru)>, ProjectError> {
    for name in PROJECT_FILES {
        let path = dir.join(name);

        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(ProjectError::Read { path, source }),
        };

        let table = if name == "muru.toml" {
            Some(
                parse_muru_toml(&text).map_err(|message| ProjectError::Invalid {
                    path: path.clone(),
                    message: with_daemon_hint(message, &text),
                })?,
            )
        } else {
            parse_pyproject(&text).map_err(|message| ProjectError::Invalid {
                path: path.clone(),
                message,
            })?
        };

        if let Some(table) = table {
            return Ok(Some((path, table)));
        }
    }

    Ok(None)
}

/// The name by convention of a file for `muructl apply` that is kept
/// beside a project's code, where `muru.toml` is the project's settings
/// (ADR 0079, in place of the muru.deploy.toml of ADR 0051: the file
/// holds releases, not the daemon's settings).
pub const DEPLOY_FILE: &str = "muru.deploy.toml";

/// A refusal of a project's settings file, with what the file is taken
/// for when the key refused belongs to a file for apply: an applied
/// file saved as muru.toml beside the code is the usual cause.
fn with_daemon_hint(message: String, text: &str) -> String {
    let Ok(table) = text.parse::<toml::Table>() else {
        return message;
    };

    let project = schema::top_level_keys(schema::File::Project);
    let mut daemon = schema::top_level_keys(schema::File::Daemon);
    daemon.extend(schema::top_level_keys(schema::File::Deployment));

    // `app` is a project's key as a name and a file for apply's as a
    // table of applications (issue 1121).

    match table.iter().map(|(key, _)| key).find(|key| {
        (daemon.contains(*key) && !project.contains(*key))
            || (key.as_str() == "app" && table[key.as_str()].is_table())
    }) {
        Some(key) => format!(
            "{message}\n`{key}` is a key of a file for muructl apply, and this file is read as \
             the project's settings; a file for muructl apply beside the code is named \
             {DEPLOY_FILE}"
        ),
        None => message,
    }
}

/// The pyproject.toml whose `[tool.muru]` table is not read because the
/// project has a muru.toml too, which is used in its place: the two are
/// never merged.
pub fn passed_over(dir: &Path) -> Option<PathBuf> {
    if !dir.join("muru.toml").is_file() {
        return None;
    }

    let path = dir.join("pyproject.toml");
    let text = std::fs::read_to_string(&path).ok()?;
    let table = text.parse::<toml::Table>().ok()?;

    table
        .get("tool")
        .and_then(|tool| tool.get("muru"))
        .is_some()
        .then_some(path)
}

/// The per-developer file beside a project's pyproject.toml or muru.toml
/// (section 13.1), never committed.
pub const LOCAL_FILE: &str = "muru.local.toml";

/// Read a project's muru.local.toml from `dir`, which holds the `[run]`
/// table and a `[build]` table with `when` and nothing else: a key outside
/// them is refused, naming `committed`, the project's own file, as where
/// it belongs. Returns the file read and what it holds, or None when
/// there is no such file.
pub fn load_local(
    dir: &Path,
    committed: Option<&Path>,
) -> Result<Option<(PathBuf, LocalFile)>, ProjectError> {
    let path = dir.join(LOCAL_FILE);

    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(ProjectError::Read { path, source }),
    };

    let table = parse_local(&text, committed).map_err(|message| ProjectError::Invalid {
        path: path.clone(),
        message,
    })?;

    Ok(Some((path, table)))
}

/// Parse a muru.local.toml: the `[run]` table, and `[build]` with `when`.
pub fn parse_local(text: &str, committed: Option<&Path>) -> Result<LocalFile, String> {
    let document: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
    let there = committed.map_or_else(
        || "the project's pyproject.toml or muru.toml".to_owned(),
        |path| path.display().to_string(),
    );

    if let Some(key) = document.keys().find(|key| {
        !matches!(
            key.as_str(),
            "run"
                | "build"
                | "instrumentation"
                | "tracing"
                | "lazy_imports"
                | "import_report"
                | "instance"
                | "places"
                | "vars"
                | "static"
                | "client_class"
                | "request_filter"
                | "secrets"
        )
    }) {
        return Err(format!(
            "{key} is not a key of {LOCAL_FILE}, which takes only the [run] table, the when key of [build], [[instrumentation]], tracing, lazy_imports, import_report, instance, [places], [vars], [secrets], [[static]], [[client_class]] and [[request_filter]]; the application's settings belong in {there}"
        ));
    }

    let instance = match document.get("instance") {
        Some(toml::Value::String(name)) => {
            check_instance_name(name)?;
            Some(name.clone())
        }
        Some(_) => return Err("instance is the name of an instance, a string".to_owned()),
        None => None,
    };

    let run = match document.get("run") {
        Some(run) => run
            .clone()
            .try_into::<RunSettings>()
            .map_err(|error| format!("[run] {error}"))?,
        None => RunSettings::default(),
    };

    run.check().map_err(|error| format!("[run] {error}"))?;

    if !run.places.is_empty() {
        return Err(format!(
            "[run.places] is a table of the project's own file; in {LOCAL_FILE} the places of \
             this machine are bound in [places]"
        ));
    }

    let places = match document.get("places") {
        Some(places) => places
            .clone()
            .try_into::<BTreeMap<String, places::Binding>>()
            .map_err(|error| format!("[places] {error}"))?,
        None => BTreeMap::new(),
    };

    if !run.vars.is_empty() {
        return Err(format!(
            "[run.vars] is a table of the project's own file; in {LOCAL_FILE} the named values \
             of this machine are set in [vars]"
        ));
    }

    let vars = match document.get("vars") {
        Some(vars) => vars
            .clone()
            .try_into::<BTreeMap<String, String>>()
            .map_err(|error| format!("[vars] {error}"))?,
        None => BTreeMap::new(),
    };

    // The build table here is for one machine: when alone, since extras
    // and groups describe the application and belong in the project.

    let build_when = match document.get("build") {
        Some(toml::Value::Table(build)) => {
            if let Some(key) = build.keys().find(|key| key.as_str() != "when") {
                return Err(format!(
                    "[build] {key} is not a key of {LOCAL_FILE}, whose [build] table takes only the when key; the rest of [build] belongs in {there}"
                ));
            }

            match build.get("when") {
                Some(value) => Some(
                    value
                        .clone()
                        .try_into::<BuildWhen>()
                        .map_err(|error| format!("[build] when: {error}"))?,
                ),
                None => None,
            }
        }
        Some(_) => return Err("[build] is not a table".to_owned()),
        None => None,
    };

    let instrumentation = match document.get("instrumentation") {
        Some(entries) => entries
            .clone()
            .try_into::<Vec<Instrumentation>>()
            .map_err(|error| format!("[[instrumentation]] {error}"))?,
        None => Vec::new(),
    };

    check_instrumentation(&instrumentation)?;

    let tracing = match document.get("tracing") {
        Some(tracing) => Some(
            tracing
                .clone()
                .try_into::<Tracing>()
                .map_err(|error| format!("tracing: {error}"))?,
        ),
        None => None,
    };

    let flag = |key: &str| match document.get(key) {
        Some(toml::Value::Boolean(on)) => Ok(Some(*on)),
        Some(_) => Err(format!("{key}: true or false")),
        None => Ok(None),
    };

    // Section 11.2: a filter of this file is for the application's own
    // requests.

    let request_filter = machine_filters(&document)?;
    read_request_filters(&request_filter, muru_common::filters::Level::Application)?;

    Ok(LocalFile {
        run,
        build_when,
        instrumentation,
        tracing,
        lazy_imports: flag("lazy_imports")?,
        import_report: flag("import_report")?,
        instance,
        places,
        vars,
        static_dirs: machine_static(&document)?,
        client_class: machine_classes(&document)?,
        request_filter,
        secrets: machine_secrets(&document)?,
    })
}

/// The `[[client_class]]` rules of muru.local.toml or a serve file
/// (issue 1172), each checked, with no name given twice.
fn machine_classes(document: &toml::Table) -> Result<Vec<ClientClass>, String> {
    let classes = match document.get("client_class") {
        Some(entries) => entries
            .clone()
            .try_into::<Vec<ClientClass>>()
            .map_err(|error| format!("[[client_class]] {error}"))?,
        None => Vec::new(),
    };

    check_client_classes(&classes)?;
    Ok(classes)
}

/// The `[[request_filter]]` tables of muru.local.toml or a serve file
/// (issue 1422), checked where the level they are at is known.
fn machine_filters(document: &toml::Table) -> Result<Vec<RequestFilter>, String> {
    match document.get("request_filter") {
        Some(entries) => entries
            .clone()
            .try_into::<Vec<RequestFilter>>()
            .map_err(|error| format!("[[request_filter]] {error}")),
        None => Ok(Vec::new()),
    }
}

/// The `[secrets]` table of muru.local.toml or a serve file (issue
/// 1185), checked.
fn machine_secrets(document: &toml::Table) -> Result<BTreeMap<String, SecretBinding>, String> {
    let secrets = match document.get("secrets") {
        Some(secrets) => secrets
            .clone()
            .try_into::<BTreeMap<String, SecretBinding>>()
            .map_err(|error| format!("[secrets] {error}"))?,
        None => BTreeMap::new(),
    };

    check_secret_bindings(&secrets).map_err(|error| format!("[secrets] {error}"))?;
    Ok(secrets)
}

/// Check a list of `[[client_class]]` rules that one file gives: each
/// rule, and that no name is given twice.
pub fn check_client_classes(classes: &[ClientClass]) -> Result<(), String> {
    let mut seen = std::collections::BTreeSet::new();

    for class in classes {
        check_client_class(class)?;

        if !seen.insert(class.name.as_str()) {
            return Err(format!("client_class {} is declared twice", class.name));
        }
    }

    Ok(())
}

/// The `[[static]]` entries of a file that is one machine's, a
/// muru.local.toml or the file `muructl serve --config` names (issue
/// 1158): full entries, checked as the project's are, except that a
/// `dir` may be an absolute path.
fn machine_static(document: &toml::Table) -> Result<Vec<StaticDir>, String> {
    let entries = match document.get("static") {
        Some(entries) => entries
            .clone()
            .try_into::<Vec<StaticDir>>()
            .map_err(|error| format!("[[static]] {error}"))?,
        None => Vec::new(),
    };

    check_machine_static(&entries).map_err(|error| format!("[[static]] {error}"))?;
    Ok(entries)
}

/// What a serve file holds: muru.serve.toml in the project directory,
/// the image's settings (ADR 0118), and the file `muructl serve
/// --config` or `MURU_SERVE_CONFIG` names (section 13.9, ADR 0108), the
/// settings of whoever operates one deployment, each laid over the
/// project's own as muru.local.toml's are for `muructl run`. A key it
/// does not set is the project's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServeFile {
    /// The `[serve]` table, over the project's serve table.
    pub serve: ServeSettings,
    /// The `[places]` table: where the project's named places are in
    /// this deployment, over the project's serve table's.
    pub places: BTreeMap<String, places::Binding>,
    /// The `[vars]` table: the values of the project's named values in
    /// this deployment, over the project's serve table's.
    pub vars: BTreeMap<String, String>,
    /// The `[[static]]` entries, each in place of the project's entry
    /// with the same path prefix or added to them. A `dir` may be an
    /// absolute path.
    pub static_dirs: Vec<StaticDir>,
    /// The `[[instrumentation]]` entries, which come before the
    /// project's.
    pub instrumentation: Vec<Instrumentation>,
    /// `tracing`, in place of the project's.
    pub tracing: Option<Tracing>,
    /// `lazy_imports`, in place of the project's.
    pub lazy_imports: Option<bool>,
    /// `import_report`, in place of the project's.
    pub import_report: Option<bool>,
    /// The `[[client_class]]` rules (issue 1172). Those of
    /// muru.serve.toml are tried before the project's own; those of the
    /// file `--config` names are tried before both. Each takes the place
    /// of a class of the same name below it.
    pub client_class: Vec<ClientClass>,
    /// The `[[request_filter]]` tables (issue 1422), layered as the
    /// client classes are.
    pub request_filter: Vec<RequestFilter>,
    /// The `[secrets]` table (issue 1185): where the secrets the project
    /// names come from in this deployment, by the secret's name.
    pub secrets: BTreeMap<String, SecretBinding>,
}

/// What the serve file is called in a message.
const SERVE_FILE: &str = "a serve file";

/// The keys of the serve file's `[serve]` table that are refused, each
/// with where what it would set is said (issue 1158). Those that find
/// the files or act on one invocation are options, and the tables of
/// names sit at the file's top level, as muru.local.toml has them.
const SERVE_FILE_REFUSED: [(&str, &str); 7] = [
    (
        "chdir",
        "the project is found before any file is read, with --chdir or MURU_SERVE_CHDIR",
    ),
    (
        "config",
        "a serve file names no other; --config or MURU_SERVE_CONFIG names the deployment's",
    ),
    (
        "print_config",
        "--print-config is given to the one command that is to print its settings",
    ),
    (
        "label",
        "a label belongs to one start, and is given with --label",
    ),
    (
        "places",
        "in this file the places of the deployment are bound in [places]",
    ),
    (
        "vars",
        "in this file the named values of the deployment are set in [vars]",
    ),
    ("static", "in this file the entries are [[static]]"),
];

/// Read the serve file at `path`.
pub fn load_serve_file(path: &Path) -> Result<ServeFile, ProjectError> {
    let text = std::fs::read_to_string(path).map_err(|source| ProjectError::Read {
        path: path.to_path_buf(),
        source,
    })?;

    parse_serve_file(&text).map_err(|message| ProjectError::Invalid {
        path: path.to_path_buf(),
        message,
    })
}

/// Parse a serve file: the `[serve]` table, `[places]`, `[vars]`,
/// `[[static]]`, `[[instrumentation]]`, `tracing`, `lazy_imports` and
/// `import_report`. Anything else is refused, saying where it belongs.
pub fn parse_serve_file(text: &str) -> Result<ServeFile, String> {
    let document: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;

    if document.contains_key("env") {
        return Err(format!(
            "env is not a key of {SERVE_FILE}: set a variable on the container, and name it in \
             pass_env when clean_env is on"
        ));
    }

    if let Some(key) = document.keys().find(|key| {
        !matches!(
            key.as_str(),
            "serve"
                | "places"
                | "vars"
                | "static"
                | "instrumentation"
                | "tracing"
                | "lazy_imports"
                | "import_report"
                | "client_class"
                | "request_filter"
                | "secrets"
        )
    }) {
        return Err(format!(
            "{key} is not a key of {SERVE_FILE}, which takes only the [serve] table, [places], \
             [vars], [secrets], [[static]], [[instrumentation]], [[client_class]], \
             [[request_filter]], tracing, lazy_imports and import_report; \
             the application's settings belong in the project's pyproject.toml or muru.toml"
        ));
    }

    let serve = match document.get("serve") {
        Some(toml::Value::Table(serve)) => {
            if let Some((key, why)) = SERVE_FILE_REFUSED
                .iter()
                .find(|(key, _)| serve.contains_key(*key))
            {
                return Err(format!("[serve] {key} is not a key of {SERVE_FILE}: {why}"));
            }

            toml::Value::Table(serve.clone())
                .try_into::<ServeSettings>()
                .map_err(|error| format!("[serve] {error}"))?
        }
        Some(_) => return Err("[serve] is not a table".to_owned()),
        None => ServeSettings::default(),
    };

    check_request_caps(serve.limits.as_ref()).map_err(|error| format!("[serve] {error}"))?;
    check_serve_timeout_names(&serve, "the [serve] table")
        .map_err(|error| format!("[serve] {error}"))?;

    if let Some(tunnel) = &serve.tunnel {
        tunnel
            .check()
            .map_err(|error| format!("[serve.tunnel] {error}"))?;
    }

    let places = match document.get("places") {
        Some(places) => places
            .clone()
            .try_into::<BTreeMap<String, places::Binding>>()
            .map_err(|error| format!("[places] {error}"))?,
        None => BTreeMap::new(),
    };

    let vars = match document.get("vars") {
        Some(vars) => vars
            .clone()
            .try_into::<BTreeMap<String, String>>()
            .map_err(|error| format!("[vars] {error}"))?,
        None => BTreeMap::new(),
    };

    let instrumentation = match document.get("instrumentation") {
        Some(entries) => entries
            .clone()
            .try_into::<Vec<Instrumentation>>()
            .map_err(|error| format!("[[instrumentation]] {error}"))?,
        None => Vec::new(),
    };

    check_instrumentation(&instrumentation)?;

    let tracing = match document.get("tracing") {
        Some(tracing) => Some(
            tracing
                .clone()
                .try_into::<Tracing>()
                .map_err(|error| format!("tracing: {error}"))?,
        ),
        None => None,
    };

    let flag = |key: &str| match document.get(key) {
        Some(toml::Value::Boolean(on)) => Ok(Some(*on)),
        Some(_) => Err(format!("{key}: true or false")),
        None => Ok(None),
    };

    Ok(ServeFile {
        serve,
        places,
        vars,
        static_dirs: machine_static(&document)?,
        client_class: machine_classes(&document)?,
        request_filter: machine_filters(&document)?,
        secrets: machine_secrets(&document)?,
        instrumentation,
        tracing,
        lazy_imports: flag("lazy_imports")?,
        import_report: flag("import_report")?,
    })
}

/// Parse a muru.toml: the `[tool.muru]` keys at the top level.
pub fn parse_muru_toml(text: &str) -> Result<ToolMuru, String> {
    let table: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;

    if table.contains_key("instance") {
        return Err(INSTANCE_IS_LOCAL.to_owned());
    }

    toml::from_str(text)
        .map_err(|error| error.to_string())
        .and_then(checked_app)
}

/// A project's table with its `app` checked as an application name is
/// (issue 1121).
fn checked_app(table: ToolMuru) -> Result<ToolMuru, String> {
    check_project_secrets(&table)?;

    if let Some(app) = &table.app
        && !valid_name(app)
    {
        return Err(format!(
            "app {app:?} is not a valid application name: lowercase letters, digits and \
             hyphens, up to 63 characters"
        ));
    }

    // Section 4.6 (ADR 0110): caps are the operator's, and the tables
    // committed with the project are the application's.

    if table.run.as_ref().is_some_and(|run| run.limits.is_some()) {
        return Err(format!(
            "limits is not a table of the project's run table: caps on what the application \
             asks are one machine's, set in [run.limits] of {LOCAL_FILE} or with \
             --max-body-size and --timeout; the application asks in its own table and its \
             requests rules"
        ));
    }

    if let Some(serve) = &table.serve {
        if serve.limits.is_some() {
            return Err(
                "limits is not a table of the project's serve table: caps on what the \
                 application asks are the operator's, set in [serve.limits] of the file \
                 muructl serve --config names, with --max-body-size and --timeout, or with \
                 MURU_SERVE_MAX_BODY_SIZE and MURU_SERVE_TIMEOUT; the application asks in its \
                 own table and its requests rules"
                    .to_owned(),
            );
        }

        if serve.tunnel.is_some() {
            return Err(
                "tunnel is not a table of the project's serve table: a tunnel and its token \
                 are one deployment's, set in [serve.tunnel] of muru.serve.toml or of the \
                 file muructl serve --config names"
                    .to_owned(),
            );
        }

        check_serve_timeout_names(serve, "the project's serve table")?;
    }

    Ok(table)
}

/// The names `--timeout` takes for the four timeouts of a request that
/// an application asks for and an operator caps (section 4.6), each
/// with its key in a `limits` table.
pub const REQUEST_TIMEOUT_NAMES: [(&str, &str); 4] = [
    ("queue", "queue_timeout"),
    ("deadline", "request_deadline"),
    ("body_idle", "body_idle_timeout"),
    ("response_idle", "response_idle_timeout"),
];

/// Refuse a request timeout in a serve table's `timeout` list: the
/// application asks for one in its own table, and the operator caps it
/// in `[serve.limits]`, with `--timeout` or with `MURU_SERVE_TIMEOUT`.
fn check_serve_timeout_names(serve: &ServeSettings, table: &str) -> Result<(), String> {
    for item in serve.timeout.iter().flatten() {
        let name = item.split_once('=').map_or(item.as_str(), |(name, _)| name);

        if let Some((name, key)) = REQUEST_TIMEOUT_NAMES
            .iter()
            .find(|(known, _)| *known == name.trim())
        {
            return Err(format!(
                "timeout: {name} is not a timeout of {table}: the application asks for \
                 {key} in the timeouts of its own table or of a requests rule, and the \
                 operator caps it as {key} in [serve.limits] of the file muructl serve \
                 --config names, with --timeout {name}= or with MURU_SERVE_TIMEOUT"
            ));
        }
    }

    Ok(())
}

/// The `[tool.muru]` table of a pyproject.toml, if it has one.
pub fn parse_pyproject(text: &str) -> Result<Option<ToolMuru>, String> {
    #[derive(Deserialize)]
    struct Pyproject {
        #[serde(default)]
        tool: Tool,
    }
    #[derive(Deserialize, Default)]
    struct Tool {
        #[serde(default)]
        muru: Option<ToolMuru>,
    }
    let table: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;

    if table
        .get("tool")
        .and_then(|tool| tool.get("muru"))
        .and_then(|muru| muru.get("instance"))
        .is_some()
    {
        return Err(format!("[tool.muru] {INSTANCE_IS_LOCAL}"));
    }

    let project: Pyproject = toml::from_str(text).map_err(|error| error.to_string())?;
    project.tool.muru.map(checked_app).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_projects_app_is_checked_as_an_application_name() {
        // Issue 1121.

        let table = parse_pyproject("[tool.muru]\napp = 'welcome'\n")
            .unwrap()
            .unwrap();
        assert_eq!(table.app.as_deref(), Some("welcome"));
        assert_eq!(
            parse_muru_toml("app = 'welcome'\n").unwrap().app.as_deref(),
            Some("welcome")
        );

        for refused in [
            parse_pyproject("[tool.muru]\napp = 'Welcome'\n").map(|_| ()),
            parse_muru_toml("app = 'my_app'\n").map(|_| ()),
        ] {
            assert!(
                refused
                    .unwrap_err()
                    .contains("is not a valid application name")
            );
        }
    }

    #[test]
    fn an_error_page_template_is_compiled_when_its_table_is_checked() {
        let pages = |template: &str| {
            BTreeMap::from([(
                "503:maintenance".to_owned(),
                ErrorPage {
                    template: Some(template.to_owned()),
                    ..ErrorPage::default()
                },
            )])
        };

        assert!(check_error_pages(&pages("<h1>{{ status }}</h1> {status}"), false).is_ok());

        let refused =
            check_error_pages(&pages("ok\n{% if app %}{{ nmae }}{% endif %}"), false).unwrap_err();
        assert!(
            refused.starts_with(
                "error_pages: 503:maintenance: template: line 2: nmae is not a value a page has"
            ),
            "{refused}"
        );
    }

    #[test]
    fn release_metadata_is_kept_within_its_limits() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect()
        };

        // Issue 866: the well-known keys and a prefixed key of a tool's
        // own are kept, and an empty value is left out.

        let given = map(&[
            ("commit", "4f2a9c1e0b3d"),
            ("ref", "refs/heads/main"),
            ("url", "https://git.example.com/shop/pull/42"),
            ("description", "Fix the basket total\nand its tax"),
            ("hosting.example/pr", "42"),
            ("dirty", ""),
        ]);
        let kept = check_metadata(&given).unwrap();
        assert_eq!(kept.len(), 5);
        assert!(!kept.contains_key("dirty"));

        let refused = |pairs: &[(&str, &str)]| check_metadata(&map(pairs)).unwrap_err();
        assert!(refused(&[("Commit", "x")]).contains("lowercase letters"));
        assert!(refused(&[("-x", "x")]).contains("starting with a letter or digit"));
        assert!(refused(&[(&"k".repeat(64), "x")]).contains("1 to 63"));
        assert!(refused(&[("note", &"v".repeat(1025))]).contains("more than 1024"));
        assert!(refused(&[("note", "a\u{7}b")]).contains("control character"));
        assert!(refused(&[("url", "javascript:alert(1)")]).contains("http or https"));

        let many: BTreeMap<String, String> =
            (0..33).map(|n| (format!("k{n}"), "v".to_owned())).collect();
        assert!(check_metadata(&many).unwrap_err().contains("33 keys"));

        let large: BTreeMap<String, String> = (0..9)
            .map(|n| (format!("k{n}"), "v".repeat(1000)))
            .collect();
        assert!(
            check_metadata(&large)
                .unwrap_err()
                .contains("more than the 8192")
        );

        // The views shorten a git commit and a branch or tag.

        let commit = "4f2a9c1e0b3d5a6b7c8d9e0f1a2b3c4d5e6f7a8b";
        assert_eq!(short_commit(commit), "4f2a9c1e0b3d");
        assert_eq!(short_commit("v1.0.0-12-g4f2a9c1"), "v1.0.0-12-g4f2a9c1");
        assert_eq!(short_ref("refs/tags/v1.0.0"), "v1.0.0");
        assert_eq!(
            metadata_origin(&map(&[
                ("commit", commit),
                ("ref", "refs/heads/main"),
                ("dirty", "true")
            ])),
            Some("commit 4f2a9c1e0b3d of main, uncommitted changes".to_owned())
        );
        assert_eq!(
            metadata_origin(&map(&[("url", "https://example.com")])),
            None
        );
    }

    #[test]
    fn media_is_a_root_of_every_mount_and_static_data_and_uploads_are_refused() {
        let source = Path::new("/src/shop");
        let dirs = places::DataDirs::new(PathBuf::from("/srv/data/shop"), None, None);
        let with_data = places::Provided {
            data: Some(&dirs),
            ..Default::default()
        };
        let none = places::Provided::default();
        let roots = vec!["media:reports".to_owned(), "files".to_owned()];

        assert_eq!(
            worker_root_paths(&roots, source, &with_data),
            [
                "/srv/data/shop/media/reports",
                "/src/shop/files",
                "/srv/data/shop/media"
            ]
        );
        assert_eq!(
            worker_root_paths(&["media:".to_owned()], source, &with_data),
            ["/srv/data/shop/media"]
        );
        assert_eq!(
            worker_root_paths(&roots, source, &none),
            ["/src/shop/files"]
        );
        assert!(check_sendfile(&roots, None).is_ok());

        for (root, why) in [
            ("static:", "a [[tool.muru.static]] entry serves"),
            ("data:", "never served"),
            ("uploads:x", "never served"),
        ] {
            let refused = check_sendfile(&[root.to_owned()], None).unwrap_err();
            assert!(refused.contains(why), "{root}: {refused}");
        }

        // The media part is Muru's, so it is not looked for in the source.

        assert!(check_sendfile_dirs(&["media:x".to_owned()], source).is_ok());
    }

    #[test]
    fn a_releases_relative_roots_are_taken_from_its_source_and_must_be_there() {
        let source = std::env::temp_dir().join(format!("muru-roots-{}", std::process::id()));
        std::fs::create_dir_all(source.join("media")).unwrap();
        let elsewhere = BTreeMap::from([(
            "elsewhere".to_owned(),
            places::Named {
                path: PathBuf::from("/srv/elsewhere"),
                create: places::Create::No,
                mode: None,
                base: places::Base::Path,
            },
        )]);
        let provided = places::Provided {
            named: Some(&elsewhere),
            ..Default::default()
        };
        let roots = vec!["media".to_owned(), "elsewhere:in".to_owned()];

        assert_eq!(
            sendfile_root_paths(&roots, &source, &provided),
            [
                source.join("media").display().to_string(),
                "/srv/elsewhere/in".to_owned()
            ]
        );
        assert!(check_sendfile(&roots, None).is_ok());

        // Issue 1030: an absolute root is refused, naming what to
        // declare, and a place that is not there resolves nowhere.

        let refused = check_sendfile(&["/srv/elsewhere".to_owned()], None).unwrap_err();
        assert_eq!(
            refused,
            "sendfile_roots: \"/srv/elsewhere\" is an absolute path; declare a place in \
             [tool.muru.places] and bind it where the project runs"
        );
        assert!(sendfile_root("nowhere:", &source, &provided).is_none());

        // A place may be bound or filled later; a relative root is part
        // of the release.

        assert!(check_sendfile_dirs(&roots, &source).is_ok());
        let missing = check_sendfile_dirs(&["reports".to_owned()], &source).unwrap_err();
        assert!(
            missing.contains("\"reports\" is not a directory in"),
            "{missing}"
        );
        assert!(check_sendfile(&[" ".to_owned()], None).is_err());

        // Issue 1027: one that leaves the source is refused, with the
        // source named where it is known, in a root and a static entry.

        let outside = ["../media".to_owned()];
        let named = format!("leaves the release's source ({})", source.display());
        let refused = check_release_sendfile(&outside, None, &source).unwrap_err();
        assert!(
            refused.starts_with("sendfile_roots: \"../media\" "),
            "{refused}"
        );
        assert!(refused.contains(&named), "{refused}");
        let refused = check_sendfile(&outside, None).unwrap_err();
        assert!(
            refused.contains("leaves the release's source; "),
            "{refused}"
        );

        let entry = StaticDir {
            path: "/assets/".to_owned(),
            dir: "../media".to_owned(),
            ..Default::default()
        };
        let refused = check_release_static(std::slice::from_ref(&entry), &source).unwrap_err();
        assert!(
            refused.starts_with("static \"/assets/\": \"../media\" "),
            "{refused}"
        );
        assert!(refused.contains(&named), "{refused}");

        // An upstream's roots have no source to be taken from.

        let upstream = Upstream {
            addresses: vec!["127.0.0.1:9000".to_owned()],
            sendfile_roots: vec!["media".to_owned()],
            ..Default::default()
        };
        assert!(check_upstream(&upstream).unwrap_err().contains("absolute"));
        std::fs::remove_dir_all(&source).unwrap();
    }

    #[test]
    fn instance_is_a_key_of_the_local_file_alone() {
        assert_eq!(
            parse_local("instance = 'dev'\n", None)
                .expect("parsed")
                .instance
                .as_deref(),
            Some("dev")
        );
        assert!(parse_local("instance = 'Dev'\n", None).is_err());
        assert!(
            parse_muru_toml("instance = 'dev'\n")
                .unwrap_err()
                .contains("instance is a key of muru.local.toml alone")
        );
        assert!(
            parse_pyproject("[tool.muru]\ninstance = 'dev'\n")
                .unwrap_err()
                .starts_with("[tool.muru] instance is a key of muru.local.toml alone")
        );

        let directory =
            std::env::temp_dir().join(format!("muru-config-local-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("made");
        std::fs::write(
            directory.join(LOCAL_FILE),
            "instance = 'dev'\n[run]\nport = 9\n",
        )
        .expect("written");
        let found = local_instance(&directory).expect("read");
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(found.map(|(_, name)| name).as_deref(), Some("dev"));
    }

    #[test]
    fn a_group_may_not_set_the_exit_grace() {
        let timeouts = Timeouts {
            exit_grace: Some("3s".to_owned()),
            ..Timeouts::default()
        };

        assert_eq!(
            check_group_timeouts(Some(&timeouts)).unwrap_err(),
            "timeouts.exit_grace applies to the whole release"
        );
    }

    #[test]
    fn a_group_may_set_its_own_start_timeout() {
        let group: Group = toml::from_str(
            "paths = ['/reports']\ntimeouts = { start_timeout = '10m', gil_stall_timeout = '1m' }\n",
        )
        .expect("parsed");
        let timeouts = group.timeouts.as_ref();

        assert_eq!(
            timeouts.and_then(|timeouts| timeouts.start_timeout.as_deref()),
            Some("10m")
        );
        assert!(check_group_timeouts(timeouts).is_ok());
    }

    #[test]
    fn names_follow_the_rules() {
        assert!(valid_name("shop"));
        assert!(valid_name("shop-2"));
        assert!(!valid_name("Shop"));
        assert!(!valid_name("-shop"));
        assert!(!valid_name(""));
        assert!(!valid_name("a".repeat(64).as_str()));

        assert!(check_mount_name("api-v2").is_ok());
        assert!(check_mount_name("async_plain").is_err());
        assert!(check_group_name("reports").is_ok());
        assert!(check_group_name("default").is_err());
        assert!(check_group_name("Reports").is_err());
        assert!(check_env_name("_SHOP_2").is_ok());
        assert!(check_env_name("2SHOP").is_err());
        assert!(check_env_name("SHOP-URL").is_err());
    }

    fn upload_route(keys: &str) -> Route {
        toml::from_str(&format!("host = 'shop'\napp = 'shop'\n{keys}")).unwrap()
    }

    #[test]
    fn upload_settings_resolve_with_their_defaults() {
        let settings = check_upload(&upload_route("upload = 'raw'"))
            .unwrap()
            .unwrap();
        assert_eq!(settings.mode, "raw");
        assert_eq!(settings.max_file_size, None);
        assert_eq!(settings.max_files, DEFAULT_MAX_FILES);
        assert_eq!(settings.hash, vec!["sha256".to_owned()]);
        assert!(!settings.precheck);
        assert_eq!(settings.spool_quota, DEFAULT_SPOOL_QUOTA);

        let settings = check_upload(&upload_route(
            "upload = 'multipart'\nmax_file_size = '5MB'\nhash = ['sha512', 'sha1']\nspool_quota = '1GB'",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(settings.max_file_size, Some(5 * 1024 * 1024));
        assert_eq!(settings.hash, vec!["sha512".to_owned(), "sha1".to_owned()]);
        assert_eq!(settings.spool_quota, 1024 * 1024 * 1024);
        assert_eq!(check_upload(&upload_route("")).unwrap(), None);
    }

    #[test]
    fn moments_are_read_in_their_time_zone() {
        // 09:00 in Sydney in November is 22:00 UTC the day before.

        assert_eq!(
            parse_moment("2026-11-02T09:00", Some("Australia/Sydney")),
            Ok(1_793_570_400_000)
        );
        assert_eq!(
            parse_moment("2026-11-01T22:00:00Z", Some("Australia/Sydney")),
            Ok(1_793_570_400_000)
        );

        // 02:30 does not exist on the morning clocks go forward in New
        // York; it is read as 03:30.

        assert_eq!(
            parse_moment("2026-03-08T02:30", Some("America/New_York")),
            parse_moment("2026-03-08T03:30", Some("America/New_York"))
        );
        assert!(parse_moment("2026-11-02T09:00", Some("Mars/Olympus")).is_err());
        assert!(parse_moment("tomorrow", None).is_err());
    }

    #[test]
    fn overlays_are_checked() {
        let overlay = |text: &str| -> Overlay { toml::from_str(text).unwrap() };
        assert!(check_overlay(
            "backup",
            &overlay("routes.shop-root = { mode = 'read-only', deny = ['POST'], error_pages = { '503:read_only' = { template = '<p>Back at 3</p>' } } }\ntrigger = { schedule = { start = '2026-11-02T02:00', end = '2026-11-02T03:00', timezone = 'UTC' } }")
        )
        .is_ok());
        assert!(check_overlay(
            "crawler-surge",
            &overlay("routes.shop-root.client_routes = { ai-crawler = { target = { static = '/srv/shop/snapshot' } } }")
        )
        .is_ok());
        assert!(check_overlay(
            "nightly",
            &overlay("apps.shop = { maintenance = true }\ntrigger = { schedule = { cron = '0 2 * * *', duration = '1h', timezone = 'Australia/Sydney' } }\nwarm_up = { lead = '30m' }\nadvisory = true")
        )
        .is_ok());

        for (text, expected) in [
            ("priority = 1", "changes no route"),
            ("routes.a = { deny = ['post'] }", "not a method"),
            ("routes.a = { answer = 'read_only' }", "answer needs deny"),
            ("routes.a = { traffic = {} }", "one of pin and split"),
            ("routes.a = { error_pages = {} }", "names no page"),
            ("routes.a = { client_routes = {} }", "names no class"),
            (
                "routes.a = { client_routes = { bot = {} } }",
                "bot sets nothing",
            ),
            (
                "routes.a = { client_routes = { 'Bot' = { mode = 'read-only' } } }",
                "client_routes",
            ),
            (
                "routes.a = { client_routes = { bot = { client_routes = { x = { mode = 'read-only' } } } } }",
                "not on a client class's",
            ),
            (
                "routes.a = { client_routes = { bot = { target = {} } } }",
                "client_routes.bot: target names one of",
            ),
            (
                "routes.a = { error_pages = { '503' = { file = 'down.html' } } }",
                "absolute",
            ),
            (
                "routes.a = { target = { app = 'x', upstream = 'y' } }",
                "one of app, static",
            ),
            (
                "apps.shop = { maintenance = true }\ntrigger = { schedule = { start = 'soon' } }",
                "schedule: start",
            ),
            (
                "apps.shop = { maintenance = true }\ntrigger = { schedule = { cron = '0 2 * * *' } }",
                "cron needs a duration",
            ),
            (
                "apps.shop = { maintenance = true }\ntrigger = { schedule = { cron = '0 2 * * *', start = '2026-11-02T09:00' } }",
                "one of start and cron",
            ),
            (
                "apps.shop = { maintenance = true }\ntrigger = { schedule = { cron = '0 25 * * *', duration = '1h' } }",
                "hour \"25\"",
            ),
            (
                "apps.shop = { maintenance = true }\nwarm_up = { lead = '30m' }",
                "warm_up needs a schedule",
            ),
            (
                "apps.shop = { maintenance = true }\nlatch = true",
                "latch applies to a schedule or a condition",
            ),
            (
                "apps.shop = { maintenance = true }\nadvisory = true\ntrigger = { condition = 'c' }",
                "advisory applies to a schedule",
            ),
            (
                "apps.shop = { maintenance = true }\ncooldown = '1m'",
                "cooldown applies to an overlay a condition activates",
            ),
            (
                "apps.shop = { maintenance = true }\ntrigger = { condition = 'c', schedule = { cron = '@daily', duration = '1h' } }",
                "do not go together",
            ),
            (
                "apps.shop = { maintenance = true }\npreconditions = { probe = '/healthz' }",
                "probe needs release_ready",
            ),
            (
                "apps.shop = { maintenance = true }\npreconditions = { release_ready = 'r2', probe = 'healthz' }",
                "is a path",
            ),
            ("apps.shop = {}", "apps.shop: sets nothing"),
            ("apps.shop = { min_workers = 0 }", "at least 1"),
            (
                "apps.shop = { min_workers = 4, max_workers = 2 }",
                "below min_workers",
            ),
            ("apps.shop = { scale_in = 'never' }", "not hold or normal"),
            (
                "apps.shop = { cap_workers = 0 }",
                "cap_workers must be at least 1",
            ),
            (
                "apps.shop = { cap_workers = 4, max_workers = 8 }",
                "do not go together",
            ),
            (
                "apps.shop = { min_workers = 4, cap_workers = 2 }",
                "below min_workers",
            ),
            (
                "apps.shop = { group = 'reports', maintenance = true }",
                "none is set",
            ),
            (
                "apps.shop = { maintenance = true }\ntrigger = { schedule = { start = '2026-11-02T09:00', end = '2026-11-02T08:00', timezone = 'UTC' } }",
                "end must be after",
            ),
        ] {
            let error = check_overlay("o", &overlay(text)).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn capacity_schedules_are_overlays_and_back() {
        let document = Document::parse(
            "[[app.shop.schedule]]\nname = 'black-friday'\nstart = '2026-11-27T00:00'\nend = '2026-11-30T23:59'\ntimezone = 'America/New_York'\nmin_workers = 24\nmax_workers = 48\nwarm_up = '30m'\nscale_in = 'hold'\nfreeze_deploys = true\n",
        )
        .unwrap();
        let schedule = &document.app["shop"].schedule[0];
        let overlay = schedule.overlay("shop");
        assert!(check_overlay("shop.black-friday", &overlay).is_ok());
        assert_eq!(overlay.apps["shop"].min_workers, Some(24));
        assert_eq!(overlay.warm_up.as_ref().unwrap().lead, "30m");
        assert_eq!(
            CapacitySchedule::from_overlay("shop.black-friday", &overlay),
            Some(("shop".to_owned(), schedule.clone()))
        );
        assert_eq!(CapacitySchedule::from_overlay("backup", &overlay), None);

        // Issue 712: a schedule's cap is the overlay's too.

        let capped = Document::parse(
            "[[app.reports.schedule]]\nname = 'office-hours'\ncron = '0 9 * * mon-fri'\nduration = '8h'\ngroup = 'batch'\ncap_workers = 2\n",
        )
        .unwrap();
        let capped_schedule = &capped.app["reports"].schedule[0];
        let capped_overlay = capped_schedule.overlay("reports");
        assert!(check_overlay("reports.office-hours", &capped_overlay).is_ok());
        assert_eq!(capped_overlay.apps["reports"].cap_workers, Some(2));
        assert_eq!(
            CapacitySchedule::from_overlay("reports.office-hours", &capped_overlay),
            Some(("reports".to_owned(), capped_schedule.clone()))
        );

        let mut merged = document.clone();
        let error = merged.merge(document).unwrap_err();
        assert!(error.contains("schedule black-friday of shop is declared twice"));
    }

    #[test]
    fn rates_are_parsed() {
        assert_eq!(parse_rate("2/s"), Ok((2, 1)));
        assert_eq!(parse_rate("100 / m"), Ok((100, 60)));
        assert_eq!(parse_rate("1000/hour"), Ok((1000, 3600)));

        for bad in ["2", "0/s", "2/d", "x/s"] {
            assert!(parse_rate(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rate_limits_resolve_with_their_defaults() {
        let limit: RateLimit = toml::from_str("rate = '120/m'").unwrap();
        let settings = check_rate_limit("crawlers", &limit).unwrap();
        assert_eq!(settings.key, vec!["address".to_owned()]);
        assert!((settings.per_second - 2.0).abs() < f64::EPSILON);
        assert_eq!(settings.burst, 120);
        assert_eq!(settings.action, "reject");
        assert_eq!((settings.ipv4_prefix, settings.ipv6_prefix), (32, 64));

        let limit: RateLimit = toml::from_str(
            "rate = '2/s'\nburst = 10\nkey = ['client_class', 'header:x-api-key']\naction = 'delay'\nmax_delay = '500ms'\nmatch = { client_class = ['ai-crawler'] }",
        )
        .unwrap();
        let settings = check_rate_limit("crawlers", &limit).unwrap();
        assert_eq!(settings.classes, vec!["ai-crawler".to_owned()]);
        assert_eq!(settings.key.len(), 2);
        assert_eq!(settings.max_delay, std::time::Duration::from_millis(500));

        for (text, expected) in [
            ("rate = '2/s'\nkey = 'path'", "key \"path\""),
            ("rate = '2/s'\naction = 'drop'", "action must be"),
            ("rate = '2/s'\nmax_delay = '1s'", "max_delay needs"),
            ("rate = '2/s'\nipv6_prefix = 0", "ipv6_prefix"),
            ("rate = 'often'", "rate:"),
        ] {
            let limit: RateLimit = toml::from_str(text).unwrap();
            let error = check_rate_limit("crawlers", &limit).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }

        assert!(check_rate_limit("Crawlers", &RateLimit::default()).is_err());
        assert!(check_rate_limit("ai_crawler", &RateLimit::default()).is_err());
    }

    #[test]
    fn request_filters_are_checked() {
        use muru_common::filters::Level;

        let filter = |text: &str| -> RequestFilter { toml::from_str(text).unwrap() };
        let read = |text: &str| read_request_filter(&filter(text), Level::Operator);

        let whole = read(
            "name = 'noise'\npaths = ['/healthz', '/sites/*/live']\nexact = true\n\
             match = { method = ['get'], host = ['Shop.example.com'], client_class = ['bots'] }\n\
             app = 'shop'\nvirtual_host = ['main']\ngroup = 'default'\n\
             status = [404, '500-503', '3xx']\nslower_than = '1500ms'\n\
             reason = 'queue_timeout'\nwebsocket_close = ['abnormal']\n\
             any_of = ['errors', 'slow:250ms']\nnone_of = 'path:/api'\n",
        )
        .unwrap();

        assert_eq!(
            whole.describe(),
            "paths = ['/healthz', '/sites/*/live'], exact = true, match.client_class = ['bots'], \
             match.host = ['shop.example.com'], match.method = ['GET'], app = 'shop', virtual_host = \
             'main', group = 'default', status = ['404', '500-503', '3xx'], slower_than = \
             '1500ms', reason = 'queue_timeout', websocket_close = 'abnormal', any_of = \
             ['errors', 'slow:250ms'], none_of = 'path:/api'"
        );

        for (text, says) in [
            (
                "name = 'Noise'\nstatus = 404",
                "is not a valid request filter name",
            ),
            ("name = 'slow'\nstatus = 404", "slow is a name Muru gives"),
            (
                "name = 'x'",
                "request_filter x: it says nothing of the requests",
            ),
            ("name = 'x'\nexact = true", "exact needs paths"),
            ("name = 'x'\npaths = ['/a**']", "request_filter x: paths:"),
            (
                "name = 'x'\nmatch = {}",
                "match names no client_class, host or method",
            ),
            (
                "name = 'x'\nstatus = 'ok'",
                "status: \"ok\" is not a status",
            ),
            ("name = 'x'\nstatus = []", "status has nothing in it"),
            ("name = 'x'\nslower_than = 'soon'", "slower_than:"),
            (
                "name = 'x'\nreason = 'Queue timeout'",
                "is not a reason such as",
            ),
            (
                "name = 'x'\nwebsocket_close = 'gone'",
                "is not one of normal",
            ),
            ("name = 'x'\nany_of = []", "any_of has nothing in it"),
            (
                "name = 'x'\nany_of = ['all', 'y']",
                "any_of: all goes alone",
            ),
            (
                "name = 'x'\nnone_of = 'all'",
                "none_of: all has no place here",
            ),
        ] {
            let error = read(text).unwrap_err();
            assert!(error.contains(says), "{text}: {error}");
        }

        // What an application defines is for its own requests.

        for key in ["app = 'shop'", "virtual_host = 'main'"] {
            let own = filter(&format!("name = 'x'\n{key}"));
            assert!(read_request_filter(&own, Level::Operator).is_ok());
            let error = read_request_filter(&own, Level::Project).unwrap_err();
            assert!(
                error.contains("is for a filter of the whole node"),
                "{error}"
            );
        }

        // A name is given once, and names go in no circle.

        let several = |text: &str| {
            let document: Document = toml::from_str(text).unwrap();
            read_request_filters(&document.request_filter, Level::Operator)
        };
        assert_eq!(
            several(
                "[[request_filter]]\nname = 'x'\nstatus = 404\n\
                 [[request_filter]]\nname = 'x'\nstatus = 500\n"
            )
            .unwrap_err(),
            "request_filter x is declared twice"
        );
        assert_eq!(
            several(
                "[[request_filter]]\nname = 'x'\nany_of = 'y'\n\
                 [[request_filter]]\nname = 'y'\nnone_of = 'x'\n"
            )
            .unwrap_err(),
            "the request filters x, y name each other in a circle"
        );
        assert!(several("[[request_filter]]\nname = 'x'\nany_of = 'y'\n").is_ok());

        // This machine's file, a project's and an application's table
        // take the same tables, for the application's own requests.

        let local = |text: &str| parse_local(text, None);
        let bots = "[[request_filter]]\nname = 'bots'\nstatus = 404\n";
        assert_eq!(local(bots).unwrap().request_filter[0].name, "bots");
        let error = local(&format!("{bots}app = 'shop'\n")).unwrap_err();
        assert!(
            error.contains("is for a filter of the whole node"),
            "{error}"
        );

        let project =
            parse_pyproject("[[tool.muru.request_filter]]\nname = 'bots'\nstatus = 404\n").unwrap();
        assert_eq!(project.unwrap().request_filter[0].name, "bots");

        let own: Document =
            toml::from_str("[[app.shop.request_filter]]\nname = 'bots'\nstatus = 404\n").unwrap();
        assert_eq!(own.app["shop"].request_filter[0].name, "bots");
        assert!(own.app["shop"].sets_own());
    }

    #[test]
    fn client_classes_are_checked() {
        let class = |text: &str| -> ClientClass { toml::from_str(text).unwrap() };
        assert!(
            check_client_class(&class("name = 'partner'\naddresses = ['203.0.113.0/24']")).is_ok()
        );

        for (text, expected) in [
            ("name = 'partner'", "names nothing"),
            (
                "name = 'default'\nuser_agent = ['x']",
                "default is the class",
            ),
            (
                "name = 'bot'\nuser_agent_regex = ['(']",
                "not a regular expression",
            ),
            (
                "name = 'bot'\nuser_agent = ['x']\nverify = 'dns'",
                "needs verify_domains",
            ),
            (
                "name = 'bot'\nuser_agent = ['x']\nverify_domains = ['a.com']",
                "needs verify = 'dns'",
            ),
            (
                "name = 'bot'\nuser_agent = ['x']\nverify = 'whois'\nverify_domains = ['a.com']",
                "verify must be dns",
            ),
        ] {
            let error = check_client_class(&class(text)).unwrap_err();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn strip_prefix_is_a_leading_part_of_the_routes_path_on_segment_boundaries() {
        let route = |path: &str, strip: &str| {
            upload_route(&format!("path = '{path}'\nstrip_prefix = '{strip}'"))
        };

        for (path, strip) in [
            ("/sub/path/api", "/sub/path"),
            ("/sub/path/api", "/sub/path/"),
            ("/sub/path/api", "/sub/path/api"),
            ("/sub/path/api/", "/sub/path/api"),
            ("/app", "/app/"),
            ("/app", "/"),
        ] {
            assert!(
                check_strip_prefix(&route(path, strip)).is_ok(),
                "{path} {strip}"
            );
        }

        for (path, strip) in [
            ("/sub/path/api", "/sub/pa"),
            ("/sub/path/api", "/sub/path/api/users"),
            ("/app", "/other"),
            ("/app", "app"),
            ("/a/b", "/a//b"),
        ] {
            assert!(
                check_strip_prefix(&route(path, strip)).is_err(),
                "{path} {strip}"
            );
        }

        assert_eq!(
            check_strip_prefix(&route("/sub/path/api", "/sub/pa")).unwrap_err(),
            "strip_prefix /sub/pa is not a leading part of its path on segment boundaries"
        );
        assert_eq!(stripped_part(Some("/sub/path/")), "/sub/path");
        assert_eq!(stripped_part(Some("/")), "");
        assert_eq!(stripped_part(None), "");
    }

    #[test]
    fn route_policies_are_checked() {
        let route = |keys: &str| upload_route(keys);
        assert!(
            check_route_policies(&route(
                "rate_limits = ['crawlers']\nmode = 'read-only'\nmethods = { deny = ['POST'] }"
            ))
            .is_ok()
        );

        for (keys, expected) in [
            ("methods = { deny = [] }", "names no method"),
            ("methods = { deny = ['post'] }", "not a method"),
            (
                "methods = { deny = ['POST'], answer = 'teapot' }",
                "methods.answer",
            ),
            ("mode = 'read only'", "mode:"),
            ("rate_limits = ['Bad']", "rate_limits:"),
            ("match = { client_class = [] }", "names no class"),
            ("match = { client_class = ['AI'] }", "match.client_class:"),
            (
                "traffic = { classes = { 'Bots' = 'r1' } }",
                "traffic.classes:",
            ),
        ] {
            let error = check_route_policies(&route(keys)).unwrap_err();
            assert!(error.contains(expected), "{keys}: {error}");
        }
    }

    #[test]
    fn routes_for_classes_have_keys_of_their_own() {
        let route = |keys: &str| upload_route(keys);
        assert_eq!(route("").key(), "/");
        assert_eq!(
            route("match = { client_class = ['partner', 'ai-crawler', 'partner'] }").key(),
            "/ client_class=ai-crawler,partner"
        );
        assert!(
            check_route_policies(&route(
                "match = { client_class = ['default'] }
traffic = { classes = { ai-crawler = 'r1' } }"
            ))
            .is_ok()
        );
    }

    #[test]
    fn chunked_body_is_reject_or_stream_and_goes_with_no_upload() {
        assert!(check_chunked_body(None, true).is_ok());
        assert!(check_chunked_body(Some("reject"), false).is_ok());
        assert!(check_chunked_body(Some("stream"), false).is_ok());

        let error = check_chunked_body(Some("buffer"), false).unwrap_err();
        assert!(error.contains("must be reject or stream"), "{error}");

        let error = check_chunked_body(Some("stream"), true).unwrap_err();
        assert!(error.contains("goes with no upload"), "{error}");
    }

    #[test]
    fn request_encoding_is_reject_decode_or_pass() {
        for value in [None, Some("reject"), Some("decode"), Some("pass")] {
            assert!(check_request_encoding(value).is_ok());
        }

        let error = check_request_encoding(Some("gzip")).unwrap_err();
        assert!(error.contains("must be reject, decode or pass"), "{error}");
    }

    #[test]
    fn upload_keys_are_checked() {
        for (keys, expected) in [
            ("upload = 'stream'", "upload must be multipart or raw"),
            ("precheck = true", "precheck needs upload"),
            ("upload = 'raw'\nmax_files = 0", "max_files must be from 1"),
            (
                "upload = 'raw'\nmax_files = 501",
                "max_files must be from 1",
            ),
            ("upload = 'raw'\nhash = ['md5']", "hash: \"md5\""),
            ("upload = 'raw'\nmax_file_size = 'big'", "max_file_size:"),
            ("limits = { max_body_size = 'lots' }", "max_body_size:"),
            (
                "limits = { max_body_size = '0' }",
                "max_body_size must be at least 1 byte",
            ),
        ] {
            let error = check_upload(&upload_route(keys)).unwrap_err();
            assert!(error.contains(expected), "{keys}: {error}");
        }
    }

    #[test]
    fn a_retry_after_under_a_second_is_refused() {
        let maintenance = |retry: &str| Maintenance {
            retry_after: Some(retry.to_owned()),
            ..Maintenance::default()
        };

        let error = check_maintenance(&maintenance("500ms")).unwrap_err();
        assert!(error.contains("retry_after must be at least 1s"), "{error}");
        assert!(check_maintenance(&maintenance("5m")).is_ok());
    }

    #[test]
    fn exempt_addresses_are_addresses_ranges_and_the_words() {
        let maintenance = |address: &str| Maintenance {
            exempt_addresses: vec![address.to_owned()],
            ..Maintenance::default()
        };

        for address in [
            "10.0.0.0/8",
            "2001:db8::/32",
            "192.0.2.1",
            "loopback",
            "private",
            "unix",
        ] {
            assert!(
                check_maintenance(&maintenance(address)).is_ok(),
                "{address}"
            );
        }

        for address in ["office", "10.0.0.0/33", "10.0.0.0/x", "localhost"] {
            let error = check_maintenance(&maintenance(address)).unwrap_err();
            assert!(error.contains("loopback, private or unix"), "{error}");
        }

        // Issue 1337: nginx's spelling is refused naming the word.

        let error = check_maintenance(&maintenance("unix:/run/app.sock")).unwrap_err();
        assert!(error.contains("write \"unix\", with no colon"), "{error}");
    }

    #[test]
    fn words_round_trip() {
        for word in Preload::ALL {
            assert_eq!(word.parse::<Preload>().unwrap().as_str(), *word);
        }

        assert_eq!("asgi".parse::<Interface>(), Ok(Interface::Asgi));
        let error = "maybe".parse::<Preload>().unwrap_err();
        assert_eq!(
            error.to_string(),
            "\"maybe\" is not a Preload: expected one of auto, true, false"
        );
    }

    #[test]
    fn sizes_use_binary_units() {
        assert_eq!(parse_size("10MB"), Ok(10 * 1024 * 1024));
        assert_eq!(parse_size("512kb"), Ok(512 * 1024));
        assert_eq!(parse_size("1G"), Ok(1024 * 1024 * 1024));
        assert_eq!(parse_size("4096"), Ok(4096));
        assert_eq!(parse_size(" 2 MB "), Ok(2 * 1024 * 1024));
        assert!(parse_size("ten").is_err());
        assert!(parse_size("99999999999999999999GB").is_err());
    }

    #[test]
    fn a_levels_request_limits_are_parsed_and_must_be_more_than_nothing() {
        assert_eq!(
            check_request_limits(None, None, None),
            Ok(RequestLimitSettings::default())
        );
        assert!(check_request_limits(None, None, None).unwrap().is_empty());

        let timeouts = RequestTimeouts {
            queue_timeout: Some("2s".to_owned()),
            request_deadline: Some("30s".to_owned()),
            body_idle_timeout: None,
            response_idle_timeout: Some("250ms".to_owned()),
        };
        assert_eq!(
            check_request_limits(Some("1MB"), Some(&timeouts), Some("16MB")),
            Ok(RequestLimitSettings {
                max_body_size: Some(1024 * 1024),
                queue_timeout: Some(Duration::from_secs(2)),
                request_deadline: Some(Duration::from_secs(30)),
                body_idle_timeout: None,
                response_idle_timeout: Some(Duration::from_millis(250)),
                websocket_max_message_size: Some(16 * 1024 * 1024),
            })
        );

        let error = check_request_limits(Some("0"), None, None).unwrap_err();
        assert!(
            error.starts_with("max_body_size must be at least 1 byte"),
            "{error}"
        );
        let error = check_request_limits(Some("lots"), None, None).unwrap_err();
        assert!(error.starts_with("max_body_size:"), "{error}");

        let zero = RequestTimeouts {
            request_deadline: Some("0s".to_owned()),
            ..RequestTimeouts::default()
        };
        let error = check_request_limits(None, Some(&zero), None).unwrap_err();
        assert!(
            error.starts_with("timeouts.request_deadline must be more than 0"),
            "{error}"
        );

        let unreadable = RequestTimeouts {
            queue_timeout: Some("soon".to_owned()),
            ..RequestTimeouts::default()
        };
        let error = check_request_limits(None, Some(&unreadable), None).unwrap_err();
        assert!(error.starts_with("timeouts.queue_timeout:"), "{error}");
        assert!(toml::from_str::<Host>("timeouts = { deadline = '1s' }").is_err());

        // Issue 1171: a WebSocket message size is at least a byte and
        // no more than a worker can declare.

        for (size, message) in [
            ("0", "websocket_max_message_size must be at least 1 byte"),
            ("4GB", "websocket_max_message_size must be less than 4GB"),
            ("big", "websocket_max_message_size:"),
        ] {
            let error = check_request_limits(None, None, Some(size)).unwrap_err();
            assert!(error.starts_with(message), "{error}");
        }

        // It is a key of a rule, a release and a limits table, and of
        // no mount, group or serve table.

        assert!(
            toml::from_str::<RequestRule>("paths = ['/a']\nwebsocket_max_message_size = '2MB'")
                .is_ok()
        );
        assert!(toml::from_str::<RequestCaps>("websocket_max_message_size = '2MB'").is_ok());
        assert!(toml::from_str::<Group>("websocket_max_message_size = '2MB'").is_err());
        assert!(toml::from_str::<Mount>("websocket_max_message_size = '2MB'").is_err());
        let refused = toml::from_str::<ServeSettings>("websocket_max_message_size = '2MB'");
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("websocket_max_message_size in [serve.limits]")
        );
    }

    #[test]
    fn header_tables_name_headers_the_edge_does_not_handle() {
        let table = |text: &str| toml::from_str::<Route>(&format!("host = 'shop'\n{text}"));
        let checked = |text: &str| {
            let route = table(text).unwrap();
            check_header_tables(
                route.request_headers.as_ref(),
                route.response_headers.as_ref(),
            )
        };

        assert_eq!(
            checked(
                "request_headers = { remove = ['X-Debug'], set = { X-Site = 'shop' } }\n\
                 response_headers = { remove = ['Server'], set = { X-Frame-Options = 'DENY' }, \
                 add = { Link = ['</a>; rel=preload', '</b>; rel=preload'], Via = '1.1 edge' } }"
            ),
            Ok(())
        );

        for (text, expected) in [
            (
                "request_headers = { set = { host = 'x' } }",
                "request_headers.set: host cannot be set or removed",
            ),
            (
                "request_headers = { remove = ['Transfer-Encoding'] }",
                "request_headers.remove: Transfer-Encoding cannot be set or removed",
            ),
            (
                "response_headers = { add = { X-Muru-Compress = 'off' } }",
                "response_headers.add: X-Muru-Compress cannot be set or removed",
            ),
            (
                "response_headers = { set = { 'X A' = '1' } }",
                "response_headers.set: \"X A\" is not a header name",
            ),
            (
                "request_headers = { set = { X_Site = 'shop' } }",
                "request_headers.set: X_Site has an underscore",
            ),
            (
                "response_headers = { set = { X-A = ' padded' } }",
                "response_headers.set.X-A: \" padded\" is not a header value",
            ),
            (
                "response_headers = { set = { X-A = '1', x-a = '2' } }",
                "response_headers.set: x-a is named twice",
            ),
            (
                "response_headers = { add = { Link = [] } }",
                "response_headers.add.Link gives no value",
            ),
        ] {
            let error = checked(text).unwrap_err();
            assert!(error.starts_with(expected), "{text}: {error}");
        }

        assert!(table("request_headers = { add = { X-A = '1' } }").is_err());
    }

    #[test]
    fn sizes_and_durations_are_written_in_the_largest_exact_unit() {
        assert_eq!(format_size(100 * 1024 * 1024), "100MB");
        assert_eq!(format_size(64 * 1024), "64KB");
        assert_eq!(format_size(1500), "1500");
        assert_eq!(format_duration(Duration::from_secs(300)), "300s");
        assert_eq!(format_duration(Duration::from_millis(250)), "250ms");
    }

    #[test]
    fn a_hosts_redirects_say_whether_they_are_permanent() {
        let host = |text: &str| toml::from_str::<Host>(text);

        let off = host("").unwrap();
        assert!(off.https_redirect.is_off() && off.canonical_redirect.is_off());
        assert!(
            host("https_redirect = false")
                .unwrap()
                .https_redirect
                .is_off()
        );

        for text in ["https_redirect = true", "https_redirect = 'temporary'"] {
            let redirect = host(text).unwrap().https_redirect;
            assert!(redirect.is_on() && !redirect.is_permanent(), "{text}");
        }

        let permanent = host("canonical_redirect = 'permanent'").unwrap();
        assert!(permanent.canonical_redirect.is_on());
        assert!(permanent.canonical_redirect.is_permanent());
        assert!(host("https_redirect = 'forever'").is_err());
        assert!(host("https_redirect = 308").is_err());

        // What was written is what is written back.

        let text = toml::to_string(&permanent).unwrap();
        assert!(
            text.contains("canonical_redirect = \"permanent\""),
            "{text}"
        );
        assert!(!text.contains("https_redirect"), "{text}");
    }

    #[test]
    fn a_document_round_trips_through_toml() {
        let mut document = Document {
            listener: vec![Listener {
                address: "127.0.0.1:8080".to_owned(),
                tunnel: None,
                owner: None,
                group: None,
                mode: None,
                tls: ListenerTls::Flag(false),
                h2c: Some(vec!["loopback".to_owned()]),
                limits: Some(ListenerLimits {
                    max_connections: Some(500),
                    ..ListenerLimits::default()
                }),
                proxy: Some(Proxy {
                    trusted: vec!["10.0.0.0/8".to_owned()],
                    ..Proxy::default()
                }),
            }],
            limits: Some(Limits {
                max_body_size: Some("100MB".to_owned()),
                ..Limits::default()
            }),
            ..Document::default()
        };
        document.app.insert(
            "shop".to_owned(),
            App {
                release: BTreeMap::from([(
                    "r1".to_owned(),
                    Release {
                        source: Some("/srv/shop".into()),
                        entrypoint: "shop.wsgi:application".to_owned(),
                        processes: Some(2),
                        preload: Some(Preload::Auto),
                        scaling: Some(Scaling {
                            mode: Some(ScalingMode::Spare),
                            max_workers: Some(8),
                            ..Scaling::default()
                        }),
                        ..Release::default()
                    },
                )]),
                ..App::default()
            },
        );
        document.host.insert(
            "shop".to_owned(),
            Host {
                names: vec![
                    "shop.example.com".to_owned(),
                    "*.shop.example.com".to_owned(),
                ],
                tls: Some(Certificate::Files(HostTls {
                    certificate: "certs/shop.pem".to_owned(),
                    key: "certs/shop-key.pem".to_owned(),
                })),
                https_redirect: HostRedirect::Flag(true),
                canonical: Some("shop.example.com".to_owned()),
                canonical_redirect: HostRedirect::Flag(true),
                limits: Some(RequestCaps {
                    max_body_size: Some("1MB".to_owned()),
                    request_deadline: Some("30s".to_owned()),
                    ..RequestCaps::default()
                }),
                access_log: Some(FilterNames::One("errors".to_owned())),
                ..Host::default()
            },
        );
        document.route.push(Route {
            name: Some("shop-root".to_owned()),
            host: "shop".to_owned(),
            path: "/".to_owned(),
            strip_prefix: None,
            matches: None,
            app: "shop".to_owned(),
            upstream: String::new(),
            static_dir: None,
            index: Vec::new(),
            fallback: None,
            cache: None,
            redirect_slash: None,
            case: None,
            internal: None,
            accept_redirects_from: Vec::new(),
            error_pages: BTreeMap::new(),
            error_override: None,
            auth: None,
            rewrite: None,
            traffic: Some(Traffic {
                split: BTreeMap::from([("r2".to_owned(), 10)]),
                sticky: Some(true),
                ..Traffic::default()
            }),
            limits: Some(RequestCaps {
                max_body_size: Some("1GB".to_owned()),
                queue_timeout: Some("2s".to_owned()),
                ..RequestCaps::default()
            }),
            compression: Some(Compression {
                enabled: Some(false),
                ..Compression::default()
            }),
            request_headers: Some(RequestHeaders {
                remove: vec!["X-Debug".to_owned()],
                set: BTreeMap::new(),
            }),
            response_headers: Some(ResponseHeaders {
                add: BTreeMap::from([(
                    "Link".to_owned(),
                    HeaderValues::Many(vec!["</a>; rel=preload".to_owned()]),
                )]),
                ..ResponseHeaders::default()
            }),
            upload: Some("multipart".to_owned()),
            max_file_size: None,
            max_files: Some(5),
            hash: Some(Vec::new()),
            precheck: Some(true),
            chunked_body: None,
            request_encoding: None,
            spool_quota: None,
            rate_limits: vec!["crawlers".to_owned()],
            methods: Some(Methods {
                deny: vec!["POST".to_owned()],
                answer: None,
            }),
            mode: Some("read-only".to_owned()),
        });
        let text = document.to_toml().unwrap();
        assert!(text.contains("name = \"shop-root\""), "{text}");
        assert!(text.contains("rate_limits = [\"crawlers\"]"), "{text}");
        assert!(text.contains("mode = \"read-only\""), "{text}");
        assert!(text.contains("upload = \"multipart\""), "{text}");
        assert!(text.contains("hash = []"), "{text}");
        assert!(text.contains("[app.shop.release.r1]"), "{text}");
        assert!(text.contains("[app.shop.release.r1.scaling]"), "{text}");
        assert!(text.contains("mode = \"spare\""), "{text}");
        assert!(text.contains("[route.traffic]"), "{text}");
        assert!(text.contains("r2 = 10"), "{text}");
        assert!(text.contains("[host.shop]"), "{text}");
        assert!(text.contains("[listener.limits]"), "{text}");
        assert!(text.contains("[listener.proxy]"), "{text}");
        assert!(text.contains("trusted = [\"10.0.0.0/8\"]"), "{text}");
        assert!(text.contains("max_connections = 500"), "{text}");
        assert!(text.contains("canonical_redirect = true"), "{text}");
        assert!(text.contains("[host.shop.limits]"), "{text}");
        assert!(text.contains("request_deadline = \"30s\""), "{text}");
        assert!(text.contains("[route.limits]"), "{text}");
        assert!(text.contains("[route.compression]"), "{text}");
        assert!(text.contains("[route.request_headers]"), "{text}");
        assert!(text.contains("remove = [\"X-Debug\"]"), "{text}");
        assert!(text.contains("[route.response_headers.add]"), "{text}");
        assert!(text.contains("enabled = false"), "{text}");
        assert!(text.contains("queue_timeout = \"2s\""), "{text}");
        assert!(text.contains("[[route]]"), "{text}");
        assert!(
            text.contains("entrypoint = \"shop.wsgi:application\""),
            "{text}"
        );
        assert!(text.contains("[[listener]]"), "{text}");
        let back: Document = toml::from_str(&text).unwrap();
        assert_eq!(back, document);
    }

    #[test]
    fn a_certificate_is_a_store_entry_or_files() {
        let document: Document = toml::from_str(
            r#"
            [[listener]]
            address = "127.0.0.1:9080"

            [[listener]]
            address = "127.0.0.1:9443"
            tls = "certs:localhost"

            [[listener]]
            address = "127.0.0.1:9444"
            tls = true

            [[listener]]
            address = "127.0.0.1:9445"
            tls = { certificate = "a.pem", key = "a-key.pem" }

            [host.shop]
            names = ["shop.test"]
            tls = "certs:shop-test"

            [host.blog]
            tls = { certificate = "b.pem", key = "b-key.pem" }
            "#,
        )
        .expect("parses");

        let on: Vec<bool> = document.listener.iter().map(|one| one.tls.on()).collect();
        assert_eq!(on, [false, true, true, true]);
        assert!(
            document.listener[1]
                .tls
                .certificate()
                .is_some_and(Certificate::is_managed)
        );
        assert!(document.listener[2].tls.certificate().is_none());
        assert_eq!(
            document.listener[3]
                .tls
                .certificate()
                .map(Certificate::shown),
            Some("a.pem")
        );

        let shop = document.host["shop"].tls.as_ref().expect("a certificate");
        assert_eq!(shop.entry(), Some("shop-test"));
        assert_eq!(shop.shown(), "certs:shop-test");
        assert!(shop.check().is_ok());
        assert_eq!(
            document.host["blog"]
                .tls
                .as_ref()
                .and_then(Certificate::entry),
            None
        );

        // The reference is written back as it was given.

        let text = toml::to_string(&document).expect("writes");
        assert!(text.contains("tls = \"certs:shop-test\""), "{text}");
        assert!(text.contains("tls = \"certs:localhost\""), "{text}");

        for wrong in [
            "shop-test",
            "certs:",
            "certs:Shop",
            "certs:../x",
            "certs:shop-key",
        ] {
            assert!(
                Certificate::Store(wrong.to_owned()).check().is_err(),
                "{wrong}"
            );
        }
    }

    #[test]
    fn a_document_rejects_unknown_keys_and_merges_releases() {
        let error = Document::parse("[app.shop.release.r1]\nentry_point = 'a:b'\n").unwrap_err();
        assert!(error.contains("entry_point"), "{error}");

        let mut first = Document::parse("[app.shop.release.r1]\nentrypoint = 'a:b'\n").unwrap();
        let second = Document::parse("[app.shop.release.r2]\nentrypoint = 'a:c'\n").unwrap();
        first.merge(second).unwrap();
        assert_eq!(first.app["shop"].release.len(), 2);

        // The application's own settings come along from the one file
        // that declares them, every key of the table (issue 925): the
        // settings its releases take were dropped here.

        let own = Document::parse(
            "[app.shop]\naccess_log = ['errors', 'slow:2s']\naccess_log_exclude = ['path:/a']\n\
             data_dir = '/srv/shop'\nmedia_dir = 'files'\nserving = 'r2'\npriority = 3\n\
             user = 'shop'\nprocesses = 4\nthreads = 2\nsync_threads = 6\nconcurrency = 50\n\
             loop = 'uvloop'\n\
             max_requests = 1000\nmax_lifetime = '1h'\n\
             [app.shop.env]\nA = '1'\n\
             [app.shop.timeouts]\nhard_timeout = '30s'\n\
             [app.shop.memory]\nsoft_limit = '200MB'\n",
        )
        .unwrap();
        let declared = own.app["shop"].clone();
        first.merge(own).unwrap();
        let shop = &first.app["shop"];
        assert_eq!(shop.release.len(), 2, "the releases of other files stay");

        let mut merged = shop.clone();
        merged.release.clear();
        assert_eq!(merged, declared, "every setting of the table came along");

        // A second file that sets any of them is refused, as a host
        // declared twice is (ADR 0082), where the later file's value used
        // to replace the earlier one's.

        for text in [
            "[app.shop]\naccess_log = 'none'\n",
            "[app.shop]\npriority = 5\n",
            "[app.shop.env]\nB = '2'\n",
            "[app.shop.memory]\nhard_limit = '300MB'\n",
        ] {
            let error = first.merge(Document::parse(text).unwrap()).unwrap_err();
            assert_eq!(
                error,
                "app shop has settings declared twice; an application's own settings go in one \
                 file",
                "{text}"
            );
        }

        let again = Document::parse("[app.shop.release.r2]\nentrypoint = 'a:c'\n").unwrap();
        let error = first.merge(again).unwrap_err();
        assert_eq!(error, "release shop@r2 is declared twice");

        let routed = Document::parse("[[route]]\nhost = 'shop'\napp = 'shop'\n").unwrap();
        assert_eq!(routed.route[0].path, "/", "the path defaults to the root");
        first.merge(routed.clone()).unwrap();
        first.merge(routed).unwrap();
        assert_eq!(first.route.len(), 2, "routes accumulate");
    }

    #[test]
    fn pyproject_table_is_optional_and_strict() {
        assert_eq!(parse_pyproject("[project]\nname = 'x'\n").unwrap(), None);
        let table = parse_pyproject(
            "[tool.muru]\nentrypoint = 'shop.wsgi:application'\nprocesses = 2\nfactory = true\nfactory_phase = 'host'\n",
        )
        .unwrap()
        .unwrap();
        assert_eq!(table.entrypoint.as_deref(), Some("shop.wsgi:application"));
        assert_eq!(table.processes, Some(2));
        assert_eq!(table.factory, Some(true));
        assert_eq!(table.factory_phase, Some(FactoryPhase::Host));
        let error = parse_pyproject("[tool.muru]\nworkers = 2\n").unwrap_err();
        assert!(error.contains("workers"), "{error}");
        let error = parse_pyproject("[tool.muru]\npreload = 'maybe'\n").unwrap_err();
        assert!(error.contains("maybe"), "{error}");
    }

    #[test]
    fn an_env_file_reads_exports_quotes_and_comments() {
        let text = concat!(
            "# a comment\n",
            "\n",
            "PLAIN=value\n",
            "export EXPORTED=one\n",
            "export\tTABBED=two\n",
            "  INDENTED = spaced out  \n",
            "EMPTY=\n",
            "EMPTY_COMMENT= # nothing\n",
            "TRAILING=value # a comment\n",
            "HASH=a#b\n",
            "SINGLE='it is $literal \\n # all'  # a comment\n",
            "DOUBLE=\"a \\\"b\\\" \\\\ \\$HOME\\n\\t\\q\"# a comment\n",
            "URL=postgres://u:p@db/x?a=b\n",
            "NOT_EXPANDED=$HOME\n",
            "QUOTE_INSIDE=a'b\n",
            "PLAIN=later wins by being last\n",
        );
        let parsed = parse_env_file(text).expect("parses");
        let value = |name: &str| {
            parsed
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };

        assert_eq!(value("PLAIN"), Some("later wins by being last"));
        assert_eq!(value("EXPORTED"), Some("one"));
        assert_eq!(value("TABBED"), Some("two"));
        assert_eq!(value("INDENTED"), Some("spaced out"));
        assert_eq!(value("EMPTY"), Some(""));
        assert_eq!(value("EMPTY_COMMENT"), Some(""));
        assert_eq!(value("TRAILING"), Some("value"));
        assert_eq!(value("HASH"), Some("a#b"));
        assert_eq!(value("SINGLE"), Some("it is $literal \\n # all"));
        assert_eq!(value("DOUBLE"), Some("a \"b\" \\ $HOME\n\t\\q"));
        assert_eq!(value("URL"), Some("postgres://u:p@db/x?a=b"));
        assert_eq!(value("NOT_EXPANDED"), Some("$HOME"));
        assert_eq!(value("QUOTE_INSIDE"), Some("a'b"));

        // A variable called export is still a variable.

        assert_eq!(
            parse_env_file("export=1\n").expect("parses"),
            [("export".to_owned(), "1".to_owned())]
        );
    }

    #[test]
    fn an_env_file_refuses_a_line_it_cannot_read_without_repeating_it() {
        for (text, wanted) in [
            ("OK=1\nno equals sign\n", "line 2: expected NAME=VALUE"),
            ("export ONLY_A_NAME\n", "line 1: expected NAME=VALUE"),
            ("A B=hunter2\n", "line 1: the name before ="),
            ("1A=hunter2\n", "line 1: the name before ="),
            ("\n\nA='hunter2\n", "line 3: the single quote is not closed"),
            ("A=\"hunter2\n", "line 1: the double quote is not closed"),
            (
                "A=\"hunter2\\\"\n",
                "line 1: the double quote is not closed",
            ),
            ("A='x'hunter2\n", "line 1: only a comment may follow"),
            ("A=\"x\" hunter2\n", "line 1: only a comment may follow"),
        ] {
            let error = parse_env_file(text).expect_err(text);
            assert!(error.starts_with(wanted), "{text:?}: {error}");
            assert!(!error.contains("hunter2"), "{text:?}: {error}");
        }
    }

    #[test]
    fn the_run_table_is_known_to_both_project_files_and_strict() {
        let table = parse_pyproject(
            "[tool.muru]\nentrypoint = 'a:b'\n[tool.muru.run]\nport = 9000\nhttps = true\nhosts = ['shop.localhost']\nreload_include = ['**/*.html']\naccess_log = 'errors'\n",
        )
        .unwrap()
        .unwrap();
        let run = table.run.unwrap();
        assert_eq!(run.port, Some(RunPort::Number(9000)));
        assert_eq!(run.https, Some(true));
        assert_eq!(run.hosts, vec!["shop.localhost".to_owned()]);
        assert_eq!(run.access_log.unwrap().list(), ["errors"]);
        let top = parse_muru_toml("entrypoint = 'a:b'\n[run]\nport = 'auto'\n").unwrap();
        assert!(top.run.unwrap().port.unwrap().is_auto());
        let error = parse_pyproject("[tool.muru.run]\nbind = '0.0.0.0'\n").unwrap_err();
        assert!(error.contains("bind"), "{error}");
    }

    #[test]
    fn run_settings_layer_and_are_checked() {
        let under = RunSettings {
            port: Some(RunPort::Number(9000)),
            hosts: vec!["a".to_owned()],
            reload: Some(false),
            clean_env: Some(true),
            pass_env: vec!["DATABASE_URL".to_owned()],
            ..RunSettings::default()
        };
        let over = RunSettings {
            port: Some(RunPort::Number(9001)),
            hosts: vec!["b".to_owned()],
            pass_env: vec!["PYDEVD_*".to_owned()],
            ..RunSettings::default()
        };
        let layered = under.layered(&over);

        // Issue 1052: the local file's list joins the project's, and its
        // clean_env, when it has one, is over the project's.

        assert_eq!(layered.clean_env, Some(true));
        assert_eq!(layered.pass_env, ["DATABASE_URL", "PYDEVD_*"]);
        let off = RunSettings {
            clean_env: Some(false),
            ..RunSettings::default()
        };
        assert_eq!(under.layered(&off).clean_env, Some(false));

        assert_eq!(layered.port, Some(RunPort::Number(9001)));
        assert_eq!(layered.hosts, vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(layered.reload, Some(false));
        let bad = |text: &str| {
            toml::from_str::<RunSettings>(text)
                .unwrap()
                .check()
                .unwrap_err()
        };
        assert!(bad("port = 'free'").contains("not a port number or auto"));
        assert!(bad("tls_cert = 'x.pem'").contains("go together"));
        assert!(bad("access_log = 'errors:5xx'").contains("errors\" takes no value"));
        assert!(bad("access_log = 'slow:soon'").starts_with("access_log: slow:soon:"));
        assert!(bad("access_log = []").starts_with("access_log has nothing in it"));
        assert!(bad("access_log = ['none', 'errors']").contains("goes alone"));
        assert!(bad("access_log_exclude = ['/healthz']").contains("written path:/healthz"));
        assert!(bad("access_log_exclude = ['all']").starts_with("access_log_exclude: all"));
        assert!(bad("dashboard = 'yes'").contains("127.0.0.1:8081, or off"));
    }

    #[test]
    fn a_tunnel_s_args_cannot_set_a_flag_that_is_muru_s() {
        let check = |args: &[&str]| {
            check_tunnel_args(&args.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>())
        };

        // Issue 1333: what args is for passes, a value after its flag
        // or joined to it, with one dash or two.

        assert_eq!(check(&[]), Ok(()));
        assert_eq!(check(&["--protocol", "http2"]), Ok(()));
        assert_eq!(
            check(&[
                "--edge-ip-version=4",
                "-region",
                "us",
                "--post-quantum",
                "--edge-bind-address",
                "192.0.2.1",
                "--loglevel=info",
                "--label=--url",
            ]),
            Ok(())
        );

        // Every flag that is Muru's is refused by every name and in
        // every spelling cloudflared takes, and the message names the
        // flag.

        for owned in TUNNEL_FLAGS_OWNED {
            let names = owned.names;

            for name in names {
                for spelling in [
                    format!("--{name}"),
                    format!("-{name}"),
                    format!("--{name}=x"),
                    format!("-{name}=x"),
                ] {
                    let refused = check(&["--protocol", "http2", &spelling]).unwrap_err();

                    assert_eq!(
                        refused,
                        format!("{spelling:?} sets --{}, which is Muru's to set", names[0])
                    );
                }
            }
        }

        for flag in [
            "url",
            "unix-socket",
            "hello-world",
            "bastion",
            "metrics",
            "grace-period",
            "no-autoupdate",
            "config",
            "name",
            "n",
            "token",
            "token-file",
            "credentials-file",
            "cred-file",
            "credentials-contents",
        ] {
            assert!(check(&[&format!("--{flag}")]).is_err(), "{flag}");
        }

        assert_eq!(
            check(&["--url", "http://127.0.0.1:8000"]).unwrap_err(),
            "\"--url\" sets --url, which is Muru's to set"
        );
        assert_eq!(
            check(&["-n=mine"]).unwrap_err(),
            "\"-n=mine\" sets --name, which is Muru's to set"
        );

        // A flag is matched whole and as cloudflared spells it.

        assert_eq!(
            check(&["--url-like", "--URL", "--metrics-update-freq=1s"]),
            Ok(())
        );

        // A word that is no flag's value would be a command, or end
        // the flags, and so would a command's name after a flag that
        // takes no value.

        let not_a_flag = "is not a flag or the value of the flag before it";

        assert_eq!(
            check(&["run"]).unwrap_err(),
            format!("\"run\" {not_a_flag}")
        );
        assert!(
            check(&["--protocol", "http2", "login"])
                .unwrap_err()
                .ends_with(not_a_flag)
        );
        assert!(
            check(&["--loglevel=debug", "list"])
                .unwrap_err()
                .ends_with(not_a_flag)
        );
        assert!(
            check(&["--", "run"])
                .unwrap_err()
                .starts_with("\"--\" is not a flag")
        );
        assert!(check(&["-"]).is_err());
        assert!(check(&[""]).is_err());
        assert_eq!(
            check(&["--post-quantum", "run"]).unwrap_err(),
            "\"run\" after --post-quantum is also a command of cloudflared's: write \
             --post-quantum=run"
        );
        assert!(
            check(&["--loglevel", "info"])
                .unwrap_err()
                .ends_with("write --loglevel=info")
        );
    }

    // Section 13.18: a listener's tunnel table.

    #[test]
    fn a_listener_s_tunnel_table_is_checked_with_the_keys_that_go_with_it() {
        let listener = |text: &str| toml::from_str::<Listener>(text).unwrap();
        let token = "token = { store = 'node', key = 'cf' }";

        let named = listener(&format!(
            "[tunnel]\nname = 'office'\n{token}\nargs = ['--protocol', 'http2']\n"
        ));
        let tunnel = named.tunneled().unwrap().unwrap();
        assert_eq!(tunnel.name(), "office");
        assert_eq!(named.label(), "tunnel office");

        let plain = listener(&format!("tunnel = {{ {token} }}\n"));
        assert_eq!(plain.tunneled().unwrap().unwrap().name(), TUNNEL_NAME);
        assert_eq!(
            listener("address = '0.0.0.0:80'\n").tunneled().unwrap(),
            None
        );

        // A tunnel listener round-trips with no address written.

        let written = toml::to_string(&plain).unwrap();
        assert!(!written.contains("address"), "{written}");
        assert_eq!(listener(&written), plain);

        let refused = |text: &str| listener(text).tunneled().unwrap_err();

        assert!(
            refused(&format!("address = '0.0.0.0:80'\ntunnel = {{ {token} }}\n"))
                .contains("has an address or a tunnel")
        );
        assert!(
            refused(&format!("tls = true\ntunnel = {{ {token} }}\n"))
                .contains("tls is not for a tunnel listener")
        );
        assert!(
            refused(&format!("tunnel = {{ name = 'Office', {token} }}\n"))
                .contains("is not a tunnel's name")
        );
        assert!(
            refused("tunnel = { token = { store = '', key = 'cf' } }\n")
                .contains("token names a store and a key")
        );
        assert!(
            refused(&format!("tunnel = {{ {token}, command = ' ' }}\n"))
                .contains("command is empty")
        );
        assert!(
            refused(&format!(
                "tunnel = {{ {token}, args = ['--url=http://x'] }}\n"
            ))
            .contains("sets --url, which is Muru's to set")
        );

        // A token is required, and the table is strict.

        assert!(toml::from_str::<Listener>("tunnel = {}\n").is_err());
        assert!(
            toml::from_str::<Listener>(&format!("tunnel = {{ {token}, access = 'open' }}\n"))
                .is_err()
        );
        assert!(
            listener("")
                .written()
                .unwrap_err()
                .contains("or a tunnel table")
        );
    }

    #[test]
    fn a_run_s_tunnel_table_layers_and_is_checked() {
        // Issue 1322: the project says which paths are open, a local
        // file where the agent is; the lists add and a key set wins.

        let read = |text: &str| toml::from_str::<RunSettings>(text).unwrap();
        let project = read("[tunnel]\nopen_paths = ['/webhooks/']\naccess = 'open'\n");
        let local = read(
            "[tunnel]\ncommand = '/opt/bin/cloudflared'\nopen_paths = ['/hooks']\n\
             access = 'link'\nargs = ['--protocol', 'http2']\n",
        );
        let layered = project.layered(&local).tunnel.unwrap();

        assert_eq!(layered.access, Some(TunnelAccess::Link));
        assert_eq!(layered.open_paths, ["/webhooks/", "/hooks"]);
        assert_eq!(layered.command.as_deref(), Some("/opt/bin/cloudflared"));
        assert_eq!(layered.args, ["--protocol", "http2"]);
        assert_eq!(layered.provider, None);
        assert_eq!(
            project.layered(&RunSettings::default()).tunnel,
            project.tunnel
        );
        assert_eq!(RunSettings::default().layered(&local).tunnel, local.tunnel);

        let bad = |text: &str| read(text).check().unwrap_err();
        assert!(bad("[tunnel]\nopen_paths = ['webhooks']").contains("must start with /"));
        assert!(bad("[tunnel]\ncommand = ' '").contains("command is empty"));
        assert!(
            bad("[tunnel]\nargs = ['--url', 'http://127.0.0.1:8000']")
                .contains("tunnel: args: \"--url\" sets --url, which is Muru's to set")
        );
        assert!(toml::from_str::<RunSettings>("[tunnel]\nprovider = 'ngrok'").is_err());
        assert!(toml::from_str::<RunSettings>("[tunnel]\naccess = 'private'").is_err());
        assert!(toml::from_str::<RunSettings>("[tunnel]\nenabled = true").is_err());
    }

    #[test]
    fn tracing_is_a_flag_or_a_table() {
        let on = parse_muru_toml("tracing = true\n").unwrap();
        assert_eq!(on.tracing, Some(Tracing::Enabled(true)));

        let table = parse_muru_toml("[tracing]\nconfig = 'tracing/wrapture.toml'\n").unwrap();
        assert_eq!(
            table.tracing,
            Some(Tracing::Settings(TracingSettings {
                config: Some("tracing/wrapture.toml".to_owned())
            }))
        );

        let error = parse_muru_toml("tracing = 'yes'\n").unwrap_err();
        assert!(error.contains("true, false or a table"), "{error}");

        assert!(parse_muru_toml("[tracing]\nconfg = 'x'\n").is_err());
    }

    #[test]
    fn tracing_puts_its_module_at_the_head_with_the_wrapped_entry_points() {
        let table = parse_muru_toml(
            "entrypoint = 'shop:app'\ntracing = true\ntracing_middleware = true\n\
             [mounts.raw]\npath = '/raw'\nentrypoint = 'raw:app'\ntracing_middleware = true\n\
             [mounts.api]\npath = '/api'\nentrypoint = 'api:app'\n",
        )
        .unwrap();

        let entry = tracing_instrumentation(
            table.tracing.as_ref(),
            table.tracing_middleware,
            &table.mounts,
            &[],
        )
        .unwrap()
        .unwrap();

        assert_eq!(entry.module, TRACING_MODULE);
        assert_eq!(
            entry.settings["middleware"],
            serde_json::json!({"entrypoint": true, "mounts": ["raw"]})
        );
        assert!(!entry.settings.contains_key("config"));
    }

    #[test]
    fn tracing_off_leaves_a_middleware_unused_and_the_module_is_not_listed_by_hand() {
        let off = parse_muru_toml("tracing = false\n").unwrap();
        assert_eq!(
            tracing_instrumentation(off.tracing.as_ref(), None, &off.mounts, &[]).unwrap(),
            None
        );

        // A project may say which entry points to wrap and leave tracing
        // itself to a developer's muru.local.toml.

        assert_eq!(
            tracing_instrumentation(None, Some(true), &BTreeMap::new(), &[]).unwrap(),
            None
        );

        let listed = [Instrumentation {
            module: TRACING_MODULE.to_owned(),
            settings: BTreeMap::new(),
        }];
        let error = tracing_instrumentation(
            Some(&Tracing::Enabled(true)),
            None,
            &BTreeMap::new(),
            &listed,
        )
        .unwrap_err();
        assert!(error.contains("set up by the tracing key"), "{error}");
    }

    #[test]
    fn the_local_file_takes_tracing() {
        let local = parse_local("tracing = true\n", None).unwrap();
        assert_eq!(local.tracing, Some(Tracing::Enabled(true)));

        let local = parse_local("[tracing]\nconfig = 'mine.toml'\n", None).unwrap();
        assert_eq!(
            local.tracing,
            Some(Tracing::Settings(TracingSettings {
                config: Some("mine.toml".to_owned())
            }))
        );

        let error = parse_local("tracing = 'on'\n", None).unwrap_err();
        assert!(error.starts_with("tracing: "), "{error}");

        assert_eq!(parse_local("", None).unwrap().tracing, None);
    }

    #[test]
    fn the_run_table_takes_tracing_and_the_local_run_table_wins() {
        let table = parse_muru_toml("[run]\ntracing = true\n").unwrap();
        let run = table.run.unwrap();
        assert_eq!(run.tracing, Some(Tracing::Enabled(true)));

        let table = parse_muru_toml("[run.tracing]\nconfig = 'dev.toml'\n").unwrap();
        assert_eq!(
            table.run.unwrap().tracing,
            Some(Tracing::Settings(TracingSettings {
                config: Some("dev.toml".to_owned())
            }))
        );

        let off = RunSettings {
            tracing: Some(Tracing::Enabled(false)),
            ..RunSettings::default()
        };
        assert_eq!(run.layered(&off).tracing, Some(Tracing::Enabled(false)));
        assert_eq!(
            run.layered(&RunSettings::default()).tracing,
            Some(Tracing::Enabled(true))
        );
    }

    #[test]
    fn the_run_table_takes_import_report_and_the_local_run_table_wins() {
        let table = parse_muru_toml("[run]\nimport_report = true\n").unwrap();
        let run = table.run.unwrap();
        assert_eq!(run.import_report, Some(true));
        assert_eq!(table.import_report, None);

        let pyproject = parse_pyproject("[tool.muru.run]\nimport_report = true\n")
            .unwrap()
            .unwrap();
        assert_eq!(pyproject.run.unwrap().import_report, Some(true));

        let off = RunSettings {
            import_report: Some(false),
            ..RunSettings::default()
        };
        assert_eq!(run.layered(&off).import_report, Some(false));
        assert_eq!(
            run.layered(&RunSettings::default()).import_report,
            Some(true)
        );

        let local = parse_local("[run]\nimport_report = false\n", None).unwrap();
        assert_eq!(local.run.import_report, Some(false));
        assert_eq!(local.import_report, None);
    }

    #[test]
    fn the_unwrapt_configuration_is_found_as_unwrapt_finds_it() {
        let dir = std::env::temp_dir().join(format!("muru-config-unwrapt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pyproject.toml"),
            "[tool.muru]\nlazy_imports = true\n",
        )
        .unwrap();
        assert_eq!(find_unwrapt_config(&dir, None), None);

        std::fs::write(
            dir.join("pyproject.toml"),
            "[tool.unwrapt.lazy_modules]\n\"shop.views\" = [\"openpyxl\"]\n",
        )
        .unwrap();
        assert_eq!(
            find_unwrapt_config(&dir, None),
            Some(dir.join("pyproject.toml"))
        );

        std::fs::write(dir.join("unwrapt.toml"), "").unwrap();
        assert_eq!(
            find_unwrapt_config(&dir, None),
            Some(dir.join("unwrapt.toml"))
        );
        assert_eq!(
            find_unwrapt_config(&dir, Some("conf/defer.toml")),
            Some(dir.join("conf/defer.toml"))
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lazy_imports_is_a_flag_whose_module_heads_the_list() {
        let local = parse_local("lazy_imports = true\n", None).unwrap();
        assert_eq!(local.lazy_imports, Some(true));
        assert_eq!(
            parse_local("lazy_imports = 'yes'\n", None).unwrap_err(),
            "lazy_imports: true or false"
        );

        let entry = lazy_imports_instrumentation(Some(true), None, 2, &[])
            .unwrap()
            .unwrap();
        assert_eq!(entry.module, LAZY_IMPORTS_MODULE);
        assert_eq!(
            serde_json::json!(entry.settings),
            serde_json::json!({"defer": true, "report": false, "workers": 2})
        );
        assert_eq!(
            lazy_imports_instrumentation(Some(false), None, 2, &[]).unwrap(),
            None
        );
        assert_eq!(
            lazy_imports_instrumentation(None, None, 2, &[]).unwrap(),
            None
        );

        // Issue 741: the import report alone records with nothing deferred.

        let report = lazy_imports_instrumentation(None, Some(true), 2, &[])
            .unwrap()
            .unwrap();
        assert_eq!(report.settings["defer"], false);
        assert_eq!(report.settings["report"], true);

        // Issue 786: the report is told where lazy_imports was set.

        let told = lazy_imports_entry(false, true, 2, "muru.local.toml").unwrap();
        assert_eq!(told.settings["lazy_imports_from"], "muru.local.toml");
        assert!(!report.settings.contains_key("lazy_imports_from"));
        assert_eq!(
            parse_local("import_report = true\n", None)
                .unwrap()
                .import_report,
            Some(true)
        );

        let listed = [entry];
        let error = lazy_imports_instrumentation(Some(true), None, 2, &listed).unwrap_err();
        assert!(error.contains("set up by the lazy_imports"), "{error}");
    }

    #[test]
    fn instrumentation_entries_are_read_in_order_and_checked() {
        let local = parse_local(
            "[[instrumentation]]\nmodule = 'timer'\n[instrumentation.settings]\ntop = 5\n",
            None,
        )
        .unwrap();
        assert_eq!(local.instrumentation[0].module, "timer");
        assert_eq!(local.instrumentation[0].settings["top"], 5);

        let table = parse_muru_toml(
            "[[instrumentation]]\nmodule = 'a.b'\n[[instrumentation]]\nmodule = 'c'\n",
        )
        .unwrap();
        let names: Vec<&str> = table
            .instrumentation
            .iter()
            .map(|entry| entry.module.as_str())
            .collect();
        assert_eq!(names, ["a.b", "c"]);

        let error = parse_local("[[instrumentation]]\nmodule = 'my-tool'\n", None).unwrap_err();
        assert!(
            error.contains("is not a dotted Python module name"),
            "{error}"
        );
        assert!(parse_muru_toml("[[instrumentation]]\nmodule = 'x'\nextra = 1\n").is_err());
    }

    #[test]
    fn the_local_file_holds_the_run_table_only() {
        let local = parse_local("[run]\nport = 9000\n", Some(Path::new("pyproject.toml"))).unwrap();
        assert_eq!(local.run.port, Some(RunPort::Number(9000)));
        assert_eq!(local.build_when, None);
        assert_eq!(parse_local("", None).unwrap(), LocalFile::default());

        let local = parse_local("[build]\nwhen = 'always'\n", None).unwrap();
        assert_eq!(local.build_when, Some(BuildWhen::Always));
        let error = parse_local(
            "[build]\nextras = ['x']\n",
            Some(Path::new("pyproject.toml")),
        )
        .unwrap_err();
        assert!(
            error.contains("[build] extras is not a key of muru.local.toml")
                && error.contains("takes only the when key"),
            "{error}"
        );
        let error =
            parse_local("entrypoint = 'a:b'\n", Some(Path::new("pyproject.toml"))).unwrap_err();
        assert!(
            error.contains("entrypoint is not a key of muru.local.toml")
                && error.contains("belong in pyproject.toml"),
            "{error}"
        );
        let error = parse_local("[run]\nbind = '0.0.0.0'\n", None).unwrap_err();
        assert!(
            error.starts_with("[run]") && error.contains("bind"),
            "{error}"
        );
    }

    #[test]
    fn logging_defaults_are_a_nested_table() {
        let table = parse_pyproject(
            "[tool.muru]\nentrypoint = 'a:b'\n[tool.muru.logging.python]\nlevel = 'INFO'\nformat = 'json'\ncapture_warnings = true\nloggers = { noisy = 'ERROR' }\n",
        )
        .unwrap()
        .unwrap();
        let python = table.logging.unwrap().python.unwrap();
        assert_eq!(python.level, Some(LogLevel::Info));
        assert_eq!(python.format.as_deref(), Some("json"));
        assert_eq!(python.capture_warnings, Some(true));
        assert_eq!(python.loggers.get("noisy"), Some(&LogLevel::Error));
        let error = parse_pyproject("[tool.muru.logging.python]\nlevel = 'loud'\n").unwrap_err();
        assert!(error.contains("loud"), "{error}");
    }

    #[test]
    fn event_sinks_are_an_array_of_tables() {
        let document = Document::parse(
            "[[events.sink]]\nname = 'ops'\nurl = 'https://example.com/hook'\nsecret = 's'\ntypes = ['release.*']\nlevel = 'warning'\n",
        )
        .unwrap();
        let sinks = document.events.unwrap().sink;
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].name, "ops");
        assert_eq!(sinks[0].types, vec!["release.*".to_owned()]);
        assert_eq!(sinks[0].level, Some(EventLevel::Warning));
        let error = Document::parse("[[events.sink]]\nname = 'ops'\nurl = 'x'\nkind = 'pigeon'\n")
            .unwrap_err();
        assert!(error.contains("pigeon"), "{error}");

        // Issue 1448: a level is one of the four, and the list of levels
        // there was is refused with the key there is.

        let refused = |line: &str| {
            Document::parse(&format!(
                "[[events.sink]]\nname = 'ops'\nurl = 'x'\n{line}\n"
            ))
            .unwrap_err()
        };
        let error = refused("level = 'loud'");
        assert!(
            error.contains("loud") && error.contains("`warning`"),
            "{error}"
        );
        let error = refused("levels = ['warning', 'error']");
        assert!(
            error.contains("`levels`") && error.contains("`level`"),
            "{error}"
        );
    }

    #[test]
    fn upstream_tables_are_checked() {
        let document = Document::parse(
            "[upstream.legacy]\naddresses = ['127.0.0.1:8080', 'unix:/run/legacy.sock']\nprotocol = 'h2c'\nhealth = { path = '/healthz', interval = '5s' }\n",
        )
        .unwrap();
        let legacy = &document.upstream["legacy"];
        assert_eq!(check_upstream(legacy), Ok(()));
        assert_eq!(
            parse_upstream_address("unix:/run/legacy.sock"),
            Ok(UpstreamAddress::Unix(PathBuf::from("/run/legacy.sock")))
        );
        assert_eq!(
            parse_upstream_address("[::1]:8080"),
            Ok(UpstreamAddress::Tcp("::1".to_owned(), 8080))
        );
        let refused = |text: &str| check_upstream(&toml::from_str(text).unwrap()).unwrap_err();
        assert!(refused("addresses = []").contains("nowhere"));
        assert!(refused("addresses = ['nowhere']").contains("host:port"));
        assert!(refused("addresses = ['unix:relative']").contains("absolute"));
        assert!(refused("addresses = ['a:0']").contains("port"));
        assert!(refused("addresses = ['a:1']\nprotocol = 'spdy'").contains("http1, h2c or h2"));
        assert!(refused("addresses = ['a:1']\nprotocol = 'h2c'\ntls = {}").contains("h2 with tls"));
        assert!(refused("addresses = ['a:1']\ntls = { ca = 'ca.pem' }").contains("absolute"));
        assert!(refused("addresses = ['a:1']\nhealth = { path = 'x' }").contains("start with /"));
        assert!(
            refused("addresses = ['a:1']\nhealth = { unhealthy_after = 0 }").contains("at least 1")
        );
        assert!(
            refused("addresses = ['a:1']\nconnect_timeout = 'soon'").contains("connect_timeout")
        );
    }

    #[test]
    fn muru_toml_holds_the_keys_at_the_top() {
        let table = parse_muru_toml("entrypoint = 'app:app'\nthreads = 8\n").unwrap();
        assert_eq!(table.entrypoint.as_deref(), Some("app:app"));
        assert_eq!(table.threads, Some(8));
    }

    #[test]
    fn a_mount_takes_a_pool_of_its_own_or_reserves_and_borrows() {
        let table = parse_muru_toml(
            "[mounts.fixed]\npath = '/f'\nentrypoint = 'a:b'\nthreads = 4\n\n\
             [mounts.borrowing]\npath = '/b'\nentrypoint = 'a:c'\n\
             threads = { reserved = 2, max = 6 }\n",
        )
        .unwrap();
        let fixed = table.mounts["fixed"].threads.unwrap();
        let borrowing = table.mounts["borrowing"].threads.unwrap();
        assert_eq!((fixed.reserved(), fixed.max()), (4, 4));
        assert_eq!((borrowing.reserved(), borrowing.max()), (2, 6));
        assert_eq!(borrowing.describe(), "{ reserved = 2, max = 6 }");
        assert!(check_mount_threads(Some(borrowing), Some(Interface::Wsgi), None).is_ok());
        assert!(check_mount_threads(Some(fixed), Some(Interface::Grpc), None).is_ok());
        assert!(check_mount_threads(Some(borrowing), Some(Interface::Grpc), None).is_err());
        assert!(check_mount_threads(Some(fixed), Some(Interface::Asgi), None).is_err());
        assert!(
            check_mount_threads(Some(fixed), Some(Interface::Asgi), Some(Handoff::Wsgi)).is_ok()
        );
        assert!(
            check_mount_threads(Some(borrowing), Some(Interface::Asgi), Some(Handoff::Wsgi))
                .is_err()
        );
        assert!(check_mount_threads(Some(MountThreads::Fixed(0)), None, None).is_err());

        let reserving_none = MountThreads::Borrowing(BorrowedThreads {
            reserved: 0,
            max: 2,
        });
        assert!(check_mount_threads(Some(reserving_none), None, None).is_ok());
        assert!(
            parse_muru_toml("[mounts.x]\npath = '/x'\nentrypoint = 'a:b'\nthreads = { min = 1 }\n")
                .is_err()
        );
    }

    #[test]
    fn a_handoff_names_the_other_interface() {
        let table = parse_muru_toml(
            "handoff = 'asgi'\n\n[mounts.api]\npath = '/api'\nentrypoint = 'a:b'\n\
             interface = 'asgi'\nhandoff = 'wsgi'\n",
        )
        .unwrap();
        assert_eq!(table.handoff, Some(Handoff::Asgi));
        assert_eq!(table.mounts["api"].handoff, Some(Handoff::Wsgi));
        assert!(check_handoff(Some(Handoff::Asgi), Some(Interface::Wsgi)).is_ok());
        assert!(check_handoff(Some(Handoff::Wsgi), Some(Interface::Asgi)).is_ok());
        assert!(check_handoff(Some(Handoff::Asgi), Some(Interface::Auto)).is_ok());
        assert!(check_handoff(Some(Handoff::Asgi), None).is_ok());
        assert!(check_handoff(None, Some(Interface::Grpc)).is_ok());
        assert!(
            check_handoff(Some(Handoff::Asgi), Some(Interface::Asgi))
                .unwrap_err()
                .contains("a WSGI application hands to 'asgi', an ASGI one to 'wsgi'")
        );
        assert!(
            check_handoff(Some(Handoff::Wsgi), Some(Interface::Grpc))
                .unwrap_err()
                .contains("a gRPC application takes no handoff")
        );
        assert!(parse_muru_toml("handoff = 'grpc'\n").is_err());
    }

    #[test]
    fn a_mount_s_limits_are_an_asgi_mount_s_declared_or_left_to_be_detected() {
        let limits = |interface, threads, handoff| {
            check_mount_limits(Some(500), Some(2000), interface, threads, handoff)
        };

        // Declared ASGI, and left to be detected, where the worker
        // checks them against what it finds.

        assert!(limits(Some(Interface::Asgi), None, None).is_ok());
        assert!(limits(Some(Interface::Auto), None, None).is_ok());
        assert!(limits(None, None, None).is_ok());
        assert!(check_mount_limits(None, None, Some(Interface::Wsgi), None, None).is_ok());

        for interface in [Interface::Wsgi, Interface::Grpc] {
            assert!(
                limits(Some(interface), None, None)
                    .unwrap_err()
                    .starts_with("concurrency: only an ASGI mount takes it")
            );
        }

        assert_eq!(
            check_mount_limits(None, Some(0), None, None, None).unwrap_err(),
            "max_connections: must be at least 1"
        );

        // Threads beside them are those an ASGI mount hands requests to.

        let threads = Some(MountThreads::Fixed(4));
        assert!(limits(None, threads, Some(Handoff::Wsgi)).is_ok());
        assert!(
            limits(None, threads, None)
                .unwrap_err()
                .starts_with("concurrency: a mount has threads or concurrency, not both")
        );
    }

    #[test]
    fn project_files_are_tried_in_order() {
        let dir = std::env::temp_dir().join(format!("muru-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_project(&dir).unwrap(), None);
        std::fs::write(
            dir.join("pyproject.toml"),
            "[tool.muru]\nentrypoint = 'a:b'\n",
        )
        .unwrap();
        let (path, table) = load_project(&dir).unwrap().unwrap();
        assert!(path.ends_with("pyproject.toml"));
        assert_eq!(table.entrypoint.as_deref(), Some("a:b"));
        std::fs::write(dir.join("muru.toml"), "entrypoint = 'c:d'\n").unwrap();
        let (path, table) = load_project(&dir).unwrap().unwrap();
        assert!(path.ends_with("muru.toml"));
        assert_eq!(table.entrypoint.as_deref(), Some("c:d"));

        // The table passed over is named, so a command can say so.

        assert_eq!(passed_over(&dir), Some(dir.join("pyproject.toml")));
        std::fs::remove_file(dir.join("muru.toml")).unwrap();
        assert_eq!(passed_over(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_serve_table_has_no_run_or_runtime_directory() {
        // Issue 1169: each is refused with what does set it.

        for (key, said) in [
            ("run_dir", NO_RUN_DIR_KEY),
            ("runtime_dir", NO_RUNTIME_DIR_KEY),
        ] {
            let refused = toml::from_str::<ServeSettings>(&format!("{key} = '/somewhere'\n"))
                .expect_err("refused")
                .to_string();
            assert!(refused.contains(said), "{refused}");
        }

        let table: ServeSettings = toml::from_str("data_dir = '/data'\n").expect("valid");
        let written = toml::to_string(&table).expect("written");
        assert_eq!(written, "data_dir = \"/data\"\n");
    }

    #[test]
    fn the_serve_table_has_no_python() {
        // Issue 1158: the interpreter is an option and a variable only.

        let refused = toml::from_str::<ServeSettings>("python = '/app/.venv/bin/python'\n")
            .expect_err("refused")
            .to_string();
        assert!(refused.contains(NO_PYTHON_KEY), "{refused}");
    }

    #[test]
    fn the_serve_tables_static_entries_are_full_entries() {
        let table: ServeSettings = toml::from_str(
            "[[static]]\npath = '/assets/'\ndir = 'static:'\ncache = { max_age = '1y' }\n",
        )
        .expect("valid");
        assert_eq!(table.static_dirs.len(), 1);
        assert_eq!(table.static_dirs[0].path, "/assets/");
        assert!(table.static_dirs[0].cache.is_some());

        // The short form is an option's and a variable's.

        assert!(toml::from_str::<ServeSettings>("static = ['/assets/=static:']\n").is_err());
    }

    #[test]
    fn a_serve_file_holds_the_operators_settings_and_no_others() {
        // Issue 1158: the file is laid over the project's settings, so
        // it holds what one deployment changes and nothing else.

        let file = parse_serve_file(
            "tracing = true\nlazy_imports = false\nimport_report = true\n\
             [serve]\nprocesses = 3\ntimeout = ['hard=30s']\n\
             [places]\nreports = '/srv/reports'\n\
             [vars]\nqueue = 'shop'\n\
             [[static]]\npath = '/assets/'\ndir = '/srv/assets'\nfallback = 'index.html'\n\
             [[instrumentation]]\nmodule = 'timer'\n",
        )
        .expect("valid");

        assert_eq!(file.serve.processes, Some(Count::Number(3)));
        assert_eq!(file.serve.timeout, Some(vec!["hard=30s".to_owned()]));
        assert_eq!(
            file.places["reports"],
            places::Binding::Path("/srv/reports".to_owned())
        );
        assert_eq!(file.vars["queue"], "shop");
        assert_eq!(file.static_dirs[0].dir, "/srv/assets");
        assert_eq!(file.static_dirs[0].fallback.as_deref(), Some("index.html"));
        assert_eq!(file.instrumentation[0].module, "timer");
        assert_eq!(file.tracing, Some(Tracing::Enabled(true)));
        assert_eq!(file.lazy_imports, Some(false));
        assert_eq!(file.import_report, Some(true));
        assert_eq!(parse_serve_file("").unwrap(), ServeFile::default());

        // Each key refused says where what it would set belongs.

        for (text, said) in [
            (
                "entrypoint = 'shop:app'\n",
                "the application's settings belong in",
            ),
            ("[mounts.api]\npath = '/api'\n", "mounts is not a key of"),
            ("[env]\nA = 'b'\n", "set a variable on the container"),
            ("[serve]\nchdir = '/app'\n", "--chdir or MURU_SERVE_CHDIR"),
            (
                "[serve]\nconfig = 'x.toml'\n",
                "--config or MURU_SERVE_CONFIG",
            ),
            ("[serve]\nprint_config = true\n", "--print-config"),
            ("[serve]\nlabel = 'a'\n", "--label"),
            ("[serve]\nrun_dir = '/run/x'\n", NO_RUN_DIR_KEY),
            ("[serve]\nruntime_dir = '/opt/x'\n", NO_RUNTIME_DIR_KEY),
            ("[serve]\npython = '3.15t'\n", NO_PYTHON_KEY),
            ("[serve.places]\na = 'b'\n", "bound in [places]"),
            ("[serve.vars]\na = 'b'\n", "set in [vars]"),
            (
                "[[serve.static]]\npath = '/a/'\ndir = 'a'\n",
                "the entries are [[static]]",
            ),
            (
                "[[static]]\npath = '/'\ndir = 'a'\n",
                "cannot be a static prefix",
            ),
        ] {
            let refused = parse_serve_file(text).expect_err(text);
            assert!(refused.contains(said), "{text}: {refused}");
        }
    }

    #[test]
    fn a_machines_static_entry_may_name_an_absolute_directory() {
        // Issue 1158: muru.local.toml and the serve file are one
        // machine's; a table committed with the project is not.

        let entry = StaticDir {
            path: "/assets/".to_owned(),
            dir: "/srv/assets".to_owned(),
            ..Default::default()
        };
        assert_eq!(check_machine_static(std::slice::from_ref(&entry)), Ok(()));
        assert!(
            check_static(std::slice::from_ref(&entry))
                .unwrap_err()
                .contains("is an absolute path")
        );

        let local = parse_local("[[static]]\npath = '/assets/'\ndir = '/srv/assets'\n", None)
            .expect("valid");
        assert_eq!(local.static_dirs, vec![entry]);

        let refused = parse_local("[[static]]\npath = 'assets'\ndir = 'a'\n", None).unwrap_err();
        assert!(refused.contains("must start with /"), "{refused}");
    }

    #[test]
    fn a_daemon_format_file_read_as_a_projects_says_what_it_is_taken_for() {
        let dir = std::env::temp_dir().join(format!("muru-config-daemon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("muru.toml"),
            "[app.shop.release.r1]\nsource = '.'\n",
        )
        .unwrap();
        let error = load_project(&dir).unwrap_err().to_string();

        // A project's app is a name (issue 1121), so a table of
        // applications is the wrong type rather than an unknown key, and
        // is still taken for a file for apply.

        assert!(error.contains("expected a string"), "{error}");
        assert!(
            error.contains(
                "`app` is a key of a file for muructl apply, and this file is read as the \
                 project's settings; a file for muructl apply beside the code is named \
                 muru.deploy.toml"
            ),
            "{error}"
        );

        // A key neither format has is refused as it was.

        std::fs::write(dir.join("muru.toml"), "entrypont = 'a:b'\n").unwrap();
        let error = load_project(&dir).unwrap_err().to_string();
        assert!(!error.contains("for muructl apply"), "{error}");

        // A key both formats have, wrongly typed, is the project's own.

        std::fs::write(dir.join("muru.toml"), "error_pages = 3\n").unwrap();
        let error = load_project(&dir).unwrap_err().to_string();
        assert!(!error.contains("for muructl apply"), "{error}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod python_logging_tests {
    use super::{LogLevel, PythonLogging, check_warnings_filter};

    #[test]
    fn a_warnings_filter_is_checked_as_python_reads_minus_w() {
        for filter in [
            "ignore",
            "i::DeprecationWarning",
            "ignore:.*pkg_resources:UserWarning",
            "error::mypkg.MyWarning:mypkg.module:12",
            "default:::",
        ] {
            assert!(check_warnings_filter(filter).is_ok(), "{filter}");
        }

        for (filter, why) in [
            ("shout", "is not an action"),
            (
                "ignore::Not A Name",
                "is not the name of a warning category",
            ),
            ("ignore::Warning:mod:twelve", "is not a line number"),
            ("ignore:a:b:c:1:extra", "more than five fields"),
        ] {
            let refused = check_warnings_filter(filter).unwrap_err();
            assert!(refused.contains(why), "{filter}: {refused}");
        }
    }

    #[test]
    fn a_more_specific_table_is_laid_over_key_by_key() {
        let daemon = PythonLogging {
            level: Some(LogLevel::Info),
            format: Some("json".to_owned()),
            loggers: [
                ("urllib3".to_owned(), LogLevel::Warning),
                ("shared".to_owned(), LogLevel::Error),
            ]
            .into(),
            warnings: vec!["ignore::DeprecationWarning".to_owned()],
            ..PythonLogging::default()
        };
        let app = PythonLogging {
            level: Some(LogLevel::Debug),
            loggers: [
                ("myapp".to_owned(), LogLevel::Debug),
                ("shared".to_owned(), LogLevel::Info),
            ]
            .into(),
            warnings: vec!["error::DeprecationWarning:myapp".to_owned()],
            ..PythonLogging::default()
        };
        let merged = daemon.layered(&app);

        assert_eq!(merged.level, Some(LogLevel::Debug));
        assert_eq!(merged.format.as_deref(), Some("json"));
        assert_eq!(merged.loggers["urllib3"], LogLevel::Warning);
        assert_eq!(merged.loggers["myapp"], LogLevel::Debug);
        assert_eq!(
            merged.loggers["shared"],
            LogLevel::Info,
            "the more specific layer wins"
        );
        assert_eq!(
            merged.warnings,
            [
                "ignore::DeprecationWarning",
                "error::DeprecationWarning:myapp"
            ],
            "the more specific layer's filters come last"
        );
        assert!(merged.check().is_ok());
    }
}

#[cfg(test)]
mod restart_tests {
    use super::{Release, Restart, RestartMode, check_release_kind, check_restart};

    #[test]
    fn a_restart_table_is_read_and_checked() {
        let release: Release = toml::from_str(
            "kind = 'http'\nprofile = 'gunicorn'\ncommand = ['gunicorn', 'shop:app']\ncwd = '/srv'\n\
             [restart]\npolicy = 'on-failure'\nsuccess_exit_codes = [0, 3]\ndelay = '2s'\n\
             max_delay = '5m'\nstable_after = '30s'\ngive_up_after = 5\n",
        )
        .unwrap();
        let restart = release.restart.clone().unwrap();
        assert_eq!(restart.policy, Some(RestartMode::OnFailure));
        assert_eq!(restart.success_exit_codes, Some(vec![0, 3]));
        assert_eq!(restart.give_up_after, Some(5));
        assert_eq!(check_release_kind(&release), Ok(()));

        // Every key has a default, so an empty table is whole.

        assert_eq!(check_restart(&Restart::default()), Ok(()));
        assert_eq!("never".parse(), Ok(RestartMode::Never));
        assert!("sometimes".parse::<RestartMode>().is_err());
    }

    #[test]
    fn a_restart_table_that_cannot_be_followed_is_refused() {
        let refused = |table: &str| {
            let restart: Restart = toml::from_str(table).unwrap();
            check_restart(&restart).unwrap_err()
        };

        assert_eq!(
            refused("delay = '0s'"),
            "restart.delay must be longer than nothing"
        );
        assert!(refused("stable_after = 'soon'").starts_with("restart.stable_after: "));
        assert_eq!(
            refused("delay = '2m'"),
            "restart.max_delay (60s) must not be shorter than restart.delay (120s)"
        );
        assert!(
            refused("success_exit_codes = []")
                .starts_with("restart.success_exit_codes must name at least one exit status")
        );
        assert_eq!(
            refused("give_up_after = 0"),
            "restart.give_up_after must be at least 1"
        );
        assert!(toml::from_str::<Restart>("success_exit_codes = [256]").is_err());
        assert!(toml::from_str::<Restart>("retries = 3").is_err());

        // The table is a managed server's, not a release of workers'.

        let workers: Release =
            toml::from_str("source = '/srv'\n[restart]\npolicy = 'never'\n").unwrap();
        assert_eq!(
            check_release_kind(&workers),
            Err("restart applies to a managed HTTP release (kind = 'http')".to_owned())
        );
    }

    #[test]
    fn a_liveness_table_is_read_and_checked() {
        let server = |liveness: &str| {
            let release: Release = toml::from_str(&format!(
                "kind = 'http'\nprofile = 'gunicorn'\ncommand = ['gunicorn', 'shop:app']\n\
                 cwd = '/srv'\nliveness = {liveness}\n"
            ))
            .unwrap();
            check_release_kind(&release)
        };

        // Every key has a default, so an empty table is a check.

        assert_eq!(server("{}"), Ok(()));
        assert_eq!(
            server("{ path = '/healthz', interval = '5s', timeout = '1s', failures = 2 }"),
            Ok(())
        );
        assert_eq!(
            server("{ path = 'healthz' }").unwrap_err(),
            "liveness.path \"healthz\" must start with /"
        );
        assert_eq!(
            server("{ interval = '0s' }").unwrap_err(),
            "liveness.interval must be longer than nothing"
        );
        assert!(
            server("{ timeout = 'soon' }")
                .unwrap_err()
                .starts_with("liveness.timeout: ")
        );
        assert_eq!(
            server("{ failures = 0 }").unwrap_err(),
            "liveness.failures must be at least 1"
        );
        assert!(toml::from_str::<Release>("liveness = { tcp = '127.0.0.1:1' }").is_err());

        // The table is a managed server's, not a release of workers'.

        let workers: Release = toml::from_str("source = '/srv'\nliveness = {}\n").unwrap();
        assert_eq!(
            check_release_kind(&workers),
            Err("liveness applies to a managed HTTP release (kind = 'http')".to_owned())
        );
    }

    // Issue 1014: a managed server's instances take the memory limits,
    // and none of the worker's other memory keys.

    #[test]
    fn a_managed_servers_memory_table_takes_the_limits_alone() {
        let server = |memory: &str| {
            let release: Release = toml::from_str(&format!(
                "kind = 'http'\nprofile = 'gunicorn'\ncommand = ['gunicorn', 'shop:app']\n\
                 cwd = '/srv'\nmemory = {memory}\n"
            ))
            .unwrap();
            check_release_kind(&release)
        };

        assert_eq!(
            server("{ soft_limit = '800MB', soft_for = '1m', hard_limit = '1GB' }"),
            Ok(())
        );
        assert_eq!(
            server("{ measure = 'pss' }").unwrap_err(),
            "memory.measure does not apply to a managed HTTP release; only soft_limit, \
             soft_for and hard_limit of the memory table do"
        );
        assert_eq!(
            server("{ soft_limit = '1GB', hard_limit = '800MB' }").unwrap_err(),
            "memory.hard_limit must not be below memory.soft_limit"
        );
        assert!(
            server("{ hard_limit = 'lots' }")
                .unwrap_err()
                .starts_with("memory.hard_limit: ")
        );
        assert_eq!(
            server("{ soft_for = '0s' }").unwrap_err(),
            "memory.soft_for must be longer than nothing"
        );
    }
}

#[cfg(test)]
mod service_tests {
    use super::{Document, Service, check_service};

    fn service(table: &str) -> Service {
        toml::from_str(table).unwrap()
    }

    #[test]
    fn the_secret_defaults_key_is_a_template_that_names_the_secret() {
        let default = |key: &str| super::SecretDefault {
            store: "local".to_owned(),
            key: key.to_owned(),
        };

        let keyed = default("${app:name}.${secret:name}");
        assert_eq!(keyed.check(), Ok(()));
        assert_eq!(
            keyed.key_for("shop", "db_password").unwrap(),
            "shop.db_password"
        );
        assert_eq!(
            default("prod/$$/${secret:name}")
                .key_for("shop", "api_key")
                .unwrap(),
            "prod/$/api_key"
        );

        // The key names the secret, so that two secrets are two keys,
        // and is refused as a template is: the form it once had is no
        // reference.

        assert_eq!(
            default("${app:name}").check().unwrap_err(),
            "[secrets.default] key needs ${secret:name}, the secret's name, so that two secrets \
             are two keys"
        );
        assert_eq!(
            default("${app}.${name}").check().unwrap_err(),
            "[secrets.default] key \"${app}.${name}\" has ${app}, which is not ${app:name}, at \
             character 1"
        );
        assert!(
            default("${ap}.${secret:name}")
                .key_for("shop", "x")
                .is_err()
        );

        // Issue 1228: a key is read back as the secret it is for.

        assert_eq!(
            keyed.secret_of("shop", "shop.db_password").as_deref(),
            Some("db_password")
        );
        assert_eq!(keyed.secret_of("blog", "shop.db_password"), None);
        assert_eq!(keyed.secret_of("shop", "shop.Not-A-Name"), None);
        assert_eq!(
            default("${secret:name}-of-${app:name}")
                .secret_of("shop", "api_key-of-shop")
                .as_deref(),
            Some("api_key")
        );
        assert_eq!(
            super::SecretDefault {
                store: String::new(),
                key: "${secret:name}".to_owned(),
            }
            .check()
            .unwrap_err(),
            "[secrets.default] store names no store"
        );
    }

    #[test]
    fn a_service_table_is_read_and_checked() {
        let document: Document = toml::from_str(
            "[service.redis]\ndescription = 'Cache'\n\
             command = ['redis-server', '--port', '63${service:index}9', '--dir', \
             '${place:data}/redis', '--save', '{60 1}', '--requirepass', '${env:REDIS_USER}$$']\n\
             user = 'redis'\n\
             instances = 2\nstop_timeout = '30s'\nstop_group = true\nreload_signal = 'HUP'\n\
             env = { SOCKET = { template = '${service:run_dir}/redis.sock' }, BRACES = '{run_dir}' }\n\
             readiness = { tcp = '127.0.0.1:63${service:index}9', timeout = '15s' }\n\
             liveness = { unix = '${service:run_dir}/redis.sock' }\n\
             restart = { policy = 'on-failure', give_up_after = 5 }\n",
        )
        .unwrap();
        let redis = &document.service["redis"];
        assert_eq!(redis.instances, Some(2));
        assert_eq!(check_service(redis), Ok(()));
        assert_eq!(document.deployment_tables(), ["[service.redis]"]);
        assert!(document.daemon_tables().is_empty());

        // A command is all a service needs.

        assert_eq!(
            check_service(&service("command = ['sleep', '600']")),
            Ok(())
        );
    }

    #[test]
    fn a_service_table_that_cannot_be_run_is_refused() {
        let refused = |table: &str| check_service(&service(table)).unwrap_err();
        let base = "command = ['x']\n";

        assert_eq!(refused(""), "command: a service needs the command it runs");

        // Every argument and every address is a template that takes a
        // service's references, and a prefix that is another's is
        // refused with where it belongs.

        assert_eq!(
            refused("command = ['x', '${service:port}']"),
            "command: the argument \"${service:port}\" has ${service:port}, which is not \
             ${service:index} or ${service:run_dir}, at character 1"
        );
        assert_eq!(
            refused("command = ['x', '--to=${input:who}']"),
            "command: the argument \"--to=${input:who}\" has ${input:who}, which belongs in the \
             run and env of a command that declares the input, at character 6"
        );
        assert!(refused("command = ['x', 'cost $5']").contains("begins no reference"));
        assert!(
            refused("command = ['x', '${secret:vault:key}']")
                .contains("which a template never takes")
        );
        assert!(
            refused(&format!(
                "{base}env = {{ A = {{ template = '${{server:bind}}' }} }}"
            ))
            .starts_with(
                "env A: the template \"${server:bind}\" has ${server:bind}, which belongs"
            )
        );
        assert!(
            refused(&format!("{base}env = {{ A = {{ input = 'who' }} }}"))
                .starts_with("env A: input = ... is a value of a command's env")
        );
        assert!(
            refused(&format!(
                "{base}readiness = {{ tcp = '127.0.0.1:${{service:run_dir}}' }}"
            ))
            .contains("is not host:port")
        );
        assert!(
            refused(&format!(
                "{base}readiness = {{ unix = '${{service:index}}.sock' }}"
            ))
            .contains("absolute path")
        );
        assert!(
            refused(&format!(
                "{base}readiness = {{ command = ['probe', '${{store:key}}'] }}"
            ))
            .starts_with("readiness.command: the argument ")
        );

        // An address a place or a variable gives is checked when the
        // probe is made.

        assert_eq!(
            check_service(&service(&format!(
                "{base}readiness = {{ unix = '${{place:data}}/control.sock' }}\n\
                 liveness = {{ tcp = '${{env:REDIS_HOST}}:6379' }}"
            ))),
            Ok(())
        );
        assert_eq!(
            refused(&format!("{base}group = 'staff'")),
            "group: a group needs the user it goes with"
        );
        assert!(refused(&format!("{base}umask = '999'")).starts_with("umask "));
        assert_eq!(
            refused(&format!("{base}instances = 0")),
            "instances must be at least 1"
        );
        assert!(
            refused(&format!("{base}stop_signal = 'KILL'"))
                .starts_with("stop_signal must be one of")
        );
        assert!(
            refused(&format!("{base}reload_signal = 'STOP'")).starts_with("reload_signal must be")
        );
        assert_eq!(
            refused(&format!("{base}stop_timeout = '0s'")),
            "stop_timeout must be longer than nothing"
        );
        assert_eq!(
            refused(&format!("{base}restart = {{ give_up_after = 0 }}")),
            "restart.give_up_after must be at least 1"
        );
        assert_eq!(
            refused(&format!(
                "{base}readiness = {{ tcp = '127.0.0.1:1', after = '1s' }}"
            )),
            "readiness: after and tcp are given, and an instance is ready one way"
        );
        assert!(
            refused(&format!("{base}readiness = {{ tcp = 'redis' }}")).contains("is not host:port")
        );
        assert!(
            refused(&format!("{base}readiness = {{ unix = 'x.sock' }}")).contains("absolute path")
        );
        assert!(
            refused(&format!("{base}readiness = {{ http = 'https://x/' }}"))
                .contains("is not a URL")
        );
        assert!(refused(&format!("{base}readiness = {{ command = [] }}")).contains("is empty"));
        assert!(
            refused(&format!(
                "{base}readiness = {{ after = '2s', interval = '1s' }}"
            ))
            .starts_with("readiness.interval is for a form that probes")
        );

        // Liveness is one of the forms that probe, checked as readiness
        // is.

        let accepted = |liveness: &str| {
            let table: Service = toml::from_str(&format!("{base}liveness = {liveness}")).unwrap();
            check_service(&table)
        };
        assert_eq!(
            accepted("{ tcp = '127.0.0.1:63${service:index}9', interval = '5s', failures = 2 }"),
            Ok(())
        );
        assert_eq!(
            accepted("{ interval = '5s' }").unwrap_err(),
            "liveness needs the check it makes: tcp, unix, http or command"
        );
        assert_eq!(
            accepted("{ tcp = '127.0.0.1:1', unix = '/x' }").unwrap_err(),
            "liveness: tcp and unix are given, and an instance is checked one way"
        );
        assert_eq!(
            accepted("{ tcp = '127.0.0.1:1', failures = 0 }").unwrap_err(),
            "liveness.failures must be at least 1"
        );
        assert!(
            accepted("{ http = 'https://x/' }")
                .unwrap_err()
                .starts_with("liveness.http")
        );
        assert!(
            accepted("{ tcp = '127.0.0.1:1', timeout = '0s' }")
                .unwrap_err()
                .starts_with("liveness.timeout")
        );
        assert!(toml::from_str::<Service>("command = ['x']\nliveness = { after = '1s' }").is_err());
        assert!(toml::from_str::<Service>("command = ['x']\nports = 1").is_err());

        // Issue 1014: the memory table takes a worker's limits.

        assert_eq!(
            check_service(&service(&format!(
                "{base}memory = {{ soft_limit = '100MB', hard_limit = '200MB' }}"
            ))),
            Ok(())
        );
        assert_eq!(
            refused(&format!("{base}memory = {{ hard_limit = '0MB' }}")),
            "memory: a limit must be more than nothing"
        );
        assert!(
            toml::from_str::<Service>("command = ['x']\nmemory = { measure = 'uss' }").is_err()
        );
    }

    #[test]
    fn a_projects_service_and_a_nodes_take_the_keys_that_are_theirs() {
        use super::{
            ServiceIdle, ServiceSwitch, ToolMuru, check_node_service, check_project_service,
        };

        let project: ToolMuru = toml::from_str(
            "entrypoint = 'shop.wsgi:application'\n\
             [services.worker]\ncommand = ['celery', '-A', 'shop', 'worker']\n\
             instances = 4\nswitch = 'start-first'\non_idle = 'stop'\ncwd = 'tasks'\n\
             [services.litestream]\ncommand = ['litestream', 'replicate']\nrequired = true\n",
        )
        .unwrap();
        let worker = &project.services["worker"];
        assert_eq!(worker.switch, Some(ServiceSwitch::StartFirst));
        assert_eq!(worker.on_idle, Some(ServiceIdle::Stop));
        assert_eq!(check_project_service(worker), Ok(()));
        assert_eq!(
            check_project_service(&project.services["litestream"]),
            Ok(())
        );

        // A node's service follows no release.

        assert_eq!(
            check_node_service(worker).unwrap_err(),
            "switch is for a service a project declares, which follows its releases"
        );
        assert!(
            check_node_service(&project.services["litestream"])
                .unwrap_err()
                .starts_with("required is for a service a project declares")
        );

        // Issue 1246: a project's service names its application in a
        // template, and a node's, which belongs to none, does not.

        let named = service(
            "command = ['x', '--name', '${app:name}']\n\
             env.RELEASE = { template = '${app:release}' }\n",
        );
        assert_eq!(check_project_service(&named), Ok(()));
        assert_eq!(
            check_node_service(&named).unwrap_err(),
            "env RELEASE: \"${app:release}\" has ${app:release}, which belongs in a template \
             that is filled for one application; a node's service belongs to none"
        );

        // A project's service runs as its application, inside its source.

        assert_eq!(
            check_project_service(&service("command = ['x']\nuser = 'redis'")).unwrap_err(),
            "user is not set on a project's service, which runs as its application does"
        );

        for cwd in ["/srv/other", "../other"] {
            let table = service(&format!("command = ['x']\ncwd = '{cwd}'"));
            assert!(
                check_project_service(&table)
                    .unwrap_err()
                    .ends_with("must be a path inside the release's source directory")
            );
        }

        assert!(toml::from_str::<Service>("command = ['x']\nswitch = 'both'").is_err());
    }

    #[test]
    fn a_nodes_settings_for_a_projects_service_are_laid_over_its_table() {
        use super::{App, ServiceIdle, ServiceOverride};

        let app: App = toml::from_str(
            "[service.worker]\ninstances = 8\nstop_timeout = '2m'\nenv = { QUEUE = 'bulk' }\n\
             [service.beat]\nautostart = false\non_idle = 'stop'\n\
             restart = { give_up_after = 3 }\n",
        )
        .unwrap();
        assert!(app.sets_own());
        let worker = &app.service["worker"];
        assert_eq!(worker.check(), Ok(()));

        // Only what is set is laid over, and the keys set are named.

        let mut table = service("command = ['celery', 'worker']\ninstances = 4\nenv = { A = 'b' }");
        assert_eq!(
            worker.apply(&mut table),
            ["instances", "stop_timeout", "env.QUEUE"]
        );
        assert_eq!(table.instances, Some(8));
        assert_eq!(table.command, ["celery", "worker"]);
        assert_eq!(table.env.len(), 2);
        let mut beat = service("command = ['celery', 'beat']");
        app.service["beat"].apply(&mut beat);
        assert_eq!(
            (beat.autostart, beat.on_idle),
            (Some(false), Some(ServiceIdle::Stop))
        );

        // A later setting replaces the same key and keeps the others.

        let over: ServiceOverride =
            toml::from_str("instances = 2\nenv = { QUEUE = 'fast' }").unwrap();
        let merged = worker.with(&over);
        assert_eq!(merged.instances, Some(2));
        assert_eq!(merged.stop_timeout.as_deref(), Some("2m"));
        assert_eq!(merged.env.len(), 1);

        // The command is the release's, and what cannot be run is refused.

        assert!(toml::from_str::<ServiceOverride>("command = ['x']").is_err());
        let refused = |text: &str| {
            toml::from_str::<ServiceOverride>(text)
                .unwrap()
                .check()
                .unwrap_err()
        };
        assert_eq!(refused("instances = 0"), "instances must be at least 1");
        assert!(refused("stop_timeout = 'soon'").starts_with("stop_timeout: "));
        assert_eq!(
            refused("restart = { give_up_after = 0 }"),
            "restart.give_up_after must be at least 1"
        );
    }

    #[test]
    fn a_service_declared_in_two_files_is_refused() {
        let mut first: Document = toml::from_str("[service.redis]\ncommand = ['a']").unwrap();
        let second: Document = toml::from_str("[service.redis]\ncommand = ['b']").unwrap();
        assert_eq!(
            first.merge(second).unwrap_err(),
            "service redis is declared twice"
        );
    }
}
