//! The Muru controller: the state store, the reconciler that drives
//! releases toward desired state, the admin API, and the hosts it
//! supervises (design specification sections 2, 9, 10 and 13).
//!
//! Built as a library so the same code runs embedded in `muructl run` and
//! in the daemon (ADR 0002).

pub mod api;
pub mod app_settings;
pub mod budget;
pub mod cache;
pub mod caps;
pub mod catalogue;
pub mod certs;
pub mod cgroup;
pub mod client;
pub mod clients;
pub mod command_plan;
pub mod commands;
pub mod conditions;
pub mod config;
pub mod daemon;
pub mod dashboard;
pub mod deployments;
pub mod detours;
pub mod diagnostics;
pub mod disk;
pub mod edges;
pub mod events;
pub mod fdpass;
pub mod filesystems;
pub mod guard;
pub mod host;
pub mod instance;
pub mod instance_memory;
pub mod local_names;
pub mod locations;
pub mod log_files;
pub mod logs;
pub mod lookup;
pub mod metrics;
pub mod model;
pub mod notify;
pub mod overlays;
pub mod ownership;
pub mod places;
pub mod probes;
pub mod processes;
pub mod provision;
pub mod references;
pub mod registry;
pub mod relay;
pub mod reload;
pub mod removal;
pub mod renames;
pub mod render;
pub mod requests;
pub mod rollouts;
pub mod rotation;
pub mod runs;
pub mod samples;
pub mod scaling;
pub mod secret_admin;
pub mod secrets;
pub mod selector;
pub mod servers;
pub mod services;
pub mod settings;
pub mod shared;
pub mod shutdown;
pub mod sinks;
pub mod sources;
pub mod store;
pub mod supervisor;
pub mod triggers;
pub mod tunnel;
pub mod urls;
pub mod uv_cache;
