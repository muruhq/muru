//! The objects the controller manages: applications and releases (design
//! specification sections 3 and 9.1). The first slice holds what a deploy
//! of one application needs; routes, hosts and the rest arrive with their
//! features.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use muru_common::filters::{PathOf, Reach};
use muru_config::{FactoryPhase, Interface, Preload, ScalingMode, ServerBind, ServerProfile};
use serde::{Deserialize, Serialize};

/// The states of section 9.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReleaseState {
    /// Recorded, not yet started.
    Pending,
    /// The environment is being built from the lock (section 8.2).
    Building,
    /// The host is starting and preloading.
    Starting,
    /// Workers are forking and not yet all ready, or all are ready and
    /// the edge has not yet been given the release.
    Warming,
    /// Every worker is ready and the edge has the release, so it can
    /// take traffic.
    Ready,
    /// Removed from traffic; requests in flight are finishing.
    Draining,
    /// Drained and kept warm for the retention window, so a rollback to it
    /// is instant (section 9.1).
    Retained,
    /// Hosts and workers are being stopped.
    Stopping,
    /// Stopped, and can be started again (a rollback target).
    Stopped,
    /// Failed to start or to stay up; `message` says why.
    Failed,
}

impl ReleaseState {
    /// Every state, for parsing.
    pub const ALL: [ReleaseState; 10] = [
        ReleaseState::Pending,
        ReleaseState::Building,
        ReleaseState::Starting,
        ReleaseState::Warming,
        ReleaseState::Ready,
        ReleaseState::Draining,
        ReleaseState::Retained,
        ReleaseState::Stopping,
        ReleaseState::Stopped,
        ReleaseState::Failed,
    ];

    /// The name as the API and the CLI show it.
    pub fn as_str(self) -> &'static str {
        match self {
            ReleaseState::Pending => "pending",
            ReleaseState::Building => "building",
            ReleaseState::Starting => "starting",
            ReleaseState::Warming => "warming",
            ReleaseState::Ready => "ready",
            ReleaseState::Draining => "draining",
            ReleaseState::Retained => "retained",
            ReleaseState::Stopping => "stopping",
            ReleaseState::Stopped => "stopped",
            ReleaseState::Failed => "failed",
        }
    }

    /// Whether the release has processes: a host that may serve or drain.
    pub fn is_running(self) -> bool {
        matches!(
            self,
            ReleaseState::Starting
                | ReleaseState::Warming
                | ReleaseState::Ready
                | ReleaseState::Draining
                | ReleaseState::Retained
                | ReleaseState::Stopping
        )
    }

    /// Whether nothing further happens to the release on its own.
    pub fn is_final(self) -> bool {
        matches!(self, ReleaseState::Stopped | ReleaseState::Failed)
    }
}

impl fmt::Display for ReleaseState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReleaseState {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        ReleaseState::ALL
            .into_iter()
            .find(|state| state.as_str() == text)
            .ok_or_else(|| format!("{text:?} is not a release state"))
    }
}

/// A directory of a release's own files (section 4.9), as the edge
/// serves it: resolved under the source and checked to exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticSpec {
    /// The path prefix.
    pub path: String,
    /// The directory: absolute, or relative to the place `within` names.
    pub dir: PathBuf,
    /// The files tried, in order, when a directory is requested.
    pub index: Vec<String>,
    /// The file served for paths with no file of their own.
    pub fallback_file: Option<String>,
    /// `max-age`, in seconds, when set.
    pub cache_max_age_s: Option<u64>,
    /// Whether `immutable` is added.
    pub cache_immutable: bool,
    /// Files that get `no-cache` instead, by pattern.
    pub cache_except: Vec<String>,
    /// Whether a directory asked for without a trailing slash is
    /// redirected to the slash form.
    pub redirect_slash: bool,
    /// Whether names may differ from the file's on disk in case.
    pub case_insensitive: bool,
    /// The place that `dir` lies in, which is then relative to it
    /// (issues 849, 850 and 1030): the application's media part, the
    /// release's directory of built static files, its source or a named
    /// place. Resolved each time the edge is given the entry, since the
    /// media part and a place's binding may move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<Within>,
}

/// A place that a static entry names by its prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Within {
    /// `media:`, the application's media part.
    Media,
    /// `static:`, the release's directory of built static files.
    Static,
    /// `source:`, or a relative path: the release's own source (issue
    /// 900).
    Source,
    /// `NAME:`, a named place (issue 1030), by its name.
    Place(String),
}

impl Within {
    /// The prefix configuration names it by.
    pub fn prefix(&self) -> String {
        match self {
            Self::Media => "media:".to_owned(),
            Self::Static => "static:".to_owned(),
            Self::Source => "source:".to_owned(),
            Self::Place(name) => format!("{name}:"),
        }
    }
}

impl StaticSpec {
    /// The directory served: `dir` itself, or `dir` inside the place
    /// it names, the release's `source` or a place Muru provides, or none
    /// when the release does not have it.
    pub fn directory(&self, source: &Path, places: &crate::places::Places) -> Option<PathBuf> {
        let base = match &self.within {
            None => return Some(self.dir.clone()),
            Some(Within::Source) => source.to_path_buf(),
            Some(Within::Media) => places.data.as_ref().map(|dirs| dirs.media.clone())?,
            Some(Within::Static) => places.static_dir.clone()?,
            Some(Within::Place(name)) => places.named.get(name)?.path.clone(),
        };

        Some(if self.dir.as_os_str().is_empty() {
            base
        } else {
            base.join(&self.dir)
        })
    }

    /// Whether the entry's directory lies in the media part: named
    /// `media:`, or through a named place that leads there.
    fn in_media(&self, places: &crate::places::Places) -> bool {
        match &self.within {
            Some(Within::Media) => true,
            Some(Within::Place(name)) => places
                .named
                .get(name)
                .is_some_and(|place| place.base == muru_config::places::Base::Media),
            _ => false,
        }
    }

    /// The entry as the snapshot carries it, or none when it names a
    /// place the release does not have. An entry in the media part is
    /// marked with the user it must belong to, under a daemon whose
    /// applications run as their own users.
    pub fn message(
        &self,
        source: &Path,
        places: &crate::places::Places,
    ) -> Option<muru_proto::edge::v1::StaticDir> {
        let dir = self.directory(source, places)?;

        Some(muru_proto::edge::v1::StaticDir {
            owner: self.in_media(places).then_some(places.owner).flatten(),
            path: self.path.clone(),
            dir: dir.display().to_string(),
            index: self.index.clone(),
            fallback_file: self.fallback_file.clone().unwrap_or_default(),
            cache_max_age_s: self.cache_max_age_s.unwrap_or(0),
            cache_immutable: self.cache_immutable,
            cache_except: self.cache_except.clone(),
            no_redirect_slash: !self.redirect_slash,
            case_insensitive: self.case_insensitive,
        })
    }

    /// The entry as a declared release's table has it, the directory
    /// absolute or by the prefix of the place Muru provides.
    pub fn table(&self) -> muru_config::StaticDir {
        muru_config::StaticDir {
            path: self.path.clone(),
            dir: match &self.within {
                Some(within) => format!("{}{}", within.prefix(), self.dir.display()),
                None => self.dir.display().to_string(),
            },
            index: self.index.clone(),
            fallback: self.fallback_file.clone(),
            cache: (self.cache_max_age_s.is_some()
                || self.cache_immutable
                || !self.cache_except.is_empty())
            .then(|| muru_config::CacheTable {
                max_age: self.cache_max_age_s.map(|seconds| {
                    muru_config::format_duration(std::time::Duration::from_secs(seconds))
                }),
                immutable: self.cache_immutable.then_some(true),
                except: self.cache_except.clone(),
            }),
            redirect_slash: (!self.redirect_slash).then_some(false),
            case: self.case_insensitive.then(|| "insensitive".to_owned()),
        }
    }
}

/// A mount of a release (section 6.7): a path served by another
/// entrypoint in the same workers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountSpec {
    /// The mount's name.
    pub name: String,
    /// The path prefix.
    pub path: String,
    /// The application as module:callable.
    pub entrypoint: String,
    /// The interface, auto when detected.
    pub interface: Interface,
    /// Reachable only through internal redirects (section 4.10).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internal: bool,
    /// Other applications whose redirects may reach the mount when it is
    /// internal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accept_redirects_from: Vec<String>,
    /// X-Accel-Redirect from the mount is an internal redirect.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accel_redirect: bool,
    /// A 200 with a local Location and no body is an internal redirect.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cgi_local_redirect: bool,
    /// An ASGI mount's requests at once on each worker, slots of its own
    /// at the edge (section 6.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
    /// An ASGI mount's open WebSockets at once on each worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    /// Directories the mount's X-Muru-Sendfile paths must lie in
    /// (section 4.9).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sendfile_roots: Vec<String>,
    /// A second header honored as X-Muru-Sendfile is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sendfile_header: Option<String>,
    /// Threads of the mount's own; the worker's shared pool when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<muru_config::MountThreads>,
    /// The interface the mount's requests may be handed to (section 6.14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<muru_config::Handoff>,
}

/// The limits a release sets on the requests it serves (section 4.6),
/// and a worker group's queue_timeout, which the edge enforces: sizes in bytes and
/// durations in milliseconds, each none where the level says nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServedLimits {
    /// The largest request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body_size: Option<u64>,
    /// How long a request may wait for a worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_timeout_ms: Option<u64>,
    /// How long a request may take to produce its response head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_deadline_ms: Option<u64>,
    /// How long a client may pause while sending a body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_idle_timeout_ms: Option<u64>,
    /// How long a worker may pause mid-response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_idle_timeout_ms: Option<u64>,
    /// The largest WebSocket message a client may send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websocket_max_message_size: Option<u64>,
}

impl ServedLimits {
    /// Whether the level says nothing.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The limits a checked table gave.
    pub fn from_settings(settings: &muru_config::RequestLimitSettings) -> Self {
        let millis = |duration: Option<std::time::Duration>| {
            duration.map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        };

        Self {
            max_body_size: settings.max_body_size,
            queue_timeout_ms: millis(settings.queue_timeout),
            request_deadline_ms: millis(settings.request_deadline),
            body_idle_timeout_ms: millis(settings.body_idle_timeout),
            response_idle_timeout_ms: millis(settings.response_idle_timeout),
            websocket_max_message_size: settings.websocket_max_message_size,
        }
    }

    /// The limits as the snapshot carries them, or none when the level
    /// says nothing.
    pub fn message(&self) -> Option<muru_proto::edge::v1::RequestLimits> {
        (!self.is_empty()).then(|| muru_proto::edge::v1::RequestLimits {
            max_body_size: self.max_body_size.unwrap_or(0),
            queue_timeout_ms: self.queue_timeout_ms.unwrap_or(0),
            request_deadline_ms: self.request_deadline_ms.unwrap_or(0),
            body_idle_timeout_ms: self.body_idle_timeout_ms.unwrap_or(0),
            response_idle_timeout_ms: self.response_idle_timeout_ms.unwrap_or(0),
            websocket_max_message_size: self.websocket_max_message_size.unwrap_or(0),
        })
    }

    /// The largest body as a table writes it.
    pub fn max_body_size_text(&self) -> Option<String> {
        self.max_body_size.map(muru_config::format_size)
    }

    /// The largest WebSocket message as a table writes it.
    pub fn websocket_size_text(&self) -> Option<String> {
        self.websocket_max_message_size
            .map(muru_config::format_size)
    }

    /// The request timeouts by the key a `timeouts` table gives each,
    /// with its value as the table writes it, those set alone.
    pub fn timeouts(&self) -> Vec<(&'static str, String)> {
        [
            ("queue_timeout", self.queue_timeout_ms),
            ("request_deadline", self.request_deadline_ms),
            ("body_idle_timeout", self.body_idle_timeout_ms),
            ("response_idle_timeout", self.response_idle_timeout_ms),
        ]
        .into_iter()
        .filter_map(|(key, ms)| {
            Some((
                key,
                muru_config::format_duration(std::time::Duration::from_millis(ms?)),
            ))
        })
        .collect()
    }

    /// Put the request timeouts into a `timeouts` table, for an export.
    pub fn fill(&self, table: &mut muru_config::Timeouts) {
        let format = |ms: Option<u64>| {
            ms.map(|ms| muru_config::format_duration(std::time::Duration::from_millis(ms)))
        };

        table.queue_timeout = format(self.queue_timeout_ms);
        table.request_deadline = format(self.request_deadline_ms);
        table.body_idle_timeout = format(self.body_idle_timeout_ms);
        table.response_idle_timeout = format(self.response_idle_timeout_ms);
    }

    /// The limits as one phrase, for comparing a declared release with
    /// the recorded one.
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = self
            .max_body_size_text()
            .map(|size| format!("max_body_size {size}"))
            .into_iter()
            .chain(
                self.websocket_size_text()
                    .map(|size| format!("websocket_max_message_size {size}")),
            )
            .collect();
        parts.extend(
            self.timeouts()
                .into_iter()
                .map(|(key, value)| format!("{key} {value}")),
        );
        parts.join(" ")
    }
}

/// A worker group of a release (section 7.1): its paths and sizes. The
/// default group is the release's own settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSpec {
    /// The group's name.
    pub name: String,
    /// The path patterns it serves: prefixes in which `*` is one
    /// segment.
    pub paths: Vec<String>,
    /// The named mounts its workers serve beside the default mount;
    /// every mount when empty (ADR 0033).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
    /// The client classes it takes (section 4.14), ahead of the groups
    /// that name none; their requests for every path without `paths`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_class: Vec<String>,
    /// The hosts it takes, lower case; every host when empty (ADR 0033).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host: Vec<String>,
    /// The methods it takes, upper case; every method when empty (ADR
    /// 0033).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub method: Vec<String>,
    /// Whether the release is ready without the group's workers (ADR
    /// 0033).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// Worker processes.
    pub processes: u32,
    /// Application threads per worker.
    pub threads: u32,
    /// Threads for synchronous code called from an ASGI application.
    pub sync_threads: u32,
    /// The event loop its workers run ASGI and gRPC applications on
    /// (section 6.6).
    #[serde(default)]
    pub event_loop: muru_config::EventLoop,
    /// Requests an ASGI worker's event loop takes at once.
    pub concurrency: u32,
    /// How many requests may wait for one of its workers at once
    /// (section 4.18); 0 for no limit.
    #[serde(default)]
    pub max_queued_requests: u64,
    /// How the group is scaled (sections 7.2 and 7.4).
    #[serde(default)]
    pub scaling: ScalingSpec,
    /// The group's own timeouts, each the release's when absent (section
    /// 7.1).
    #[serde(default, skip_serializing_if = "GroupTimeouts::is_empty")]
    pub timeouts: GroupTimeouts,
    /// How long a request may wait for one of the group's workers
    /// (section 4.6), the release's when absent: the one limit on a
    /// request that is a group's, since the queue is its own.
    #[serde(default, skip_serializing_if = "ServedLimits::is_empty")]
    pub limits: ServedLimits,
    /// The group's own memory policy, resolved over the release's; the
    /// release's when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryPolicy>,
    /// The GIL switch interval of the group's workers, in microseconds;
    /// the release's when absent (section 6.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_interval_us: Option<u64>,
    /// Requests a worker of the group serves before it is replaced; the
    /// release's when absent (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u64>,
    /// How long a worker of the group lives before it is replaced, in
    /// milliseconds; the release's when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_ms: Option<u64>,
    /// How many workers the group may run over its count while workers
    /// are swapped; the release's when absent (section 7.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_surge: Option<u32>,
    /// How many workers the group may run under its count while workers
    /// are swapped; the release's when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_unavailable: Option<u32>,
    /// The workers the group starts with and keeps while the release
    /// takes no traffic, when that is fewer than `processes` (issue 964).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_processes: Option<u32>,
}

impl GroupSpec {
    /// The workers the group's host forks at start: its initial count,
    /// or its `processes`.
    pub fn starting_processes(&self) -> u32 {
        self.initial_processes.unwrap_or(self.processes)
    }
}

/// A worker group's own timeouts (section 7.1): the ones a group may
/// set, each the release's when absent. The stop budget is the release's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupTimeouts {
    /// How long a request may run before it is interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_timeout_ms: Option<u64>,
    /// How long a request may run before its worker is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_timeout_ms: Option<u64>,
    /// How long a replaced worker gets to finish its other requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_drain_grace_ms: Option<u64>,
    /// How long the event loop may go without running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_stall_timeout_ms: Option<u64>,
    /// How long no thread may run Python, or no report arrive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gil_stall_timeout_ms: Option<u64>,
    /// How long a worker may take from its fork to its first report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_timeout_ms: Option<u64>,
}

impl GroupTimeouts {
    /// Whether the group sets nothing of its own.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The timeouts in force for the group: its own over the release's.
    pub fn resolve(&self, release: &WorkerTimeouts) -> WorkerTimeouts {
        WorkerTimeouts {
            soft_timeout_ms: self.soft_timeout_ms.or(release.soft_timeout_ms),
            hard_timeout_ms: self.hard_timeout_ms.or(release.hard_timeout_ms),
            hard_drain_grace_ms: self
                .hard_drain_grace_ms
                .unwrap_or(release.hard_drain_grace_ms),
            shutdown_timeout_ms: release.shutdown_timeout_ms,
            websocket_drain_grace_ms: release.websocket_drain_grace_ms,
            exit_grace_ms: release.exit_grace_ms,
            loop_stall_timeout_ms: self
                .loop_stall_timeout_ms
                .unwrap_or(release.loop_stall_timeout_ms),
            gil_stall_timeout_ms: self
                .gil_stall_timeout_ms
                .unwrap_or(release.gil_stall_timeout_ms),
            start_timeout_ms: self.start_timeout_ms.unwrap_or(release.start_timeout_ms),
        }
    }

    /// The group's own timeouts as a `timeouts` table, for an export.
    pub fn table(&self) -> Option<muru_config::Timeouts> {
        if self.is_empty() {
            return None;
        }

        let format = |ms: Option<u64>| {
            ms.map(|ms| muru_config::format_duration(std::time::Duration::from_millis(ms)))
        };

        Some(muru_config::Timeouts {
            soft_timeout: format(self.soft_timeout_ms),
            hard_timeout: format(self.hard_timeout_ms),
            hard_drain_grace: format(self.hard_drain_grace_ms),
            loop_stall_timeout: format(self.loop_stall_timeout_ms),
            gil_stall_timeout: format(self.gil_stall_timeout_ms),
            start_timeout: format(self.start_timeout_ms),
            ..muru_config::Timeouts::default()
        })
    }
}

/// What a release runs: its source and the settings fixed at creation
/// Where a secret a release's project names is kept (ADR 0123): the
/// store and key a binding gave it when the release was made, and the
/// layer that bound it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundSecret {
    /// The store, one the daemon's file declares.
    pub store: String,
    /// The key in the store.
    pub key: String,
    /// What bound it, as it is shown: `[app.shop.secrets]`, `deploy
    /// flags` or `the daemon's default`.
    pub from: String,
}

/// (ADR 0003). Scale is the one thing that changes live, later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSpec {
    /// The source directory.
    pub source: PathBuf,
    /// Section 8.8: the digest of the source the daemon holds that
    /// `source` is the directory of, for a release deployed from a
    /// stored source; none for one run from a directory given by path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<String>,
    /// The application as module:callable.
    pub entrypoint: String,
    /// The interface, auto when detected.
    pub interface: Interface,
    /// The interpreter.
    pub python: PathBuf,
    /// Worker processes.
    pub processes: u32,
    /// Application threads per worker.
    pub threads: u32,
    /// Threads for synchronous code called from an ASGI application.
    pub sync_threads: u32,
    /// The event loop the workers run ASGI and gRPC applications on
    /// (section 6.6).
    #[serde(default)]
    pub event_loop: muru_config::EventLoop,
    /// Requests an ASGI worker's loop takes at once.
    pub concurrency: u32,
    /// How many requests may wait for a worker of the default group at
    /// once (section 4.18); 0 for no limit.
    #[serde(default)]
    pub max_queued_requests: u64,
    /// The preload mode.
    pub preload: Preload,
    /// The hooks module, if any.
    pub hooks: Option<String>,
    /// The modules the host imports after the entrypoint and the mounts
    /// (section 6.1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preload_modules: Vec<String>,
    /// The instrumentation modules, in order (section 6.15).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instrumentation: Vec<muru_config::Instrumentation>,
    /// Whether imports are deferred with unwrapt (section 6.17), by a
    /// module of Muru's own put at the head of the host's list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lazy_imports: bool,
    /// Whether the host records its imports for `muructl debug imports`
    /// (section 6.18), through the same module.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub import_report: bool,
    /// Whether the entrypoint is a factory, and when it is called.
    pub factory: Option<FactoryPhase>,
    /// The origins whose pages may call it through gRPC-Web, answered
    /// with CORS (section 6.13).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grpc_web_origins: Vec<String>,
    /// Whether gRPC server reflection is served (section 6.13).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reflection: bool,
    /// The interface the default mount's requests may be handed to
    /// (section 6.14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<muru_config::Handoff>,
    /// Named worker groups beside the default one.
    #[serde(default)]
    pub groups: Vec<GroupSpec>,
    /// Named mounts beside the default one at /.
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
    /// The release's own directories of files (section 4.9), served by
    /// the edge from under its source; none for a release recorded
    /// before they existed.
    #[serde(default)]
    pub static_dirs: Vec<StaticSpec>,
    /// The release's rules for some of its requests (section 4.6), as
    /// its table has them, checked; none for a release recorded before
    /// they existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<muru_config::RequestRule>,
    /// The release's rewrite rules (section 4.23), as its table has
    /// them, checked; none for a release recorded before they existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewrite: Vec<muru_config::RewriteRule>,
    /// The project's own client classes (section 4.14, ADR 0123), as
    /// its table has them, checked: the rules tried last for a request
    /// to the release that the node's rules left `default`. A list
    /// file's path is relative to the release's source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_classes: Vec<muru_config::ClientClass>,
    /// The project's own request filters (section 11.2), as its table
    /// has them, checked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_filters: Vec<muru_config::RequestFilter>,
    /// Python logging defaults (section 11.4).
    #[serde(default)]
    pub logging: muru_config::PythonLogging,
    /// The GIL switch interval, in microseconds; Python's own when absent
    /// (section 6.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_interval_us: Option<u64>,
    /// Requests a worker serves before it is replaced (section 7.7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u64>,
    /// How long a worker lives before it is replaced, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_ms: Option<u64>,
    /// How many workers a group may run over its count while workers are
    /// swapped (section 7.8). A record from before the setting has the
    /// default.
    #[serde(default = "default_max_surge")]
    pub max_surge: u32,
    /// How many workers a group may run under its count while workers
    /// are swapped.
    #[serde(default)]
    pub max_unavailable: u32,
    /// The workers the default group starts with and keeps while the
    /// release takes no traffic, when that is fewer than `processes`
    /// (issue 964). `processes` stays the count the release is declared
    /// with, which it takes once it serves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_processes: Option<u32>,
    /// The timeouts the host enforces on its workers (section 7.6).
    #[serde(default)]
    pub timeouts: WorkerTimeouts,
    /// The release's own limits on the requests it serves (section 4.6),
    /// which the edge enforces.
    #[serde(default, skip_serializing_if = "ServedLimits::is_empty")]
    pub limits: ServedLimits,
    /// The memory policy for the workers (section 7.7).
    #[serde(default)]
    pub memory: MemoryPolicy,
    /// Environment variables for the workers (section 10.8), in name
    /// order; secret values are never recorded, only their references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvSpec>,
    /// How the default group is scaled (sections 7.2 and 7.4).
    #[serde(default)]
    pub scaling: ScalingSpec,
    /// The default mount honors X-Accel-Redirect (section 4.10).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accel_redirect: bool,
    /// The default mount treats a 200 with a local Location and no body
    /// as an internal redirect.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cgi_local_redirect: bool,
    /// Directories the default mount's X-Muru-Sendfile paths must lie in
    /// (section 4.9).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sendfile_roots: Vec<String>,
    /// A second header honored as X-Muru-Sendfile is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sendfile_header: Option<String>,
    /// Where each secret the release names is kept (ADR 0123), by the
    /// secret's name, bound when the release was made: its variables, its
    /// commands' and its services' are given the values from there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, BoundSecret>,
    /// The places the source's project declares (issue 1030), by name,
    /// as declared: a default is resolved against this release's own
    /// source, and the application's bindings replace it, at each start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub places: BTreeMap<String, muru_config::places::Declaration>,
    /// The named values the source's project declares (issue 1042), by
    /// name, as declared: the application's own replace them, and each
    /// is resolved, with the places, at each start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, muru_config::vars::Declaration>,
    /// Custom error pages (section 4.12), by status or status:reason; a
    /// relative file is taken from the source directory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub error_pages: BTreeMap<String, muru_config::ErrorPage>,
    /// Which of the application's own error responses the edge replaces
    /// with error pages (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_override: Option<muru_config::ErrorOverride>,
    /// What maintenance mode lets through (section 4.12).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<muru_config::Maintenance>,
    /// Section 9.9: the HTTP server the release runs instead of workers,
    /// when it is a managed HTTP release; `source` is then the directory
    /// its command runs in, and the worker settings are unused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http: Option<HttpServerSpec>,
    /// Section 3.3: the layer each setting came from, by key.
    #[serde(default, skip_serializing_if = "Layers::is_empty")]
    pub layers: Layers,
    /// Section 8.1: what the interpreter was found to be when the release
    /// was resolved, and the request that chose it; none for a release
    /// recorded before probing existed or resolved without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpreter: Option<Interpreter>,
    /// Section 8.2: when and how the environment is built on the node.
    #[serde(default)]
    pub build: BuildSpec,
    /// Section 8.2: where compiled bytecode goes.
    #[serde(default)]
    pub bytecode: BytecodeSpec,
    /// Section 9.12: the commands the application declares, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandSpec>,
    /// Section 9.17: the services the application declares, by name, as
    /// their tables, checked: they run beside the release while it is
    /// its application's serving release.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, muru_config::Service>,
    /// Section 9.14: what the deploy recorded of where the code came
    /// from, as checked against the limits; not in the environment but
    /// for `commit`, where a template asks for it as `${app:revision}`
    /// (section 8.7.5).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// Where a release's code came from, as its `release.created` event says
/// after "from": the source directory, or the stored source it runs
/// from by its digest (section 8.8), and the commit and ref its metadata
/// names (section 9.14).
pub fn created_from(spec: &ReleaseSpec) -> String {
    let source = match &spec.stored {
        Some(digest) => format!("the stored source {digest}"),
        None => spec.source.display().to_string(),
    };

    match muru_config::metadata_origin(&spec.metadata) {
        Some(origin) => format!("{source}, {origin}"),
        None => source,
    }
}

fn default_max_surge() -> u32 {
    muru_config::DEFAULT_MAX_SURGE
}

impl ReleaseSpec {
    /// The release's `max_surge` and `max_unavailable` (section 7.8).
    pub fn swap(&self) -> (u32, u32) {
        (self.max_surge, self.max_unavailable)
    }

    /// A group's `max_surge` and `max_unavailable`: its own, else the
    /// release's. The default group has the release's.
    pub fn group_swap(&self, group: &str) -> (u32, u32) {
        let (max_surge, max_unavailable) = self.swap();

        match self.groups.iter().find(|candidate| candidate.name == group) {
            Some(group) => (
                group.max_surge.unwrap_or(max_surge),
                group.max_unavailable.unwrap_or(max_unavailable),
            ),
            None => (max_surge, max_unavailable),
        }
    }

    /// How long the release's host may take to load the application
    /// (section 9.1): the release's `start_timeout`.
    pub fn load_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.timeouts.start_timeout_ms)
    }

    /// How long the release's workers may take to be ready once the host
    /// forks them (section 9.1): the largest `start_timeout` of the
    /// default group and the groups the release cannot be ready without.
    pub fn ready_timeout(&self) -> std::time::Duration {
        let largest = self
            .groups
            .iter()
            .filter(|group| !group.optional)
            .map(|group| group.timeouts.resolve(&self.timeouts).start_timeout_ms)
            .fold(self.timeouts.start_timeout_ms, u64::max);

        std::time::Duration::from_millis(largest)
    }

    /// The workers the default group's host forks at start: the
    /// release's initial count, or its `processes` (issue 964).
    pub fn starting_processes(&self) -> u32 {
        self.initial_processes.unwrap_or(self.processes)
    }

    /// The initial count of a group, the default group under its name:
    /// the workers it keeps while the release takes no traffic. None for
    /// a group that starts at its `processes`, and for one the release
    /// does not have.
    pub fn group_initial(&self, group: &str) -> Option<u32> {
        if group == muru_edge::routing::DEFAULT_GROUP {
            return self.initial_processes;
        }

        self.groups
            .iter()
            .find(|known| known.name == group)
            .and_then(|known| known.initial_processes)
    }

    /// The instrumentation list the host is given (sections 6.15, 6.17
    /// and 6.18): the module that defers imports and records the import
    /// report first when either key is on, then the release's own list.
    pub fn host_instrumentation(&self) -> Vec<muru_config::Instrumentation> {
        let workers = self.starting_processes() as usize
            + self
                .groups
                .iter()
                .map(|group| group.starting_processes() as usize)
                .sum::<usize>();

        muru_config::lazy_imports_entry(
            self.lazy_imports,
            self.import_report,
            workers,
            "the release's settings",
        )
        .into_iter()
        .chain(self.instrumentation.iter().cloned())
        .collect()
    }
}

/// A command's variables as a record holds them. A record written before
/// a command's table took every value form (issue 1034) holds each as a
/// pair of name and text, which is the text form.
fn recorded_command_env<'de, D>(deserializer: D) -> Result<Vec<EnvSpec>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Recorded {
        Spec(EnvSpec),
        Pair(String, String),
    }

    let recorded = Vec::<Recorded>::deserialize(deserializer)?;

    Ok(recorded
        .into_iter()
        .map(|entry| match entry {
            Recorded::Spec(spec) => spec,
            Recorded::Pair(name, value) => EnvSpec::plain(&name, &value),
        })
        .collect())
}

/// Section 9.12: a command the application declares, resolved and
/// checked from its table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    /// Its name, a valid name.
    pub name: String,
    /// What it does.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The program and its arguments, each a template that takes
    /// `${input:NAME}` (section 8.7.2); empty for a callable.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,
    /// The callable as module:function, called with the inputs as
    /// keyword arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    /// Its own environment variables, each in any form an `env` table
    /// takes (issue 1034) or an input's value, with `${input:NAME}` in a
    /// template (issue 1039).
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "recorded_command_env"
    )]
    pub env: Vec<EnvSpec>,
    /// The inputs it takes, by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<CommandInputSpec>,
    /// How long it may run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// How long a run that is stopped has after SIGTERM before it is
    /// killed; the default grace when absent (issue 997).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_timeout_ms: Option<u64>,
    /// One run at a time for the application.
    #[serde(default)]
    pub exclusive: bool,
    /// When the daemon runs it by itself (issue 268).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    /// A gate before the release's host forks its workers (issue 266).
    #[serde(default)]
    pub before_fork: bool,
    /// A gate before a promotion moves all traffic to the release.
    #[serde(default)]
    pub before_promote: bool,
    /// A `before_fork` gate run at every start of the host.
    #[serde(default)]
    pub every_start: bool,
}

impl CommandSpec {
    /// Whether it is a gate at `stage`.
    pub fn gates(&self, stage: Gate) -> bool {
        match stage {
            Gate::BeforeFork => self.before_fork,
            Gate::BeforePromote => self.before_promote,
        }
    }
}

/// Section 9.12 (issue 266): a point in a release's life at which its
/// gates run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Once the host has preloaded, before it forks its workers.
    BeforeFork,
    /// Before a promotion moves all traffic to the release.
    BeforePromote,
}

impl Gate {
    /// The gate as its key and a run's trigger name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BeforeFork => "before_fork",
            Self::BeforePromote => "before_promote",
        }
    }

    /// The trigger of a run of a gate at this stage.
    pub fn trigger(self) -> &'static str {
        match self {
            Self::BeforeFork => "gate:before_fork",
            Self::BeforePromote => "gate:before_promote",
        }
    }
}

/// Section 9.12 (issue 268): when the daemon runs a command by itself,
/// checked when the release was created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    /// The cron expression, as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// The time zone it is read in; the system's when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Run it when the daemon starts from nothing.
    #[serde(default)]
    pub at_boot: bool,
    /// Input values a scheduled run is given.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<(String, String)>,
    /// Inputs taken from a secret store, as STORE/KEY.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_inputs: Vec<(String, String)>,
}

impl ScheduleSpec {
    /// The next time the cron expression is due after `after_unix_ms`,
    /// Unix milliseconds; none without one.
    pub fn next_after(&self, after_unix_ms: u64) -> Option<u64> {
        muru_config::cron_next(
            self.cron.as_deref()?,
            self.timezone.as_deref(),
            after_unix_ms,
        )
    }

    /// The schedule in words: `30 3 * * * in Australia/Sydney, and when
    /// the daemon starts`.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();

        if let Some(cron) = &self.cron {
            parts.push(match &self.timezone {
                Some(zone) => format!("{cron} in {zone}"),
                None => cron.clone(),
            });
        }

        if self.at_boot {
            parts.push("when the daemon starts".to_owned());
        }

        parts.join(", and ")
    }
}

/// Section 9.12: how a run of a command went, kept for the last run of
/// each of an application's commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRun {
    /// The release it ran with.
    pub release: String,
    /// When it started.
    pub started_unix_ms: u64,
    /// How long it took.
    pub duration_ms: u64,
    /// Its exit status, or 128 plus the signal that killed it.
    pub exit_code: i32,
    /// Whether it succeeded.
    pub ok: bool,
    /// How it ended.
    pub message: String,
}

/// Section 9.12 (issue 688): a run of a command as the store keeps it,
/// from its start, with the process it runs as, to how it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunRecord {
    /// Its id, which the store gives it.
    pub id: u64,
    /// The application.
    pub app: String,
    /// The release it runs with.
    pub release: String,
    /// The declared command's name, or `exec` for a one-off command.
    pub name: String,
    /// What started it: `manual`, `schedule`, `gate:before_fork` or
    /// `gate:before_promote`.
    pub trigger: String,
    /// Who asked for it: a user, or `daemon` for a trigger of the daemon's
    /// own.
    pub requested_by: String,
    /// Whether it was started detached, outliving its caller.
    pub detached: bool,
    /// Whether it holds the application's claim on its command, which
    /// lasts until it has ended.
    pub exclusive: bool,
    /// Its inputs as its events show them, a secret's value as `***`.
    pub inputs: String,
    /// How long it may run, in milliseconds; 0 for no limit.
    pub timeout_ms: u64,
    /// How long it has after SIGTERM before it is killed, in
    /// milliseconds; 0 for the default grace, as a run recorded before
    /// the store kept it has (issue 997).
    pub stop_timeout_ms: u64,
    /// When it started.
    pub started_unix_ms: u64,
    /// When it ended; 0 while it is under way.
    pub ended_unix_ms: u64,
    /// Its exit status, or 128 plus the signal that killed it.
    pub exit_code: i32,
    /// Whether it succeeded.
    pub ok: bool,
    /// How it ended.
    pub message: String,
    /// Its process, and that process's start time, which together name
    /// it; 0 while not known.
    pub pid: u32,
    /// The process's start time.
    pub start_time: u64,
    /// The log relay a detached run runs under, and its start time; 0
    /// for a run its caller's stream carries.
    pub relay_pid: u32,
    /// The relay's start time.
    pub relay_start_time: u64,
    /// Why it is being stopped, once a stop has been asked for.
    pub stopping: String,
    /// The directory of its own secret files, removed when it ends.
    pub secrets: String,
}

impl RunRecord {
    /// Whether it is still under way.
    pub fn under_way(&self) -> bool {
        self.ended_unix_ms == 0
    }
}

/// Section 9.12: an input a command takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInputSpec {
    /// Its name: letters, digits and underscores.
    pub name: String,
    /// What the value is.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Whether a run needs it.
    #[serde(default)]
    pub required: bool,
    /// The value when none is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// A regular expression the whole value must match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Never shown, logged or put in an event.
    #[serde(default)]
    pub secret: bool,
}

/// Section 3.3: where each of a release's settings came from, by key:
/// the release table or deploy flags, the application's settings, the
/// source's [tool.muru] table, or the default. It records how the settings
/// were reached, not what they are, so two specs are equal whatever
/// their layers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Layers(pub BTreeMap<String, String>);

impl Layers {
    /// Whether nothing is recorded, as for a release made before
    /// layers were.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl PartialEq for Layers {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Layers {}

/// Section 8.2: where a release's bytecode goes. `precompiled` records
/// what was found in the source at resolution, so it stays out of the
/// comparison that keeps releases immutable.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BytecodeSpec {
    /// The setting.
    #[serde(default)]
    pub mode: muru_config::Bytecode,
    /// Whether the source holds bytecode for the interpreter's cache tag,
    /// in which case a redirected release runs on it instead.
    #[serde(default)]
    pub precompiled: bool,
}

impl BytecodeSpec {
    /// What the release runs with: the setting, except that redirecting
    /// gives way to precompiled bytecode in the source.
    pub fn effective(&self) -> muru_config::Bytecode {
        match self.mode {
            muru_config::Bytecode::Redirect if self.precompiled => muru_config::Bytecode::Source,
            mode => mode,
        }
    }

    /// A short description, as `redirect`, `source (precompiled)` or `off`.
    pub fn describe(&self) -> String {
        match (self.mode, self.precompiled) {
            (muru_config::Bytecode::Redirect, true) => "source (precompiled)".to_owned(),
            (mode, _) => mode.as_str().to_owned(),
        }
    }
}

impl PartialEq for BytecodeSpec {
    fn eq(&self, other: &Self) -> bool {
        self.mode == other.mode
    }
}

impl Eq for BytecodeSpec {}

/// Section 8.2: the build table as resolved for a release, and whether
/// the daemon builds an environment for it. `builds` follows from the
/// mode and the source as they were at resolution, so it stays out of
/// the comparison that keeps releases immutable.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildSpec {
    /// The mode in force.
    #[serde(default)]
    pub when: muru_config::BuildWhen,
    /// Extras the environment includes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extras: Vec<String>,
    /// Dependency groups beyond the defaults.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// Whether sdists may be built on the node.
    #[serde(default)]
    pub source_builds: bool,
    /// Whether bytecode is compiled at build time.
    #[serde(default = "default_true")]
    pub compile_bytecode: bool,
    /// Whether the daemon builds an environment for the release: the mode
    /// says so and the source has a lock.
    #[serde(default)]
    pub builds: bool,
}

impl PartialEq for BuildSpec {
    fn eq(&self, other: &Self) -> bool {
        self.when == other.when
            && self.extras == other.extras
            && self.groups == other.groups
            && self.source_builds == other.source_builds
            && self.compile_bytecode == other.compile_bytecode
    }
}

impl Eq for BuildSpec {}

/// Section 8.1: the interpreter as the probe found it when the release
/// was resolved. It records what was found, not a setting, so two specs
/// are equal whatever their probes say.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Interpreter {
    /// The version, as `3.13.9`.
    pub version: String,
    /// The wheel tag, as `cp313` or `cp314t`.
    pub tag: String,
    /// `sys.implementation.cache_tag`, as `cpython-313`, which names the
    /// bytecode files.
    #[serde(default)]
    pub cache_tag: String,
    /// Whether the GIL is disabled.
    #[serde(default)]
    pub free_threaded: bool,
    /// `sys.platform` and the machine, as `linux x86_64`.
    #[serde(default)]
    pub platform: String,
    /// The request that chose the interpreter and its source, as `3.13
    /// from .python-version`, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
}

impl Interpreter {
    /// What a resolution found.
    pub fn from_resolved(resolved: &muru_provision::Resolved) -> Self {
        Self {
            version: resolved.probe.version.clone(),
            tag: resolved.probe.tag(),
            cache_tag: resolved.probe.cache_tag.clone(),
            free_threaded: resolved.probe.free_threaded,
            platform: format!("{} {}", resolved.probe.platform, resolved.probe.machine),
            request: resolved
                .request()
                .map(|request| format!("{} from {}", request.text, request.source.as_str())),
        }
    }

    /// A short description, as `3.13.9, cp313, free-threaded`.
    pub fn describe(&self) -> String {
        let mut text = format!("{}, {}", self.version, self.tag);

        if self.free_threaded {
            text.push_str(", free-threaded");
        }

        text
    }
}

impl PartialEq for Interpreter {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Interpreter {}

/// Section 9.9: a release that runs an HTTP server of its own instead
/// of Muru workers, started from a command and routed to as an upstream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpServerSpec {
    /// The server, which fixes how it binds and how it is stopped.
    pub profile: ServerProfile,
    /// The command, each argument a template that takes
    /// `${server:bind}` and the like where the server takes its address
    /// (section 8.7.2).
    pub command: Vec<String>,
    /// How each instance binds.
    pub bind: ServerBind,
    /// How many instances run.
    pub instances: u32,
    /// The path probed until an instance answers 2xx or 3xx; any answer
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness_path: Option<String>,
    /// How long the instances get to be ready, in milliseconds.
    pub readiness_timeout_ms: u64,
    /// The signal that stops an instance gracefully, when the release
    /// names one; the profile's otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_signal: Option<String>,
    /// What happens when an instance exits.
    #[serde(default)]
    pub restart: RestartSpec,
    /// The check made of each running instance, when the release has
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness: Option<LivenessSpec>,
}

/// The `liveness` table of a managed HTTP release as resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivenessSpec {
    /// The path asked for, which passes with a 2xx or 3xx answer; any
    /// HTTP response passes when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How often an instance is asked, in milliseconds.
    pub interval_ms: u64,
    /// How long one answer may take, in milliseconds.
    pub timeout_ms: u64,
    /// How many failures in a row stop the instance.
    pub failures: u32,
}

impl LivenessSpec {
    /// The check as a phrase, for a plan and a status.
    pub fn describe(&self) -> String {
        format!(
            "{} every {}, restarted after {} in a row",
            self.path.as_deref().unwrap_or("any answer"),
            muru_config::format_duration(std::time::Duration::from_millis(self.interval_ms)),
            match self.failures {
                1 => "1 failure".to_owned(),
                failures => format!("{failures} failures"),
            }
        )
    }
}

/// The `restart` table of a managed HTTP release as resolved: when an
/// instance that exited is started again, and after what wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartSpec {
    /// When an instance is started again.
    pub policy: muru_config::RestartMode,
    /// The exit statuses that count as a clean exit.
    pub success_exit_codes: Vec<u8>,
    /// The wait before the next start, in milliseconds.
    pub delay_ms: u64,
    /// The longest that wait gets, in milliseconds.
    pub max_delay_ms: u64,
    /// How long a run lasts to clear the count of quick exits, in
    /// milliseconds.
    pub stable_after_ms: u64,
    /// Quick exits in a row after which the instance is left failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub give_up_after: Option<u32>,
}

impl Default for RestartSpec {
    fn default() -> Self {
        Self {
            policy: muru_config::RestartMode::Always,
            success_exit_codes: vec![0],
            delay_ms: muru_config::DEFAULT_RESTART_DELAY.as_millis() as u64,
            max_delay_ms: muru_config::DEFAULT_RESTART_MAX_DELAY.as_millis() as u64,
            stable_after_ms: muru_config::DEFAULT_RESTART_STABLE_AFTER.as_millis() as u64,
            give_up_after: None,
        }
    }
}

impl RestartSpec {
    /// The table as the supervisor takes it.
    pub fn policy(&self) -> crate::supervisor::RestartPolicy {
        crate::supervisor::RestartPolicy {
            mode: self.policy,
            success_exit_codes: self
                .success_exit_codes
                .iter()
                .map(|code| i32::from(*code))
                .collect(),
            delay: std::time::Duration::from_millis(self.delay_ms),
            max_delay: std::time::Duration::from_millis(self.max_delay_ms),
            stable_after: std::time::Duration::from_millis(self.stable_after_ms),
            give_up_after: self.give_up_after,
            jitter: 0.0,
            foreground: false,
        }
    }

    /// The table as one phrase: `always, 1s to 60s, stable after 60s`.
    pub fn describe(&self) -> String {
        let wait = |ms| muru_config::format_duration(std::time::Duration::from_millis(ms));
        let mut text = format!(
            "{}, {} to {}, stable after {}",
            self.policy.as_str(),
            wait(self.delay_ms),
            wait(self.max_delay_ms),
            wait(self.stable_after_ms)
        );

        if self.success_exit_codes != [0] {
            text.push_str(&format!(", clean exits {:?}", self.success_exit_codes));
        }

        if let Some(count) = self.give_up_after {
            text.push_str(&format!(", gives up after {count}"));
        }

        text
    }
}

impl HttpServerSpec {
    /// The server and its instances as a phrase: `gunicorn, 2 instances`.
    pub fn describe(&self) -> String {
        format!(
            "{}, {} instance{}",
            self.profile.as_str(),
            self.instances,
            if self.instances == 1 { "" } else { "s" }
        )
    }
}

/// One environment variable of a release (section 10.8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvSpec {
    /// The variable's name.
    pub name: String,
    /// Its value as written, when it is not a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The store a secret value comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_store: Option<String>,
    /// The key of the secret in its store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key: Option<String>,
    /// Whether the secret is delivered as a file named by NAME_FILE.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub as_file: bool,
    /// The secret by the name the project gives it (ADR 0123), when the
    /// value is one a binding finds: the release's `secrets` say which
    /// store and key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_name: Option<String>,
    /// The place whose absolute path is the value (issue 1030), as a
    /// reference, `NAME:` or `NAME:SUBDIR`, resolved at each start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    /// The template the value is built from (issue 1031), as written,
    /// resolved at each start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The input of a command whose value is the variable's (issue
    /// 1039), in a command's own table alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    /// The entries of the same variable below this one in the `env`
    /// precedence, lowest first: kept only under a template that refers
    /// to its own variable, which stands for the value they give.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub below: Vec<EnvSpec>,
}

impl EnvSpec {
    /// The variable as a phrase that never shows a secret's value.
    pub fn describe(&self) -> String {
        if let Some(place) = &self.place {
            return format!("{}=place {place}", self.name);
        }

        if let Some(template) = &self.template {
            return format!("{}=template {template}", self.name);
        }

        if let Some(input) = &self.input {
            return format!("{}=input {input}", self.name);
        }

        if let Some(secret) = &self.secret_name {
            return format!(
                "{}=secret {secret}{}",
                self.name,
                if self.as_file { " as file" } else { "" }
            );
        }

        match (&self.secret_store, &self.secret_key) {
            (Some(store), Some(key)) => format!(
                "{}=secret {store}/{key}{}",
                self.name,
                if self.as_file { " as file" } else { "" }
            ),
            _ => format!("{}={}", self.name, self.value.clone().unwrap_or_default()),
        }
    }

    /// The variable an admin message gives, checked: text, a secret by
    /// its store and key, a place by its reference, or a template. A
    /// message carries a release's or an application's variables, which
    /// take no input of a command.
    pub fn from_entry(entry: &muru_proto::admin::v1::EnvEntry) -> Result<Self, String> {
        muru_config::check_env_name(&entry.name)?;

        if !entry.input.is_empty() {
            return Err(muru_config::input_elsewhere(&entry.name));
        }

        if !entry.template.is_empty() {
            if !entry.secret_store.is_empty() || !entry.place.is_empty() {
                return Err(format!(
                    "env {}: a value is a secret, a place or a template, not two of them",
                    entry.name
                ));
            }

            return Self::templated(
                muru_config::templates::Scope::ENV,
                &entry.name,
                &entry.template,
            );
        }

        if entry.secret_store.is_empty() != entry.secret_key.is_empty() {
            return Err(format!(
                "env {}: a secret needs both a store and a key",
                entry.name
            ));
        }

        if !entry.secret.is_empty() {
            if !entry.secret_store.is_empty() || !entry.place.is_empty() {
                return Err(format!(
                    "env {}: a secret is named, or given by its store and key, not both",
                    entry.name
                ));
            }

            muru_config::check_secret_name(&entry.secret)
                .map_err(|error| format!("env {}: {error}", entry.name))?;

            return Ok(Self {
                value: None,
                secret_name: Some(entry.secret.clone()),
                as_file: entry.as_file,
                ..Self::plain(&entry.name, "")
            });
        }

        if !entry.place.is_empty() {
            if !entry.secret_store.is_empty() {
                return Err(format!(
                    "env {}: a value is a secret or a place, not both",
                    entry.name
                ));
            }

            muru_config::check_env_place(&entry.name, &entry.place)?;

            return Ok(Self {
                value: None,
                place: Some(muru_config::places::env_place_reference(&entry.place)),
                ..Self::plain(&entry.name, "")
            });
        }

        Ok(Self {
            name: entry.name.clone(),
            value: entry.secret_store.is_empty().then(|| entry.value.clone()),
            secret_store: (!entry.secret_store.is_empty()).then(|| entry.secret_store.clone()),
            secret_key: (!entry.secret_key.is_empty()).then(|| entry.secret_key.clone()),
            as_file: entry.as_file && !entry.secret_store.is_empty(),
            secret_name: None,
            place: None,
            template: None,
            input: None,
            below: Vec::new(),
        })
    }

    /// A variable built from a template of a table in `scope`, which is
    /// checked.
    pub fn templated(
        scope: muru_config::templates::Scope,
        name: &str,
        template: &str,
    ) -> Result<Self, String> {
        muru_config::check_env_template(scope, name, template)?;

        Ok(Self {
            value: None,
            template: Some(template.to_owned()),
            ..Self::plain(name, "")
        })
    }

    /// This entry laid over `lower`, the entry of the same variable
    /// below it in the `env` precedence. A template that refers to its
    /// own variable keeps what is below, which it stands on; any other
    /// entry replaces it. An entry equal to the one below takes its
    /// place, so a release written out and declared again is the same
    /// release.
    pub fn over(mut self, lower: Option<EnvSpec>) -> Self {
        let Some(mut lower) = lower else {
            return self;
        };

        let refers = self
            .template
            .as_deref()
            .is_some_and(|text| muru_config::templates::refers_to_itself(&self.name, text));

        if !refers {
            return self;
        }

        let mut below = std::mem::take(&mut lower.below);

        if lower != self {
            below.push(lower);
        }

        self.below = below;
        self
    }

    /// What the variable is given, as a template that refers to it sees
    /// it: the entries below, lowest first, then this one.
    pub fn declared(&self) -> Vec<muru_config::templates::Declared> {
        use muru_config::templates::Declared;

        let one = |entry: &EnvSpec| match (&entry.template, &entry.place, &entry.input) {
            (Some(template), ..) => Declared::Template(template.clone()),
            (_, Some(place), _) => Declared::Place(place.clone()),
            (.., Some(input)) => Declared::Own(muru_config::templates::Kind::Input, input.clone()),
            _ if entry.secret_store.is_some() => Declared::Secret,
            _ => Declared::Value(entry.value.clone().unwrap_or_default()),
        };

        self.below.iter().chain([self]).map(one).collect()
    }

    /// What each variable of an environment is given, for the
    /// templates among them to be checked or resolved.
    pub fn declared_env(
        env: &[EnvSpec],
    ) -> BTreeMap<String, Vec<muru_config::templates::Declared>> {
        env.iter()
            .map(|entry| (entry.name.clone(), entry.declared()))
            .collect()
    }

    /// The places the variable names, each as written, `NAME:`, `NAME`
    /// or `NAME:SUBDIR`: a place value's own and a template's, of this
    /// entry and of those below it.
    pub fn places(&self) -> Vec<String> {
        self.below
            .iter()
            .chain([self])
            .flat_map(|entry| {
                let named = entry.template.as_deref().and_then(|text| {
                    muru_config::check_env_template(
                        muru_config::templates::Scope::ANY,
                        &entry.name,
                        text,
                    )
                    .ok()
                    .map(|template| template.places().map(str::to_owned).collect::<Vec<_>>())
                });

                entry.place.iter().cloned().chain(named.unwrap_or_default())
            })
            .collect()
    }

    /// The vars the variable's templates name (issue 1042), of this
    /// entry and of those below it.
    pub fn vars(&self) -> Vec<String> {
        self.below
            .iter()
            .chain([self])
            .filter_map(|entry| entry.template.as_deref())
            .flat_map(muru_config::templates::vars_in)
            .collect()
    }

    /// The variable as an admin message carries it.
    pub fn entry(&self) -> muru_proto::admin::v1::EnvEntry {
        muru_proto::admin::v1::EnvEntry {
            name: self.name.clone(),
            value: self.value.clone().unwrap_or_default(),
            secret_store: self.secret_store.clone().unwrap_or_default(),
            secret_key: self.secret_key.clone().unwrap_or_default(),
            as_file: self.as_file,
            place: self.place.clone().unwrap_or_default(),
            template: self.template.clone().unwrap_or_default(),
            input: self.input.clone().unwrap_or_default(),
            secret: self.secret_name.clone().unwrap_or_default(),
        }
    }

    /// A variable with a value as written.
    pub fn plain(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: Some(value.to_owned()),
            secret_store: None,
            secret_key: None,
            as_file: false,
            secret_name: None,
            place: None,
            template: None,
            input: None,
            below: Vec::new(),
        }
    }

    /// Whether the variable's value is a secret: one from a store, or
    /// one the project names.
    pub fn is_secret(&self) -> bool {
        self.secret_name.is_some() || (self.secret_store.is_some() && self.secret_key.is_some())
    }

    /// Each variable of `env` with the store and key `bound` gives the
    /// secret it names, for the values to be read from the stores.
    pub fn stored_env(env: &[EnvSpec], bound: &BTreeMap<String, BoundSecret>) -> Vec<EnvSpec> {
        env.iter().map(|entry| entry.stored(bound)).collect()
    }

    /// This variable with the store and key `bound` gives the secret it
    /// names, as an operator's file writes it; itself when it names
    /// none, or none that is bound.
    pub fn stored(&self, bound: &BTreeMap<String, BoundSecret>) -> Self {
        match self.secret_name.as_ref().and_then(|name| bound.get(name)) {
            Some(binding) => Self {
                secret_name: None,
                secret_store: Some(binding.store.clone()),
                secret_key: Some(binding.key.clone()),
                ..self.clone()
            },
            None => self.clone(),
        }
    }

    /// The names of the variables of `env` whose values are secrets from
    /// a store, which no template and no command line may refer to,
    /// however each is delivered.
    pub fn secrets(env: &[EnvSpec]) -> std::collections::BTreeSet<String> {
        env.iter()
            .filter(|entry| entry.is_secret())
            .map(|entry| entry.name.clone())
            .collect()
    }

    /// The variable whose value `muructl debug inspect` shows without
    /// `--env` (section 11.7): a plain value's own name, a secret
    /// delivered as a file's NAME_FILE, which holds only its path, and
    /// none for a secret's value.
    pub fn shown_name(&self) -> Option<String> {
        match (self.secret_store.is_some(), self.as_file) {
            (false, _) => Some(self.name.clone()),
            (true, true) => Some(format!("{}_FILE", self.name)),
            (true, false) => None,
        }
    }
}

/// How a worker group is scaled (sections 7.2 and 7.4), resolved with
/// the defaults of appendix C; durations in milliseconds. The default is
/// a fixed count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScalingSpec {
    /// static, spare or target.
    pub mode: ScalingMode,
    /// The fewest workers.
    pub min_workers: u32,
    /// The most workers; the fixed count in static mode.
    pub max_workers: u32,
    /// Spare mode: scale out below this many idle workers.
    pub min_spare: u32,
    /// Spare mode: scale in above this many idle workers.
    pub max_spare: u32,
    /// Target mode: the percentage of slots to keep busy.
    pub slot_utilization_percent: u32,
    /// Scale out while the p95 of the requests' waits, in the edge's
    /// queue or for a worker's event loop, is over this, and do not
    /// scale in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_p95_ms: Option<u64>,
    /// How long a scale-out condition must hold.
    pub scale_out_window_ms: u64,
    /// How long every scale-in condition must hold.
    pub scale_in_window_ms: u64,
    /// No scale-in this long after a scale-out.
    pub hold_after_growth_ms: u64,
    /// At most one worker reaped per this interval.
    pub reap_interval_ms: u64,
    /// A wholly idle group scales in after this.
    pub idle_reap_after_ms: u64,
    /// No worker younger than this is reaped; from the measured time to
    /// ready when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_lifetime_ms: Option<u64>,
    /// The most workers one scale-out adds.
    pub max_step_up: u32,
    /// Reaps allowed per hour per release.
    pub churn_budget: u32,
    /// Decide and report without acting.
    pub advisory: bool,
    /// How long the host stays once every group has scaled to zero, for
    /// the default group's spec; it stays while the release runs when
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_idle_timeout_ms: Option<u64>,
}

impl Default for ScalingSpec {
    fn default() -> Self {
        Self {
            mode: ScalingMode::Static,
            min_workers: 1,
            max_workers: 0,
            min_spare: 1,
            max_spare: 3,
            slot_utilization_percent: 70,
            wait_p95_ms: None,
            scale_out_window_ms: 5_000,
            scale_in_window_ms: 600_000,
            hold_after_growth_ms: 300_000,
            reap_interval_ms: 60_000,
            idle_reap_after_ms: 600_000,
            min_lifetime_ms: None,
            max_step_up: 4,
            churn_budget: 6,
            advisory: false,
            host_idle_timeout_ms: None,
        }
    }
}

impl ScalingSpec {
    /// Whether the count is fixed.
    pub fn is_static(&self) -> bool {
        self.mode == ScalingMode::Static
    }

    /// The policy as one phrase, for reports: `static`, or the mode with
    /// its bounds and what makes it move.
    pub fn describe(&self) -> String {
        let wait = match self.wait_p95_ms {
            Some(ms) => format!(", wait p95 {ms} ms"),
            None => String::new(),
        };

        match self.mode {
            ScalingMode::Static => "static".to_owned(),
            ScalingMode::Spare => format!(
                "spare {}-{} workers, {}-{} idle{wait}{}",
                self.min_workers,
                self.max_workers,
                self.min_spare,
                self.max_spare,
                if self.advisory { ", advisory" } else { "" }
            ),
            ScalingMode::Target => format!(
                "target {}-{} workers, {}% of slots busy{wait}{}",
                self.min_workers,
                self.max_workers,
                self.slot_utilization_percent,
                if self.advisory { ", advisory" } else { "" }
            ),
        }
    }
}

/// The memory policy of a release's workers (section 7.7), in bytes and
/// milliseconds; the defaults are those of appendix C.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPolicy {
    /// What is measured.
    #[serde(default = "default_measure")]
    pub measure: muru_config::Measure,
    /// Over this for `soft_for_ms`, the worker reclaims and then
    /// recycles; off when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_limit: Option<u64>,
    /// How long a worker may stay over the soft limit.
    #[serde(default = "default_soft_for_ms")]
    pub soft_for_ms: u64,
    /// Whether to reclaim before recycling over the soft limit.
    #[serde(default = "default_true")]
    pub reclaim_first: bool,
    /// Over this the worker leaves routing at once and is replaced; off
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_limit: Option<u64>,
    /// How often memory is measured.
    #[serde(default = "default_check_interval_ms")]
    pub check_interval_ms: u64,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            measure: default_measure(),
            soft_limit: None,
            soft_for_ms: default_soft_for_ms(),
            reclaim_first: true,
            hard_limit: None,
            check_interval_ms: default_check_interval_ms(),
        }
    }
}

fn default_measure() -> muru_config::Measure {
    muru_config::Measure::Uss
}

fn default_soft_for_ms() -> u64 {
    120_000
}

fn default_true() -> bool {
    true
}

fn default_check_interval_ms() -> u64 {
    5_000
}

/// The timeouts a host enforces on its workers (section 7.6), in
/// milliseconds; the defaults are those of appendix C.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerTimeouts {
    /// How long a request may run before it is interrupted; off when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_timeout_ms: Option<u64>,
    /// How long a request may run before its worker is replaced; off
    /// when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_timeout_ms: Option<u64>,
    /// How long a replaced worker gets to finish its other requests.
    #[serde(default = "default_hard_drain_grace_ms")]
    pub hard_drain_grace_ms: u64,
    /// How long a worker told to stop gets before it is killed, from
    /// when its WebSockets are closed.
    #[serde(default = "default_shutdown_timeout_ms")]
    pub shutdown_timeout_ms: u64,
    /// How long a worker told to stop keeps its open WebSockets before it
    /// closes them with 1001.
    #[serde(default)]
    pub websocket_drain_grace_ms: u64,
    /// How long a worker has for its shutdown work once its requests have
    /// had the WebSockets' grace and the shutdown timeout.
    #[serde(default = "default_exit_grace_ms")]
    pub exit_grace_ms: u64,
    /// How long an ASGI worker's event loop may go without running
    /// before the worker is replaced.
    #[serde(default = "default_loop_stall_timeout_ms")]
    pub loop_stall_timeout_ms: u64,
    /// How long a worker may go with no thread running Python, or with
    /// no report to its host, before it is replaced.
    #[serde(default = "default_gil_stall_timeout_ms")]
    pub gil_stall_timeout_ms: u64,
    /// How long a start may take: the host loading the application, and
    /// each worker from its fork to its first report to its host.
    #[serde(default = "default_start_timeout_ms")]
    pub start_timeout_ms: u64,
}

impl Default for WorkerTimeouts {
    fn default() -> Self {
        Self {
            soft_timeout_ms: None,
            hard_timeout_ms: None,
            hard_drain_grace_ms: default_hard_drain_grace_ms(),
            shutdown_timeout_ms: default_shutdown_timeout_ms(),
            websocket_drain_grace_ms: 0,
            exit_grace_ms: default_exit_grace_ms(),
            loop_stall_timeout_ms: default_loop_stall_timeout_ms(),
            gil_stall_timeout_ms: default_gil_stall_timeout_ms(),
            start_timeout_ms: default_start_timeout_ms(),
        }
    }
}

impl WorkerTimeouts {
    /// How long a worker told to stop may take before it is killed: the
    /// WebSockets' grace, the shutdown timeout, then the exit grace.
    pub fn stop_budget(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.websocket_drain_grace_ms
                .saturating_add(self.shutdown_timeout_ms)
                .saturating_add(self.exit_grace_ms),
        )
    }
}

impl MemoryPolicy {
    /// The policy a `memory` table makes of this one: each key the
    /// table sets replaces the value here (section 7.1, a group's policy
    /// over the release's).
    pub fn with_table(&self, table: &muru_config::Memory) -> Result<Self, String> {
        let size = |text: Option<&String>, name: &str| -> Result<Option<u64>, String> {
            text.map(|text| {
                muru_config::parse_size(text).map_err(|error| format!("memory.{name}: {error}"))
            })
            .transpose()
        };
        let duration = |text: Option<&String>, name: &str| -> Result<Option<u64>, String> {
            text.map(|text| {
                muru_config::parse_duration(text)
                    .map(|duration| duration.as_millis() as u64)
                    .map_err(|error| format!("memory.{name}: {error}"))
            })
            .transpose()
        };
        let policy = Self {
            measure: table.measure.unwrap_or(self.measure),
            soft_limit: size(table.soft_limit.as_ref(), "soft_limit")?.or(self.soft_limit),
            soft_for_ms: duration(table.soft_for.as_ref(), "soft_for")?.unwrap_or(self.soft_for_ms),
            reclaim_first: table.reclaim_first.unwrap_or(self.reclaim_first),
            hard_limit: size(table.hard_limit.as_ref(), "hard_limit")?.or(self.hard_limit),
            check_interval_ms: duration(table.check_interval.as_ref(), "check_interval")?
                .unwrap_or(self.check_interval_ms),
        };

        if let (Some(soft), Some(hard)) = (policy.soft_limit, policy.hard_limit)
            && hard < soft
        {
            return Err("memory.hard_limit must not be below memory.soft_limit".to_owned());
        }

        if policy.check_interval_ms == 0 {
            return Err("memory.check_interval must be longer than nothing".to_owned());
        }

        Ok(policy)
    }

    /// The policy as a `memory` table, every key spelled out.
    pub fn table(&self) -> muru_config::Memory {
        let duration = |ms: u64| muru_config::format_duration(std::time::Duration::from_millis(ms));

        muru_config::Memory {
            measure: Some(self.measure),
            soft_limit: self.soft_limit.map(muru_config::format_size),
            soft_for: Some(duration(self.soft_for_ms)),
            reclaim_first: Some(self.reclaim_first),
            hard_limit: self.hard_limit.map(muru_config::format_size),
            check_interval: Some(duration(self.check_interval_ms)),
        }
    }

    /// The limits of a managed server's instances as a `memory` table,
    /// the three keys that apply to them spelled out; none when neither
    /// limit is set (issue 1014).
    pub fn instance_table(&self) -> Option<muru_config::Memory> {
        if self.soft_limit.is_none() && self.hard_limit.is_none() {
            return None;
        }

        Some(muru_config::Memory {
            soft_limit: self.soft_limit.map(muru_config::format_size),
            soft_for: Some(muru_config::format_duration(
                std::time::Duration::from_millis(self.soft_for_ms),
            )),
            hard_limit: self.hard_limit.map(muru_config::format_size),
            ..muru_config::Memory::default()
        })
    }

    /// The limits as the instances of a managed server hold them.
    pub fn instance_limits(&self) -> crate::instance_memory::Limits {
        crate::instance_memory::Limits {
            soft_limit: self.soft_limit,
            soft_for: std::time::Duration::from_millis(self.soft_for_ms),
            hard_limit: self.hard_limit,
        }
    }
}

fn default_hard_drain_grace_ms() -> u64 {
    10_000
}

fn default_shutdown_timeout_ms() -> u64 {
    5_000
}

fn default_exit_grace_ms() -> u64 {
    2_000
}

fn default_loop_stall_timeout_ms() -> u64 {
    10_000
}

fn default_gil_stall_timeout_ms() -> u64 {
    30_000
}

fn default_start_timeout_ms() -> u64 {
    120_000
}

/// Section 9.3: where a rollout is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RolloutState {
    /// Shifting traffic step by step.
    Running,
    /// Held where it is by hand; resume continues.
    Paused,
    /// The next step waits for approval (resume).
    AwaitingApproval,
    /// The candidate serves everything; the rollout is over.
    Promoted,
    /// The candidate was taken out of traffic; the rollout is over.
    RolledBack,
}

impl RolloutState {
    /// The name as the API and the CLI show it.
    pub fn as_str(self) -> &'static str {
        match self {
            RolloutState::Running => "running",
            RolloutState::Paused => "paused",
            RolloutState::AwaitingApproval => "awaiting_approval",
            RolloutState::Promoted => "promoted",
            RolloutState::RolledBack => "rolled_back",
        }
    }

    /// Whether the rollout still shapes traffic.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            RolloutState::Running | RolloutState::Paused | RolloutState::AwaitingApproval
        )
    }
}

/// One step of a rollout: the candidate's share and how long it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RolloutStep {
    /// Percent of the application's requests.
    pub percent: u32,
    /// How long the step lasts before the gates decide.
    pub hold_ms: u64,
}

/// Section 9.3: what the candidate must not exceed over a step, judged
/// against the baseline over the same window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RolloutGates {
    /// The 5xx ratio.
    pub max_error_rate: f64,
    /// The 95th percentile of total request time, when set.
    pub max_p95_ms: Option<u64>,
    /// The 99th percentile of total request time, when set.
    #[serde(default)]
    pub max_p99_ms: Option<u64>,
    /// Worker crashes and timeout kills, which need no request count to
    /// judge.
    #[serde(default)]
    pub max_worker_faults: u64,
    /// The 95th percentile of the wait for a worker thread, when set.
    #[serde(default)]
    pub max_queue_wait_p95_ms: Option<u64>,
    /// URLs requested through the edge from each release in turn, by
    /// preview; one failing on the candidate alone rolls back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probes: Vec<String>,
    /// Requests the candidate must have served before the gates judge.
    pub min_requests: u64,
}

/// A rollout record (section 9.3): a candidate release taking a growing
/// share of its application's traffic from the baseline, step by step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rollout {
    /// The application.
    pub app: String,
    /// The id, unique within the application.
    pub id: String,
    /// The release gaining traffic.
    pub candidate: String,
    /// The release that served when the rollout began.
    pub baseline: String,
    /// The steps, in order; the last one passing promotes the candidate.
    pub steps: Vec<RolloutStep>,
    /// The gates.
    pub gates: RolloutGates,
    /// Whether each step after the first waits for approval.
    pub approve_each_step: bool,
    /// Where it is.
    pub state: RolloutState,
    /// The current step's index.
    pub step: usize,
    /// When the current step began, Unix milliseconds.
    pub step_started_unix_ms: u64,
    /// What it is doing, or why it ended.
    pub message: String,
    /// When it was created, Unix milliseconds.
    pub created_unix_ms: u64,
    /// When it last changed, Unix milliseconds.
    pub updated_unix_ms: u64,
    /// Section 9.16: the total of workers the two releases share, and
    /// where the sharing stands; none when each runs at its own size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<SharedCapacity>,
}

/// Section 9.16 (issue 321): a rollout whose baseline and candidate
/// share one total of workers, each sized by its share of the traffic.
/// It is kept with the rollout, so a daemon that restarts carries on
/// from the counts it finds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedCapacity {
    /// The total, by worker group: the baseline's worker count when the
    /// rollout began.
    #[serde(default)]
    pub totals: BTreeMap<String, u32>,
    /// The count the rollout has pinned each group of the baseline to.
    #[serde(default)]
    pub baseline: BTreeMap<String, u32>,
    /// The count the rollout has pinned each group of the candidate to.
    #[serde(default)]
    pub candidate: BTreeMap<String, u32>,
    /// Whether the current step's workers are still being put in place,
    /// its traffic not yet moved: the step before's share is in force.
    #[serde(default)]
    pub sizing: bool,
    /// Whether every step has passed and the candidate is being grown
    /// to the total ahead of its promotion, the last step's share still
    /// in force.
    #[serde(default)]
    pub finishing: bool,
}

impl Rollout {
    /// The candidate's share in force: the current step's while running
    /// or paused, the step before while the next awaits approval or its
    /// workers are being put in place (section 9.16), all of it once
    /// promoted and none once rolled back.
    pub fn percent(&self) -> u32 {
        let before = || {
            self.step
                .checked_sub(1)
                .and_then(|index| self.steps.get(index))
                .map_or(0, |step| step.percent)
        };

        match self.state {
            RolloutState::Promoted => 100,
            RolloutState::RolledBack => 0,
            RolloutState::AwaitingApproval => before(),
            RolloutState::Running | RolloutState::Paused
                if self.shared.as_ref().is_some_and(|shared| shared.sizing) =>
            {
                before()
            }
            RolloutState::Running | RolloutState::Paused => {
                self.steps.get(self.step).map_or(0, |step| step.percent)
            }
        }
    }
}

/// A release record: its spec, where it is in section 9.1, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The application.
    pub app: String,
    /// The release id, unique within the application.
    pub id: String,
    /// The spec.
    pub spec: ReleaseSpec,
    /// Where it is.
    pub state: ReleaseState,
    /// Why it failed, or what it is doing.
    pub message: String,
    /// When it was created, Unix milliseconds.
    pub created_unix_ms: u64,
    /// For optimistic concurrency.
    pub resource_version: u64,
    /// Its number among every release this store has held, from 1, never
    /// given twice: it names the directories of the release's host
    /// (section 13.8), so no socket path carries an application's name
    /// or a release's ID.
    pub number: u64,
}

/// An application: a name and which of its releases serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// The name.
    pub name: String,
    /// The release traffic goes to, if any.
    pub current: Option<String>,
    /// The release a rollback restores, if any.
    pub previous: Option<String>,
    /// How the serving release was last set, when applied files or a
    /// rollback set it; none when a deploy, a rollout or another command
    /// did (ADR 0082).
    pub serving_origin: Option<ServingOrigin>,
    /// When it was created, Unix milliseconds.
    pub created_unix_ms: u64,
    /// For optimistic concurrency.
    pub resource_version: u64,
    /// The user its hosts and workers run as, when the daemon is root
    /// (section 10.9).
    pub user: Option<String>,
    /// The group, else the user's primary group.
    pub group: Option<String>,
    /// The file creation mask, in octal.
    pub umask: Option<String>,
    /// Which applications' scale-ups the node's budget admits first, the
    /// highest first (section 7.4).
    pub priority: i32,
    /// The application's own access log choice (section 11.2).
    pub access_log: AccessLogSpec,
    /// Where its data directory is, when not `STATE/data/APP` (issue
    /// 849).
    pub data_dir: Option<String>,
    /// Where its media part is, a relative one in the data directory.
    pub media_dir: Option<String>,
    /// Where its uploads part is, a relative one in the data directory.
    pub uploads_dir: Option<String>,
    /// Where its named places are on this node (issue 1030), by name,
    /// for every release: each an absolute path or a place reference.
    pub places: BTreeMap<String, muru_config::places::Binding>,
    /// The values of its named values on this node (issue 1042), by
    /// name, for every release: each as written, a template.
    pub vars: BTreeMap<String, String>,
    /// The release settings every release deployed from now takes
    /// (issue 899).
    pub settings: crate::app_settings::AppSettings,
}

/// How an application's serving release came to serve, which an apply
/// reads before it moves traffic (ADR 0082): an apply does not undo a
/// rollback on its own, and says when it moves traffic away from a
/// release a command made serving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServingOrigin {
    /// What set it.
    pub how: ServingSetBy,
    /// When, Unix milliseconds.
    pub at_unix_ms: u64,
}

/// What set an application's serving release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServingSetBy {
    /// Applied files.
    Apply,
    /// `muructl rollback`, away from the release named.
    Rollback {
        /// The release that served before, which the rollback took out
        /// of traffic.
        from: String,
    },
}

impl ServingOrigin {
    /// The origin as the store keeps it.
    pub fn encode(&self) -> String {
        match &self.how {
            ServingSetBy::Apply => format!("apply {}", self.at_unix_ms),
            ServingSetBy::Rollback { from } => format!("rollback {} {from}", self.at_unix_ms),
        }
    }

    /// The origin the store kept, none for one this version does not
    /// know.
    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, ' ');
        let how = parts.next()?;
        let at_unix_ms = parts.next()?.parse().ok()?;

        let how = match (how, parts.next()) {
            ("apply", None) => ServingSetBy::Apply,
            ("rollback", Some(from)) => ServingSetBy::Rollback {
                from: from.to_owned(),
            },
            _ => return None,
        };

        Some(Self { how, at_unix_ms })
    }
}

impl App {
    /// The identity as one phrase, or none.
    pub fn describe_identity(&self) -> Option<String> {
        let user = self.user.as_ref()?;
        let mut text = user.clone();

        if let Some(group) = &self.group {
            text.push(':');
            text.push_str(group);
        }

        if let Some(umask) = &self.umask {
            text.push_str(&format!(" umask {umask}"));
        }

        Some(text)
    }
}

/// An application's own access log choice (section 11.2), laid over its
/// virtual host's and the `[logs]` table's: its first list takes the
/// place of theirs, and what its second matches is left out besides what
/// theirs do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessLogSpec {
    /// The request filters, one of which a request has to match to be
    /// written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_log: Option<muru_config::FilterNames>,
    /// The request filters whose requests are not written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_log_exclude: Vec<String>,
}

impl AccessLogSpec {
    /// The keys of an `[app.NAME]` table.
    pub fn from_table(app: &muru_config::App) -> Self {
        Self {
            access_log: app.access_log.clone(),
            access_log_exclude: app.access_log_exclude.clone(),
        }
    }

    /// Whether the application has no choice of its own.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The keys of a `[host.NAME]` table.
    pub fn from_host(host: &muru_config::Host) -> Self {
        Self {
            access_log: host.access_log.clone(),
            access_log_exclude: host.access_log_exclude.clone(),
        }
    }

    /// The choice as the edge lays it over the levels beneath: the keys
    /// given, and none for the rest.
    fn choice(&self, reach: Reach, path_of: PathOf) -> muru_edge::access::Choice {
        let include = self
            .access_log
            .as_ref()
            .map(muru_config::FilterNames::list)
            .unwrap_or_default();

        muru_edge::access::Choice {
            include: muru_edge::access::listed(include, reach, path_of),
            exclude: muru_edge::access::listed(&self.access_log_exclude, reach, path_of),
            ..muru_edge::access::Choice::default()
        }
    }

    /// The choice as an application's: it may name a filter of any
    /// level, and compares the path the application sees.
    pub fn of_app(&self) -> muru_edge::access::Choice {
        self.choice(Reach::Every, PathOf::Application)
    }

    /// The choice as a virtual host's: it may name the node's filters,
    /// and compares the path the client sent.
    pub fn of_host(&self) -> muru_edge::access::Choice {
        self.choice(Reach::Operator, PathOf::Client)
    }

    /// The choice as one phrase.
    pub fn describe(&self) -> String {
        if self.is_empty() {
            return "the access log as the [logs] table says".to_owned();
        }

        let mut parts = vec![format!(
            "access log {}",
            self.access_log.as_ref().map_or_else(
                || "as the [logs] table says".to_owned(),
                |names| names.list().join(", ")
            )
        )];

        if !self.access_log_exclude.is_empty() {
            parts.push(format!(
                "leaving out {}",
                self.access_log_exclude.join(", ")
            ));
        }

        parts.join(", ")
    }
}

/// Whether a string is an octal file creation mask such as 027.
pub fn valid_umask(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4 && text.chars().all(|c| ('0'..='7').contains(&c))
}

/// One state change (section 11.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// The node-wide sequence number.
    pub sequence: u64,
    /// When, Unix milliseconds.
    pub time_unix_ms: u64,
    /// For example release.ready.
    pub kind: String,
    /// What it is about: app, or app@release.
    pub subject: String,
    /// info, notice, warning or error.
    pub level: &'static str,
    /// The sentence.
    pub message: String,
    /// What the sentence says, as fields, for a type that has any.
    pub data: Option<muru_proto::admin::v1::EventData>,
}

/// An overlay's state (section 9.10): active, with what made it so, or
/// held inactive after a person ended it, its preconditions failed or it
/// was promoted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayState {
    /// The overlay.
    pub name: String,
    /// Whether it is applied.
    pub active: bool,
    /// `schedule` or `manual` while active; `ended`, `skipped` or
    /// `promoted` while held.
    pub source: String,
    /// When it became active or was held, Unix milliseconds.
    pub since_unix_ms: u64,
    /// When it ends, while active, or may activate again, while held;
    /// never without one.
    pub until_unix_ms: Option<u64>,
}

// The name rules live with the configuration they check, so muructl run
// applies the same ones as the daemon.

pub use muru_config::{valid_env_name, valid_name};

/// Now, as Unix milliseconds.
pub fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_through_their_names() {
        for state in ReleaseState::ALL {
            assert_eq!(state.as_str().parse::<ReleaseState>(), Ok(state));
        }

        assert!("running".parse::<ReleaseState>().is_err());
    }

    #[test]
    fn the_stop_budget_is_the_requests_time_and_the_exit_grace() {
        let timeouts = WorkerTimeouts {
            websocket_drain_grace_ms: 250,
            shutdown_timeout_ms: 1_000,
            exit_grace_ms: 3_000,
            ..WorkerTimeouts::default()
        };
        assert_eq!(
            timeouts.stop_budget(),
            std::time::Duration::from_millis(4_250)
        );
        assert_eq!(
            WorkerTimeouts::default().stop_budget(),
            std::time::Duration::from_secs(7)
        );
    }
}
