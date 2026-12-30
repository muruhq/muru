//! An application's own release settings (issue 899, ADR 0076, section
//! 3.3's layer 4): the environment, secrets by reference, worker counts,
//! recycling, the host's timeouts and the memory policy that every release
//! deployed after they are set takes, over the source's `[tool.muru]` and
//! under the release's own flags or table. They are kept with the
//! application, set by `muructl app set` (the SetAppSettings call) or by
//! `[app.NAME]` keys in an applied document, and recorded in each release
//! as the layer `the application`.
//!
//! Tables (groups, mounts, static entries, logging, scaling, error pages)
//! stay with the source and the release, and so do the settings that say
//! what the code is: the entrypoint, the interface and the interpreter.

use std::collections::BTreeMap;
use std::time::Duration;

use muru_common::filters::Level;
use muru_proto::admin::v1 as pb;
use serde::{Deserialize, Serialize};

use crate::model::EnvSpec;

/// The layer a release records for a setting its application gave.
pub const LAYER: &str = "the application";

/// What the settings are, every one optional; the environment by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    /// The variables, by name, secrets by reference.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvSpec>,
    /// Worker processes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<u32>,
    /// Application threads per worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
    /// Threads for synchronous code called from ASGI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_threads: Option<u32>,
    /// The event loop of its ASGI and gRPC applications (section 6.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_loop: Option<muru_config::EventLoop>,
    /// Requests an ASGI worker's loop takes at once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
    /// The GIL switch interval, in microseconds (section 6.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_interval_us: Option<u64>,
    /// Requests a worker serves before it is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_requests: Option<u64>,
    /// How long a worker lives before it is replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_ms: Option<u64>,
    /// Workers a group may run over its count while workers are swapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_surge: Option<u32>,
    /// Workers a group may run under its count while workers are swapped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_unavailable: Option<u32>,
    /// The host's timeouts, by the key of a `timeouts` table.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub timeouts_ms: BTreeMap<String, u64>,
    /// What memory is measured as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_measure: Option<muru_config::Measure>,
    /// The soft memory limit, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_soft_limit: Option<u64>,
    /// How long a worker may be over the soft limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_soft_for_ms: Option<u64>,
    /// Whether a worker over the soft limit reclaims first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_reclaim_first: Option<bool>,
    /// The hard memory limit, in bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_hard_limit: Option<u64>,
    /// How often memory is measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_check_interval_ms: Option<u64>,
    /// What the node changes of the services the releases declare
    /// (section 9.17, issue 1011), by the service's name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, muru_config::ServiceOverride>,
    /// The operator's caps on what the application may ask for a
    /// request (section 4.6, ADR 0110), by the key of a `limits` table:
    /// `max_body_size` in bytes and the four timeouts in milliseconds;
    /// and how many of its requests may wait for a worker.
    /// Unlike the rest these are no release's settings: they bound the
    /// releases that serve, from the next snapshot.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub limits: BTreeMap<String, u64>,
    /// How many of the application's releases are kept beside the
    /// serving and rollback ones (issue 1157), which the daemon prunes
    /// to after a release takes the traffic. No release's setting
    /// either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_releases: Option<u32>,
    /// The application's client classes on this node (section 4.14, ADR
    /// 0123), tried before its project's own for a request the node's
    /// rules left `default`. No release's setting: they apply to the
    /// releases that serve, from the next snapshot. A list file's path
    /// is absolute.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_classes: Vec<muru_config::ClientClass>,
    /// The application's request filters on this node (section 11.2),
    /// each over its project's of the same name. No release's setting
    /// either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_filters: Vec<muru_config::RequestFilter>,
    /// Where the secrets the application's project names are kept on
    /// this node (ADR 0123), by the secret's name: a store and a key,
    /// which every release made after takes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, muru_config::SecretRef>,
}

/// The keys of an application's `limits`, in the order they are shown.
pub const LIMITS: [&str; 7] = [
    "max_body_size",
    "queue_timeout",
    "request_deadline",
    "body_idle_timeout",
    "response_idle_timeout",
    "websocket_max_message_size",
    MAX_QUEUED,
];

/// The key of `limits` that is no cap on a request: how many of the
/// application's may wait for a worker (section 4.18).
const MAX_QUEUED: &str = "max_queued_requests";

/// The host timeouts an application sets, by their key in a `timeouts`
/// table, in the order they are shown.
pub const TIMEOUTS: [&str; 9] = [
    "soft_timeout",
    "hard_timeout",
    "hard_drain_grace",
    "shutdown_timeout",
    "websocket_drain_grace",
    "exit_grace",
    "loop_stall_timeout",
    "gil_stall_timeout",
    "start_timeout",
];

/// The keys `unset` takes besides `timeouts.KEY` and `env.NAME`.
const SCALARS: [&str; 17] = [
    "processes",
    "threads",
    "sync_threads",
    "loop",
    "concurrency",
    "switch_interval",
    "max_requests",
    "max_lifetime",
    "max_surge",
    "max_unavailable",
    "keep_releases",
    "memory.measure",
    "memory.soft_limit",
    "memory.soft_for",
    "memory.reclaim_first",
    "memory.hard_limit",
    "memory.check_interval",
];

/// A duration in milliseconds as a table writes it.
fn duration(ms: u64) -> String {
    muru_config::format_duration(Duration::from_millis(ms))
}

/// A duration a table gives, in milliseconds.
fn parse_ms(text: &str, key: &str) -> Result<u64, String> {
    muru_config::parse_duration(text)
        .map(|duration| duration.as_millis() as u64)
        .map_err(|error| format!("{key}: {error}"))
}

/// A size a table gives, in bytes.
fn parse_bytes(text: &str, key: &str) -> Result<u64, String> {
    muru_config::parse_size(text).map_err(|error| format!("{key}: {error}"))
}

impl AppSettings {
    /// Whether nothing is set.
    pub fn is_empty(&self) -> bool {
        *self == AppSettings::default()
    }

    /// The settings an admin message gives, checked.
    pub fn from_message(message: &pb::AppSettings) -> Result<AppSettings, String> {
        let mut env = BTreeMap::new();

        for entry in &message.env {
            env.insert(entry.name.clone(), EnvSpec::from_entry(entry)?);
        }

        let timeouts_ms = TIMEOUTS
            .iter()
            .zip([
                message.soft_timeout_ms,
                message.hard_timeout_ms,
                message.hard_drain_grace_ms,
                message.shutdown_timeout_ms,
                message.websocket_drain_grace_ms,
                message.exit_grace_ms,
                message.loop_stall_timeout_ms,
                message.gil_stall_timeout_ms,
                message.start_timeout_ms,
            ])
            .filter_map(|(key, ms)| Some(((*key).to_owned(), ms?)))
            .collect();

        let memory_measure = match message.memory_measure.as_str() {
            "" => None,
            text => Some(
                text.parse()
                    .map_err(|error: muru_config::ParseError| format!("memory.measure: {error}"))?,
            ),
        };

        let event_loop = match message.r#loop.as_str() {
            "" => None,
            text => Some(
                text.parse()
                    .map_err(|error: muru_config::ParseError| format!("loop: {error}"))?,
            ),
        };

        let settings = AppSettings {
            env: env.into_values().collect(),
            processes: message.processes,
            threads: message.threads,
            sync_threads: message.sync_threads,
            event_loop,
            concurrency: message.concurrency,
            switch_interval_us: message.switch_interval_us,
            max_requests: message.max_requests,
            max_lifetime_ms: message.max_lifetime_ms,
            max_surge: message.max_surge,
            max_unavailable: message.max_unavailable,
            keep_releases: message.keep_releases,
            timeouts_ms,
            memory_measure,
            memory_soft_limit: message.memory_soft_limit,
            memory_soft_for_ms: message.memory_soft_for_ms,
            memory_reclaim_first: message.memory_reclaim_first,
            memory_hard_limit: message.memory_hard_limit,
            memory_check_interval_ms: message.memory_check_interval_ms,
            services: message
                .services
                .iter()
                .map(|(name, text)| {
                    serde_json::from_str::<muru_config::ServiceOverride>(text)
                        .map(|settings| (name.clone(), settings))
                        .map_err(|error| format!("service.{name}: {error}"))
                })
                .collect::<Result<_, _>>()?,
            limits: message.limits.clone().into_iter().collect(),
            client_classes: message
                .client_classes
                .iter()
                .map(|text| {
                    serde_json::from_str::<muru_config::ClientClass>(text)
                        .map_err(|error| format!("client_class: {error}"))
                })
                .collect::<Result<_, _>>()?,
            request_filters: message
                .request_filters
                .iter()
                .map(|text| {
                    serde_json::from_str::<muru_config::RequestFilter>(text)
                        .map_err(|error| format!("request_filter: {error}"))
                })
                .collect::<Result<_, _>>()?,
            secrets: message
                .secrets
                .iter()
                .map(|(name, secret)| {
                    (
                        name.clone(),
                        muru_config::SecretRef {
                            store: secret.store.clone(),
                            key: secret.key.clone(),
                        },
                    )
                })
                .collect(),
        };

        settings.check()?;
        Ok(settings)
    }

    /// The caps as the edge is given them (section 4.6).
    pub fn cap(&self) -> crate::model::ServedLimits {
        let limit = |key: &str| self.limits.get(key).copied();

        crate::model::ServedLimits {
            max_body_size: limit("max_body_size"),
            queue_timeout_ms: limit("queue_timeout"),
            request_deadline_ms: limit("request_deadline"),
            body_idle_timeout_ms: limit("body_idle_timeout"),
            response_idle_timeout_ms: limit("response_idle_timeout"),
            websocket_max_message_size: limit("websocket_max_message_size"),
        }
    }

    /// How many of the application's requests may wait for a worker; 0
    /// for no limit.
    pub fn max_queued_requests(&self) -> u64 {
        self.limits.get(MAX_QUEUED).copied().unwrap_or(0)
    }

    /// A limit as a table writes it: a size, a count, or a duration.
    fn limit_text(key: &str, value: u64) -> String {
        if key == MAX_QUEUED {
            return value.to_string();
        }

        if key == "max_body_size" || key == "websocket_max_message_size" {
            muru_config::format_size(value)
        } else {
            duration(value)
        }
    }

    /// The settings as an admin message.
    pub fn to_message(&self) -> pb::AppSettings {
        let timeout = |key: &str| self.timeouts_ms.get(key).copied();

        pb::AppSettings {
            env: self.env.iter().map(EnvSpec::entry).collect(),
            processes: self.processes,
            threads: self.threads,
            sync_threads: self.sync_threads,
            r#loop: self
                .event_loop
                .map(|value| value.as_str().to_owned())
                .unwrap_or_default(),
            concurrency: self.concurrency,
            switch_interval_us: self.switch_interval_us,
            max_requests: self.max_requests,
            max_lifetime_ms: self.max_lifetime_ms,
            max_surge: self.max_surge,
            max_unavailable: self.max_unavailable,
            keep_releases: self.keep_releases,
            soft_timeout_ms: timeout("soft_timeout"),
            hard_timeout_ms: timeout("hard_timeout"),
            hard_drain_grace_ms: timeout("hard_drain_grace"),
            shutdown_timeout_ms: timeout("shutdown_timeout"),
            websocket_drain_grace_ms: timeout("websocket_drain_grace"),
            exit_grace_ms: timeout("exit_grace"),
            loop_stall_timeout_ms: timeout("loop_stall_timeout"),
            gil_stall_timeout_ms: timeout("gil_stall_timeout"),
            start_timeout_ms: timeout("start_timeout"),
            memory_measure: self
                .memory_measure
                .map(|measure| measure.as_str().to_owned())
                .unwrap_or_default(),
            memory_soft_limit: self.memory_soft_limit,
            memory_soft_for_ms: self.memory_soft_for_ms,
            memory_reclaim_first: self.memory_reclaim_first,
            memory_hard_limit: self.memory_hard_limit,
            memory_check_interval_ms: self.memory_check_interval_ms,
            services: self
                .services
                .iter()
                .map(|(name, settings)| {
                    (
                        name.clone(),
                        serde_json::to_string(settings).unwrap_or_default(),
                    )
                })
                .collect(),
            limits: self.limits.clone().into_iter().collect(),
            secrets: self
                .secrets
                .iter()
                .map(|(name, secret)| {
                    (
                        name.clone(),
                        pb::SecretRef {
                            store: secret.store.clone(),
                            key: secret.key.clone(),
                        },
                    )
                })
                .collect(),
            client_classes: self
                .client_classes
                .iter()
                .map(|class| serde_json::to_string(class).unwrap_or_default())
                .collect(),
            request_filters: self
                .request_filters
                .iter()
                .map(|filter| serde_json::to_string(filter).unwrap_or_default())
                .collect(),
            notice: String::new(),
            warnings: Vec::new(),
        }
    }

    /// The settings an `[app.NAME]` table gives, checked.
    pub fn from_table(table: &muru_config::App) -> Result<AppSettings, String> {
        // Section 4.14: the application's own classes, with their lists
        // read, so that one that cannot be read refuses the table.

        muru_config::check_client_classes(&table.client_class)?;
        crate::clients::ClientPolicies::scoped(
            table
                .client_class
                .iter()
                .map(|class| (class.clone(), std::path::PathBuf::from("/")))
                .collect(),
        )?;

        muru_config::read_request_filters(&table.request_filter, Level::Application)?;
        let mut env = Vec::new();

        for (name, value) in &table.env {
            env.push(crate::config::env_spec_from_table(
                muru_config::templates::Scope::ENV,
                name,
                value,
            )?);
        }

        let count = |value: Option<usize>, key: &str| -> Result<Option<u32>, String> {
            value
                .map(|value| {
                    u32::try_from(value).map_err(|_| format!("{key}: {value} is too many"))
                })
                .transpose()
        };

        let timeouts = table.timeouts.clone().unwrap_or_default();
        let mut timeouts_ms = BTreeMap::new();

        for (key, text) in TIMEOUTS.iter().zip([
            &timeouts.soft_timeout,
            &timeouts.hard_timeout,
            &timeouts.hard_drain_grace,
            &timeouts.shutdown_timeout,
            &timeouts.websocket_drain_grace,
            &timeouts.exit_grace,
            &timeouts.loop_stall_timeout,
            &timeouts.gil_stall_timeout,
            &timeouts.start_timeout,
        ]) {
            if let Some(text) = text {
                timeouts_ms.insert(
                    (*key).to_owned(),
                    parse_ms(text, &format!("timeouts.{key}"))?,
                );
            }
        }

        let memory = table.memory.clone().unwrap_or_default();
        let optional_ms = |text: &Option<String>, key: &str| {
            text.as_deref().map(|text| parse_ms(text, key)).transpose()
        };
        let optional_bytes = |text: &Option<String>, key: &str| {
            text.as_deref()
                .map(|text| parse_bytes(text, key))
                .transpose()
        };

        let settings = AppSettings {
            env,
            processes: count(table.processes, "processes")?,
            threads: count(table.threads, "threads")?,
            sync_threads: count(table.sync_threads, "sync_threads")?,
            event_loop: table.event_loop,
            concurrency: count(table.concurrency, "concurrency")?,
            switch_interval_us: table
                .switch_interval
                .as_deref()
                .map(muru_config::parse_switch_interval)
                .transpose()
                .map_err(|error| format!("switch_interval: {error}"))?,
            max_requests: table.max_requests,
            max_lifetime_ms: optional_ms(&table.max_lifetime, "max_lifetime")?,
            max_surge: table.max_surge,
            max_unavailable: table.max_unavailable,
            keep_releases: table.keep_releases,
            timeouts_ms,
            memory_measure: memory.measure,
            memory_soft_limit: optional_bytes(&memory.soft_limit, "memory.soft_limit")?,
            memory_soft_for_ms: optional_ms(&memory.soft_for, "memory.soft_for")?,
            memory_reclaim_first: memory.reclaim_first,
            memory_hard_limit: optional_bytes(&memory.hard_limit, "memory.hard_limit")?,
            memory_check_interval_ms: optional_ms(&memory.check_interval, "memory.check_interval")?,
            services: table.service.clone(),
            client_classes: table.client_class.clone(),
            request_filters: table.request_filter.clone(),
            secrets: table.secrets.clone(),
            limits: {
                let own = table.limits.as_ref().map(muru_config::AppLimits::caps);
                let caps = muru_config::check_request_caps(own.as_ref())?;
                let ms = |value: Option<Duration>| value.map(|value| value.as_millis() as u64);

                LIMITS
                    .iter()
                    .zip([
                        caps.max_body_size,
                        ms(caps.queue_timeout),
                        ms(caps.request_deadline),
                        ms(caps.body_idle_timeout),
                        ms(caps.response_idle_timeout),
                        caps.websocket_max_message_size,
                        table
                            .limits
                            .as_ref()
                            .and_then(|limits| limits.max_queued_requests),
                    ])
                    .filter_map(|(key, value)| Some(((*key).to_owned(), value?)))
                    .collect()
            },
        };

        settings.check()?;
        Ok(settings)
    }

    /// Write the settings into an `[app.NAME]` table, as an export does.
    pub fn write_table(&self, table: &mut muru_config::App) {
        let timeout = |key: &str| self.timeouts_ms.get(key).copied().map(duration);

        table.env = crate::config::env_table_from(&self.env);
        table.processes = self.processes.map(|value| value as usize);
        table.threads = self.threads.map(|value| value as usize);
        table.sync_threads = self.sync_threads.map(|value| value as usize);
        table.event_loop = self.event_loop;
        table.concurrency = self.concurrency.map(|value| value as usize);
        table.switch_interval = self
            .switch_interval_us
            .map(muru_config::format_switch_interval);
        table.max_requests = self.max_requests;
        table.max_lifetime = self.max_lifetime_ms.map(duration);
        table.max_surge = self.max_surge;
        table.max_unavailable = self.max_unavailable;
        table.keep_releases = self.keep_releases;
        table.timeouts = (!self.timeouts_ms.is_empty()).then(|| muru_config::HostTimeouts {
            soft_timeout: timeout("soft_timeout"),
            hard_timeout: timeout("hard_timeout"),
            hard_drain_grace: timeout("hard_drain_grace"),
            shutdown_timeout: timeout("shutdown_timeout"),
            websocket_drain_grace: timeout("websocket_drain_grace"),
            exit_grace: timeout("exit_grace"),
            loop_stall_timeout: timeout("loop_stall_timeout"),
            gil_stall_timeout: timeout("gil_stall_timeout"),
            start_timeout: timeout("start_timeout"),
        });

        let memory = muru_config::Memory {
            measure: self.memory_measure,
            soft_limit: self.memory_soft_limit.map(muru_config::format_size),
            soft_for: self.memory_soft_for_ms.map(duration),
            reclaim_first: self.memory_reclaim_first,
            hard_limit: self.memory_hard_limit.map(muru_config::format_size),
            check_interval: self.memory_check_interval_ms.map(duration),
        };
        table.memory = (memory != muru_config::Memory::default()).then_some(memory);
        table.service = self.services.clone();
        table.client_class = self.client_classes.clone();
        table.request_filter = self.request_filters.clone();
        table.secrets = self.secrets.clone();

        let limit = |key: &str| {
            self.limits
                .get(key)
                .map(|value| Self::limit_text(key, *value))
        };

        table.limits = (!self.limits.is_empty()).then(|| muru_config::AppLimits {
            max_body_size: limit("max_body_size"),
            queue_timeout: limit("queue_timeout"),
            request_deadline: limit("request_deadline"),
            body_idle_timeout: limit("body_idle_timeout"),
            response_idle_timeout: limit("response_idle_timeout"),
            websocket_max_message_size: limit("websocket_max_message_size"),
            max_queued_requests: self.limits.get(MAX_QUEUED).copied(),
        });
    }

    /// What can be refused before a release is deployed with them.
    fn check(&self) -> Result<(), String> {
        let zero = [
            ("processes", self.processes.map(u64::from)),
            ("threads", self.threads.map(u64::from)),
            ("sync_threads", self.sync_threads.map(u64::from)),
            ("concurrency", self.concurrency.map(u64::from)),
            ("switch_interval", self.switch_interval_us),
            ("max_requests", self.max_requests),
            ("max_lifetime", self.max_lifetime_ms),
            ("memory.check_interval", self.memory_check_interval_ms),
        ];

        // Section 8.7.1: the templates among the variables, as far as
        // this table alone says: none refers to a secret of the table,
        // and none is in a cycle. Each is checked again with the release
        // it joins.

        muru_config::templates::check(
            muru_config::templates::Scope::ENV,
            &EnvSpec::declared_env(&self.env),
        )?;

        // Section 7.8: with both set here, they must leave a way to swap
        // a worker; one set alone is checked with the release it joins.

        if let (Some(max_surge), Some(max_unavailable)) = (self.max_surge, self.max_unavailable) {
            muru_config::check_swap(max_surge, max_unavailable)?;
        }

        if let Some((key, _)) = zero.iter().find(|(_, value)| *value == Some(0)) {
            return Err(format!("{key} must be more than 0"));
        }

        for (key, value) in &self.limits {
            if !LIMITS.contains(&key.as_str()) {
                return Err(format!(
                    "limits.{key} is not a limit: the limits are {}",
                    LIMITS.join(", ")
                ));
            }

            if *value == 0 && key != MAX_QUEUED {
                return Err(format!("limits.{key} must be more than 0"));
            }
        }

        if let (Some(soft), Some(hard)) = (self.memory_soft_limit, self.memory_hard_limit)
            && hard < soft
        {
            return Err("memory.hard_limit must not be below memory.soft_limit".to_owned());
        }

        // Issue 1244: a binding names a secret as a project does, with
        // a store and a key, and a class is one a table could write, its
        // lists by an absolute path since no file's directory is theirs.

        for (name, secret) in &self.secrets {
            muru_config::check_secret_name(name).map_err(|error| format!("secrets: {error}"))?;

            if secret.store.is_empty() || secret.key.is_empty() {
                return Err(format!("secrets.{name} needs a store and a key"));
            }
        }

        muru_config::read_request_filters(&self.request_filters, Level::Application)?;
        muru_config::check_client_classes(&self.client_classes)?;

        for class in &self.client_classes {
            let relative = [&class.user_agent_list, &class.address_list, &class.ja4_list]
                .into_iter()
                .flatten()
                .find(|list| !std::path::Path::new(list).is_absolute());

            if let Some(list) = relative {
                return Err(format!(
                    "client_class {}: the list {list} must be an absolute path",
                    class.name
                ));
            }
        }

        for (name, settings) in &self.services {
            if !muru_config::valid_name(name) {
                return Err(format!("service.{name}: {name:?} is not a service's name"));
            }

            settings
                .check()
                .map_err(|error| format!("service.{name}: {error}"))?;
        }

        Ok(())
    }

    /// These settings with `over`'s laid on them: a setting `over` gives
    /// replaces this one's, a variable by its name.
    pub fn with(&self, over: &AppSettings) -> AppSettings {
        let mut env: BTreeMap<String, EnvSpec> = self
            .env
            .iter()
            .map(|entry| (entry.name.clone(), entry.clone()))
            .collect();

        for entry in &over.env {
            env.insert(entry.name.clone(), entry.clone());
        }

        let mut timeouts_ms = self.timeouts_ms.clone();
        timeouts_ms.extend(over.timeouts_ms.clone());
        let mut limits = self.limits.clone();
        limits.extend(over.limits.clone());

        AppSettings {
            env: env.into_values().collect(),
            processes: over.processes.or(self.processes),
            threads: over.threads.or(self.threads),
            sync_threads: over.sync_threads.or(self.sync_threads),
            event_loop: over.event_loop.or(self.event_loop),
            concurrency: over.concurrency.or(self.concurrency),
            switch_interval_us: over.switch_interval_us.or(self.switch_interval_us),
            max_requests: over.max_requests.or(self.max_requests),
            max_lifetime_ms: over.max_lifetime_ms.or(self.max_lifetime_ms),
            max_surge: over.max_surge.or(self.max_surge),
            max_unavailable: over.max_unavailable.or(self.max_unavailable),
            keep_releases: over.keep_releases.or(self.keep_releases),
            timeouts_ms,
            memory_measure: over.memory_measure.or(self.memory_measure),
            memory_soft_limit: over.memory_soft_limit.or(self.memory_soft_limit),
            memory_soft_for_ms: over.memory_soft_for_ms.or(self.memory_soft_for_ms),
            memory_reclaim_first: over.memory_reclaim_first.or(self.memory_reclaim_first),
            memory_hard_limit: over.memory_hard_limit.or(self.memory_hard_limit),
            memory_check_interval_ms: over
                .memory_check_interval_ms
                .or(self.memory_check_interval_ms),
            services: {
                let mut services = self.services.clone();

                for (name, settings) in &over.services {
                    let merged = services
                        .get(name)
                        .map_or_else(|| settings.clone(), |under| under.with(settings));
                    services.insert(name.clone(), merged);
                }

                services
            },
            limits,
            client_classes: if over.client_classes.is_empty() {
                self.client_classes.clone()
            } else {
                over.client_classes.clone()
            },
            request_filters: if over.request_filters.is_empty() {
                self.request_filters.clone()
            } else {
                over.request_filters.clone()
            },
            secrets: {
                let mut secrets = self.secrets.clone();
                secrets.extend(over.secrets.clone());
                secrets
            },
        }
    }

    /// Remove a setting by its key: a scalar's (`processes`,
    /// `memory.soft_limit`), `timeouts.KEY`, `env.NAME`, or `env` for
    /// every variable. A key that names no setting is refused; one that
    /// names a setting not set is no change.
    pub fn unset(&mut self, key: &str) -> Result<(), String> {
        if key == "env" {
            self.env.clear();
            return Ok(());
        }

        if let Some(name) = key.strip_prefix("env.") {
            muru_config::check_env_name(name)?;
            self.env.retain(|entry| entry.name != name);
            return Ok(());
        }

        // Issue 1011: `service.SVC` removes all a service has set, and
        // `service.SVC.KEY` one key of it, a variable as `env.NAME`.

        if let Some(rest) = key.strip_prefix("service.") {
            let (name, inner) = rest.split_once('.').unwrap_or((rest, ""));

            let Some(settings) = self.services.get_mut(name) else {
                return Ok(());
            };

            match inner {
                "" => {
                    self.services.remove(name);
                    return Ok(());
                }
                "autostart" => settings.autostart = None,
                "instances" => settings.instances = None,
                "restart" => settings.restart = None,
                "stop_timeout" => settings.stop_timeout = None,
                "on_idle" => settings.on_idle = None,
                "env" => settings.env.clear(),
                other => match other.strip_prefix("env.") {
                    Some(variable) => {
                        settings.env.remove(variable);
                    }
                    None => {
                        return Err(format!(
                            "{key} is not an application setting: a service's are {}",
                            muru_config::SERVICE_OVERRIDE_KEYS.join(", ")
                        ));
                    }
                },
            }

            if settings.is_empty() {
                self.services.remove(name);
            }

            return Ok(());
        }

        if key == "limits" {
            self.limits.clear();
            return Ok(());
        }

        // Issue 1244: a secret's binding and a client class by name, or
        // every one of either.

        if key == "secrets" {
            self.secrets.clear();
            return Ok(());
        }

        if let Some(name) = key.strip_prefix("secrets.") {
            muru_config::check_secret_name(name)?;
            self.secrets.remove(name);
            return Ok(());
        }

        if key == "client_class" {
            self.client_classes.clear();
            return Ok(());
        }

        if let Some(name) = key.strip_prefix("client_class.") {
            self.client_classes.retain(|class| class.name != name);
            return Ok(());
        }

        if key == "request_filter" {
            self.request_filters.clear();
            return Ok(());
        }

        if let Some(name) = key.strip_prefix("request_filter.") {
            self.request_filters.retain(|filter| filter.name != name);
            return Ok(());
        }

        if let Some(name) = key.strip_prefix("limits.") {
            if !LIMITS.contains(&name) {
                return Err(format!(
                    "{key} is not an application setting: the limits are {}",
                    LIMITS.join(", ")
                ));
            }

            self.limits.remove(name);
            return Ok(());
        }

        if let Some(name) = key.strip_prefix("timeouts.") {
            if !TIMEOUTS.contains(&name) {
                return Err(format!(
                    "{key} is not an application setting: the timeouts are {}",
                    TIMEOUTS.join(", ")
                ));
            }

            self.timeouts_ms.remove(name);
            return Ok(());
        }

        match key {
            "processes" => self.processes = None,
            "threads" => self.threads = None,
            "sync_threads" => self.sync_threads = None,
            "loop" => self.event_loop = None,
            "concurrency" => self.concurrency = None,
            "switch_interval" => self.switch_interval_us = None,
            "max_requests" => self.max_requests = None,
            "max_lifetime" => self.max_lifetime_ms = None,
            "max_surge" => self.max_surge = None,
            "max_unavailable" => self.max_unavailable = None,
            "keep_releases" => self.keep_releases = None,
            "memory.measure" => self.memory_measure = None,
            "memory.soft_limit" => self.memory_soft_limit = None,
            "memory.soft_for" => self.memory_soft_for_ms = None,
            "memory.reclaim_first" => self.memory_reclaim_first = None,
            "memory.hard_limit" => self.memory_hard_limit = None,
            "memory.check_interval" => self.memory_check_interval_ms = None,
            other => {
                return Err(format!(
                    "{other} is not an application setting: {}, timeouts.KEY, limits.KEY, \
                     limits, env.NAME, env, secrets.NAME, secrets, client_class.NAME, \
                     client_class, request_filter.NAME, request_filter, service.NAME or \
                     service.NAME.KEY",
                    SCALARS.join(", ")
                ));
            }
        }

        Ok(())
    }

    /// Each setting as `key = value`, by the key a release records its
    /// layer under, a secret by its reference. In a stable order: the
    /// scalars, the timeouts, the memory policy, then the variables.
    pub fn lines(&self) -> Vec<(String, String)> {
        let mut lines: Vec<(String, String)> = [
            ("processes", self.processes.map(|value| value.to_string())),
            ("threads", self.threads.map(|value| value.to_string())),
            (
                "sync_threads",
                self.sync_threads.map(|value| value.to_string()),
            ),
            ("loop", self.event_loop.map(|value| value.to_string())),
            (
                "concurrency",
                self.concurrency.map(|value| value.to_string()),
            ),
            (
                "switch_interval",
                self.switch_interval_us
                    .map(muru_config::format_switch_interval),
            ),
            (
                "max_requests",
                self.max_requests.map(|value| value.to_string()),
            ),
            ("max_lifetime", self.max_lifetime_ms.map(duration)),
            ("max_surge", self.max_surge.map(|value| value.to_string())),
            (
                "max_unavailable",
                self.max_unavailable.map(|value| value.to_string()),
            ),
            (
                "keep_releases",
                self.keep_releases.map(|value| value.to_string()),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), value?)))
        .collect();

        for key in TIMEOUTS {
            if let Some(ms) = self.timeouts_ms.get(key) {
                lines.push((format!("timeouts.{key}"), duration(*ms)));
            }
        }

        for (key, value) in [
            (
                "memory.measure",
                self.memory_measure
                    .map(|measure| measure.as_str().to_owned()),
            ),
            (
                "memory.soft_limit",
                self.memory_soft_limit.map(muru_config::format_size),
            ),
            ("memory.soft_for", self.memory_soft_for_ms.map(duration)),
            (
                "memory.reclaim_first",
                self.memory_reclaim_first.map(|value| value.to_string()),
            ),
            (
                "memory.hard_limit",
                self.memory_hard_limit.map(muru_config::format_size),
            ),
            (
                "memory.check_interval",
                self.memory_check_interval_ms.map(duration),
            ),
        ] {
            if let Some(value) = value {
                lines.push((key.to_owned(), value));
            }
        }

        for key in LIMITS {
            if let Some(value) = self.limits.get(key) {
                lines.push((format!("limits.{key}"), Self::limit_text(key, *value)));
            }
        }

        for entry in &self.env {
            let value = match (&entry.secret_store, &entry.secret_key) {
                (Some(store), Some(key)) if entry.as_file => {
                    format!("secret {store}:{key} as a file")
                }
                (Some(store), Some(key)) => format!("secret {store}:{key}"),
                _ => entry.value.clone().unwrap_or_default(),
            };

            lines.push((crate::config::env_layer(&entry.name), value));
        }

        for (name, secret) in &self.secrets {
            lines.push((
                format!("secrets.{name}"),
                format!("{}:{}", secret.store, secret.key),
            ));
        }

        for class in &self.client_classes {
            lines.push((
                format!("client_class.{}", class.name),
                crate::config::describe_class(class),
            ));
        }

        for filter in &self.request_filters {
            lines.push((
                format!("request_filter.{}", filter.name),
                muru_config::read_request_filter(filter, Level::Application)
                    .map(|filter| filter.describe())
                    .unwrap_or_default(),
            ));
        }

        // Issue 1011: what is changed of each service, by its key.

        for (name, settings) in &self.services {
            let key = |inner: &str| format!("service.{name}.{inner}");

            if let Some(autostart) = settings.autostart {
                lines.push((key("autostart"), autostart.to_string()));
            }

            if let Some(instances) = settings.instances {
                lines.push((key("instances"), instances.to_string()));
            }

            if let Some(restart) = &settings.restart {
                lines.push((
                    key("restart"),
                    serde_json::to_string(restart).unwrap_or_default(),
                ));
            }

            if let Some(stop_timeout) = &settings.stop_timeout {
                lines.push((key("stop_timeout"), stop_timeout.clone()));
            }

            if let Some(on_idle) = settings.on_idle {
                lines.push((key("on_idle"), on_idle.as_str().to_owned()));
            }

            for (variable, value) in &settings.env {
                lines.push((
                    key(&format!("env.{variable}")),
                    match value {
                        muru_config::EnvValue::Plain(value) => value.clone(),
                        muru_config::EnvValue::Secret(secret) => match &secret.secret {
                            muru_config::SecretSource::Named(secret) => format!("secret {secret}"),
                            muru_config::SecretSource::Stored(stored) => {
                                format!("secret {}:{}", stored.store, stored.key)
                            }
                        },
                        muru_config::EnvValue::Place(value) => {
                            format!("place {}", value.place)
                        }
                        muru_config::EnvValue::Template(value) => {
                            format!("template {}", value.template)
                        }
                        muru_config::EnvValue::Input(value) => {
                            format!("input {}", value.input)
                        }
                    },
                ));
            }
        }

        lines
    }

    /// Lay these settings under a deploy request: each the request does
    /// not give itself is given, a variable by its name. Answers with the
    /// keys given, as a release records their layers. A managed HTTP
    /// release takes only the environment, since it has no workers.
    pub fn under(&self, request: &mut pb::DeployRequest) -> Vec<String> {
        let mut given = Vec::new();

        for entry in &self.env {
            // A variable the request gives is the request's. Where that
            // is a template that refers to its own variable (issue
            // 1031), this entry goes in ahead of it, as the value it
            // stands on, unless the two are the same entry.

            if let Some(at) = request.env.iter().position(|own| own.name == entry.name) {
                let own = &request.env[at];

                if muru_config::templates::refers_to_itself(&own.name, &own.template)
                    && *own != entry.entry()
                {
                    request.env.insert(at, entry.entry());
                }

                continue;
            }

            request.env.push(entry.entry());
            given.push(crate::config::env_layer(&entry.name));
        }

        if request.kind == "http" {
            return given;
        }

        // Section 7.8: the swap settings, which are counts.

        let mut fill_count = |slot: &mut Option<u32>, value: Option<u32>, key: &str| {
            if slot.is_none()
                && let Some(value) = value
            {
                *slot = Some(value);
                given.push(key.to_owned());
            }
        };

        fill_count(&mut request.max_surge, self.max_surge, "max_surge");
        fill_count(
            &mut request.max_unavailable,
            self.max_unavailable,
            "max_unavailable",
        );

        let mut fill = |slot: &mut Option<u64>, value: Option<u64>, key: &str| {
            if slot.is_none()
                && let Some(value) = value
            {
                *slot = Some(value);
                given.push(key.to_owned());
            }
        };

        let timeout = |key: &str| self.timeouts_ms.get(key).copied();

        fill(
            &mut request.switch_interval_us,
            self.switch_interval_us,
            "switch_interval",
        );
        fill(&mut request.max_requests, self.max_requests, "max_requests");
        fill(
            &mut request.max_lifetime_ms,
            self.max_lifetime_ms,
            "max_lifetime",
        );
        fill(
            &mut request.soft_timeout_ms,
            timeout("soft_timeout"),
            "timeouts.soft_timeout",
        );
        fill(
            &mut request.hard_timeout_ms,
            timeout("hard_timeout"),
            "timeouts.hard_timeout",
        );
        fill(
            &mut request.hard_drain_grace_ms,
            timeout("hard_drain_grace"),
            "timeouts.hard_drain_grace",
        );
        fill(
            &mut request.shutdown_timeout_ms,
            timeout("shutdown_timeout"),
            "timeouts.shutdown_timeout",
        );
        fill(
            &mut request.websocket_drain_grace_ms,
            timeout("websocket_drain_grace"),
            "timeouts.websocket_drain_grace",
        );
        fill(
            &mut request.exit_grace_ms,
            timeout("exit_grace"),
            "timeouts.exit_grace",
        );
        fill(
            &mut request.loop_stall_timeout_ms,
            timeout("loop_stall_timeout"),
            "timeouts.loop_stall_timeout",
        );
        fill(
            &mut request.gil_stall_timeout_ms,
            timeout("gil_stall_timeout"),
            "timeouts.gil_stall_timeout",
        );
        fill(
            &mut request.start_timeout_ms,
            timeout("start_timeout"),
            "timeouts.start_timeout",
        );
        fill(
            &mut request.memory_soft_limit,
            self.memory_soft_limit,
            "memory.soft_limit",
        );
        fill(
            &mut request.memory_soft_for_ms,
            self.memory_soft_for_ms,
            "memory.soft_for",
        );
        fill(
            &mut request.memory_hard_limit,
            self.memory_hard_limit,
            "memory.hard_limit",
        );
        fill(
            &mut request.memory_check_interval_ms,
            self.memory_check_interval_ms,
            "memory.check_interval",
        );

        for (slot, value, key) in [
            (&mut request.processes, self.processes, "processes"),
            (&mut request.threads, self.threads, "threads"),
            (&mut request.sync_threads, self.sync_threads, "sync_threads"),
            (&mut request.concurrency, self.concurrency, "concurrency"),
        ] {
            if slot.is_none()
                && let Some(value) = value
            {
                *slot = Some(value);
                given.push(key.to_owned());
            }
        }

        if request.memory_reclaim_first.is_none()
            && let Some(value) = self.memory_reclaim_first
        {
            request.memory_reclaim_first = Some(value);
            given.push("memory.reclaim_first".to_owned());
        }

        if request.r#loop.is_empty()
            && let Some(event_loop) = self.event_loop
        {
            request.r#loop = event_loop.as_str().to_owned();
            given.push("loop".to_owned());
        }

        if request.memory_measure.is_empty()
            && let Some(measure) = self.memory_measure
        {
            request.memory_measure = measure.as_str().to_owned();
            given.push("memory.measure".to_owned());
        }

        given
    }
}

/// Resolve a deploy request with the application's settings under it, and
/// record the keys they gave as the layer `the application`.
pub fn resolve(
    request: &pb::DeployRequest,
    settings: &AppSettings,
    tables: &crate::config::Tables<'_>,
    provisioning: &crate::provision::Provisioning,
) -> Result<crate::model::ReleaseSpec, String> {
    resolve_as(request, settings, tables, provisioning, LAYER)
}

/// [`resolve`] with the layer the settings are recorded as: the file a
/// deploy read them from (issue 1200), where it read one.
pub fn resolve_as(
    request: &pb::DeployRequest,
    settings: &AppSettings,
    tables: &crate::config::Tables<'_>,
    provisioning: &crate::provision::Provisioning,
    layer: &str,
) -> Result<crate::model::ReleaseSpec, String> {
    let mut request = request.clone();
    let given = settings.under(&mut request);
    let mut spec = crate::config::resolve_spec(&request, tables, provisioning)?;

    for key in given {
        spec.layers.0.insert(key, layer.to_owned());
    }

    // Issue 1011: what the node changes of the release's services is laid
    // over the tables the release declares; a service the release does
    // not declare has nothing to change. The result is checked as the
    // project's own table was.

    for (name, settings) in &settings.services {
        let Some(table) = spec.services.get_mut(name) else {
            continue;
        };

        for key in settings.apply(table) {
            spec.layers
                .0
                .insert(format!("services.{name}.{key}"), layer.to_owned());
        }

        muru_config::check_project_service(table)
            .map_err(|error| format!("service.{name}: {error}"))?;
    }

    bind_secrets(
        &mut spec,
        &request.app,
        settings,
        provisioning.secret_default().as_ref(),
        layer,
    )?;

    Ok(spec)
}

/// The secrets a release names (ADR 0123), each with the variables it
/// is the value of: in its own `env`, its commands' and its services'.
pub fn named_secrets(spec: &crate::model::ReleaseSpec) -> BTreeMap<String, Vec<String>> {
    let mut names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut note = |secret: &str, variable: &str| {
        let variables = names.entry(secret.to_owned()).or_default();

        if !variables.iter().any(|known| known == variable) {
            variables.push(variable.to_owned());
        }
    };

    for entry in spec
        .env
        .iter()
        .chain(spec.commands.iter().flat_map(|command| &command.env))
    {
        if let Some(secret) = &entry.secret_name {
            note(secret, &entry.name);
        }
    }

    for service in spec.services.values() {
        for (variable, value) in &service.env {
            if let muru_config::EnvValue::Secret(muru_config::SecretValue {
                secret: muru_config::SecretSource::Named(secret),
                ..
            }) = value
            {
                note(secret, variable);
            }
        }
    }

    names
}

/// Where the application's settings or the daemon's default keep the
/// secret `secret`: the application's `secrets`, named as `table`, then
/// the key the default's template makes for this application and
/// secret. None when neither binds it.
fn stored_binding(
    app: &str,
    secret: &str,
    settings: &AppSettings,
    default: Option<&muru_config::SecretDefault>,
    table: &str,
) -> Result<Option<crate::model::BoundSecret>, String> {
    if let Some(stored) = settings.secrets.get(secret) {
        return Ok(Some(crate::model::BoundSecret {
            store: stored.store.clone(),
            key: stored.key.clone(),
            from: table.to_owned(),
        }));
    }

    default
        .map(|default| {
            Ok(crate::model::BoundSecret {
                store: default.store.clone(),
                key: default.key_for(app, secret)?,
                from: "the daemon's [secrets.default]".to_owned(),
            })
        })
        .transpose()
}

/// Where the secret `secret` of `app` is kept, as a deploy that gives
/// no binding of its own finds it (issue 1228): a variable of the
/// application's settings with the secret's name and a store and key,
/// the application's `secrets`, then the daemon's default. What the
/// Admin API writes when it is given an application and a secret's
/// name, and what a listing says reaches a key.
pub fn binding_of(
    app: &str,
    secret: &str,
    settings: &AppSettings,
    default: Option<&muru_config::SecretDefault>,
) -> Result<Option<crate::model::BoundSecret>, String> {
    let table = format!("[app.{app}.secrets]");

    let variable =
        settings
            .env
            .iter()
            .find_map(|entry| match (&entry.secret_store, &entry.secret_key) {
                (Some(store), Some(key)) if entry.name == secret => {
                    Some(crate::model::BoundSecret {
                        store: store.clone(),
                        key: key.clone(),
                        from: table.clone(),
                    })
                }
                _ => None,
            });

    match variable {
        Some(bound) => Ok(Some(bound)),
        None => stored_binding(app, secret, settings, default, &table),
    }
}

/// The secrets a release names whose key has no value (issue 1228), as
/// a deploy refuses them: each with its variables, the store and the
/// key, and no value. A file store's key is a file, an env store's a
/// variable of the daemon's environment; an exec store's command is
/// not run until the release starts, so its keys are not checked.
pub fn unset_secrets(
    spec: &crate::model::ReleaseSpec,
    stores: &[crate::secrets::Store],
) -> Vec<String> {
    let mut unset = Vec::new();

    for (secret, variables) in named_secrets(spec) {
        let Some(bound) = spec.secrets.get(&secret) else {
            continue;
        };

        let named = format!("secret {secret} ({})", variables.join(", "));
        let (store, key) = (&bound.store, &bound.key);

        let Some(found) = stores.iter().find(|candidate| &candidate.name == store) else {
            unset.push(format!(
                "{named} has no value: {} binds it to the store {store}, and the daemon's file \
                 declares no store of that name",
                bound.from
            ));
            continue;
        };

        if found.has_value(key) != Some(false) {
            continue;
        }

        unset.push(match found.kind {
            crate::secrets::Kind::File(_) => format!(
                "{named} has no value: the key {key} of the store {store} is not set; set it \
                 with muructl secret set {store} {key}"
            ),
            _ => format!(
                "{named} has no value: the store {store} reads the daemon's environment, which \
                 has no variable {key}"
            ),
        });
    }

    unset
}

/// Bind each secret a release names to a store and key (ADR 0123, issue
/// 1185), the first of: a variable of the secret's own name given as a
/// store and key, which is how `--secret NAME=STORE:KEY` of a deploy or
/// of `muructl app set` arrives; the application's `secrets`; and the
/// daemon's default. One that none binds refuses the release, saying
/// how to bind it. `layer` names the application's table.
fn bind_secrets(
    spec: &mut crate::model::ReleaseSpec,
    app: &str,
    settings: &AppSettings,
    default: Option<&muru_config::SecretDefault>,
    layer: &str,
) -> Result<(), String> {
    let named = named_secrets(spec);

    let table = if layer == LAYER {
        format!("[app.{app}.secrets]")
    } else {
        format!("[app.{app}.secrets] in {layer}")
    };

    for (secret, variables) in &named {
        let given = spec
            .env
            .iter()
            .position(|entry| &entry.name == secret && entry.secret_name.is_none());

        let flag = given.and_then(|index| {
            let entry = &spec.env[index];
            let from = spec
                .layers
                .0
                .get(&crate::config::env_layer(secret))
                .map_or_else(
                    || "--secret".to_owned(),
                    |layer| layer.replace("--env", "--secret"),
                );

            match (&entry.secret_store, &entry.secret_key) {
                (Some(store), Some(key)) => Some(crate::model::BoundSecret {
                    store: store.clone(),
                    key: key.clone(),
                    from,
                }),
                _ => None,
            }
        });

        let bound = match flag {
            Some(bound) => Some(bound),
            None => stored_binding(app, secret, settings, default, &table)?,
        };

        let Some(bound) = bound else {
            return Err(format!(
                "secret {secret} ({}) is not bound: bind it in [app.{app}.secrets] of \
                 muru.deploy.toml or an applied file, with muructl deploy --secret \
                 {secret}=STORE:KEY or muructl app set {app} --secret {secret}=STORE:KEY, or \
                 set [secrets.default] in the daemon's file",
                variables.join(", ")
            ));
        };

        // The variable that carried the binding was no variable of the
        // application's.

        if let Some(index) = given
            && spec.env[index].is_secret()
        {
            spec.env.remove(index);
            spec.layers.0.remove(&crate::config::env_layer(secret));
        }

        spec.secrets.insert(secret.clone(), bound);
    }

    Ok(())
}

/// The lines that say where each secret a release names is kept (ADR
/// 0123): the secret, its variables, the store and key and what bound
/// it. Never a value.
pub fn secret_lines(spec: &crate::model::ReleaseSpec) -> Vec<String> {
    named_secrets(spec)
        .into_iter()
        .filter_map(|(secret, variables)| {
            spec.secrets.get(&secret).map(|bound| {
                format!(
                    "secret {secret} ({}): {}:{} ({})",
                    variables.join(", "),
                    bound.store,
                    bound.key,
                    bound.from
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, pb};

    #[test]
    fn a_services_settings_are_set_shown_merged_and_removed_by_key() {
        let message = |services: &[(&str, &str)]| pb::AppSettings {
            services: services
                .iter()
                .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
                .collect(),
            ..pb::AppSettings::default()
        };
        let first = AppSettings::from_message(&message(&[
            ("worker", r#"{"instances": 8, "env": {"QUEUE": "bulk"}}"#),
            ("beat", r#"{"autostart": false}"#),
        ]))
        .unwrap();
        assert_eq!(
            first.lines(),
            [
                ("service.beat.autostart".to_owned(), "false".to_owned()),
                ("service.worker.instances".to_owned(), "8".to_owned()),
                ("service.worker.env.QUEUE".to_owned(), "bulk".to_owned()),
            ]
        );

        // They go to a message and back, and to a table and back.

        assert_eq!(
            AppSettings::from_message(&first.to_message()).unwrap(),
            first
        );
        let mut table = muru_config::App::default();
        first.write_table(&mut table);
        assert_eq!(table.service["worker"].instances, Some(8));
        assert_eq!(AppSettings::from_table(&table).unwrap(), first);

        // A later setting replaces one key of a service and keeps the rest.

        let over = AppSettings::from_message(&message(&[("worker", r#"{"stop_timeout": "2m"}"#)]))
            .unwrap();
        let mut merged = first.with(&over);
        assert_eq!(merged.services["worker"].instances, Some(8));
        assert_eq!(
            merged.services["worker"].stop_timeout.as_deref(),
            Some("2m")
        );

        // One key is removed, then a variable, then a whole service.

        merged.unset("service.worker.instances").unwrap();
        merged.unset("service.worker.env.QUEUE").unwrap();
        assert_eq!(
            merged.lines(),
            [
                ("service.beat.autostart".to_owned(), "false".to_owned()),
                ("service.worker.stop_timeout".to_owned(), "2m".to_owned()),
            ]
        );
        merged.unset("service.beat").unwrap();
        merged.unset("service.worker.stop_timeout").unwrap();
        assert!(merged.is_empty());
        assert!(merged.clone().unset("service.worker.command").is_ok());
        let mut again = first.clone();
        assert!(
            again
                .unset("service.worker.command")
                .unwrap_err()
                .starts_with("service.worker.command is not an application setting")
        );

        // What cannot be taken is refused when it is set.

        assert!(
            AppSettings::from_message(&message(&[("worker", r#"{"instances": 0}"#)]))
                .unwrap_err()
                .starts_with("service.worker: instances must be at least 1")
        );
        assert!(
            AppSettings::from_message(&message(&[("worker", r#"{"command": ["x"]}"#)]))
                .unwrap_err()
                .starts_with("service.worker: ")
        );
    }

    fn settings() -> AppSettings {
        AppSettings::from_message(&pb::AppSettings {
            env: vec![
                pb::EnvEntry {
                    name: "DATABASE_URL".to_owned(),
                    value: "postgres://db/shop".to_owned(),
                    ..Default::default()
                },
                pb::EnvEntry {
                    name: "API_KEY".to_owned(),
                    secret_store: "vault".to_owned(),
                    secret_key: "shop/api".to_owned(),
                    ..Default::default()
                },
            ],
            processes: Some(4),
            hard_timeout_ms: Some(60_000),
            memory_soft_limit: Some(800 * 1024 * 1024),
            ..Default::default()
        })
        .expect("valid settings")
    }

    #[test]
    fn a_request_keeps_what_it_gives_and_takes_the_rest() {
        let mut request = pb::DeployRequest {
            processes: Some(2),
            env: vec![pb::EnvEntry {
                name: "DATABASE_URL".to_owned(),
                value: "postgres://db/trial".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let given = settings().under(&mut request);

        assert_eq!(request.processes, Some(2));
        assert_eq!(request.hard_timeout_ms, Some(60_000));
        assert_eq!(request.env.len(), 2);
        assert_eq!(request.env[0].value, "postgres://db/trial");
        assert_eq!(request.env[1].secret_key, "shop/api");
        assert_eq!(
            given,
            ["env.API_KEY", "timeouts.hard_timeout", "memory.soft_limit"]
        );

        // Issue 1031: under a template of the request that refers to
        // its own variable, the application's entry goes in ahead of it,
        // unless it is the same entry.

        let template = |text: &str| pb::EnvEntry {
            name: "DATABASE_URL".to_owned(),
            template: text.to_owned(),
            ..Default::default()
        };
        let mut request = pb::DeployRequest {
            env: vec![template("${env:DATABASE_URL}?sslmode=require")],
            ..Default::default()
        };
        assert_eq!(settings().under(&mut request)[0], "env.API_KEY");
        assert_eq!(request.env.len(), 3);
        assert_eq!(request.env[0].value, "postgres://db/shop");
        assert!(!request.env[1].template.is_empty());

        let mut same = pb::DeployRequest {
            env: vec![template("${env:DATABASE_URL}?x")],
            ..Default::default()
        };
        let mut equal = settings();
        equal.env.retain(|entry| entry.name != "DATABASE_URL");
        equal.env.push(
            crate::model::EnvSpec::templated(
                muru_config::templates::Scope::ENV,
                "DATABASE_URL",
                "${env:DATABASE_URL}?x",
            )
            .unwrap(),
        );
        equal.under(&mut same);
        assert_eq!(same.env.len(), 2);

        // A managed server takes the environment alone.

        let mut http = pb::DeployRequest {
            kind: "http".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            settings().under(&mut http),
            ["env.API_KEY", "env.DATABASE_URL"]
        );
        assert_eq!(http.processes, None);
    }

    #[test]
    fn settings_round_trip_through_the_table_and_the_message() {
        let settings = settings();
        let mut table = muru_config::App::default();
        settings.write_table(&mut table);

        assert_eq!(table.processes, Some(4));
        assert_eq!(
            table
                .timeouts
                .as_ref()
                .and_then(|t| t.hard_timeout.as_deref()),
            Some("60s")
        );
        assert_eq!(AppSettings::from_table(&table).unwrap(), settings);
        assert_eq!(
            AppSettings::from_message(&settings.to_message()).unwrap(),
            settings
        );
    }

    #[test]
    fn a_message_carries_the_secret_bindings_and_the_client_classes() {
        // Issue 1244: both cross the Admin API as they are stored, and
        // are removed by name or all at once.

        let message = pb::AppSettings {
            secrets: [(
                "db_password".to_owned(),
                pb::SecretRef {
                    store: "local".to_owned(),
                    key: "shop.db_password".to_owned(),
                },
            )]
            .into(),
            client_classes: vec![
                r#"{"name": "office", "addresses": ["10.0.0.0/8"]}"#.to_owned(),
                r#"{"name": "crawler", "user_agent": ["bot"]}"#.to_owned(),
            ],
            ..Default::default()
        };

        let mut settings = AppSettings::from_message(&message).unwrap();
        let keys = |settings: &AppSettings| -> Vec<String> {
            settings.lines().into_iter().map(|(key, _)| key).collect()
        };

        assert_eq!(
            settings.lines()[0],
            (
                "secrets.db_password".to_owned(),
                "local:shop.db_password".to_owned()
            )
        );
        assert_eq!(
            keys(&settings),
            [
                "secrets.db_password",
                "client_class.office",
                "client_class.crawler"
            ]
        );

        let back = settings.to_message();
        assert_eq!(back.secrets, message.secrets);
        assert_eq!(AppSettings::from_message(&back).unwrap(), settings);

        settings.unset("client_class.office").unwrap();
        assert_eq!(
            keys(&settings),
            ["secrets.db_password", "client_class.crawler"]
        );
        settings.unset("secrets.db_password").unwrap();
        settings.unset("client_class").unwrap();
        assert!(settings.is_empty());

        // Issue 1422: so do its request filters, whose table says them
        // again as they were written.

        let message = pb::AppSettings {
            request_filters: vec![
                r#"{"name": "probes", "paths": ["/healthz"], "exact": true}"#.to_owned(),
                r#"{"name": "bots", "status": "4xx", "none_of": "probes"}"#.to_owned(),
            ],
            ..Default::default()
        };
        let mut settings = AppSettings::from_message(&message).unwrap();
        assert_eq!(
            settings.lines(),
            [
                (
                    "request_filter.probes".to_owned(),
                    "paths = ['/healthz'], exact = true".to_owned()
                ),
                (
                    "request_filter.bots".to_owned(),
                    "status = '4xx', none_of = 'probes'".to_owned()
                ),
            ]
        );
        assert_eq!(
            AppSettings::from_message(&settings.to_message()).unwrap(),
            settings
        );

        let mut table = muru_config::App::default();
        settings.write_table(&mut table);
        assert_eq!(AppSettings::from_table(&table).unwrap(), settings);
        assert_eq!(AppSettings::default().with(&settings), settings);
        assert_eq!(settings.with(&AppSettings::default()), settings);

        settings.unset("request_filter.probes").unwrap();
        assert_eq!(keys(&settings), ["request_filter.bots"]);
        settings.unset("request_filter").unwrap();
        assert!(settings.is_empty());

        // What a table would refuse is refused here.

        let refused = |message: pb::AppSettings| AppSettings::from_message(&message).unwrap_err();
        let filter = |text: &str| pb::AppSettings {
            request_filters: vec![text.to_owned()],
            ..Default::default()
        };
        assert!(
            refused(filter(r#"{"name": "bots", "app": "blog"}"#))
                .contains("is for a filter of the whole node")
        );
        assert!(refused(filter(r#"{"name": "bots", "other": 1}"#)).starts_with("request_filter: "));

        let binding = |name: &str, store: &str| pb::AppSettings {
            secrets: [(
                name.to_owned(),
                pb::SecretRef {
                    store: store.to_owned(),
                    key: "k".to_owned(),
                },
            )]
            .into(),
            ..Default::default()
        };
        let class = |text: &str| pb::AppSettings {
            client_classes: vec![text.to_owned()],
            ..Default::default()
        };

        assert!(refused(binding("DB_PASSWORD", "local")).contains("is not a secret's name"));
        assert_eq!(
            refused(binding("db_password", "")),
            "secrets.db_password needs a store and a key"
        );
        assert!(refused(class(r#"{"name": "office", "other": 1}"#)).starts_with("client_class: "));
        assert_eq!(
            refused(class(r#"{"name": "listed", "address_list": "office.txt"}"#)),
            "client_class listed: the list office.txt must be an absolute path"
        );
    }

    #[test]
    fn unset_removes_by_key_and_refuses_what_is_not_one() {
        let mut settings = settings();

        settings.unset("env.API_KEY").unwrap();
        settings.unset("timeouts.hard_timeout").unwrap();
        settings.unset("processes").unwrap();
        assert_eq!(
            settings.lines(),
            [
                ("memory.soft_limit".to_owned(), "800MB".to_owned()),
                (
                    "env.DATABASE_URL".to_owned(),
                    "postgres://db/shop".to_owned()
                ),
            ]
        );

        assert!(
            settings
                .unset("entrypoint")
                .unwrap_err()
                .contains("not an application setting")
        );
        assert!(settings.unset("timeouts.queue_timeout").is_err());

        settings.unset("env").unwrap();
        settings.unset("memory.soft_limit").unwrap();
        assert!(settings.is_empty());
    }

    #[test]
    fn a_count_of_nothing_is_refused() {
        let error = AppSettings::from_message(&pb::AppSettings {
            threads: Some(0),
            ..Default::default()
        })
        .unwrap_err();

        assert_eq!(error, "threads must be more than 0");
    }
}
