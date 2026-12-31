//! The admin API (design specification section 10.6 and appendix B): the
//! `muru.admin.v1` service over the admin Unix socket, which muructl and
//! the dashboard's gateway speak.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use muru_proto::admin::v1 as pb;
use muru_proto::admin::v1::admin_server::{Admin, AdminServer};
use tokio::sync::oneshot;
use tokio_stream::Stream;
use tonic::{Request, Response, Status};

use crate::config::{self, Action, Added, Plan};
use crate::daemon::{CertificateChanges, Command, Handle, RolloutAction};
use crate::deployments::Kind;
use crate::model::{
    Event, Release, ReleaseSpec, ReleaseState, Rollout, RolloutGates, RolloutStep, now_unix_ms,
};
use crate::removal;

/// Serve the API on the socket until the returned future ends.
pub async fn serve(
    socket: PathBuf,
    handle: Handle,
    shutdown: oneshot::Receiver<()>,
    mut retained: tokio::sync::mpsc::UnboundedReceiver<String>,
    mut upkept: tokio::sync::mpsc::UnboundedReceiver<crate::cache::Upkeep>,
) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<()>>> {
    // Unix socket paths are limited to about a hundred bytes, which a
    // deep runtime directory can exceed (section 13.8 keeps the defaults
    // short for that reason).

    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).map_err(|error| {
        anyhow::anyhow!(
            "cannot listen on the admin socket {}: {error}; a shorter --run-dir may be needed, \
             since socket paths are limited to about a hundred bytes",
            socket.display()
        )
    })?;
    let incoming = crate::listen::surviving(
        tokio_stream::wrappers::UnixListenerStream::new(listener),
        "the admin socket",
    );
    let service = Service {
        handle,
        applying: Arc::default(),
    };

    // Issue 1157: the daemon names an application when one of its
    // releases has taken all its traffic, and its keep_releases is
    // applied here, one application at a time, as a prune by hand is.

    let retention = Service {
        handle: service.handle.clone(),
        applying: service.applying.clone(),
    };

    // Issue 1257: the cache of a build that a daemon stopped in the
    // middle of goes before anything is built.

    crate::uv_cache::remove_left_builds(&retention.handle.info.locations.state.path);

    tokio::spawn(async move {
        // Issue 865: what the source store holds that nothing uses is
        // looked at once, as the daemon starts.

        retention.settle_sources_at_start().await;

        // Issue 1202: the cache is looked at once as the daemon starts,
        // for what an upgrade left stale, and after releases are
        // removed.

        retention.prune_cache_at_start().await;

        // Issue 1257: the age of each uv cache is looked at as the
        // daemon starts and once an hour.

        let mut hourly = tokio::time::interval(std::time::Duration::from_secs(3600));

        loop {
            tokio::select! {
                _ = hourly.tick() => retention.uv_hold_to_age().await,
                app = retained.recv() => {
                    let Some(app) = app else { break };
                    retention.apply_retention(&app).await;
                }
                told = upkept.recv() => {
                    let Some(told) = told else { break };
                    retention.upkeep(told, &mut upkept).await;
                }
            }
        }
    });

    let service = AdminServer::new(service);

    // The server stops taking connections when told and finishes the
    // responses in flight, so the answer to a Shutdown call is flushed
    // before the daemon exits.

    Ok(async move {
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(incoming, async move {
                let _ = shutdown.await;
            })
            .await
            .map_err(anyhow::Error::from)
    })
}

struct Service {
    handle: Handle,
    /// Held by the apply under way, from its plan until it ends, so that
    /// applies happen one after another (section 10.10).
    applying: Arc<tokio::sync::Mutex<()>>,
}

impl Service {
    /// An application's data directory, while the application is known.
    fn data_dir(&self, app: &str) -> Option<PathBuf> {
        let record = self.handle.store.app(app).ok()?;
        Some(crate::places::app_data(&self.handle.info.locations.state.path, &record).data)
    }

    /// Issue 943: with `remove_data`, each application the plan removes
    /// says the data directory that goes with it, and how much it holds.
    async fn note_data(&self, plan: &mut Plan) {
        for change in &mut plan.changes {
            let Action::RemoveApp { app } = &change.action else {
                continue;
            };

            let Some(data) = self.data_dir(app).filter(|data| data.exists()) else {
                continue;
            };

            let measured = data.clone();
            let size = tokio::task::spawn_blocking(move || crate::disk::measure(&measured))
                .await
                .ok()
                .and_then(Result::ok)
                .map_or(0, |taken| taken.freed);
            change.detail.push_str(&format!(
                ", with its data directory {} ({})",
                data.display(),
                crate::disk::human_size(size)
            ));
        }
    }

    /// Remove the data directory of an application an apply has removed,
    /// when there is one to remove, and say how the removal ended.
    async fn remove_data(&self, app: &str, data: Option<PathBuf>) -> Result<String, String> {
        let Some(data) = data else {
            return Ok("removed".to_owned());
        };

        let path = data.clone();
        let removed = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&path))
            .await
            .map_err(|error| error.to_string())
            .and_then(|removed| removed.map_err(|error| error.to_string()));

        match removed {
            Ok(()) => {
                self.handle.events.emit(
                    "app.data_removed",
                    app,
                    "notice",
                    &format!("the data directory {} was removed", data.display()),
                );
                Ok("removed, with its data directory".to_owned())
            }
            Err(error) => Err(format!(
                "the application was removed, and removing its data directory {} did not \
                 work: {error}",
                data.display()
            )),
        }
    }

    /// The open detours, as the daemon last published them.
    fn detours(&self) -> Vec<pb::Detour> {
        self.handle
            .info
            .detours
            .lock()
            .expect("detours poisoned")
            .clone()
    }

    /// The detour `app@release` names, when `release` is a detour's ID or
    /// `detour`, the application's one detour; none for any other
    /// release. `detour` with several open is refused, naming each.
    fn detour_named(&self, app: &str, release: &str) -> Result<Option<pb::Detour>, Status> {
        if release != crate::detours::ALIAS && !crate::detours::is_detour_release(release) {
            return Ok(None);
        }

        let mut found: Vec<pb::Detour> = self
            .detours()
            .into_iter()
            .filter(|detour| {
                detour.app == app && (release == crate::detours::ALIAS || detour.release == release)
            })
            .collect();

        match found.len() {
            0 if release == crate::detours::ALIAS => Err(Status::not_found(format!(
                "application {app} has no detour open"
            ))),
            0 => Ok(None),
            1 => Ok(found.pop()),
            _ => Err(Status::failed_precondition(format!(
                "{app}@{release} is ambiguous: {} detours of {app} are open: {}",
                found.len(),
                found
                    .iter()
                    .map(|detour| format!("{app}@{}", detour.release))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }
}

/// A detour as a release (section 9.13): of kind `detour`, ready while it
/// is open, serving nothing of its own.
fn detour_release(detour: pb::Detour) -> pb::Release {
    pb::Release {
        app: detour.app.clone(),
        id: detour.release.clone(),
        state: ReleaseState::Ready.as_str().to_owned(),
        message: format!(
            "a development detour, pid {} in {}",
            detour.pid,
            crate::registry::home_shortened(std::path::Path::new(&detour.directory))
        ),
        source: detour.directory.clone(),
        kind: "detour".to_owned(),
        traffic: format!(
            "detour, {}",
            crate::detours::listed_traffic(&detour.traffic, detour.until_unix_ms, &detour.paths)
        ),
        created_unix_ms: u64::try_from(detour.opened_unix_ms).unwrap_or_default(),
        detour: Some(detour),
        ..Default::default()
    }
}

/// The instant `seconds` ago, for an age limit; none for 0.
fn older_than(seconds: u64) -> Option<std::time::SystemTime> {
    (seconds > 0).then(|| std::time::SystemTime::now() - std::time::Duration::from_secs(seconds))
}

/// Cut the named logs to `keep` bytes each, holding them against
/// rotation: section 11.3 has `keep` of 0 truncate in place, and any
/// other size swap in the kept part, have the writers reopen, and add
/// what arrived meanwhile.
async fn truncate_logs(
    handle: Handle,
    directory: std::path::PathBuf,
    existing: crate::log_files::Existing,
    target: pb::LogTarget,
    keep: u64,
) -> Result<pb::TruncateLogsResponse, Status> {
    use crate::log_files::Target;

    let logs = crate::log_files::list(&directory, Some(&existing))
        .map_err(|error| Status::internal(format!("reading the log directory: {error}")))?;
    let selected = crate::log_files::select(&logs, &target).map_err(Status::failed_precondition)?;
    let paths: Vec<std::path::PathBuf> = selected
        .iter()
        .map(|log| directory.join(&log.name))
        .collect();

    let (done_tx, done_rx) = oneshot::channel();
    handle
        .commands
        .send(Command::ClaimLogs {
            paths: paths.clone(),
            done: done_tx,
        })
        .await
        .map_err(|_| Status::unavailable(STOPPING))?;
    done_rx
        .await
        .map_err(|_| Status::unavailable(STOPPING))?
        .map_err(Status::failed_precondition)?;

    // Under the daemon every writer reopens its file, so a cut swaps the
    // kept part in rather than cutting the file in place.

    let targets: Vec<Target> = selected
        .iter()
        .zip(&paths)
        .map(|(log, path)| Target {
            path: path.clone(),
            name: log.name.clone(),
            keep,
            in_place: false,
        })
        .collect();
    let sizes: std::collections::HashMap<String, (u64, u64)> = selected
        .iter()
        .map(|log| {
            let cut = crate::log_files::cut_point(&directory.join(&log.name), log.size, keep)
                .unwrap_or(0);
            (log.name.clone(), (log.size, cut))
        })
        .collect();

    let outcome = run_truncate(&handle, targets, keep, sizes).await;
    let _ = handle.commands.send(Command::ReleaseLogs { paths }).await;

    if let Ok(answer) = &outcome {
        let names: Vec<&str> = answer
            .logs
            .iter()
            .filter(|log| log.error.is_empty() && log.freed > 0)
            .map(|log| log.name.as_str())
            .collect();

        if !names.is_empty() {
            handle.events.emit(
                "logs.truncated",
                "logs",
                "info",
                &format!("truncated {}", names.join(", ")),
            );
        }
    }

    outcome
}

/// Cut each of the targets: the steps, in order, of section 11.3.
async fn run_truncate(
    handle: &Handle,
    targets: Vec<crate::log_files::Target>,
    keep: u64,
    sizes: std::collections::HashMap<String, (u64, u64)>,
) -> Result<pb::TruncateLogsResponse, Status> {
    let cut = tokio::task::spawn_blocking(move || {
        let mut swapped = Vec::new();
        let mut results = Vec::new();

        for target in targets {
            let (size, cut) = sizes.get(&target.name).copied().unwrap_or_default();
            let mut result = pb::TruncatedLog {
                name: target.name.clone(),
                size,
                kept: size - cut,
                freed: cut,
                in_place: target.in_place && keep > 0,
                ..Default::default()
            };

            let done = if target.in_place || keep == 0 {
                crate::log_files::cut_in_place(&target).map(|_| None)
            } else {
                crate::log_files::swap_in(&target)
            };

            match done {
                Ok(Some(one)) => swapped.push(one),
                Ok(None) => {}
                Err(error) => {
                    result.error = error.to_string();
                    result.freed = 0;
                    result.kept = size;
                }
            }

            results.push(result);
        }

        (results, swapped)
    })
    .await
    .map_err(|error| Status::internal(error.to_string()))?;

    let (mut results, swapped) = cut;

    if !swapped.is_empty() {
        let (done_tx, done_rx) = oneshot::channel();
        handle
            .commands
            .send(Command::ReopenLogs {
                workers: false,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        done_rx.await.map_err(|_| Status::unavailable(STOPPING))?;

        for (name, added) in crate::log_files::finish_swaps(swapped).await {
            let Some(result) = results.iter_mut().find(|result| result.name == name) else {
                continue;
            };

            match added {
                Ok(bytes) => result.late = bytes,
                Err(error) => result.error = format!("adding the lines written meanwhile: {error}"),
            }
        }
    }

    Ok(pb::TruncateLogsResponse {
        freed: results
            .iter()
            .filter(|log| log.error.is_empty())
            .map(|log| log.freed)
            .sum(),
        logs: results,
        dry_run: false,
    })
}

type EventStream = Pin<Box<dyn Stream<Item = Result<pb::Event, Status>> + Send>>;
type LogStream = Pin<Box<dyn Stream<Item = Result<pb::LogLine, Status>> + Send>>;
type CommandStream = Pin<Box<dyn Stream<Item = Result<pb::CommandOutput, Status>> + Send>>;
type DetourStream = Pin<Box<dyn Stream<Item = Result<pb::DetourMessage, Status>> + Send>>;
type RequestBatches = Pin<Box<dyn Stream<Item = Result<pb::RequestBatch, Status>> + Send>>;

/// Held by a detour's stream: when the stream is dropped, because its run
/// went away or the daemon ended it, the daemon is told, and a detour it
/// has closed already is nothing to it (section 9.13).
struct DetourCloser {
    commands: tokio::sync::mpsc::Sender<Command>,
    serial: u64,
}

impl Drop for DetourCloser {
    fn drop(&mut self) {
        let commands = self.commands.clone();
        let serial = self.serial;

        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = commands
                    .send(Command::CloseDetour {
                        serial,
                        reason: "its run went away".to_owned(),
                    })
                    .await;
            });
        }
    }
}

/// A tunnel listener as the API gives it.
fn tunnel_brief(tunnel: &crate::daemon::TunnelBrief) -> pb::TunnelBrief {
    pb::TunnelBrief {
        name: tunnel.name.clone(),
        socket: format!("unix:{}", tunnel.socket.display()),
        state: tunnel.state.to_owned(),
        provider: tunnel.provider.to_owned(),
        pid: tunnel.pid.unwrap_or(0),
        restarts: tunnel.restarts,
        detail: tunnel.detail.clone(),
    }
}

#[tonic::async_trait]
impl Admin for Service {
    async fn list_processes(
        &self,
        request: Request<pb::ListProcessesRequest>,
    ) -> Result<Response<pb::Processes>, Status> {
        crate::daemon::processes(
            &self.handle.commands,
            &self.handle.info,
            request.into_inner(),
        )
        .await
        .map(Response::new)
        .ok_or_else(|| Status::unavailable("the daemon is stopping"))
    }

    async fn probe(
        &self,
        request: Request<pb::ProbeRequest>,
    ) -> Result<Response<pb::ProbeAnswer>, Status> {
        let request = request.into_inner();

        if !matches!(request.probe.as_str(), "live" | "ready" | "startup") {
            return Err(Status::invalid_argument(format!(
                "{:?} is not a probe: live, ready or startup",
                request.probe
            )));
        }

        let probes = crate::probes::Probes {
            store: Arc::clone(&self.handle.store),
            info: Arc::clone(&self.handle.info),
        };
        let answer = probes.answer(&request.probe, &request.app, request.min_ready);

        Ok(Response::new(pb::ProbeAnswer {
            ok: answer.is_ok(),
            reason: answer.err().unwrap_or_default(),
        }))
    }

    async fn get_status(
        &self,
        _: Request<pb::GetStatusRequest>,
    ) -> Result<Response<pb::Status>, Status> {
        let info = &self.handle.info;
        let apps = self.handle.store.apps().map_err(internal)?;
        let releases = self.handle.store.releases(None).map_err(internal)?;
        let (budget, budget_memory, budget_memory_from) = {
            let view = &info.defined.read().expect("defined names poisoned").budget;

            let described = if view.budget.is_set() {
                format!("{}{}", view.budget.describe(&view.used), view.sources)
            } else {
                String::new()
            };

            // Issue 961: whether the node has a memory limit, and whose.

            let from = match (view.budget.memory, view.memory_from_cgroup) {
                (None, _) => "",
                (Some(_), true) => "cgroup",
                (Some(_), false) => "file",
            };

            (described, view.budget.memory, from.to_owned())
        };

        let services = info
            .services
            .lock()
            .expect("services poisoned")
            .iter()
            .map(|status| pb::ServiceBrief {
                name: status.name.clone(),
                state: status.state.to_owned(),
            })
            .collect();

        // Issue 1255: the node's caps on what an application may ask
        // for a request, each from the daemon's table or built-in.

        let caps = crate::caps::node_caps(
            &crate::caps::values(&info.limits.read().expect("limits poisoned").caps),
            &crate::caps::node_from(&info.caps_stated.read().expect("caps poisoned")),
        );

        // Issue 1258: the file systems its directories are on, asked
        // now, off the runtime.

        let file_systems = {
            let info = Arc::clone(&self.handle.info);
            let apps = apps.clone();

            tokio::task::spawn_blocking(move || info.file_systems(&apps))
                .await
                .map_err(internal)?
        };

        // Issue 481: the tunnel listeners, each with its agent's state.

        let tunnels = info
            .tunnels
            .lock()
            .expect("tunnels poisoned")
            .iter()
            .map(tunnel_brief)
            .collect();

        Ok(Response::new(pb::Status {
            file_systems,
            tunnel: None,
            tunnels,
            caps,
            max_queued_requests: Some(
                info.limits
                    .read()
                    .expect("limits poisoned")
                    .max_queued_requests as u64,
            ),
            services,
            budget_memory,
            budget_memory_from,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            pid: std::process::id(),
            instance_id: info.instance_id.to_string(),
            hostname: crate::processes::hostname(),
            name: info.locations.instance_name().unwrap_or_default(),
            state_dir: info.locations.state.path.display().to_string(),
            run_dir: info.locations.run.path.display().to_string(),
            socket: info.locations.admin_socket().display().to_string(),
            listeners: info
                .listeners
                .read()
                .expect("listeners poisoned")
                .iter()
                .map(crate::daemon::listener_text)
                .collect(),
            started_unix_ms: info.started_unix_ms,
            app_count: apps.len() as u32,
            release_count: releases.len() as u32,
            edge_pid: info.edge_pid.load(std::sync::atomic::Ordering::Relaxed),
            snapshot_version: info
                .snapshot_version
                .load(std::sync::atomic::Ordering::Relaxed),
            metrics: info
                .metrics
                .map(|address| address.to_string())
                .unwrap_or_default(),
            websockets: info
                .websockets
                .lock()
                .expect("websockets poisoned")
                .values()
                .sum::<u64>() as u32,
            dashboard: info
                .dashboard
                .map(|address| address.to_string())
                .unwrap_or_default(),
            budget,
            kind: "daemon".to_owned(),
            app: String::new(),
            release: String::new(),
            project: String::new(),
            no_host: info.no_host.lock().expect("no_host poisoned").clone(),
            config: info.locations.config.path.display().to_string(),
            log_dir: info.locations.logs.path.display().to_string(),
            cache_dir: info.locations.cache.path.display().to_string(),
            start_flags: info.start_flags.clone(),
            limits: info.cgroup_limits.lock().expect("limits poisoned").clone(),
        }))
    }

    async fn list_apps(
        &self,
        _: Request<pb::ListAppsRequest>,
    ) -> Result<Response<pb::ListAppsResponse>, Status> {
        let apps = self.handle.store.apps().map_err(internal)?;
        let maintenance = app_maintenance(&self.handle.store).map_err(internal)?;
        let owners = self.handle.store.ownership().map_err(internal)?;
        Ok(Response::new(pb::ListAppsResponse {
            apps: apps
                .into_iter()
                .map(|app| {
                    let maintenance = maintenance(&app.name);
                    pb::App {
                        deployment: owner_of(&owners, Kind::App, &app.name),
                        ..app_message(app, maintenance)
                    }
                })
                .collect(),
        }))
    }

    async fn get_app(
        &self,
        request: Request<pb::GetAppRequest>,
    ) -> Result<Response<pb::App>, Status> {
        let app = self
            .handle
            .store
            .app(&request.into_inner().name)
            .map_err(not_found)?;
        let maintenance = app_maintenance(&self.handle.store).map_err(internal)?(&app.name);
        let owners = self.handle.store.ownership().map_err(internal)?;
        Ok(Response::new(pb::App {
            caps_in_force: self.caps_in_force(&crate::caps::Around::after(
                &self.handle.store,
                &app.name,
                &[],
            )),
            deployment: owner_of(&owners, Kind::App, &app.name),
            ..app_message(app, maintenance)
        }))
    }

    async fn set_app_settings(
        &self,
        request: Request<pb::SetAppSettingsRequest>,
    ) -> Result<Response<pb::AppSettings>, Status> {
        let request = request.into_inner();

        if !crate::model::valid_name(&request.app) {
            return Err(Status::invalid_argument(format!(
                "{:?} is not a valid application name: lowercase letters, digits and hyphens, up to 63 characters",
                request.app
            )));
        }

        // ADR 0080: an application a named deployment owns has its
        // settings from that deployment's files, which state them in
        // full. A setting made here would be gone at their next apply,
        // with nothing failing until a release ran without it.

        // ADR 0123: an application muructl deploy put in a deployment
        // of its own has no file that states its table, unless the
        // deploy read one, which the notice below then names.

        if let Some(deployment) = crate::deployments::stored(&self.handle.store)
            .get(&(crate::deployments::Kind::App, request.app.clone()))
            && !self.handle.store.deployed(&request.app).unwrap_or(false)
        {
            return Err(Status::failed_precondition(format!(
                "{app} belongs to the deployment {deployment}, whose files state its settings: \
                 change [app.{app}] there and apply, or give the value to one release with \
                 muructl deploy",
                app = request.app
            )));
        }

        let given = crate::app_settings::AppSettings::from_message(
            &request.set.clone().unwrap_or_default(),
        )
        .map_err(Status::invalid_argument)?;

        // Section 4.14: the application's own classes, with their lists
        // read as the daemon reads them, so that one that cannot be
        // read refuses the change (issue 1244).

        crate::clients::ClientPolicies::scoped(
            given
                .client_classes
                .iter()
                .map(|class| (class.clone(), std::path::PathBuf::from("/")))
                .collect(),
        )
        .map_err(Status::invalid_argument)?;

        // A key both set and removed says two things at once.

        let set_keys: Vec<String> = given.lines().into_iter().map(|(key, _)| key).collect();

        if let Some(key) = request.unset.iter().find(|key| {
            set_keys
                .iter()
                .any(|set| set == *key || set.starts_with(&format!("{key}.")))
        }) {
            return Err(Status::invalid_argument(format!(
                "{key} is both set and removed"
            )));
        }

        let before = self
            .handle
            .store
            .app(&request.app)
            .map(|app| app.settings)
            .unwrap_or_default();
        let filters_were = self.filters();

        let settings = self
            .handle
            .store
            .update_app_settings(&request.app, |settings| {
                if request.clear {
                    *settings = crate::app_settings::AppSettings::default();
                }

                for key in &request.unset {
                    settings.unset(key)?;
                }

                *settings = settings.with(&given);
                Ok(())
            })
            .map_err(internal)?
            .map_err(Status::invalid_argument)?;

        // Section 4.6: the caps bound the releases that serve, and
        // section 4.14: so do the application's own client classes, and
        // section 11.2: its request filters, so the edge is told now.

        if settings.limits != before.limits
            || settings.client_classes != before.client_classes
            || settings.request_filters != before.request_filters
        {
            let (done, pushed) = oneshot::channel();

            self.handle
                .commands
                .send(Command::Republish { done })
                .await
                .map_err(|_| Status::unavailable(STOPPING))?;

            pushed
                .await
                .map_err(|_| Status::unavailable(STOPPING))?
                .map_err(Status::internal)?;
        }

        // Section 11.5: the change is an event, naming the keys and never
        // a value, since a variable may hold something private.

        if settings != before {
            let keys = |settings: &crate::app_settings::AppSettings| -> BTreeMap<String, String> {
                settings.lines().into_iter().collect()
            };
            let (old, new) = (keys(&before), keys(&settings));
            let changed: Vec<&str> = old
                .keys()
                .chain(new.keys())
                .filter(|key| old.get(*key) != new.get(*key))
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();

            self.handle.events.emit(
                "app.settings_changed",
                &request.app,
                "notice",
                &format!(
                    "the application's settings changed: {}; releases deployed from now take them",
                    changed.join(", ")
                ),
            );
        }

        // In `default` the change stands until files that state the
        // application's table are applied again, which is said when
        // such files wrote the settings last.

        let applied = self
            .handle
            .store
            .settings_applied(&request.app, true)
            .unwrap_or(None);

        let notice = match applied.as_deref() {
            Some("apply") => format!(
                "applied files last wrote {}'s settings, and state them in full: their next \
                 apply removes what they do not carry",
                request.app
            ),
            Some(file) => format!(
                "the last deploy of {app} read its settings from {file}, which states them in \
                 full: the next deploy that reads the file removes what it does not carry; \
                 put the setting in [app.{app}] there to keep it",
                app = request.app
            ),
            None => String::new(),
        };

        Ok(Response::new(pb::AppSettings {
            notice,
            warnings: self.filters().warnings(&filters_were, false),
            ..settings.to_message()
        }))
    }

    async fn dashboard_login(
        &self,
        request: Request<pb::DashboardLoginRequest>,
    ) -> Result<Response<pb::DashboardLoginLink>, Status> {
        let request = request.into_inner();
        let info = &self.handle.info;
        let (Some(address), Some(sessions)) = (info.dashboard, info.dashboard_sessions.as_ref())
        else {
            return Err(Status::failed_precondition(
                "the dashboard is not served; set listen in the [dashboard] table",
            ));
        };

        if request.token {
            let token = sessions.issue_token();
            self.handle.events.emit(
                "dashboard.login_issued",
                "dashboard",
                "notice",
                &format!(
                    "a dashboard token was issued over the admin socket, session {}",
                    &token[..8]
                ),
            );
            return Ok(Response::new(pb::DashboardLoginLink {
                token,
                ..Default::default()
            }));
        }

        let code = sessions.issue_code();
        self.handle.events.emit(
            "dashboard.login_issued",
            "dashboard",
            "notice",
            "a dashboard login link was issued over the admin socket",
        );
        Ok(Response::new(pb::DashboardLoginLink {
            url: format!("http://{address}/login?code={code}"),
            expires_in_s: muru_dashboard::signin::CODE_LIFETIME.as_secs(),
            code,
            token: String::new(),
        }))
    }

    async fn set_maintenance(
        &self,
        request: Request<pb::SetMaintenanceRequest>,
    ) -> Result<Response<pb::MaintenanceStatus>, Status> {
        let request = request.into_inner();
        let (done_tx, done_rx) = oneshot::channel();

        // Section 4.12: a virtual host, or an application.

        let command = if request.host.is_empty() {
            self.handle.store.app(&request.app).map_err(not_found)?;
            Command::SetMaintenance {
                app: request.app.clone(),
                on: request.on,
                done: done_tx,
            }
        } else if !request.app.is_empty() {
            return Err(Status::invalid_argument(
                "maintenance is for an application or a virtual host, not both",
            ));
        } else {
            let hosts = self.handle.store.hosts().map_err(internal)?;

            if !hosts.iter().any(|(name, _)| *name == request.host) {
                return Err(Status::not_found(format!(
                    "no virtual host named {}",
                    request.host
                )));
            }

            Command::SetHostMaintenance {
                host: request.host.clone(),
                on: request.on,
                done: done_tx,
            }
        };

        self.handle
            .commands
            .send(command)
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let since = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(pb::MaintenanceStatus {
            app: request.app,
            host: request.host,
            on: since.is_some(),
            since_unix_ms: since.unwrap_or(0),
        }))
    }

    async fn deploy(
        &self,
        request: Request<pb::DeployRequest>,
    ) -> Result<Response<pb::Release>, Status> {
        let request = request.into_inner();
        self.check_freeze(&request.app, "deploy", request.override_freeze)?;

        if !request.planned_source.is_empty() {
            return Err(Status::invalid_argument(
                "planned_source is for the plan of a deploy: a deploy names the source the \
                 daemon holds as stored_source",
            ));
        }

        let owned = crate::deployments::placed(&self.handle.store);
        let file = deploy_file(&request, &owned)
            .map_err(|refusals| Status::invalid_argument(refusals.join("\n")))?;

        let info = std::sync::Arc::clone(&self.handle.info);
        let spec = self
            .resolve_deploy(&request, file.as_ref(), info.provisioning.clone())
            .await?
            .map_err(Status::invalid_argument)?;

        // ADR 0123: the deployment the application belongs to, found
        // before the file is applied, which records it.

        let mut placing = self.placing(&request, file.as_ref());
        let was_deployed = self.handle.store.deployed(&request.app).unwrap_or(false);
        let classes = self.class_report(&request.app, &spec, file.as_ref());
        placing.notes.extend(classes.replaced);
        placing.warnings.extend(classes.warnings);
        placing
            .notes
            .extend(crate::app_settings::secret_lines(&spec));

        // Issue 1200: what the file states of the application is written
        // first, so the release starts with the places and values it
        // binds.

        if let Some(file) = &file {
            self.apply_deploy_file(&request, file, &spec).await?;
        }

        // Issue 1246: the release's templates name the deployment from
        // its first start, before the placing is recorded.

        let _placed = info.place([(request.app.clone(), placing.name.clone())]);

        let (created_tx, created_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();
        let made = spec.clone();
        self.handle
            .commands
            .send(Command::Deploy {
                app: request.app.clone(),
                spec: Box::new(spec),
                id: (!request.release.is_empty()).then(|| request.release.clone()),
                retain: crate::daemon::Retention {
                    lasts: request
                        .retain_ms
                        .map_or(crate::daemon::RETENTION, Duration::from_millis),
                    workers: request.retain_workers,
                    slot: true,
                },
                hold: request.hold,
                created: created_tx,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;

        // Without wait, the record is enough; with it, the outcome.

        let created = created_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::invalid_argument)?;

        let filters = self.filter_report(&created.app, &created.id, &made, file.as_ref());
        placing.notes.extend(filters.replaced);
        placing.warnings.extend(filters.warnings);

        self.record_placing(&request.app, &placing, file.is_some(), was_deployed)
            .map_err(internal)?;

        // ADR 0082: an application applied files declare gets its
        // releases from them. A deploy on it works, for an emergency,
        // and its caller is told what the files will do with the release.

        let declared = self.declared_in_files(&request.app);
        let noticed = |release: Release| {
            let notice = if declared {
                undeclared_release(&release.app, &release.id)
            } else {
                String::new()
            };

            pb::Release {
                notice,
                deployment: placing.name.clone(),
                deployment_origin: placing.phrase.clone(),
                deploy_notes: placing.notes.clone(),
                deploy_warnings: placing.warnings.clone(),
                ..release_message(release, &self.handle)
            }
        };

        if !request.wait {
            return Ok(Response::new(noticed(created)));
        }

        let release = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        await_host_report(&self.handle, &release).await;

        if request.wait_services {
            await_services(&self.handle, &release)
                .await
                .map_err(Status::failed_precondition)?;
        }

        Ok(Response::new(noticed(release)))
    }

    async fn plan_deploy(
        &self,
        request: Request<pb::DeployRequest>,
    ) -> Result<Response<pb::DeployPlan>, Status> {
        let request = request.into_inner();
        let store = &self.handle.store;
        let mut refusals = Vec::new();

        if !crate::model::valid_name(&request.app) {
            refusals.push(format!(
                "{:?} is not a valid application name: lowercase letters, digits and hyphens, up to 63 characters",
                request.app
            ));
        }

        if let Some(by) = self.frozen().map_err(internal)?.get(&request.app)
            && !request.override_freeze
        {
            refusals.push(format!(
                "deploys of {} are frozen by overlay {}; give --override-freeze to deploy anyway",
                request.app,
                by.join(", ")
            ));
        }

        let app = store.app(&request.app).ok();

        let id = if request.release.is_empty() {
            store.next_release_id(&request.app).map_err(internal)?
        } else {
            request.release.clone()
        };

        if !request.hold
            && let Some(refusal) = config::second_app_refusal(
                store,
                &request.app,
                crate::local_names::cover_of(&self.handle.info),
            )
        {
            refusals.push(refusal);
        }

        if !crate::model::valid_name(&id) {
            refusals.push(format!("{id:?} is not a valid release id"));
        } else if let Some(refusal) = crate::detours::reserved_release(&id) {
            refusals.push(refusal);
        } else if store.release(&request.app, &id).is_ok() {
            refusals.push(format!("release {}@{id} already exists", request.app));
        }

        // A plan installs nothing: an interpreter the node lacks, which
        // a deploy would have uv fetch, is found or the plan says so.

        let mut provisioning = self.handle.info.provisioning.clone();
        let downloads = provisioning.downloads_allowed();
        provisioning.isolation.no_downloads = true;

        let owned = crate::deployments::placed(store);

        let file = match deploy_file(&request, &owned) {
            Ok(file) => file,
            Err(found) => {
                refusals.extend(found);
                None
            }
        };

        // Issue 1206: the plan of a deploy that would store its source
        // first is made from the directory the source would be packed
        // from, and names the directory the release would run from.

        let mut planned_source = None;

        let resolved = self
            .resolve_deploy(&request, file.as_ref(), provisioning)
            .await?
            .and_then(|mut spec| {
                if request.planned_source.is_empty() {
                    return Ok(spec);
                }

                let sources = self
                    .sources()
                    .map_err(|status| status.message().to_owned())?;
                let tree = sources.tree(&request.app, &request.planned_source)?;
                let held = sources.held(&request.app, &request.planned_source);

                planned_source = Some(match &held {
                    Some(held) => self.stored_source(held, false),
                    None => pb::StoredSource {
                        app: request.app.clone(),
                        digest: request.planned_source.clone(),
                        path: tree.display().to_string(),
                        ..Default::default()
                    },
                });
                spec.source = tree;
                spec.stored = Some(request.planned_source.clone());
                Ok(spec)
            });

        let spec = match resolved {
            Ok(spec) => Some(spec),
            Err(error) => {
                refusals.push(if downloads && error.contains("uv python install") {
                    format!("{error}; a deploy would try to install it, which a dry run does not")
                } else {
                    error
                });
                None
            }
        };

        // Issue 1200: what the file would change of the application, and
        // the application as it would then be, which the rest of the plan
        // is made against.

        let mut file_changes = Vec::new();
        let mut planned = Vec::new();
        let mut after = None;

        if let (Some(file), Some(spec)) = (&file, &spec) {
            let plan = self.plan_deploy_file(file, &request.app, &id, spec);

            refusals.extend(
                plan.errors
                    .iter()
                    .map(|error| format!("{}: {error}", file.path)),
            );
            file_changes = plan.changes.iter().map(change_line).collect();
            after = Some(config::app_after(app.clone(), &request.app, &plan.changes));
            planned = plan.changes;
        }

        let after = after.as_ref();

        // Issue 1246: the plan's templates name the deployment the
        // deploy would place the application in.

        let _placed = self.handle.info.place([(
            request.app.clone(),
            self.placing(&request, file.as_ref()).name,
        )]);

        // Section 13.6: whether the release's memory fits the node's
        // budget, with the retained releases making way.

        if let Some(spec) = &spec {
            let budget = self
                .handle
                .info
                .defined
                .read()
                .expect("defined names poisoned")
                .budget
                .clone();

            if let Err(why) = budget.release_fits(&request.app, spec, budget.retained) {
                refusals.push(format!("not started: {}: {why}", request.app));
            }
        }

        // What the serving release would keep once it is replaced.

        let retained = app
            .as_ref()
            .and_then(|app| app.current.as_deref())
            .and_then(|serving| self.handle.store.release(&request.app, serving).ok())
            .map(|serving| {
                crate::daemon::retained_workers_phrase(&serving.spec, request.retain_workers)
            })
            .unwrap_or_default();

        let listing = spec
            .as_ref()
            .map(|spec| release_listing_of(&request.app, &id, spec, &self.handle, after))
            .unwrap_or_default();

        // Issue 1053: its command lines, as written and as far as a dry
        // run resolves them. A managed server whose command would be
        // refused when it is prepared would not start, which refuses the
        // deploy; a service or a command that would fail at start does
        // not fail the release, and is said under its line.

        let commands = spec
            .as_ref()
            .map(|spec| planned_commands(&request.app, &id, spec, &self.handle, after))
            .unwrap_or_default();

        for command in &commands {
            if command.kind == crate::command_plan::SERVER && !command.error.is_empty() {
                refusals.push(format!(
                    "the server's command would be refused when its instances start: {}",
                    command.error
                ));
            }
        }

        let mut placing = self.placing(&request, file.as_ref());

        if let Some(spec) = &spec {
            let classes = self.class_report(&request.app, spec, file.as_ref());
            placing.notes.extend(classes.defined);
            placing.notes.extend(classes.replaced);
            placing.warnings.extend(classes.warnings);

            let filters = self.filter_report(&request.app, &id, spec, file.as_ref());
            placing.notes.extend(filters.defined);
            placing.notes.extend(filters.replaced);
            placing.warnings.extend(filters.warnings);

            // Issue 1246: a revision the templates name and the
            // deploy would not record.

            placing.notes.extend(crate::places::revision_note(spec));
            placing
                .notes
                .extend(crate::app_settings::secret_lines(spec));
        }

        // ADR 0082: what applied files would do with the release, which
        // the deploy's answer gives as its notice (issue 1426).

        if self.declared_in_files(&request.app) {
            placing.warnings.push(undeclared_release(&request.app, &id));
        }

        // Section 4.6: the caps as the file leaves them, which are those
        // the release would come under.

        let around = crate::caps::Around::after(store, &request.app, &planned);

        Ok(Response::new(pb::DeployPlan {
            caps_in_force: self.caps_in_force(&around),
            deployment: placing.name,
            deployment_origin: placing.phrase,
            notes: placing.notes,
            warnings: placing.warnings,
            planned_source,
            source_notes: Vec::new(),
            deploy_file: file.map(|file| file.path).unwrap_or_default(),
            file_changes,
            lowered: spec
                .as_ref()
                .map(|spec| {
                    let limits = self.handle.info.limits.read().expect("limits poisoned");
                    around.lowered(spec, &limits)
                })
                .unwrap_or_default(),
            commands,
            places: listing.places,
            vars: listing.vars,
            named_error: listing.error,
            metadata: spec
                .as_ref()
                .map(|spec| spec.metadata.clone())
                .unwrap_or_default(),
            app: request.app.clone(),
            release: id.clone(),
            new_app: app.is_none(),
            description: spec.as_ref().map(config::describe).unwrap_or_default(),
            settings: spec
                .as_ref()
                .filter(|spec| spec.http.is_none())
                .map(|spec| {
                    config::release_settings(spec)
                        .into_iter()
                        .map(|(key, value)| pb::DeploySetting {
                            layer: spec.layers.0.get(key).cloned().unwrap_or_default(),
                            key: key.to_owned(),
                            value,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            env: spec
                .as_ref()
                .map(|spec| planned_env(&request.app, &id, spec, &self.handle, after))
                .unwrap_or_default(),
            builds: spec.as_ref().is_some_and(|spec| spec.build.builds),
            serving: app.and_then(|app| app.current).unwrap_or_default(),
            hold: request.hold,
            retain_ms: request
                .retain_ms
                .unwrap_or(crate::daemon::RETENTION.as_millis() as u64),
            retain_workers: request.retain_workers,
            refusals,
            retained,
        }))
    }

    async fn list_releases(
        &self,
        request: Request<pb::ListReleasesRequest>,
    ) -> Result<Response<pb::ListReleasesResponse>, Status> {
        let request = request.into_inner();
        let app = (!request.app.is_empty()).then_some(request.app);
        let releases = self
            .handle
            .store
            .releases(app.as_deref())
            .map_err(internal)?;
        let traffic = traffic_lines(&self.handle.store).map_err(internal)?;
        let mut releases: Vec<pb::Release> = releases
            .into_iter()
            .map(|release| {
                let mut message = release_message(release, &self.handle);
                message.traffic = traffic
                    .get(&(message.app.clone(), message.id.clone()))
                    .cloned()
                    .unwrap_or_default();

                // A held release a route sends traffic to is serving that
                // share, which the traffic line says (issue 759).

                let shared = message
                    .traffic
                    .split(' ')
                    .any(|word| word.ends_with('%') && word != "0%");

                if shared && message.message.starts_with(crate::daemon::HELD) {
                    message.message.clear();
                }

                message
            })
            .collect();

        // Walking the environments is only done when asked for.

        if request.disk {
            let locations = self.handle.info.locations.clone();

            releases = tokio::task::spawn_blocking(move || {
                for release in &mut releases {
                    let measure =
                        removal::measure_release(&locations, &release.app, &release.id, false);
                    let total = measure.total();
                    release.disk_bytes = total.used;
                    release.disk_freed_bytes = total.freed;

                    // Section 8.8: the stored source it runs from is
                    // part of what it takes, and of what removing it
                    // gives back when no other release runs from it.

                    if let Some(source) = &mut release.stored_source {
                        let disk = crate::disk::measure(std::path::Path::new(&source.path))
                            .map_or(0, |disk| disk.used);
                        source.disk_bytes = disk;
                        release.disk_bytes += disk;

                        if source.releases.len() <= 1 {
                            release.disk_freed_bytes += disk;
                        }
                    }
                }

                releases
            })
            .await
            .map_err(internal)?;
        }

        // Section 9.13: the detours are releases the daemon holds in
        // memory alone, listed after the stored ones.

        releases.extend(
            self.detours()
                .into_iter()
                .filter(|detour| app.as_deref().is_none_or(|app| detour.app == app))
                .map(detour_release),
        );

        Ok(Response::new(pb::ListReleasesResponse { releases }))
    }

    async fn prune_releases(
        &self,
        request: Request<pb::PruneReleasesRequest>,
    ) -> Result<Response<pb::RemoveReleasesResponse>, Status> {
        let request = request.into_inner();
        let store = &self.handle.store;

        let apps = if request.app.is_empty() {
            store.apps().map_err(internal)?
        } else {
            vec![store.app(&request.app).map_err(not_found)?]
        };

        // Section 9.1: a removal waits for an apply under way, which may
        // be about to start or promote what is chosen here.

        let _applying = if request.dry_run {
            None
        } else {
            Some(self.applying.clone().lock_owned().await)
        };

        let referenced = self.referenced_releases().await?;
        let mut planned = Vec::new();
        let mut kept = Vec::new();

        for app in apps {
            let candidates = self.candidates(&app.name, &referenced)?;
            let decision = removal::decide_prune(
                app.current.as_deref(),
                app.previous.as_deref(),
                &candidates,
                request.keep,
                request.force,
            );

            for (id, why) in decision.kept {
                let state = candidates
                    .iter()
                    .find(|candidate| candidate.id == id)
                    .map(|candidate| candidate.state.to_string())
                    .unwrap_or_default();

                kept.push(pb::KeptRelease {
                    app: app.name.clone(),
                    id,
                    state,
                    why: why.as_str().to_owned(),
                });
            }

            for (id, why) in decision.removed {
                let Some(candidate) = candidates.iter().find(|candidate| candidate.id == id) else {
                    continue;
                };

                planned.push(Planned {
                    app: app.name.clone(),
                    id,
                    state: candidate.state,
                    created_unix_ms: candidate.created_unix_ms,
                    why,
                });
            }
        }

        let mut answer = self
            .carry_out(planned, request.keep_logs, request.dry_run)
            .await?;
        answer.kept = kept;

        Ok(Response::new(answer))
    }

    async fn remove_app(
        &self,
        request: Request<pb::RemoveAppRequest>,
    ) -> Result<Response<pb::RemoveReleasesResponse>, Status> {
        let request = request.into_inner();
        let store = &self.handle.store;
        let app = store.app(&request.app).map_err(not_found)?;

        let _applying = if request.dry_run {
            None
        } else {
            Some(self.applying.clone().lock_owned().await)
        };

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::AppRemovalRefused {
                app: app.name.clone(),
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;

        if let Some(why) = done_rx.await.map_err(|_| Status::unavailable(STOPPING))? {
            return Err(Status::failed_precondition(format!(
                "{} cannot be removed: {why}",
                app.name
            )));
        }

        let planned: Vec<Planned> = store
            .releases(Some(&app.name))
            .map_err(internal)?
            .into_iter()
            .map(|release| Planned {
                app: app.name.clone(),
                id: release.id,
                state: release.state,
                created_unix_ms: release.created_unix_ms,
                why: removal::Reason::Application,
            })
            .collect();
        let mut answer = self.measured(&planned, false, request.dry_run).await?;

        // Issue 849: the data directory is the application's, kept unless
        // asked for; a part that lies outside it, by configuration or
        // through a link, is never removed and is named.

        let dirs = crate::places::app_data(&self.handle.info.locations.state.path, &app);
        let resolved = dirs.resolved();
        answer.data_dir = dirs.data.display().to_string();
        answer.data_removed = request.data && dirs.data.exists();

        for (name, path) in [("media", &resolved.media), ("uploads", &resolved.uploads)] {
            if !path.starts_with(&resolved.data) {
                answer.data_kept.push(format!("{name} {}", path.display()));
            }
        }

        if request.dry_run {
            return Ok(Response::new(answer));
        }

        // The daemon drains what runs and drops the records in one step;
        // the files follow, since a release's environment can be large.

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::RemoveApp {
                app: app.name.clone(),
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;

        for (item, message) in planned.iter().zip(answer.removed.iter_mut()) {
            self.handle.events.emit(
                "release.removed",
                &format!("{}@{}", item.app, item.id),
                "notice",
                item.why.event_message(),
            );
            message.error = self
                .remove_files(&item.app, &item.id, false)
                .await
                .join("; ");
        }

        if !planned.is_empty() {
            self.told_removed();
        }

        // Section 8.8: every source the daemon held for it goes, those
        // no release ever ran from among them.

        if let Ok(sources) = self.sources() {
            let name = app.name.clone();
            let held = sources.of(&name);

            let removed = tokio::task::spawn_blocking(move || sources.remove_app(&name))
                .await
                .map_err(internal)?;

            match removed {
                Ok(()) => {
                    for stored in held {
                        self.handle.events.emit(
                            "source.removed",
                            &app.name,
                            "notice",
                            &format!("{}: its application was removed", stored.record.digest),
                        );
                    }
                }
                Err(error) => tracing::warn!("{error}"),
            }
        }

        // Issue 688: the output of the application's command runs goes
        // with it, and then its log directory when that is left empty.

        let logs = self
            .handle
            .info
            .locations
            .logs
            .path
            .join("apps")
            .join(&app.name);
        let _ = std::fs::remove_dir_all(logs.join("commands"));
        let _ = std::fs::remove_dir(&logs);

        if answer.data_removed {
            let data = dirs.data.clone();

            tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&data))
                .await
                .map_err(internal)?
                .map_err(|error| {
                    Status::internal(format!(
                        "{} was removed, and removing its data directory {} failed: {error}",
                        app.name,
                        dirs.data.display()
                    ))
                })?;
            self.handle.events.emit(
                "app.data_removed",
                &app.name,
                "notice",
                &format!("the data directory {} was removed", dirs.data.display()),
            );
        }

        settle_freed(&mut answer);
        Ok(Response::new(answer))
    }

    async fn get_app_data(
        &self,
        request: Request<pb::GetAppDataRequest>,
    ) -> Result<Response<pb::AppData>, Status> {
        let request = request.into_inner();

        if request.app.is_empty() {
            return Err(Status::invalid_argument(
                "name the application whose data directory to show",
            ));
        }

        let app = self.handle.store.app(&request.app).map_err(not_found)?;
        let state = self.handle.info.locations.state.path.clone();
        let dirs = crate::places::app_data(&state, &app);
        let expected = planned_identity(&app.name, &self.handle, None)
            .map_or_else(crate::host::Identity::current_uid, |identity| identity.uid);

        // Measuring walks the parts, so it goes on the blocking pool.

        let answer = tokio::task::spawn_blocking(move || {
            crate::places::describe(
                &app.name,
                Some(&dirs),
                "",
                expected,
                Some(&state.join("spool")),
                request.sizes,
            )
        })
        .await
        .map_err(internal)?;

        Ok(Response::new(answer))
    }

    async fn remove_release(
        &self,
        request: Request<pb::RemoveReleaseRequest>,
    ) -> Result<Response<pb::RemoveReleasesResponse>, Status> {
        let request = request.into_inner();
        let app = self.handle.store.app(&request.app).map_err(not_found)?;

        let _applying = if request.dry_run {
            None
        } else {
            Some(self.applying.clone().lock_owned().await)
        };

        let referenced = self.referenced_releases().await?;
        let candidates = self.candidates(&app.name, &referenced)?;
        let candidate = candidates
            .iter()
            .find(|candidate| candidate.id == request.release)
            .ok_or_else(|| {
                Status::not_found(format!("no release {}@{}", app.name, request.release))
            })?;

        // Section 9.1: the protected releases are refused by name too. A
        // failed release named goes without waiting for the cutoff.

        if let Some(why) =
            removal::protection(app.current.as_deref(), app.previous.as_deref(), candidate)
        {
            return Err(Status::failed_precondition(format!(
                "{}@{} cannot be removed: {}",
                app.name,
                candidate.id,
                why.describe()
            )));
        }

        // Issue 926: a release applied files declare stays unless forced,
        // as prune leaves one. Removed with its file left in place, it was
        // created again by the next apply and given the traffic.

        if candidate.declared && !request.force {
            return Err(Status::failed_precondition(format!(
                "{}@{} cannot be removed: {}",
                app.name,
                candidate.id,
                removal::Keep::Declared.describe()
            )));
        }

        let planned = vec![Planned {
            app: app.name.clone(),
            id: candidate.id.clone(),
            state: candidate.state,
            created_unix_ms: candidate.created_unix_ms,
            why: removal::Reason::Named,
        }];

        Ok(Response::new(
            self.carry_out(planned, request.keep_logs, request.dry_run)
                .await?,
        ))
    }

    async fn get_release(
        &self,
        request: Request<pb::GetReleaseRequest>,
    ) -> Result<Response<pb::Release>, Status> {
        let request = request.into_inner();

        if let Some(detour) = self.detour_named(&request.app, &request.release)? {
            return Ok(Response::new(detour_release(detour)));
        }

        let release = self
            .handle
            .store
            .release(&request.app, &request.release)
            .map_err(not_found)?;

        // Issue 1054: one release in full has its places and vars, as a
        // start would resolve them now.

        let listing = release_listing(&release.app, &release.id, &release.spec, &self.handle);
        let mut message = release_message(release, &self.handle);
        message.places = listing.places;
        message.vars = listing.vars;
        message.named_error = listing.error;
        Ok(Response::new(message))
    }

    async fn wait_release(
        &self,
        request: Request<pb::WaitReleaseRequest>,
    ) -> Result<Response<pb::Release>, Status> {
        let request = request.into_inner();
        let mut states = Vec::new();

        for name in &request.states {
            states.push(
                name.parse::<ReleaseState>()
                    .map_err(Status::invalid_argument)?,
            );
        }

        if states.is_empty() {
            states = vec![ReleaseState::Ready, ReleaseState::Failed];
        }

        let deadline = tokio::time::Instant::now()
            + Duration::from_millis(if request.timeout_ms == 0 {
                300_000
            } else {
                request.timeout_ms
            });

        loop {
            let release = self
                .handle
                .store
                .release(&request.app, &request.release)
                .map_err(not_found)?;

            if states.contains(&release.state) {
                return Ok(Response::new(release_message(release, &self.handle)));
            }

            if tokio::time::Instant::now() >= deadline {
                return Err(Status::deadline_exceeded(format!(
                    "{}@{} is {} after the timeout",
                    request.app, request.release, release.state
                )));
            }

            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn rollback(
        &self,
        request: Request<pb::RollbackRequest>,
    ) -> Result<Response<pb::Release>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Rollback {
                app: request.into_inner().app,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let release = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(moved_message(release, &self.handle)))
    }

    async fn drain_release(
        &self,
        request: Request<pb::DrainReleaseRequest>,
    ) -> Result<Response<pb::Release>, Status> {
        let request = request.into_inner();
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Drain {
                app: request.app,
                id: request.release,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let release = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(release_message(release, &self.handle)))
    }

    type TailLogsStream = LogStream;

    async fn tail_logs(
        &self,
        request: Request<pb::TailLogsRequest>,
    ) -> Result<Response<LogStream>, Status> {
        let request = request.into_inner();
        let locations = &self.handle.info.locations;

        // The access log, the edge's and the daemon's are one file each;
        // a release's output is its host's file, the current release's
        // when none is named.

        let (app, release, path) = if !request.service.is_empty() {
            // Section 9.17: a service's output is one file, every instance's.

            // A node's is named by itself, and a project's as APP/NAME.

            let path = match request.service.split_once('/') {
                Some((app, name)) => {
                    let known = self
                        .handle
                        .info
                        .services
                        .lock()
                        .expect("services poisoned")
                        .iter()
                        .any(|status| status.name == request.service);

                    known.then(|| locations.app_service_log(app, name))
                }
                None => self
                    .handle
                    .store
                    .services()
                    .map_err(internal)?
                    .iter()
                    .any(|stored| stored.name == request.service)
                    .then(|| locations.service_log(&request.service)),
            };

            let Some(path) = path else {
                return Err(Status::not_found(format!(
                    "there is no service named {}",
                    request.service
                )));
            };

            (String::new(), String::new(), path)
        } else if request.edge {
            (String::new(), String::new(), locations.edge_log())
        } else if request.daemon {
            (String::new(), String::new(), locations.daemon_log())
        } else if request.access {
            // Section 11.2: a virtual host may name a file of its own.

            let own = if request.host.is_empty() {
                None
            } else {
                self.handle
                    .store
                    .hosts()
                    .map_err(internal)?
                    .into_iter()
                    .find(|(name, _)| *name == request.host)
                    .ok_or_else(|| {
                        Status::not_found(format!("no virtual host named {}", request.host))
                    })?
                    .1
                    .access_log_file
            };

            let path = own.map_or_else(
                || locations.access_log(),
                |file| locations.logs.path.join(file),
            );
            (String::new(), String::new(), path)
        } else {
            if request.app.is_empty() {
                return Err(Status::invalid_argument(
                    "name an application, or ask for the access log; only a development \
                     run's application can be left out",
                ));
            }

            let app = self.handle.store.app(&request.app).map_err(not_found)?;

            let release = if request.release.is_empty() {
                app.current.clone().ok_or_else(|| {
                    Status::failed_precondition(format!("{} has no current release", app.name))
                })?
            } else {
                self.handle
                    .store
                    .release(&app.name, &request.release)
                    .map_err(not_found)?
                    .id
            };

            let path = locations.release_log(&app.name, &release);
            (app.name, release, path)
        };

        if !request.follow && !path.exists() {
            return Err(Status::not_found(crate::logs::missing(&path)));
        }

        let lines = crate::logs::tail(path, request.lines as usize, request.follow);
        let stream =
            tokio_stream::StreamExt::map(lines, move |line| Ok(line.into_message(&app, &release)));
        Ok(Response::new(Box::pin(stream)))
    }

    type RunCommandStream = CommandStream;
    type OpenDetourStream = DetourStream;

    async fn open_detour(
        &self,
        request: Request<pb::OpenDetourRequest>,
    ) -> Result<Response<DetourStream>, Status> {
        let opening = crate::detours::Opening::from_message(request.into_inner())
            .map_err(Status::invalid_argument)?;

        // Section 9.13: the daemon's edge has to reach the run's socket,
        // which is tried here, outside the daemon's loop.

        tokio::net::UnixStream::connect(&opening.socket)
            .await
            .map_err(|error| {
                Status::failed_precondition(format!(
                    "the daemon cannot reach the detour's socket {}: {error}",
                    opening.socket.display()
                ))
            })?;

        // The daemon keeps the only sender, so the stream ends when it
        // closes the detour; the stream's end closes it too.

        let (updates, received) = tokio::sync::mpsc::channel(16);
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::OpenDetour {
                opening,
                updates,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let (_, serial) = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;

        let closer = DetourCloser {
            commands: self.handle.commands.clone(),
            serial,
        };
        let stream = tokio_stream::StreamExt::map(
            tokio_stream::wrappers::ReceiverStream::new(received),
            move |message| {
                let _ = &closer;
                message
            },
        );
        Ok(Response::new(Box::pin(stream)))
    }

    async fn run_command(
        &self,
        request: Request<pb::RunCommandRequest>,
    ) -> Result<Response<CommandStream>, Status> {
        let requested_by = requested_by(&request);
        let request = request.into_inner();
        let detach = request.detach;
        let stop_timeout = crate::commands::requested_stop_timeout(&request);
        let app = request.app.clone();
        let release = self.current_release(&app, &request.release)?;
        let command = crate::commands::CommandRequest::from_message(request)
            .map_err(Status::invalid_argument)?;

        // Section 9.12: the daemon resolves what the release runs with,
        // then the command runs here, outside the daemon's loop, for as
        // long as it takes.

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::PrepareCommand {
                app,
                id: release,
                request: command,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let mut prepared = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;

        if let Some(grace) = stop_timeout {
            prepared.stop_timeout = grace;
        }

        // Issue 688: a detached run is started under a relay of its own
        // and answered with its id at once.

        if detach {
            let executable = crate::daemon::running_executable().map_err(internal)?;
            let release = prepared.release.clone();
            let run = self
                .handle
                .runs
                .start_detached(prepared, crate::runs::MANUAL, &requested_by, &executable)
                .await
                .map_err(Status::failed_precondition)?;
            let started = pb::CommandOutput {
                release,
                run,
                detached: true,
                message: format!("started as run {run}"),
                ok: true,
                ..Default::default()
            };
            let stream = tokio_stream::once(Ok(started));
            return Ok(Response::new(Box::pin(stream)));
        }

        let output = self
            .handle
            .underway
            .run(
                prepared,
                std::sync::Arc::new(
                    self.handle
                        .runs
                        .recorded(crate::runs::MANUAL, &requested_by),
                ),
            )
            .map_err(Status::failed_precondition)?;
        let stream =
            tokio_stream::StreamExt::map(tokio_stream::wrappers::ReceiverStream::new(output), Ok);
        Ok(Response::new(Box::pin(stream)))
    }

    async fn list_conditions(
        &self,
        request: Request<pb::ListConditionsRequest>,
    ) -> Result<Response<pb::ListConditionsResponse>, Status> {
        let name = request.into_inner().name;
        let conditions: Vec<pb::ConditionStatus> = self
            .handle
            .info
            .conditions
            .lock()
            .expect("conditions poisoned")
            .iter()
            .filter(|status| name.is_empty() || status.name == name)
            .map(condition_message)
            .collect();

        if !name.is_empty() && conditions.is_empty() {
            return Err(Status::not_found(format!("no condition named {name}")));
        }

        Ok(Response::new(pb::ListConditionsResponse { conditions }))
    }

    async fn list_command_runs(
        &self,
        request: Request<pb::ListCommandRunsRequest>,
    ) -> Result<Response<pb::ListCommandRunsResponse>, Status> {
        let request = request.into_inner();
        self.handle.store.app(&request.app).map_err(not_found)?;
        let name = (!request.name.is_empty()).then_some(request.name.as_str());
        let runs = self
            .handle
            .store
            .runs(&request.app, name)
            .map_err(internal)?
            .iter()
            .map(run_message)
            .collect();

        Ok(Response::new(pb::ListCommandRunsResponse { runs }))
    }

    async fn get_command_run(
        &self,
        request: Request<pb::GetCommandRunRequest>,
    ) -> Result<Response<pb::CommandRunRecord>, Status> {
        let run = self
            .handle
            .store
            .run(request.into_inner().run)
            .map_err(not_found)?;
        Ok(Response::new(run_message(&run)))
    }

    type TailCommandRunStream = LogStream;

    async fn tail_command_run(
        &self,
        request: Request<pb::TailCommandRunRequest>,
    ) -> Result<Response<LogStream>, Status> {
        let request = request.into_inner();
        let run = self.handle.store.run(request.run).map_err(not_found)?;
        let path = self.handle.runs.log_path(&run.app, &run.name, run.id);

        if !path.exists() {
            return Err(Status::not_found(crate::logs::missing(&path)));
        }

        // Followed, the lines come until the run has ended and its last
        // line has been read.

        let follow = request.follow && run.under_way();
        let mut lines = crate::logs::tail(path, request.lines as usize, follow);
        let (sender, receiver) = tokio::sync::mpsc::channel(256);
        let store = std::sync::Arc::clone(&self.handle.store);
        let (app, release) = (run.app.clone(), run.release.clone());

        tokio::spawn(async move {
            let mut ended_at: Option<tokio::time::Instant> = None;
            let mut check = tokio::time::interval(std::time::Duration::from_millis(250));

            loop {
                tokio::select! {
                    line = tokio_stream::StreamExt::next(&mut lines) => {
                        let Some(line) = line else {
                            return;
                        };

                        let message = line.into_message(&app, &release);

                        if sender.send(Ok(message)).await.is_err() {
                            return;
                        }
                    }
                    _ = check.tick(), if follow => {
                        if let Some(at) = ended_at {
                            if at.elapsed() >= std::time::Duration::from_secs(1) {
                                return;
                            }
                        } else if store.run(run.id).map(|run| !run.under_way()).unwrap_or(true) {
                            ended_at = Some(tokio::time::Instant::now());
                        }
                    }
                }
            }
        });

        Ok(Response::new(Box::pin(
            tokio_stream::wrappers::ReceiverStream::new(receiver),
        )))
    }

    async fn stop_command_run(
        &self,
        request: Request<pb::StopCommandRunRequest>,
    ) -> Result<Response<pb::CommandRunRecord>, Status> {
        let requested_by = requested_by(&request);
        let id = request.into_inner().run;
        let run = self.handle.store.run(id).map_err(not_found)?;

        if !run.under_way() {
            return Err(Status::failed_precondition(format!(
                "run {id} has ended: it {}",
                run.message
            )));
        }

        let why = format!("{requested_by} stopped it");
        let told = self.handle.runs.stop(id, &why) || self.handle.underway.stop_run(id, &why);

        if !told {
            return Err(Status::failed_precondition(format!(
                "run {id} is not one this daemon is running"
            )));
        }

        let run = self.handle.store.run(id).map_err(not_found)?;
        Ok(Response::new(run_message(&run)))
    }

    async fn list_commands(
        &self,
        request: Request<pb::ListCommandsRequest>,
    ) -> Result<Response<pb::ListCommandsResponse>, Status> {
        let request = request.into_inner();
        let release = self.current_release(&request.app, &request.release)?;
        let spec = self
            .handle
            .store
            .release(&request.app, &release)
            .map_err(not_found)?
            .spec;
        let runs: BTreeMap<String, crate::model::CommandRun> = self
            .handle
            .store
            .command_runs(&request.app)
            .map_err(internal)?
            .into_iter()
            .collect();

        let commands = spec
            .commands
            .iter()
            .map(|command| crate::commands::info(command, runs.get(&command.name)))
            .collect();

        Ok(Response::new(pb::ListCommandsResponse {
            app: request.app,
            release,
            commands,
        }))
    }

    async fn reopen_logs(
        &self,
        request: Request<pb::ReopenLogsRequest>,
    ) -> Result<Response<pb::ReopenLogsResponse>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::ReopenLogs {
                workers: request.into_inner().workers,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let reopened = done_rx.await.map_err(|_| Status::unavailable(STOPPING))?;
        Ok(Response::new(pb::ReopenLogsResponse {
            edge: reopened.edge,
            hosts: reopened.hosts,
        }))
    }

    async fn list_logs(
        &self,
        _: Request<pb::ListLogsRequest>,
    ) -> Result<Response<pb::ListLogsResponse>, Status> {
        let existing = crate::log_files::Existing::read(&self.handle.store).map_err(internal)?;
        let directory = self.handle.info.locations.logs.path.clone();
        let report = tokio::task::spawn_blocking(move || {
            crate::log_files::report(&directory, Some(&existing))
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?
        .map_err(|error| Status::internal(format!("reading the log directory: {error}")))?;

        Ok(Response::new(report))
    }

    async fn truncate_logs(
        &self,
        request: Request<pb::TruncateLogsRequest>,
    ) -> Result<Response<pb::TruncateLogsResponse>, Status> {
        let request = request.into_inner();
        let target = request.target.unwrap_or_default();
        let keep = request.keep;
        let existing = crate::log_files::Existing::read(&self.handle.store).map_err(internal)?;
        let directory = self.handle.info.locations.logs.path.clone();

        if request.dry_run {
            let plan = tokio::task::spawn_blocking(move || {
                crate::log_files::plan_truncate(&directory, Some(&existing), &target, keep)
            })
            .await
            .map_err(|error| Status::internal(error.to_string()))?
            .map_err(Status::failed_precondition)?;

            return Ok(Response::new(plan));
        }

        // A task of its own carries the cut to its end: a caller that
        // goes away must not leave files held against rotation.

        let handle = self.handle.clone();

        tokio::spawn(truncate_logs(handle, directory, existing, target, keep))
            .await
            .map_err(|error| Status::internal(error.to_string()))?
            .map(Response::new)
    }

    async fn rotate_logs(
        &self,
        request: Request<pb::RotateLogsRequest>,
    ) -> Result<Response<pb::RotateLogsResponse>, Status> {
        let target = request.into_inner().target.unwrap_or_default();
        let existing = crate::log_files::Existing::read(&self.handle.store).map_err(internal)?;
        let directory = self.handle.info.locations.logs.path.clone();
        let selected = tokio::task::spawn_blocking(move || {
            let logs = crate::log_files::list(&directory, Some(&existing))
                .map_err(|error| format!("reading the log directory: {error}"))?;

            crate::log_files::select_for_rotation(&logs, &target).map(|selected| {
                selected
                    .iter()
                    .map(|log| (log.name.clone(), log.size, directory.join(&log.name)))
                    .collect::<Vec<_>>()
            })
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?
        .map_err(Status::failed_precondition)?;

        let sizes: std::collections::HashMap<String, u64> = selected
            .iter()
            .map(|(name, size, _)| (name.clone(), *size))
            .collect();
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::RotateLogs {
                logs: selected
                    .into_iter()
                    .map(|(name, _, path)| (name, path))
                    .collect(),
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let rotated = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;

        Ok(Response::new(pb::RotateLogsResponse {
            logs: rotated
                .into_iter()
                .map(|log| pb::RotatedLog {
                    size: sizes.get(&log.name).copied().unwrap_or_default(),
                    error: log.archive.as_ref().err().cloned().unwrap_or_default(),
                    archive: log.archive.unwrap_or_default(),
                    name: log.name,
                })
                .collect(),
        }))
    }

    async fn prune_logs(
        &self,
        request: Request<pb::PruneLogsRequest>,
    ) -> Result<Response<pb::PruneLogsResponse>, Status> {
        let request = request.into_inner();
        let rules = crate::log_files::PruneRules {
            keep: request.keep,
            older_than: older_than(request.older_than_s),
            orphaned: request.orphaned,
        };

        if rules.keep.is_none() && rules.older_than.is_none() && !rules.orphaned {
            return Err(Status::invalid_argument(
                "name what to prune: --keep, --older-than or --orphaned",
            ));
        }

        let store = self.handle.store.clone();
        let existing = crate::log_files::Existing::read(&store).map_err(internal)?;
        let directory = self.handle.info.locations.logs.path.clone();
        let dry_run = request.dry_run;
        let events = self.handle.events.clone();

        // The store is read again after the listing, so a log whose
        // release was created in between is not taken for an orphan.

        let answer = tokio::task::spawn_blocking(move || -> Result<_, Status> {
            let logs = crate::log_files::list(&directory, Some(&existing))
                .map_err(|error| Status::internal(format!("reading the log directory: {error}")))?;
            let latest = crate::log_files::Existing::read(&store).map_err(internal)?;
            let mut removed = crate::log_files::plan_prune(&logs, &rules, Some(&latest));

            if !dry_run {
                crate::log_files::carry_out_prune(&directory, &mut removed);
            }

            Ok(crate::log_files::prune_answer(removed, dry_run))
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))??;

        if !dry_run && !answer.removed.is_empty() {
            events.emit(
                "logs.pruned",
                "logs",
                "info",
                &format!(
                    "pruned {} file{}, freeing {}",
                    answer.removed.len(),
                    if answer.removed.len() == 1 { "" } else { "s" },
                    crate::disk::human_size(answer.freed)
                ),
            );
        }

        Ok(Response::new(answer))
    }

    async fn store_source(
        &self,
        request: Request<tonic::Streaming<pb::StoreSourceRequest>>,
    ) -> Result<Response<pb::StoredSource>, Status> {
        use pb::store_source_request::Part;

        let mut stream = request.into_inner();

        let Some(Part::Header(header)) = stream.message().await?.and_then(|first| first.part)
        else {
            return Err(Status::invalid_argument(
                "the first message of a source's upload names it: the application, the \
                 archive's digest and its size",
            ));
        };

        if !crate::model::valid_name(&header.app) {
            return Err(Status::invalid_argument(format!(
                "{:?} is not a valid application name: lowercase letters, digits and hyphens, up to 63 characters",
                header.app
            )));
        }

        let sources = self.sources()?;
        crate::sources::digest_hex(&header.digest).map_err(Status::invalid_argument)?;

        // A source the daemon holds is not stored again, and one that
        // is only asked after is not stored at all.

        if let Some(held) = sources.held(&header.app, &header.digest) {
            sources.touch(&held);
            return Ok(Response::new(self.stored_source(&held, false)));
        }

        if header.check {
            return Ok(Response::new(pb::StoredSource {
                app: header.app,
                digest: header.digest,
                ..Default::default()
            }));
        }

        let limit = self
            .handle
            .info
            .max_source_size
            .load(std::sync::atomic::Ordering::Relaxed);
        let refused = |refusal: crate::sources::Refusal| match refusal {
            crate::sources::Refusal::Invalid(why) => Status::invalid_argument(why),
            crate::sources::Refusal::TooLarge(why) => Status::resource_exhausted(why),
            crate::sources::Refusal::Failed(why) => Status::internal(why),
        };

        // The archive is written, and then unpacked, off the async
        // workers. An upload that ends early, by a refusal or because
        // its caller went away, drops what it wrote.

        let mut incoming = {
            let (app, digest) = (header.app.clone(), header.digest.clone());

            tokio::task::spawn_blocking(move || sources.begin(&app, &digest, header.size, limit))
                .await
                .map_err(internal)?
                .map_err(refused)?
        };

        while let Some(message) = stream.message().await? {
            let Some(Part::Chunk(chunk)) = message.part else {
                return Err(Status::invalid_argument(
                    "a source's upload has one header, its first message",
                ));
            };

            incoming = tokio::task::spawn_blocking(move || {
                incoming.write(&chunk)?;
                Ok(incoming)
            })
            .await
            .map_err(internal)?
            .map_err(refused)?;
        }

        let packed_from = header.packed_from.clone();
        let (stored, new) = tokio::task::spawn_blocking(move || incoming.finish(&packed_from))
            .await
            .map_err(internal)?
            .map_err(refused)?;

        if new {
            self.handle.events.emit(
                "source.stored",
                &stored.app,
                "info",
                &format!(
                    "{}: {} file(s), {}{}",
                    stored.record.digest,
                    stored.record.files,
                    muru_config::format_size_approx(stored.record.bytes),
                    if stored.record.packed_from.is_empty() {
                        String::new()
                    } else {
                        format!(", packed from {}", stored.record.packed_from)
                    }
                ),
            );
        }

        Ok(Response::new(self.stored_source(&stored, new)))
    }

    async fn list_stored_sources(
        &self,
        request: Request<pb::ListStoredSourcesRequest>,
    ) -> Result<Response<pb::ListStoredSourcesResponse>, Status> {
        let request = request.into_inner();
        let sources = self.sources()?;

        let apps = if request.app.is_empty() {
            sources.apps()
        } else {
            vec![request.app]
        };

        let mut listed: Vec<pb::StoredSource> = apps
            .iter()
            .flat_map(|app| sources.of(app))
            .map(|stored| self.stored_source(&stored, false))
            .collect();

        // Walking the trees is done off the async workers.

        let listed = tokio::task::spawn_blocking(move || {
            for source in &mut listed {
                source.disk_bytes = crate::disk::measure(std::path::Path::new(&source.path))
                    .map_or(0, |disk| disk.used);
            }

            listed
        })
        .await
        .map_err(internal)?;

        Ok(Response::new(pb::ListStoredSourcesResponse {
            sources: listed,
            directory: sources.root().display().to_string(),
            max_size: self
                .handle
                .info
                .max_source_size
                .load(std::sync::atomic::Ordering::Relaxed),
        }))
    }

    async fn list_cache(
        &self,
        _: Request<pb::ListCacheRequest>,
    ) -> Result<Response<pb::ListCacheResponse>, Status> {
        let releases = self.handle.store.releases(None).map_err(internal)?;
        let locations = self.handle.info.locations.clone();

        let answer =
            tokio::task::spawn_blocking(move || crate::cache::state_report(&locations, &releases))
                .await
                .map_err(internal)?;

        Ok(Response::new(answer))
    }

    async fn set_secret(
        &self,
        request: Request<pb::SetSecretRequest>,
    ) -> Result<Response<pb::Secret>, Status> {
        use pb::set_secret_request::Target;

        let request = request.into_inner();

        let target = match request.target {
            Some(Target::Stored(stored)) => crate::secret_admin::Target::of(Some(stored), None),
            Some(Target::Named(named)) => crate::secret_admin::Target::of(None, Some(named)),
            None => crate::secret_admin::Target::of(None, None),
        }?;

        let state = Arc::clone(&self.handle.store);
        let provisioning = self.handle.info.provisioning.clone();

        let (found, answer) = tokio::task::spawn_blocking(move || {
            crate::secret_admin::set(&state, &provisioning, &target, &request.value)
        })
        .await
        .map_err(internal)??;

        // Section 11.5: the change is an event that names the store and
        // the key, and never the value.

        self.handle.events.emit(
            "secret.set",
            &found.store.name,
            "notice",
            &format!("the secret {} was set", found.label()),
        );

        Ok(Response::new(answer))
    }

    async fn remove_secret(
        &self,
        request: Request<pb::RemoveSecretRequest>,
    ) -> Result<Response<pb::Secret>, Status> {
        use pb::remove_secret_request::Target;

        let target = match request.into_inner().target {
            Some(Target::Stored(stored)) => crate::secret_admin::Target::of(Some(stored), None),
            Some(Target::Named(named)) => crate::secret_admin::Target::of(None, Some(named)),
            None => crate::secret_admin::Target::of(None, None),
        }?;

        let state = Arc::clone(&self.handle.store);
        let provisioning = self.handle.info.provisioning.clone();

        let (found, answer) = tokio::task::spawn_blocking(move || {
            crate::secret_admin::remove(&state, &provisioning, &target)
        })
        .await
        .map_err(internal)??;

        self.handle.events.emit(
            "secret.removed",
            &found.store.name,
            "notice",
            &format!("the secret {} was removed", found.label()),
        );

        Ok(Response::new(answer))
    }

    async fn list_secrets(
        &self,
        request: Request<pb::ListSecretsRequest>,
    ) -> Result<Response<pb::ListSecretsResponse>, Status> {
        use pb::list_secrets_request::Scope;

        let scope = match request.into_inner().scope {
            Some(Scope::Store(store)) => crate::secret_admin::Scope::Store(store),
            Some(Scope::App(app)) => crate::secret_admin::Scope::App(app),
            None => {
                return Err(Status::invalid_argument("name a store or an application"));
            }
        };

        let state = Arc::clone(&self.handle.store);
        let provisioning = self.handle.info.provisioning.clone();

        let secrets = tokio::task::spawn_blocking(move || {
            crate::secret_admin::list(&state, &provisioning, &scope)
        })
        .await
        .map_err(internal)??;

        Ok(Response::new(pb::ListSecretsResponse { secrets }))
    }

    async fn list_certificates(
        &self,
        _: Request<pb::ListCertificatesRequest>,
    ) -> Result<Response<pb::ListCertificatesResponse>, Status> {
        let (store, system, uses) = self.certificate_uses()?;

        let answer = tokio::task::spawn_blocking(move || pb::ListCertificatesResponse {
            directory: store.dir().display().to_string(),
            certificates: store.list(&uses, system),
        })
        .await
        .map_err(internal)?;

        Ok(Response::new(answer))
    }

    async fn put_certificate(
        &self,
        request: Request<pb::PutCertificateRequest>,
    ) -> Result<Response<pb::PutCertificateResponse>, Status> {
        let request = request.into_inner();
        let (store, system, uses) = self.certificate_uses()?;
        let name = request.name.clone();

        let authority = tokio::task::spawn_blocking(move || {
            if request.certificate_pem.is_empty() && request.key_pem.is_empty() {
                store.create(&request.name, &request.names).map(Some)
            } else {
                store
                    .add(&request.name, &request.certificate_pem, &request.key_pem)
                    .map(|()| None)
            }
        })
        .await
        .map_err(internal)?
        .map_err(|error| Status::failed_precondition(format!("{error:#}")))?;

        // The edge is given a changed entry as it is a renewed one.

        let mut notes = Vec::new();

        if crate::certs::named_by(&uses, &name).is_some() {
            let changes = self
                .refresh_certificates()
                .await
                .map_err(Status::unavailable)?;

            if let Some(error) = changes.refused {
                notes.push(format!("the edge keeps the certificate it had: {error}"));
            } else if !changes.renewed.is_empty() {
                notes.push(format!(
                    "the edge has the certificate of {}",
                    changes.renewed.join(", ")
                ));
            }
        }

        let (store, _, _) = self.certificate_uses()?;

        let certificate = store
            .list(&uses, system)
            .into_iter()
            .find(|listed| listed.name == name);

        Ok(Response::new(pb::PutCertificateResponse {
            certificate,
            authority: match authority {
                Some(crate::certs::Authority::Mkcert(root)) => root.display().to_string(),
                _ => String::new(),
            },
            notes,
        }))
    }

    async fn remove_certificate(
        &self,
        request: Request<pb::RemoveCertificateRequest>,
    ) -> Result<Response<pb::RemoveCertificateResponse>, Status> {
        let name = request.into_inner().name;
        let (store, _, uses) = self.certificate_uses()?;

        if let Some(named) = crate::certs::named_by(&uses, &name) {
            return Err(Status::failed_precondition(format!(
                "the certificate {name} is named by {named}; name another there first"
            )));
        }

        let removed = name.clone();

        tokio::task::spawn_blocking(move || store.remove(&removed))
            .await
            .map_err(internal)?
            .map_err(|error| Status::failed_precondition(format!("{error:#}")))?;

        Ok(Response::new(pb::RemoveCertificateResponse { name }))
    }

    async fn prune_cache(
        &self,
        request: Request<pb::PruneCacheRequest>,
    ) -> Result<Response<pb::RemoveCacheResponse>, Status> {
        let request = request.into_inner();
        let named = |text: String| (!text.is_empty()).then_some(text);
        let (version, tag) = (named(request.version), named(request.tag));

        // Issue 1257: the uv caches are cleaned too when asked, of the
        // packages no kept release's lock names or whole.

        let whole = match request.uv.as_str() {
            "" => None,
            "packages" => Some(false),
            "all" => Some(true),
            other => {
                return Err(Status::invalid_argument(format!(
                    "the uv caches are cleaned of \"packages\" or \"all\", not {other:?}"
                )));
            }
        };

        if whole.is_some() && (version.is_some() || tag.is_some()) {
            return Err(Status::invalid_argument(
                "the uv caches are not cleaned by a prune of one version or tag",
            ));
        }

        let mut answer = self
            .prune_cache_for(crate::cache::Why::ByHand, version, tag, request.dry_run)
            .await?;

        if let Some(whole) = whole {
            for cache in crate::uv_cache::names(&self.handle.info.locations.state.path) {
                let why = crate::uv_cache::Why::ByHand;

                if let Some(entry) = self.uv_clean(&cache, whole, why, request.dry_run).await {
                    answer.freed += entry.freed;
                    answer.removed.push(entry);
                }
            }
        }

        Ok(Response::new(answer))
    }

    async fn clear_cache(
        &self,
        request: Request<pb::ClearCacheRequest>,
    ) -> Result<Response<pb::RemoveCacheResponse>, Status> {
        let dry_run = request.into_inner().dry_run;
        let releases = self.handle.store.releases(None).map_err(internal)?;
        let locations = self.handle.info.locations.clone();

        let answer = tokio::task::spawn_blocking(move || {
            crate::cache::clear_state(&locations, &releases, dry_run)
        })
        .await
        .map_err(internal)?;

        Ok(Response::new(answer))
    }

    async fn get_metrics(
        &self,
        _: Request<pb::GetMetricsRequest>,
    ) -> Result<Response<pb::MetricsText>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Metrics { done: done_tx })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let text = done_rx.await.map_err(|_| Status::unavailable(STOPPING))?;
        Ok(Response::new(pb::MetricsText { text }))
    }

    async fn get_history(
        &self,
        request: Request<pb::GetHistoryRequest>,
    ) -> Result<Response<pb::History>, Status> {
        crate::history::answer(&self.handle.history, &request.into_inner()).map(Response::new)
    }

    type WatchHistoryStream = crate::history::PointStream;

    async fn watch_history(
        &self,
        request: Request<pb::WatchHistoryRequest>,
    ) -> Result<Response<Self::WatchHistoryStream>, Status> {
        Ok(Response::new(crate::history::watch(
            Arc::clone(&self.handle.history),
            &request.into_inner(),
        )))
    }

    async fn list_web_sockets(
        &self,
        request: Request<pb::ListWebSocketsRequest>,
    ) -> Result<Response<pb::WebSocketList>, Status> {
        let request = request.into_inner();
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::WebSockets {
                app: request.app,
                limit: request.limit,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let report = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(|error| Status::unavailable(error.to_string()))?;
        let mut list = muru_edge::endpoints::admin_list(report);

        if request.detail {
            crate::in_worker::of_websockets(&mut list, |app, release| {
                self.bookkeeping(app, release)
            })
            .await;
        }

        Ok(Response::new(list))
    }

    async fn get_request(
        &self,
        _request: Request<pb::GetRequestRequest>,
    ) -> Result<Response<pb::RequestRecord>, Status> {
        Err(Status::failed_precondition(
            "the daemon keeps no request records: only muructl run in development mode does",
        ))
    }

    async fn list_requests(
        &self,
        request: Request<pb::ListRequestsRequest>,
    ) -> Result<Response<pb::RequestList>, Status> {
        let request = request.into_inner();
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Requests {
                app: request.app,
                limit: request.limit,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let report = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(|error| Status::unavailable(error.to_string()))?;
        let mut list = muru_edge::requests::admin_list(report);

        if request.detail {
            crate::in_worker::of_requests(&mut list, |app, release| self.bookkeeping(app, release))
                .await;
        }

        Ok(Response::new(list))
    }

    type WatchRequestsStream = RequestBatches;

    async fn watch_requests(
        &self,
        request: Request<pb::WatchRequestsRequest>,
    ) -> Result<Response<Self::WatchRequestsStream>, Status> {
        let request = request.into_inner();

        // The edge would refuse it too, but only once it is asked, and
        // the daemon asks it again after each replacement. A name that
        // nothing defines is refused here alone, so that a stream which
        // is running is never ended for one.

        let watch =
            muru_edge::finished::Watch::parse(&request).map_err(Status::invalid_argument)?;

        watch
            .refuse_strict(&self.filters().defined())
            .map_err(Status::failed_precondition)?;
        let (batches, received) = tokio::sync::mpsc::channel(4);
        self.handle
            .commands
            .send(Command::WatchRequests { request, batches })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;

        let stream = futures::stream::unfold(received, |mut received| async move {
            received.recv().await.map(|batch| (Ok(batch), received))
        });

        Ok(Response::new(Box::pin(stream)))
    }

    async fn list_request_filters(
        &self,
        request: Request<pb::ListRequestFiltersRequest>,
    ) -> Result<Response<pb::ListRequestFiltersResponse>, Status> {
        let app = request.into_inner().app;

        if !app.is_empty() {
            self.handle
                .store
                .app(&app)
                .map_err(|_| Status::not_found(format!("no application named {app}")))?;
        }

        Ok(Response::new(self.filters().listed(&app)))
    }

    async fn reload_config(
        &self,
        _: Request<pb::ReloadConfigRequest>,
    ) -> Result<Response<pb::ReloadConfigResponse>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Reload { done: done_tx })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let reloaded = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(pb::ReloadConfigResponse {
            message: reloaded.message,
            stale: reloaded.stale,
            notes: reloaded.classes.notes,
            warnings: reloaded
                .classes
                .warnings
                .into_iter()
                .chain(reloaded.filters)
                .collect(),
        }))
    }

    async fn plan_reload(
        &self,
        request: Request<pb::PlanReloadRequest>,
    ) -> Result<Response<pb::PlanReloadResponse>, Status> {
        let store = &self.handle.store;
        let request = request.into_inner();
        let taking = crate::clients::taking_requests(store, &[]);
        let file = request.client_classes;
        let change = crate::clients::node_change(
            &taking,
            &self.node_classes(),
            &taking,
            &crate::clients::node_names(&file, store, &[]),
        );
        let mut warnings = change.warnings;
        let mut notes = change.notes;

        // Section 11.2: what the file's lists and what is served would
        // name that nothing defines.

        if let Some(rules) = request.filters {
            let file = crate::filters::File::from_message(&rules);
            let after = crate::filters::Filters::on_node(&file, store, &[]);

            if let Some(circle) = after.node_circle() {
                return Err(Status::failed_precondition(circle));
            }

            let before = self.filters();
            warnings.extend(after.warnings(&before, true));
            notes.extend(after.notes(&before));
        }

        Ok(Response::new(pb::PlanReloadResponse { notes, warnings }))
    }

    async fn list_events(
        &self,
        request: Request<pb::ListEventsRequest>,
    ) -> Result<Response<pb::ListEventsResponse>, Status> {
        let request = request.into_inner();

        let limit = if request.limit == 0 {
            100
        } else {
            request.limit as usize
        };
        let store = &self.handle.store;

        let filter = crate::events::EventFilter::from_request(request.filter)
            .map_err(Status::invalid_argument)?;

        // The newest when a count of them is asked for, as a log's tail
        // reads; otherwise the first after the sequence, to page forward.

        let events = if request.last > 0 {
            store.events_latest_matching(request.after, request.last as usize, &filter)
        } else {
            store.events_after_matching(request.after, limit, &filter)
        }
        .map_err(internal)?;

        // Issue 1256: a reader that goes on from a number whose
        // successors retention has removed is told which have gone, and so
        // is one that asks for a period starting before the oldest kept
        // (issue 511).

        let removed = match request.after {
            0 => {
                let oldest = store.events_after(0, 1).map_err(internal)?;
                filter.removed_since(
                    oldest
                        .first()
                        .map(|event| (event.sequence, event.time_unix_ms)),
                )
            }
            after => store.events_removed_after(after).map_err(internal)?,
        };

        let (past_retention_first, past_retention_last) = removed.unwrap_or((0, 0));

        Ok(Response::new(pb::ListEventsResponse {
            events: events.into_iter().map(event_message).collect(),
            past_retention_first,
            past_retention_last,
        }))
    }

    type WatchEventsStream = EventStream;

    async fn watch_events(
        &self,
        request: Request<pb::WatchEventsRequest>,
    ) -> Result<Response<EventStream>, Status> {
        let request = request.into_inner();
        let filter = crate::events::EventFilter::from_request(request.filter)
            .map_err(Status::invalid_argument)?;
        let watch = self
            .handle
            .events
            .watch(request.after, request.last as usize, filter);
        let stream =
            tokio_stream::StreamExt::map(watch, |event| event.map(event_message).map_err(internal));

        Ok(Response::new(Box::pin(stream)))
    }

    async fn debug(
        &self,
        request: Request<pb::DebugRequest>,
    ) -> Result<Response<pb::DebugResponse>, Status> {
        let request = request.into_inner();
        refuse_host_request(&request.op).map_err(Status::invalid_argument)?;
        let release = self.current_release(&request.app, &request.release)?;

        let args: serde_json::Value = if request.args_json.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(&request.args_json)
                .map_err(|error| Status::invalid_argument(format!("args: {error}")))?
        };

        // Section 11.7: an operation over a period has the host wait for
        // it, and this waits for the host.

        let wait = args
            .get("timeout_s")
            .and_then(serde_json::Value::as_f64)
            .map_or(Duration::from_secs(20), |seconds| {
                Duration::from_secs_f64(seconds.clamp(0.0, 3600.0)) + Duration::from_secs(15)
            });
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Debug {
                app: request.app.clone(),
                id: release.clone(),
                op: request.op.clone(),
                worker: request
                    .worker
                    .map(|index| muru_common::worker::WorkerName::new(&request.group, index)),
                args,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let answered = tokio::time::timeout(wait, done_rx)
            .await
            .map_err(|_| {
                Status::deadline_exceeded(format!(
                    "the host did not answer in {} seconds",
                    wait.as_secs()
                ))
            })?
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;

        // Section 6.18: the import report of the host's load is the
        // store's, and stands without a worker to ask, as for a release
        // whose workers have not started.

        let host_json = if request.op == "imports" {
            self.handle
                .store
                .import_report(&request.app, &release)
                .map_err(internal)?
                .unwrap_or_default()
        } else {
            String::new()
        };

        let answered = match answered {
            Err(_) if request.op == "imports" && request.worker.is_none() => Vec::new(),
            answered => answered.map_err(Status::failed_precondition)?,
        };

        // Issue 1054: inspect leads with the release's places and vars
        // as a start would resolve them now.

        let listing = if request.op == "inspect" {
            self.handle
                .store
                .release(&request.app, &release)
                .map(|found| release_listing(&found.app, &found.id, &found.spec, &self.handle))
                .unwrap_or_default()
        } else {
            crate::places::Listing::default()
        };

        Ok(Response::new(pb::DebugResponse {
            places: listing.places,
            vars: listing.vars,
            named_error: listing.error,
            workers: answered
                .into_iter()
                .map(|reply| pb::WorkerDebug {
                    index: reply.index,
                    group: reply.group,
                    pid: reply.pid,
                    ok: reply.ok,
                    error: reply.error,
                    result_json: reply.result_json,
                })
                .collect(),
            release,
            host_json,
        }))
    }

    /// Section 10.14: every worker of a release replaced in turn by its
    /// host, which holds the marks.
    async fn restart_release(
        &self,
        request: Request<pb::RestartReleaseRequest>,
    ) -> Result<Response<pb::RestartReleaseResponse>, Status> {
        let request = request.into_inner();
        let release = self.current_release(&request.app, &request.release)?;

        // Section 9.9 (issue 393): a managed server has no host to ask,
        // and its instances are restarted by the daemon's supervisor.

        if self.is_managed(&request.app, &release) {
            return self.restart_servers(request, release).await;
        }

        if request.index.is_some() {
            return Err(Status::invalid_argument(format!(
                "release {}@{release} runs workers: one is named with --worker, and --index \
                 names an instance of a managed HTTP server",
                request.app
            )));
        }

        let marked = self
            .ask_host(
                &request.app,
                &release,
                "restart_all",
                serde_json::json!({ "group": request.group }),
            )
            .await?;

        // Its host says how far it has got, and nothing once it has
        // finished; a release that stops meanwhile has no restart either.

        if request.wait && !marked.is_empty() {
            let deadline = tokio::time::Instant::now() + restart_wait(request.wait_timeout_ms);

            while self.restart_of(&request.app, &release).is_some()
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(RESTART_POLL).await;
            }
        }

        Ok(Response::new(pb::RestartReleaseResponse {
            restart: self.restart_of(&request.app, &release),
            app: request.app,
            release,
            workers: marked,
            instances: false,
        }))
    }

    async fn cancel_restart(
        &self,
        request: Request<pb::CancelRestartRequest>,
    ) -> Result<Response<pb::RestartReleaseResponse>, Status> {
        let request = request.into_inner();
        let release = self.current_release(&request.app, &request.release)?;
        let instances = self.is_managed(&request.app, &release);

        let left = match instances {
            true => {
                self.ask_servers(&request.app, &release, true, None, false)
                    .await?
            }
            false => {
                self.ask_host(
                    &request.app,
                    &release,
                    "restart_cancel",
                    serde_json::json!({}),
                )
                .await?
            }
        };

        Ok(Response::new(pb::RestartReleaseResponse {
            restart: self.restart_of(&request.app, &release),
            app: request.app,
            release,
            workers: left,
            instances,
        }))
    }

    /// Section 11.9: a bundle holds the system's logs and configuration
    /// and leaves it, so making one is recorded, as the operations that
    /// reach into a worker are. The collection itself is the command's.
    async fn note_bundle(
        &self,
        request: Request<pb::NoteBundleRequest>,
    ) -> Result<Response<pb::NoteBundleResponse>, Status> {
        let request = request.into_inner();
        let (subject, message) = crate::diagnostics::bundle_event(&request);
        self.handle
            .events
            .emit("debug.bundle", &subject, "notice", &message);
        Ok(Response::new(pb::NoteBundleResponse {}))
    }

    async fn list_detours(
        &self,
        _: Request<pb::ListDetoursRequest>,
    ) -> Result<Response<pb::ListDetoursResponse>, Status> {
        Ok(Response::new(pb::ListDetoursResponse {
            detours: self.detours(),
        }))
    }

    async fn set_detour_traffic(
        &self,
        request: Request<pb::SetDetourTrafficRequest>,
    ) -> Result<Response<pb::Detour>, Status> {
        let request = request.into_inner();
        let traffic =
            crate::detours::Traffic::parse(&request.traffic).map_err(Status::invalid_argument)?;

        // Issue 909: the paths change only when some are given, or every
        // path is asked for again.

        let paths = if request.all_paths {
            Some(Vec::new())
        } else if request.paths.is_empty() {
            None
        } else {
            Some(crate::detours::scope_paths(&request.paths).map_err(Status::invalid_argument)?)
        };

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::SetDetourTraffic {
                app: request.app,
                release: request.release,
                traffic,
                until_unix_ms: request.until_unix_ms,
                paths,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let detour = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(detour))
    }

    async fn preview_release(
        &self,
        request: Request<pb::PreviewReleaseRequest>,
    ) -> Result<Response<pb::ReleasePreview>, Status> {
        let request = request.into_inner();
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::PreviewRelease {
                request,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let preview = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(preview))
    }

    async fn list_overlays(
        &self,
        _: Request<pb::ListOverlaysRequest>,
    ) -> Result<Response<pb::ListOverlaysResponse>, Status> {
        let store = &self.handle.store;
        let states: std::collections::HashMap<String, crate::model::OverlayState> = store
            .overlay_states()
            .map_err(internal)?
            .into_iter()
            .map(|state| (state.name.clone(), state))
            .collect();
        let now = crate::model::now_unix_ms();
        let conditions = self
            .handle
            .info
            .conditions
            .lock()
            .expect("conditions poisoned")
            .clone();
        let owners = store.ownership().map_err(internal)?;
        let overlays = store
            .overlays()
            .map_err(internal)?
            .into_iter()
            .map(|(name, overlay)| {
                let state = states.get(&name);
                let window = crate::overlays::window(&overlay, now);
                let condition = crate::overlays::condition(&overlay)
                    .unwrap_or_default()
                    .to_owned();
                let condition_state = conditions
                    .iter()
                    .find(|status| status.name == condition)
                    .map(|status| status.state.as_str().to_owned())
                    .unwrap_or_default();
                pb::OverlayInfo {
                    deployment: if crate::overlays::is_temporary(&name) {
                        String::new()
                    } else {
                        owner_of(&owners, Kind::Overlay, &name)
                    },
                    condition,
                    condition_state,
                    active: state.is_some_and(|state| state.active),
                    state: state.map(|state| state.source.clone()).unwrap_or_default(),
                    since_unix_ms: state.map_or(0, |state| state.since_unix_ms),
                    until_unix_ms: state.and_then(|state| state.until_unix_ms).unwrap_or(0),
                    trigger: crate::overlays::describe_trigger(&overlay),
                    changes: overlay
                        .routes
                        .keys()
                        .map(|route| format!("route {route}"))
                        .chain(overlay.apps.keys().map(|app| format!("app {app}")))
                        .collect(),
                    starts_unix_ms: window
                        .map(|(start, _)| start)
                        .filter(|start| *start > now)
                        .unwrap_or(0),
                    name,
                }
            })
            .collect::<Vec<_>>();

        // Section 9.13: an application's detours that take more than
        // previews own an overlay, active while they do, held in memory.

        let mut overlays = overlays;
        let detours = self.detours();
        let apps: BTreeSet<&str> = detours.iter().map(|detour| detour.app.as_str()).collect();

        for app in apps {
            let traffic: Vec<(String, crate::detours::Traffic, Vec<String>)> = detours
                .iter()
                .filter(|detour| detour.app == app)
                .filter_map(|detour| {
                    crate::detours::Traffic::parse(&detour.traffic)
                        .ok()
                        .map(|traffic| (detour.release.clone(), traffic, detour.paths.clone()))
                })
                .collect();
            let takings: Vec<crate::detours::Taking<'_>> = traffic
                .iter()
                .map(|(release, traffic, paths)| crate::detours::Taking {
                    app,
                    release,
                    traffic,
                    paths,
                })
                .collect();
            let changes = crate::detours::changes(&takings);

            if changes.is_empty() {
                continue;
            }

            let since = detours
                .iter()
                .filter(|detour| detour.app == app)
                .map(|detour| u64::try_from(detour.opened_unix_ms).unwrap_or_default())
                .min()
                .unwrap_or_default();
            overlays.push(pb::OverlayInfo {
                name: crate::detours::overlay_name(app),
                active: true,
                state: crate::detours::OVERLAY_SOURCE.to_owned(),
                since_unix_ms: since,
                trigger: "its detour".to_owned(),
                changes,
                ..Default::default()
            });
        }

        Ok(Response::new(pb::ListOverlaysResponse { overlays }))
    }

    async fn control_overlay(
        &self,
        request: Request<pb::ControlOverlayRequest>,
    ) -> Result<Response<pb::ControlOverlayResponse>, Status> {
        let request = request.into_inner();

        // Section 9.13: a detour's overlay lives and ends with the detour.

        if crate::detours::is_overlay(&request.name) {
            return Err(Status::failed_precondition(format!(
                "{} is a detour's, which begins and ends with the detour's traffic: muructl \
                 detour traffic changes it",
                request.name
            )));
        }

        let action = match request.action.as_str() {
            "activate" => crate::daemon::OverlayAction::Activate {
                until: (request.until_unix_ms > 0).then_some(request.until_unix_ms),
            },
            "end" => crate::daemon::OverlayAction::End,
            "promote" => crate::daemon::OverlayAction::Promote,
            other => {
                return Err(Status::invalid_argument(format!(
                    "{other:?} is not activate, end or promote"
                )));
            }
        };

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Overlay {
                name: request.name,
                action,
                external: false,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let outcome = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(pb::ControlOverlayResponse {
            message: outcome.message,
            files: outcome.files,
        }))
    }

    async fn preview_overlay(
        &self,
        request: Request<pb::PreviewOverlayRequest>,
    ) -> Result<Response<pb::PreviewOverlayResponse>, Status> {
        let name = request.into_inner().name;
        let store = &self.handle.store;
        let overlays = store.overlays().map_err(internal)?;
        let overlay = overlays
            .iter()
            .find(|(declared, _)| *declared == name)
            .map(|(_, overlay)| overlay.clone())
            .ok_or_else(|| Status::not_found(format!("no overlay is named {name}")))?;

        // Against the routes as they stand now, with the other active
        // overlays applied.

        let states = store.overlay_states().map_err(internal)?;
        let others: Vec<(String, muru_config::Overlay)> = overlays
            .iter()
            .filter(|(declared, _)| *declared != name)
            .cloned()
            .collect();
        let active = crate::overlays::ordered(&others, &states);
        let mut routes = store.routes().map_err(internal)?;
        crate::overlays::apply_routes(&mut routes, &active);
        let base: std::collections::BTreeSet<String> = store
            .maintenance()
            .map_err(internal)?
            .into_iter()
            .map(|(app, _)| app)
            .collect();
        let maintenance = crate::overlays::apply_maintenance(&base, &active);

        // Issue 689: the condition it follows, and that condition's terms
        // now.

        let condition = crate::overlays::condition(&overlay)
            .unwrap_or_default()
            .to_owned();
        let status = self
            .handle
            .info
            .conditions
            .lock()
            .expect("conditions poisoned")
            .iter()
            .find(|status| status.name == condition)
            .cloned();
        let condition_terms = status
            .as_ref()
            .map(|status| {
                status
                    .terms
                    .iter()
                    .map(|(term, value)| match value {
                        crate::conditions::Value::Known(value) => format!("{term} is {value}"),
                        crate::conditions::Value::Unknown(why) => {
                            format!("{term} is unknown: {why}")
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(Response::new(pb::PreviewOverlayResponse {
            changes: crate::overlays::preview(&overlay, &routes, &maintenance),
            condition_state: status
                .map(|status| status.state.as_str().to_owned())
                .unwrap_or_default(),
            condition,
            condition_terms,
        }))
    }

    async fn upgrade_daemon(
        &self,
        _: Request<pb::UpgradeDaemonRequest>,
    ) -> Result<Response<pb::UpgradeDaemonResponse>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Upgrade { done: done_tx })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let upgrade = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(pb::UpgradeDaemonResponse {
            executable: upgrade.executable.display().to_string(),
            version: upgrade.version,
        }))
    }

    async fn restart_daemon(
        &self,
        _: Request<pb::RestartDaemonRequest>,
    ) -> Result<Response<pb::RestartDaemonResponse>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Restart { done: done_tx })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let restart = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(pb::RestartDaemonResponse {
            executable: restart.executable.display().to_string(),
        }))
    }

    async fn shutdown(
        &self,
        request: Request<pb::ShutdownRequest>,
    ) -> Result<Response<pb::ShutdownResponse>, Status> {
        let drain = request.into_inner().drain;
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Shutdown {
                drain,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let _ = done_rx.await;
        Ok(Response::new(pb::ShutdownResponse {}))
    }

    async fn start_rollout(
        &self,
        request: Request<pb::StartRolloutRequest>,
    ) -> Result<Response<pb::Rollout>, Status> {
        let request = request.into_inner();
        self.check_freeze(&request.app, "start a rollout", request.override_freeze)?;
        let steps = request
            .steps
            .iter()
            .map(|step| RolloutStep {
                percent: step.percent,
                hold_ms: step.hold_ms,
            })
            .collect();
        let gates = RolloutGates {
            max_error_rate: if request.max_error_rate > 0.0 {
                request.max_error_rate
            } else {
                0.01
            },
            max_p95_ms: (request.max_p95_ms > 0).then_some(request.max_p95_ms),
            max_p99_ms: (request.max_p99_ms > 0).then_some(request.max_p99_ms),
            max_worker_faults: request.max_worker_faults,
            max_queue_wait_p95_ms: (request.max_queue_wait_p95_ms > 0)
                .then_some(request.max_queue_wait_p95_ms),
            probes: request.probes,
            min_requests: if request.min_requests > 0 {
                request.min_requests
            } else {
                100
            },
        };

        // Section 9.16: whether the two releases share the baseline's
        // worker count.

        let shared = match request.capacity.as_str() {
            "" | "own" => false,
            "shared" => true,
            other => {
                return Err(Status::invalid_argument(format!(
                    "capacity {other:?} is not own or shared"
                )));
            }
        };

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::StartRollout {
                app: request.app,
                release: request.release,
                steps,
                gates,
                approve_each_step: request.approve_each_step,
                shared,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let rollout = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(rollout_message(&rollout)))
    }

    async fn get_rollout(
        &self,
        request: Request<pb::GetRolloutRequest>,
    ) -> Result<Response<pb::Rollout>, Status> {
        let request = request.into_inner();
        let rollout = self
            .handle
            .store
            .rollout(&request.app, &request.rollout)
            .map_err(not_found)?;
        Ok(Response::new(rollout_message(&rollout)))
    }

    async fn list_rollouts(
        &self,
        request: Request<pb::ListRolloutsRequest>,
    ) -> Result<Response<pb::ListRolloutsResponse>, Status> {
        let request = request.into_inner();
        let rollouts = self
            .handle
            .store
            .rollouts((!request.app.is_empty()).then_some(request.app.as_str()))
            .map_err(internal)?;
        Ok(Response::new(pb::ListRolloutsResponse {
            rollouts: rollouts.iter().map(rollout_message).collect(),
        }))
    }

    async fn pause_rollout(
        &self,
        request: Request<pb::RolloutControlRequest>,
    ) -> Result<Response<pb::Rollout>, Status> {
        self.control_rollout(request.into_inner().app, RolloutAction::Pause)
            .await
    }

    async fn resume_rollout(
        &self,
        request: Request<pb::RolloutControlRequest>,
    ) -> Result<Response<pb::Rollout>, Status> {
        self.control_rollout(request.into_inner().app, RolloutAction::Resume)
            .await
    }

    async fn promote_rollout(
        &self,
        request: Request<pb::RolloutControlRequest>,
    ) -> Result<Response<pb::Rollout>, Status> {
        let request = request.into_inner();
        self.check_freeze(&request.app, "promote", request.override_freeze)?;
        self.control_rollout(request.app, RolloutAction::Promote)
            .await
    }

    async fn abort_rollout(
        &self,
        request: Request<pb::RolloutControlRequest>,
    ) -> Result<Response<pb::Rollout>, Status> {
        self.control_rollout(request.into_inner().app, RolloutAction::Abort)
            .await
    }

    async fn promote_release(
        &self,
        request: Request<pb::PromoteReleaseRequest>,
    ) -> Result<Response<pb::Release>, Status> {
        let request = request.into_inner();
        self.check_freeze(&request.app, "promote", request.override_freeze)?;
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::PromoteRelease {
                app: request.app,
                id: request.release,
                retain: crate::daemon::Retention::default(),
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let release = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(moved_message(release, &self.handle)))
    }

    async fn set_scale(
        &self,
        request: Request<pb::SetScaleRequest>,
    ) -> Result<Response<pb::ScaleStatus>, Status> {
        let request = request.into_inner();
        let release = self.current_release(&request.app, &request.release)?;

        let group = if request.group.is_empty() {
            muru_edge::routing::DEFAULT_GROUP.to_owned()
        } else {
            request.group.clone()
        };

        // Section 7.5: a floor until a time is a temporary schedule over
        // the application, whichever release serves, and so is a cap
        // (issue 712).

        if request.min_workers.is_some() || request.cap_workers.is_some() {
            let (done_tx, done_rx) = oneshot::channel();
            self.handle
                .commands
                .send(Command::ScaleTemporary {
                    app: request.app.clone(),
                    group,
                    min_workers: request.min_workers,
                    max_workers: request.max_workers,
                    cap_workers: request.cap_workers,
                    until: request.until_unix_ms,
                    done: done_tx,
                })
                .await
                .map_err(|_| Status::unavailable(STOPPING))?;
            done_rx
                .await
                .map_err(|_| Status::unavailable(STOPPING))?
                .map_err(Status::failed_precondition)?;
            return self
                .get_scale_status(Request::new(pb::GetScaleStatusRequest {
                    app: request.app,
                    release,
                }))
                .await;
        }

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::SetScale {
                app: request.app.clone(),
                id: release.clone(),
                group,
                processes: request.processes,
                unpin: request.unpin,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let groups = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(scale_message(&request.app, &release, groups)))
    }

    async fn get_scale_status(
        &self,
        request: Request<pb::GetScaleStatusRequest>,
    ) -> Result<Response<pb::ScaleStatus>, Status> {
        let request = request.into_inner();
        let release = self.current_release(&request.app, &request.release)?;
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::GetScaleStatus {
                app: request.app.clone(),
                id: release.clone(),
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let groups = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        let mut status = scale_message(&request.app, &release, groups);
        status.traffic = traffic_lines(&self.handle.store)
            .map_err(internal)?
            .remove(&(request.app.clone(), release))
            .unwrap_or_default();
        Ok(Response::new(status))
    }

    async fn application_urls(
        &self,
        request: Request<pb::ApplicationUrlsRequest>,
    ) -> Result<Response<pb::ApplicationUrlsResponse>, Status> {
        let request = request.into_inner();
        let app = request.app;
        let name = (!request.name.is_empty()).then_some(request.name.as_str());
        let apps = self.handle.store.apps().map_err(internal)?;

        if !apps.iter().any(|known| known.name == app) {
            return Err(Status::not_found(format!("no application {app}")));
        }

        let routes = self.handle.store.routes().map_err(internal)?;
        let hosts = self.handle.store.hosts().map_err(internal)?;
        let listeners = self
            .handle
            .info
            .listeners
            .read()
            .expect("listeners poisoned")
            .clone();

        let local = crate::local_names::of(&self.handle.store, &self.handle.info);
        let urls: Vec<pb::ApplicationUrl> =
            crate::urls::for_app(&app, &routes, &hosts, &listeners, name, &local)
                .into_iter()
                .map(application_url)
                .collect();

        // Issue 908: no URL is an answer, with why, for the caller to say.

        let unreachable = if urls.is_empty() {
            crate::urls::no_address(&app, &routes, &hosts, name)
        } else {
            String::new()
        };

        Ok(Response::new(pb::ApplicationUrlsResponse {
            urls,
            app,
            unreachable,
        }))
    }

    async fn list_hosts(
        &self,
        _: Request<pb::ListHostsRequest>,
    ) -> Result<Response<pb::ListHostsResponse>, Status> {
        let hosts = self.handle.store.hosts().map_err(internal)?;
        let maintenance = self.handle.store.host_maintenance().map_err(internal)?;
        let owners = self.handle.store.ownership().map_err(internal)?;

        // Section 4.3: a user daemon's automatic names, after the
        // declared hosts. Issue 1278: an automatic host is in no
        // deployment, and is in maintenance when the declared host it
        // is like is.

        let mut local = crate::local_names::of(&self.handle.store, &self.handle.info);
        let declared = hosts.len();
        let automatic = std::mem::take(&mut local.hosts);
        Ok(Response::new(pb::ListHostsResponse {
            hosts: hosts
                .into_iter()
                .chain(automatic)
                .enumerate()
                .map(|(index, (name, host))| pb::Host {
                    automatic: index >= declared,
                    deployment: if index >= declared {
                        String::new()
                    } else {
                        owner_of(&owners, Kind::Host, &name)
                    },
                    maintenance: maintenance
                        .iter()
                        .any(|(host, _)| *host == name || local.like.get(&name) == Some(host)),
                    like: local.like.get(&name).cloned().unwrap_or_default(),
                    access_log_format: host.access_log_format.clone().unwrap_or_default(),
                    access_log_file: host.access_log_file.clone().unwrap_or_default(),
                    access_log_query: host.access_log_query.clone().unwrap_or_default(),
                    name,
                    names: host.names,
                    listeners: host.listeners,
                    tls: host.tls.is_some(),
                    certificate: host
                        .tls
                        .map(|tls| tls.shown().to_owned())
                        .unwrap_or_default(),
                    canonical: host.canonical.unwrap_or_default(),
                    https_redirect: host.https_redirect.is_on(),
                    https_redirect_permanent: host.https_redirect.is_permanent(),
                    use_canonical_name: host.use_canonical_name,
                    default: host.default,
                    canonical_redirect: host.canonical_redirect.is_on(),
                    canonical_redirect_permanent: host.canonical_redirect.is_permanent(),
                    max_body_size: cap_text(host.limits.as_ref(), "max_body_size"),
                    timeouts: timeouts_map(host.limits.as_ref()),
                    access_log: host
                        .access_log
                        .map(|names| names.list().join(", "))
                        .unwrap_or_default(),
                    compression: compression_note(host.compression.as_ref()),
                    request_headers: crate::overlays::describe_request_headers(
                        host.request_headers.as_ref(),
                    ),
                    response_headers: crate::overlays::describe_response_headers(
                        host.response_headers.as_ref(),
                    ),
                })
                .collect(),
        }))
    }

    async fn list_upstreams(
        &self,
        _: Request<pb::ListUpstreamsRequest>,
    ) -> Result<Response<pb::ListUpstreamsResponse>, Status> {
        let upstreams = self.handle.store.upstreams().map_err(internal)?;
        let owners = self.handle.store.ownership().map_err(internal)?;
        Ok(Response::new(pb::ListUpstreamsResponse {
            upstreams: upstreams
                .into_iter()
                .map(|(name, upstream)| pb::Upstream {
                    deployment: owner_of(&owners, Kind::Upstream, &name),
                    name,
                    addresses: upstream.addresses,
                    protocol: upstream.protocol.unwrap_or_else(|| "http1".to_owned()),
                    tls: upstream.tls.is_some(),
                    health_path: upstream
                        .health
                        .and_then(|health| health.path)
                        .unwrap_or_default(),
                    trust_muru_headers: upstream.trust_muru_headers,
                })
                .collect(),
        }))
    }

    async fn list_services(
        &self,
        request: Request<pb::ListServicesRequest>,
    ) -> Result<Response<pb::ListServicesResponse>, Status> {
        let request = request.into_inner();
        let owners = self.handle.store.ownership().map_err(internal)?;
        let services: Vec<pb::ServiceStatus> = self
            .handle
            .info
            .services
            .lock()
            .expect("services poisoned")
            .iter()
            .filter(|status| request.names.is_empty() || request.names.contains(&status.name))
            .filter(|status| {
                request.app.is_empty()
                    || status
                        .owner
                        .as_ref()
                        .is_some_and(|(app, _)| app == &request.app)
            })
            .map(|status| service_status(status, &owners))
            .collect();
        let missing = request
            .names
            .iter()
            .filter(|name| !services.iter().any(|service| &service.name == *name))
            .cloned()
            .collect();

        Ok(Response::new(pb::ListServicesResponse {
            services,
            missing,
        }))
    }

    /// Section 13.18: start a tunnel listener's agent again, answered
    /// when the new agent has taken over and the old one has gone.
    async fn restart_tunnel(
        &self,
        request: Request<pb::RestartTunnelRequest>,
    ) -> Result<Response<pb::RestartTunnelResponse>, Status> {
        let request = request.into_inner();
        let name = request.name;
        let within = request.timeout_ms.map(Duration::from_millis);

        if name.is_empty() {
            return Err(Status::invalid_argument(
                "a tunnel listener's name is needed",
            ));
        }

        if within.is_some_and(|within| within.is_zero()) {
            return Err(Status::invalid_argument(
                "the time the new agent has to be connected in cannot be nothing",
            ));
        }

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::RestartTunnel {
                name: name.clone(),
                within,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let restarted = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(|why| match why.starts_with("there is no tunnel listener") {
                true => Status::not_found(why),
                false => Status::failed_precondition(why),
            })?;

        let tunnel = self
            .handle
            .info
            .tunnels
            .lock()
            .expect("tunnels poisoned")
            .iter()
            .find(|tunnel| tunnel.name == name)
            .map(tunnel_brief);
        let millis = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);

        Ok(Response::new(pb::RestartTunnelResponse {
            name: restarted.name,
            pid: restarted.pid,
            previous_pid: restarted.previous_pid,
            ready_ms: millis(restarted.ready),
            stopped_ms: millis(restarted.stopped),
            tunnel,
        }))
    }

    async fn act_on_service(
        &self,
        request: Request<pb::ActOnServiceRequest>,
    ) -> Result<Response<pb::ActOnServiceResponse>, Status> {
        let request = request.into_inner();

        let action = crate::services::Action::parse(
            &request.action,
            request.timeout_ms.map(Duration::from_millis),
            request.kill,
            request.rolling,
            &request.signal,
        )
        .map_err(Status::invalid_argument)?;

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Service {
                name: request.name.clone(),
                index: request.index,
                action,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let touched = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(|why| match why.starts_with("there is no service") {
                true => Status::not_found(why),
                false => Status::failed_precondition(why),
            })?;

        let owners = self.handle.store.ownership().map_err(internal)?;
        let service = self
            .handle
            .info
            .services
            .lock()
            .expect("services poisoned")
            .iter()
            .find(|status| status.name == request.name)
            .map(|status| service_status(status, &owners));

        Ok(Response::new(pb::ActOnServiceResponse {
            name: request.name,
            instances: touched
                .into_iter()
                .map(|(index, pid)| pb::ServiceTouched { index, pid })
                .collect(),
            service,
        }))
    }

    async fn list_routes(
        &self,
        _: Request<pb::ListRoutesRequest>,
    ) -> Result<Response<pb::ListRoutesResponse>, Status> {
        let routes = self.handle.store.routes().map_err(internal)?;
        let owners = self.handle.store.ownership().map_err(internal)?;
        let local = crate::local_names::of(&self.handle.store, &self.handle.info);

        // Issue 1278: an automatic route is in no deployment.

        let declared = routes.len();
        Ok(Response::new(pb::ListRoutesResponse {
            routes: routes
                .into_iter()
                .chain(local.routes)
                .enumerate()
                .map(|(index, route)| pb::Route {
                    automatic: index >= declared,
                    deployment: if index >= declared {
                        String::new()
                    } else {
                        owner_of(
                            &owners,
                            Kind::Route,
                            &crate::deployments::route_key(&route.host, &route.key()),
                        )
                    },
                    client_classes: route.classes().to_vec(),
                    strip_prefix: route.strip_prefix.clone().unwrap_or_default(),
                    traffic_classes: route
                        .traffic
                        .as_ref()
                        .map(|traffic| traffic.classes.clone().into_iter().collect())
                        .unwrap_or_default(),
                    traffic: route
                        .traffic
                        .as_ref()
                        .map(|traffic| {
                            traffic
                                .split
                                .iter()
                                .map(|(release, percent)| pb::TrafficShare {
                                    release: release.clone(),
                                    percent: *percent,
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    sticky: route
                        .traffic
                        .as_ref()
                        .and_then(|traffic| traffic.sticky)
                        .unwrap_or(false),
                    hash_key: route
                        .traffic
                        .as_ref()
                        .and_then(|traffic| traffic.hash_key.clone())
                        .unwrap_or_default(),
                    internal: route.internal == Some(true),
                    accept_redirects_from: route.accept_redirects_from,
                    auth: route
                        .auth
                        .as_ref()
                        .map(|auth| format!("{} {}", config::auth_handler(auth), auth.path))
                        .unwrap_or_default(),
                    upload: match (&route.upload, route.precheck) {
                        (Some(mode), Some(true)) => format!("{mode}, precheck"),
                        (Some(mode), _) => mode.clone(),
                        (None, _) => String::new(),
                    },
                    chunked_body: route.chunked_body.clone().unwrap_or_default(),
                    request_encoding: route.request_encoding.clone().unwrap_or_default(),
                    max_body_size: cap_text(route.limits.as_ref(), "max_body_size"),
                    timeouts: timeouts_map(route.limits.as_ref()),
                    compression: compression_note(route.compression.as_ref()),
                    request_headers: crate::overlays::describe_request_headers(
                        route.request_headers.as_ref(),
                    ),
                    response_headers: crate::overlays::describe_response_headers(
                        route.response_headers.as_ref(),
                    ),
                    host: route.host,
                    path: route.path,
                    app: route.app,
                    upstream: route.upstream,
                    static_dir: route.static_dir.unwrap_or_default(),
                    fallback_app: route
                        .fallback
                        .as_ref()
                        .and_then(|fallback| fallback.app.clone())
                        .unwrap_or_default(),
                    fallback_upstream: route
                        .fallback
                        .and_then(|fallback| fallback.upstream)
                        .unwrap_or_default(),
                })
                .collect(),
        }))
    }

    async fn apply_config(
        &self,
        request: Request<pb::ApplyConfigRequest>,
    ) -> Result<Response<pb::ConfigReport>, Status> {
        let request = request.into_inner();

        let declared = match declared_by(
            &request.document,
            &request.documents,
            &request.document_files,
            &crate::deployments::placed(&self.handle.store),
        ) {
            Ok(declared) => declared,
            Err(error) => return Ok(Response::new(parse_failure(error))),
        };

        let prune = match (request.prune, request.prune_all, request.prune_default) {
            (_, true, _) => crate::deployments::Prune::All,
            (true, false, true) => crate::deployments::Prune::Default,
            (true, false, false) => crate::deployments::Prune::Files,
            (false, false, _) => crate::deployments::Prune::No,
        };

        // Section 10.10: an apply waits for the one under way to end, and
        // is then planned against what that one left. A dry run changes
        // nothing and does not wait.

        let mut waited = false;

        let applying = if request.dry_run {
            None
        } else {
            Some(match self.applying.clone().try_lock_owned() {
                Ok(applying) => applying,
                Err(_) => {
                    waited = true;
                    self.applying.clone().lock_owned().await
                }
            })
        };

        let defined = self
            .handle
            .info
            .defined
            .read()
            .expect("defined names poisoned")
            .clone();
        let mut plan = config::plan_declared(
            &self.handle.store,
            &declared,
            prune,
            request.hold,
            &defined,
            &self.handle.info.provisioning,
        );
        let frozen = self.frozen().map_err(internal)?;
        let mut overridden = BTreeMap::new();

        for change in &plan.changes {
            let (app, id, what) = match &change.action {
                Action::Deploy { app, id, .. } => (app, id, "deploy"),
                Action::Promote { app, id } => (app, id, "promote"),
                _ => continue,
            };

            if let Some(by) = frozen.get(app) {
                if request.override_freeze {
                    overridden.insert(app.clone(), (id.clone(), what, by.join(", ")));
                } else {
                    plan.errors.push(format!(
                        "{app}@{id}: deploys of {app} are frozen by overlay {}; give --override-freeze to {what} anyway",
                        by.join(", ")
                    ));
                }
            }
        }

        if request.remove_data {
            self.note_data(&mut plan).await;
        }

        let mut report = report_message(&plan);

        // ADR 0123: the deployment of each file and where it came from.
        // A dry run says it of every file; an apply of a file whose
        // application is given a deployment of its own name by it.

        let several = declared.filed.len() > 1;

        for (index, filed) in declared.filed.iter().enumerate() {
            let chosen = matches!(filed.origin, crate::deployments::Origin::Automatic(_));

            if request.dry_run || chosen {
                let line = if several && !filed.path.is_empty() {
                    format!("{}: {}", filed.path, filed.line())
                } else {
                    filed.line()
                };
                report.notes.insert(index.min(report.notes.len()), line);
            }
        }

        if waited {
            report
                .notes
                .push("another apply was under way; this one waited for it to end".to_owned());
        }

        // Section 10.4: how the releases the apply adds are deployed, and
        // what becomes of each release one of them, or a promotion, takes
        // over from. The plan says which it holds.

        let deploying = Deploying {
            remove_data: request.remove_data,
            wait: !request.no_wait,
            retain: crate::daemon::Retention {
                lasts: request
                    .retain_ms
                    .map_or(crate::daemon::RETENTION, Duration::from_millis),
                workers: request.retain_workers,
                slot: true,
            },
        };

        if request.dry_run {
            report.notes.extend(self.deploy_notes(&plan, &deploying));

            // Issue 1246: a release whose templates name a revision it
            // does not have says so before it is made.

            report.notes.extend(
                plan.changes
                    .iter()
                    .filter_map(|change| match &change.action {
                        Action::Deploy { app, id, spec, .. } => crate::places::revision_note(spec)
                            .map(|note| format!("{app}@{id}: {note}")),
                        _ => None,
                    }),
            );
        }

        if !request.dry_run && plan.errors.is_empty() {
            for (app, (id, what, by)) in &overridden {
                self.handle.events.emit(
                    "deploy.freeze_overridden",
                    app,
                    "warning",
                    &format!("apply {what}s {app}@{id} despite the freeze set by overlay {by}"),
                );
            }
        }

        if !plan.errors.is_empty() || request.dry_run {
            return Ok(Response::new(report));
        }

        // Section 10.10: the prepare phase records the releases the plan
        // adds, which --no-wait returns after, and starts them; the commit
        // phase then writes the rest in one transaction and gives the edge
        // one snapshot of it.

        let tls = declared
            .document
            .host
            .values()
            .any(|host| host.tls.is_some());
        let starts = plan.changes.iter().any(|change| {
            matches!(
                change.action,
                Action::Deploy {
                    added: Added::Held | Added::Serving,
                    ..
                } | Action::Promote { .. }
            )
        });
        let service = Service {
            handle: self.handle.clone(),
            applying: self.applying.clone(),
        };

        // The rest of the apply runs in a task of its own, which holds
        // the lock until it has finished. A client that goes away drops
        // this handler's future, but not the task, so an apply whose
        // releases do not start is still undone. A --no-wait apply is
        // answered once its releases are recorded; any other is answered
        // when the task ends.

        let (early_tx, early_rx) = oneshot::channel();

        let task = tokio::spawn(async move {
            let _applying = applying;
            let mut prepared = Prepared::default();

            if let Err(error) = service.record(&plan, &mut report, &mut prepared) {
                service.undo(&mut report, prepared, error).await;
                return report;
            }

            if !deploying.wait && starts {
                let _ = early_tx.send(early_report(&report));
            }

            service
                .complete(&plan, &mut report, prepared, &deploying, tls)
                .await;
            report
        });

        if let Ok(early) = early_rx.await {
            return Ok(Response::new(early));
        }

        let report = task.await.map_err(internal)?;
        Ok(Response::new(report))
    }

    async fn list_deployments(
        &self,
        _: Request<pb::ListDeploymentsRequest>,
    ) -> Result<Response<pb::ListDeploymentsResponse>, Status> {
        let deployments = crate::deployments::list(&self.handle.store)
            .into_iter()
            .map(|(name, summary)| pb::Deployment {
                name,
                apps: summary.apps,
                hosts: summary.hosts as u32,
                routes: summary.routes as u32,
                others: summary.others as u32,
            })
            .collect();

        Ok(Response::new(pb::ListDeploymentsResponse { deployments }))
    }

    async fn diff_config(
        &self,
        request: Request<pb::DiffConfigRequest>,
    ) -> Result<Response<pb::ConfigReport>, Status> {
        let request = request.into_inner();

        let declared = match declared_by(
            &request.document,
            &request.documents,
            &request.document_files,
            &crate::deployments::placed(&self.handle.store),
        ) {
            Ok(declared) => declared,
            Err(error) => return Ok(Response::new(parse_failure(error))),
        };

        // A diff shows both directions: what the files would add and what
        // the deployments they name hold beyond them.

        let defined = self
            .handle
            .info
            .defined
            .read()
            .expect("defined names poisoned")
            .clone();
        let mut plan = config::plan_declared(
            &self.handle.store,
            &declared,
            crate::deployments::Prune::Default,
            false,
            &defined,
            &self.handle.info.provisioning,
        );

        // A diff says what the daemon holds that the files do not, the
        // releases a prune would leave for later among them.

        let deferred = std::mem::take(&mut plan.deferred);
        plan.changes.extend(deferred);
        Ok(Response::new(report_message(&plan)))
    }

    async fn export_config(
        &self,
        request: Request<pb::ExportConfigRequest>,
    ) -> Result<Response<pb::ExportConfigResponse>, Status> {
        let request = request.into_inner();
        let app = (!request.app.is_empty()).then_some(request.app.as_str());
        let mut document = config::export(&self.handle.store, app).map_err(not_found)?;

        if request.resolve_rollouts {
            config::resolve_rollouts(&self.handle.store, &mut document).map_err(internal)?;
        }

        // ADR 0080: one deployment's own objects, with its key, which is
        // a file that applies back as that deployment.

        if !request.deployment.is_empty() {
            if !crate::deployments::list(&self.handle.store).contains_key(&request.deployment) {
                return Err(Status::not_found(format!(
                    "there is no deployment {}",
                    request.deployment
                )));
            }

            let owners = crate::deployments::stored(&self.handle.store);
            crate::deployments::keep(&mut document, &owners, &request.deployment);
        }

        if !request.as_deployment.is_empty() {
            if !crate::model::valid_name(&request.as_deployment) {
                return Err(Status::invalid_argument(format!(
                    "{:?} is not a valid deployment name: lowercase letters, digits and \
                     hyphens, up to 63 characters",
                    request.as_deployment
                )));
            }

            document.deployment = Some(request.as_deployment.clone());
        }

        let (attributions, layers) = if request.effective {
            let attributions =
                config::make_effective(&self.handle.store, &mut document, app).map_err(internal)?;
            let mut layers =
                config::release_layers(&self.handle.store, &document).map_err(internal)?;
            let limits = self
                .handle
                .info
                .limits
                .read()
                .expect("limits poisoned")
                .clone();
            layers.extend(
                config::served_layers(&self.handle.store, &document, &limits).map_err(internal)?,
            );
            let python_logging = self
                .handle
                .info
                .python_logging
                .read()
                .expect("python logging poisoned")
                .clone();
            layers.extend(
                config::logging_layers(&self.handle.store, &document, &python_logging)
                    .map_err(internal)?,
            );
            layers.extend(config::route_layers(&self.handle.store, &document, &limits));
            layers.extend(named_layers(&document, &self.handle));

            // Issue 1202: whether the node prunes its cache.

            layers.push(crate::settings::prune_cache_layer(
                *self.handle.info.prune_cache.read().expect("cache poisoned"),
            ));

            // Issue 1257: how the node bounds its uv caches.

            layers.extend(
                self.handle
                    .info
                    .uv_cache
                    .read()
                    .expect("uv cache poisoned")
                    .layers(),
            );

            // Issue 1157: the releases kept of each application, with
            // where the number is set.

            for name in document.app.keys() {
                if let Some((keep, layer)) = self.keep_releases(name) {
                    layers.push(format!("{name}: keep_releases = {keep} ({layer})"));
                }
            }

            // Issue 1260: how the node rotates its logs and what it
            // keeps of them.

            layers.extend(
                self.handle
                    .info
                    .rotation_layers
                    .read()
                    .expect("logs poisoned")
                    .iter()
                    .cloned(),
            );

            // Issue 1256: how long the node keeps its events.

            layers.extend(crate::settings::event_retention_layers(
                &self
                    .handle
                    .info
                    .event_retention
                    .read()
                    .expect("events poisoned"),
            ));

            (attributions, layers)
        } else {
            (Vec::new(), Vec::new())
        };

        let text = document.to_toml().map_err(internal)?;

        Ok(Response::new(pb::ExportConfigResponse {
            document: text,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            node: config::hostname(),
            time_unix_ms: now_unix_ms(),
            state_version: self.handle.store.state_version().map_err(internal)?,
            attributions,
            layers,
        }))
    }
}

/// The file a deploy reads beside its source (issue 1200): the
/// deployment the application belongs to and the application's own
/// table, which an apply of them alone would write.
struct DeployFile {
    /// What the file declares, as an apply takes it.
    declared: crate::deployments::Declared,
    /// The application's settings as the file states them, in full.
    settings: crate::app_settings::AppSettings,
    /// The file's name, the layer of what it sets.
    label: String,
    /// Where the file is.
    path: String,
}

/// The file a deploy request carries, checked for what a deploy does not
/// read; none when it carries no file, and the refusals when the file
/// cannot be taken.
fn deploy_file(
    request: &pb::DeployRequest,
    owned: &crate::deployments::Owners,
) -> Result<Option<DeployFile>, Vec<String>> {
    if request.deploy_file.is_empty() {
        return Ok(None);
    }

    let path = if request.deploy_file_path.is_empty() {
        muru_config::DEPLOY_FILE.to_owned()
    } else {
        request.deploy_file_path.clone()
    };

    let mut document = muru_config::Document::parse(&request.deploy_file)
        .map_err(|error| vec![format!("{path}: {error}")])?;
    let refusals = config::deploy_file_refusals(&document, &request.app, &path);

    if !refusals.is_empty() {
        return Err(refusals);
    }

    // The file states the application's table in full, so one that
    // leaves the table out states an empty one.

    let table = document.app.entry(request.app.clone()).or_default();
    let settings = crate::app_settings::AppSettings::from_table(table)
        .map_err(|error| vec![format!("{path}: [app.{}]: {error}", request.app)])?;
    let declared = crate::deployments::fold(vec![(document, String::new())], owned)
        .map_err(|error| vec![format!("{path}: {error}")])?;

    Ok(Some(DeployFile {
        declared,
        settings,
        label: std::path::Path::new(&path)
            .file_name()
            .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned()),
        path,
    }))
}

/// Where a deploy puts its application (ADR 0123), and what it says of
/// it.
struct Placing {
    /// The deployment.
    name: String,
    /// How it was chosen.
    origin: crate::deployments::Origin,
    /// The same as a phrase, for the deploy's output.
    phrase: String,
    /// What else happens: the application moving out of `default`.
    notes: Vec<String>,
    /// What the deploy warns of: a class a group or a rule names that
    /// nothing defines.
    warnings: Vec<String>,
}

/// The names of the node's client classes (section 4.14): the daemon's
/// file's and the applied files'.
fn node_classes(handle: &Handle) -> Vec<String> {
    let defined = handle.info.defined.read().expect("defined names poisoned");

    crate::clients::node_names(&defined.client_classes, &handle.store, &[])
}

/// The request filters the node defines and what names them.
fn filters(handle: &Handle) -> crate::filters::Filters {
    let file = handle
        .info
        .defined
        .read()
        .expect("defined names poisoned")
        .filters
        .clone();

    crate::filters::Filters::on_node(&file, &handle.store, &[])
}

/// A release that a rollback or a promotion gave the traffic, with the
/// names its application's lists have and it does not define.
fn moved_message(release: Release, handle: &Handle) -> pb::Release {
    let warnings = filters(handle).warnings_for(&release.app, &release.id);

    pb::Release {
        deploy_warnings: warnings,
        ..release_message(release, handle)
    }
}

/// The application's own client classes that apply to a release's
/// requests now (ADR 0123), in the order they are tried, each with
/// where it is defined, and then those its groups and rules name that
/// nothing defines (issue 1425).
fn own_classes(release: &Release, handle: &Handle) -> Vec<String> {
    let own = handle
        .store
        .app(&release.app)
        .map(|app| app.settings.client_classes)
        .unwrap_or_default();
    let node = node_classes(handle);
    let classed = crate::clients::Classed::new(&release.app, &release.id, &own, &release.spec);

    classed
        .layered(&node)
        .sources
        .into_iter()
        .map(|(name, by)| format!("{name} ({by})"))
        .chain(
            classed
                .undefined(&node)
                .iter()
                .map(crate::clients::Undefined::row),
        )
        .collect()
}

/// What a deploy says of its application's client classes (ADR 0123), and
/// of its request filters.
struct ClassReport {
    /// Each that stands, with the level that defines it.
    defined: Vec<String>,
    /// Each definition a level above replaces.
    replaced: Vec<String>,
    /// Each name in use that nothing defines.
    warnings: Vec<String>,
}

/// What applied files that declare the application, and do not have the
/// release, would do with it (ADR 0082).
fn undeclared_release(app: &str, id: &str) -> String {
    format!(
        "{app} is declared in applied files, which do not have {app}@{id}: the next apply moves \
         traffic back when the files name the release that serves, and an apply with --prune \
         removes {id} once it neither serves nor is the release a rollback restores. Add it to \
         the files to keep it; muructl deployment export writes it"
    )
}

/// A planned change as one line, as a deploy's dry run lists what its
/// file would change.
fn change_line(change: &config::Change) -> String {
    let subject = change.subject();

    if change.detail.is_empty() {
        format!("{} {subject}", change.action.name())
    } else {
        format!("{} {subject}: {}", change.action.name(), change.detail)
    }
}

/// One key of a host's or a route's `limits` (section 4.6), as
/// configured; empty where it is not set.
fn cap_text(limits: Option<&muru_config::RequestCaps>, key: &str) -> String {
    limits
        .into_iter()
        .flat_map(muru_config::RequestCaps::entries)
        .find(|(name, _)| *name == key)
        .map(|(_, value)| value.to_owned())
        .unwrap_or_default()
}

/// The timeouts of a host's or a route's `limits` (section 4.6), by
/// key, as configured.
fn timeouts_map(limits: Option<&muru_config::RequestCaps>) -> BTreeMap<String, String> {
    limits
        .into_iter()
        .flat_map(muru_config::RequestCaps::entries)
        .filter(|(key, _)| *key != "max_body_size")
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// A host's or a route's own compression settings (section 4.17) as one
/// word: off when it turns compression off, set when it sets anything
/// else, and nothing without a table.
fn compression_note(table: Option<&muru_config::Compression>) -> String {
    match table {
        None => String::new(),
        Some(table) if table.enabled == Some(false) => "off".to_owned(),
        Some(_) => "set".to_owned(),
    }
}

/// What an apply's prepare phase did, for its undoing when the apply
/// fails (section 10.10).
#[derive(Default)]
struct Prepared {
    /// The applications it created.
    apps: Vec<String>,
    /// Each application the daemon had whose identity or priority it set,
    /// as it was.
    settings: Vec<crate::model::App>,
    /// The releases it recorded.
    releases: Vec<(String, String)>,
    /// The releases the daemon had that it started.
    started: Vec<(String, String)>,
}

/// How an apply deploys the releases it adds and promotes the ones
/// `serving` names (section 10.4).
struct Deploying {
    /// Whether the data directory of each application the apply removes
    /// goes with it (issue 943).
    remove_data: bool,
    /// Wait for each to serve or fail.
    wait: bool,
    /// How long a release one of them replaces stays warm, and with how
    /// many workers.
    retain: crate::daemon::Retention,
}

impl Service {
    /// Resolve a deploy request into the release it describes. Section
    /// 3.3: a deploy takes what its flags do not give from the
    /// application's settings, then the source, then the defaults, and
    /// nothing from the release before it (issues 861 and 899).
    /// Resolution may run uv and the interpreter, so it is off the
    /// runtime's threads.
    async fn resolve_deploy(
        &self,
        request: &pb::DeployRequest,
        file: Option<&DeployFile>,
        provisioning: crate::provision::Provisioning,
    ) -> Result<Result<ReleaseSpec, String>, Status> {
        // Issue 1200: a file the deploy reads states the application's
        // settings in full, so they stand where the application's own
        // would, and are named as the file's.

        let (settings, layer) = match file {
            Some(file) => (file.settings.clone(), file.label.clone()),
            None => (
                self.handle
                    .store
                    .app(&request.app)
                    .map(|app| app.settings)
                    .unwrap_or_default(),
                crate::app_settings::LAYER.to_owned(),
            ),
        };

        let resolving = request.clone();
        let defined = self
            .handle
            .info
            .defined
            .read()
            .expect("defined names poisoned")
            .clone();

        tokio::task::spawn_blocking(move || {
            let spec = crate::app_settings::resolve_as(
                &resolving,
                &settings,
                &config::Tables::default(),
                &provisioning,
                &layer,
            )?;

            // Issue 1228: a key that is bound and has no value refuses
            // the deploy and its dry run, where it once failed the
            // release at its start. Every such secret is named.

            let unset = crate::app_settings::unset_secrets(&spec, &provisioning.secret_stores());

            if !unset.is_empty() {
                return Err(unset.join("\n"));
            }

            // Issue 1009: a node may run no services of a project.

            config::refuse_project_services(defined.services, &spec.services)
                .map_err(|error| format!("the release is refused: {error}"))?;
            Ok(spec)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))
    }

    /// The names of the node's client classes (section 4.14): the
    /// daemon's file's and the applied files'.
    fn node_classes(&self) -> Vec<String> {
        node_classes(&self.handle)
    }

    /// The request filters the node defines and what names them.
    fn filters(&self) -> crate::filters::Filters {
        filters(&self.handle)
    }

    /// What a deploy of the release `id` of `app` says of its request
    /// filters: a line for each that is the application's or the
    /// project's, for each that a level above replaces, and a warning
    /// for each name that nothing defines. The application's settings
    /// are those the deploy's file states, when it reads one, else those
    /// recorded.
    fn filter_report(
        &self,
        app: &str,
        id: &str,
        spec: &ReleaseSpec,
        file: Option<&DeployFile>,
    ) -> ClassReport {
        let mut record = config::app_after(self.handle.store.app(app).ok(), app, &[]);

        if let Some(table) = file.and_then(|file| file.declared.document.app.get(app)) {
            record.access_log = crate::model::AccessLogSpec::from_table(table);
            record
                .settings
                .request_filters
                .clone_from(&table.request_filter);
        }

        let mut filters = self.filters();
        filters.add(&record, id, spec);

        ClassReport {
            defined: filters.defined_for(app, id),
            replaced: filters.replaced_for(app, id),
            warnings: filters.warnings_for(app, id),
        }
    }

    /// What a deploy says of its application's client classes (ADR
    /// 0123, issue 1172): a note for each definition a level above
    /// replaces, with a line for each class and where it is defined,
    /// and a warning for each class a group or a requests rule names
    /// that no level defines. The application's own are those the
    /// deploy's file states, when it reads one, else those recorded.
    fn class_report(
        &self,
        app: &str,
        spec: &ReleaseSpec,
        file: Option<&DeployFile>,
    ) -> ClassReport {
        let node = self.node_classes();

        let own = match file {
            Some(file) => file.settings.client_classes.clone(),
            None => self
                .handle
                .store
                .app(app)
                .map(|app| app.settings.client_classes)
                .unwrap_or_default(),
        };

        let layered = crate::clients::of_app(app, &own, &spec.client_classes, &spec.source, &node);
        let groups: Vec<(String, Vec<String>)> = spec
            .groups
            .iter()
            .map(|group| (group.name.clone(), group.client_class.clone()))
            .collect();
        let warnings = crate::clients::undefined(&groups, &spec.requests, &|class| {
            node.iter().any(|name| name == class) || layered.names().any(|name| name == class)
        });

        ClassReport {
            defined: layered
                .sources
                .iter()
                .map(|(name, by)| format!("client class {name} of {app}: defined by {by}"))
                .collect(),
            replaced: layered.replaced,
            warnings,
        }
    }

    /// Whether applied files declare releases of the application, so that
    /// a deploy makes one they do not have (ADR 0082).
    fn declared_in_files(&self, app: &str) -> bool {
        !self
            .handle
            .store
            .declared_releases(app)
            .unwrap_or_default()
            .is_empty()
    }

    /// The deployment a deploy puts its application in (ADR 0123, issue
    /// 1223): the one its file's key names; with no key the named
    /// deployment that owns the application already, else one of the
    /// application's name. With it, the note for an application that
    /// leaves `default`, and the warning for a serving release that came
    /// from another directory than this deploy's.
    fn placing(&self, request: &pb::DeployRequest, file: Option<&DeployFile>) -> Placing {
        use crate::deployments::{DEFAULT, Kind, Origin};

        let store = &self.handle.store;
        let owned = crate::deployments::stored(store);
        let app = &request.app;

        let (name, origin) = match file.and_then(|file| file.declared.filed.first()) {
            Some(filed) => (filed.name.clone(), filed.origin.clone()),
            None => crate::deployments::automatic(app, &crate::deployments::placed(store)),
        };

        let phrase = match (&origin, file) {
            (Origin::Key, Some(file)) => format!("the deployment key of {}", file.label),
            (Origin::Automatic(_), _) => "automatic: the application's name".to_owned(),
            (Origin::Kept(_), _) if name == DEFAULT => {
                "kept: an applied file declares it".to_owned()
            }
            (Origin::Kept(_), _) if name == *app => "kept".to_owned(),
            (Origin::Kept(_), _) => format!("kept: {name} declares it"),
            _ => String::new(),
        };

        let mut notes = Vec::new();
        let record = store.app(app).ok();

        if record.is_some() && name != DEFAULT && !owned.contains_key(&(Kind::App, app.clone())) {
            notes.push(format!(
                "app {app} moves from the deployment default to {name}"
            ));
        }

        Placing {
            name,
            origin,
            phrase,
            notes,
            warnings: Vec::new(),
        }
    }

    /// Record where a deploy put its application: the deployment, which
    /// the file's apply has recorded already when the deploy read one,
    /// and whether the deploy chose it, which no applied file's table
    /// then stands behind.
    fn record_placing(
        &self,
        app: &str,
        placing: &Placing,
        file: bool,
        was_deployed: bool,
    ) -> Result<(), crate::store::StoreError> {
        use crate::deployments::{DEFAULT, Kind, Origin};

        let store = &self.handle.store;

        match &placing.origin {
            Origin::Automatic(_) | Origin::Key => {
                if !file {
                    let owners = crate::deployments::Owners::from([(
                        (Kind::App, app.to_owned()),
                        placing.name.clone(),
                    )]);
                    store.set_owners(&owners, &BTreeMap::new())?;
                }

                store.mark_deployed(app, placing.name != DEFAULT)
            }
            Origin::Kept(_) if file && was_deployed => store.mark_deployed(app, true),
            _ => Ok(()),
        }
    }

    /// The plan of a deploy's file (issue 1200): what an apply of the
    /// deployment key and the application's table would change, with the
    /// release the deploy is about to make counted among the
    /// application's, so that the file may bind a place the release
    /// declares and must bind one it needs.
    fn plan_deploy_file(&self, file: &DeployFile, app: &str, id: &str, spec: &ReleaseSpec) -> Plan {
        let defined = self
            .handle
            .info
            .defined
            .read()
            .expect("defined names poisoned")
            .clone();

        config::plan_declared_with(
            &self.handle.store,
            &file.declared,
            crate::deployments::Prune::No,
            false,
            &defined,
            &self.handle.info.provisioning,
            &[(app.to_owned(), id.to_owned(), spec.clone())],
        )
    }

    /// Write what a deploy's file states of its application before the
    /// release is made (issue 1200), as an apply of it would, one apply
    /// at a time. Refused with what the plan refuses.
    async fn apply_deploy_file(
        &self,
        request: &pb::DeployRequest,
        file: &DeployFile,
        spec: &ReleaseSpec,
    ) -> Result<(), Status> {
        let applying = self.applying.clone().lock_owned().await;
        let store = &self.handle.store;

        let id = if request.release.is_empty() {
            store.next_release_id(&request.app).map_err(internal)?
        } else {
            request.release.clone()
        };

        let plan = self.plan_deploy_file(file, &request.app, &id, spec);

        if !plan.errors.is_empty() {
            return Err(Status::failed_precondition(format!(
                "{} is refused:\n{}",
                file.path,
                plan.errors.join("\n")
            )));
        }

        // With nothing to change, the deployment is still recorded.

        if plan.changes.is_empty() {
            store
                .set_owners(&plan.owners, &plan.files)
                .map_err(internal)?;
        } else {
            let mut report = report_message(&plan);
            let service = Service {
                handle: self.handle.clone(),
                applying: self.applying.clone(),
            };
            let deploying = Deploying {
                remove_data: false,
                wait: true,
                retain: crate::daemon::Retention {
                    lasts: crate::daemon::RETENTION,
                    workers: None,
                    slot: true,
                },
            };

            // In a task of its own, as an apply's is, so that a client
            // that goes away does not leave it half written.

            let task = tokio::spawn(async move {
                let _applying = applying;
                let mut prepared = Prepared::default();

                if let Err(error) = service.record(&plan, &mut report, &mut prepared) {
                    service.undo(&mut report, prepared, error).await;
                    return report;
                }

                service
                    .complete(&plan, &mut report, prepared, &deploying, false)
                    .await;
                report
            });
            let report = task.await.map_err(internal)?;

            if !report.applied {
                let mut why = report.errors.clone();

                if !report.snapshot_error.is_empty() {
                    why.push(report.snapshot_error.clone());
                }

                return Err(Status::failed_precondition(format!(
                    "{} was not applied:\n{}",
                    file.path,
                    why.join("\n")
                )));
            }
        }

        store
            .mark_settings_deployed(&request.app, &file.path)
            .map_err(internal)
    }

    /// Issue 1202: tell the upkeep of the cache that releases were
    /// removed. It prunes once the action that removed them has ended.
    fn told_removed(&self) {
        let _ = self.handle.info.upkeep.send(crate::cache::Upkeep::Removed);
    }

    /// Issue 1202: record the version of the daemon that runs on the
    /// state directory, and prune the cache when the daemon that last
    /// ran was of another.
    async fn prune_cache_at_start(&self) {
        let store = &self.handle.store;
        let version = env!("CARGO_PKG_VERSION");

        let recorded = match store.node_value(crate::cache::DAEMON_VERSION) {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(%error, "reading the version of the daemon that last ran failed");
                return;
            }
        };

        if !crate::cache::upgraded(recorded.as_deref(), version) {
            return;
        }

        if let Err(error) = store.set_node_value(crate::cache::DAEMON_VERSION, version) {
            tracing::warn!(%error, "recording the version of the daemon failed");
        }

        self.prune_cache_when_set(crate::cache::Why::Upgrade(recorded))
            .await;
    }

    /// Issue 1202: act on what the upkeep of the cache was told. A
    /// removal is acted on once the action that made it has ended, and
    /// one prune covers every release that action removed.
    async fn upkeep(
        &self,
        told: crate::cache::Upkeep,
        upkept: &mut tokio::sync::mpsc::UnboundedReceiver<crate::cache::Upkeep>,
    ) {
        match told {
            crate::cache::Upkeep::Removed => {
                drop(self.applying.lock().await);

                // What else the action left: its other removals are
                // covered by this prune, and the builds that ended
                // meanwhile by the look at every cache's size below.

                while upkept.try_recv().is_ok() {}

                self.prune_cache_when_set(crate::cache::Why::Removed).await;
                self.uv_after_removal().await;
            }
            crate::cache::Upkeep::Built { cache } => self.uv_hold_to_size(&cache).await,
        }
    }

    /// Issue 1257: after releases are removed, clean from each uv cache
    /// the packages no kept release's lock names, when the mode is
    /// `prune`, and hold each to `max_size`.
    async fn uv_after_removal(&self) {
        let bounds = *self.handle.info.uv_cache.read().expect("uv cache poisoned");

        if !bounds.persists() {
            return;
        }

        for cache in crate::uv_cache::names(&self.handle.info.locations.state.path) {
            if bounds.mode == crate::uv_cache::Mode::Prune {
                self.uv_clean(&cache, false, crate::uv_cache::Why::Removed, false)
                    .await;
            }

            self.uv_hold_to_size(&cache).await;
        }
    }

    /// Issue 1257: clean a uv cache whole when what only it holds is
    /// over `max_size`.
    async fn uv_hold_to_size(&self, cache: &str) {
        let bounds = *self.handle.info.uv_cache.read().expect("uv cache poisoned");

        let Some(max) = bounds.max_size.filter(|_| bounds.persists()) else {
            return;
        };

        let directory = self.uv_cache_dir(cache);
        let only = tokio::task::spawn_blocking(move || crate::uv_cache::sizes(&directory).only)
            .await
            .unwrap_or(0);

        if crate::uv_cache::over(only, Some(max)) {
            let why = crate::uv_cache::Why::MaxSize(only, max);
            self.uv_clean(cache, true, why, false).await;
        }
    }

    /// Issue 1257: clean whole each uv cache whose last whole clean is
    /// longer ago than `max_age`. A cache with no clean recorded counts
    /// from now.
    async fn uv_hold_to_age(&self) {
        let bounds = *self.handle.info.uv_cache.read().expect("uv cache poisoned");

        let Some(max_age) = bounds.max_age.filter(|_| bounds.persists()) else {
            return;
        };

        let store = &self.handle.store;
        let now = now_unix_ms();

        for cache in crate::uv_cache::names(&self.handle.info.locations.state.path) {
            let key = format!("{}{cache}", crate::uv_cache::CLEANED);
            let cleaned = store
                .node_value(&key)
                .ok()
                .flatten()
                .and_then(|text| text.parse::<u64>().ok());

            match cleaned {
                Some(cleaned) if crate::uv_cache::due(cleaned, now, max_age) => {
                    let why = crate::uv_cache::Why::MaxAge(max_age);
                    self.uv_clean(&cache, true, why, false).await;
                }
                Some(_) => {}
                None => {
                    if let Err(error) = store.set_node_value(&key, &now.to_string()) {
                        tracing::warn!(%error, "recording when the uv cache {cache} was first seen failed");
                    }
                }
            }
        }
    }

    /// Where the uv cache `cache` is.
    fn uv_cache_dir(&self, cache: &str) -> PathBuf {
        self.handle
            .info
            .locations
            .state
            .path
            .join(crate::uv_cache::DIR)
            .join(cache)
    }

    /// Issue 1257: clean a uv cache, whole or of the packages that the
    /// locks of removed releases named and no kept release's lock
    /// names, once no build uses it, or with `dry_run` say what a clean
    /// would do. What it gave back is a `cache.pruned` event, and a
    /// clean that fails a `cache.prune_failed` warning, with the reason
    /// in the entry returned. None when there is no such cache.
    async fn uv_clean(
        &self,
        cache: &str,
        whole: bool,
        why: crate::uv_cache::Why,
        dry_run: bool,
    ) -> Option<pb::CacheEntry> {
        use crate::uv_cache::{self, How};

        let directory = self.uv_cache_dir(cache);

        if !directory.is_dir() {
            return None;
        }

        let name = format!("{}/{cache}", uv_cache::DIR);
        let store = &self.handle.store;

        // What was built on the cache, by whether its release is left.

        let live: BTreeSet<(String, String)> = store
            .releases(None)
            .unwrap_or_default()
            .into_iter()
            .map(|release| (release.app, release.id))
            .collect();
        let builds = store
            .uv_builds(cache)
            .unwrap_or_default()
            .into_iter()
            .map(|(app, release, packages)| uv_cache::Built {
                app,
                release,
                packages: uv_cache::from_record(&packages),
            })
            .collect();
        let (gone, kept) = uv_cache::split(builds, &live);

        let how = match whole {
            true => How::Whole,
            false => How::Packages(uv_cache::stale(&gone, &kept)),
        };

        let mut entry = pb::CacheEntry {
            kind: crate::cache::UV_CACHE.to_owned(),
            name: name.clone(),
            path: directory.display().to_string(),
            detail: how.describe(),
            ..Default::default()
        };

        if dry_run {
            let measured = directory.clone();
            let sizes = tokio::task::spawn_blocking(move || uv_cache::sizes(&measured))
                .await
                .unwrap_or_default();
            entry.size = sizes.only + sizes.shared;
            entry.only = sizes.only;

            // What a clean of some packages gives back is known once
            // they are cleaned.

            if whole {
                entry.freed = sizes.only;
            }

            return Some(entry);
        }

        // A clean waits for the builds that use the cache, and a build
        // for the clean.

        let lock = self.handle.info.uv_locks.of(cache);
        let _cleaning = lock.write_owned().await;

        let cleaned = match self.handle.info.provisioning.uv.clone() {
            None => Err("uv was not found".to_owned()),
            Some(uv) => {
                let isolation = self
                    .handle
                    .info
                    .provisioning
                    .build_isolation(directory.clone());
                let (cleaned, how) = (directory.clone(), how.clone());

                tokio::task::spawn_blocking(move || {
                    uv_cache::clean(&uv, &isolation, &cleaned, &how)
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
            }
        };

        match cleaned {
            Ok(freed) => {
                // What the removed releases left is cleaned, so their
                // builds are forgotten; a whole clean is dated.

                let forgotten: Vec<(String, String)> = gone
                    .into_iter()
                    .map(|built| (built.app, built.release))
                    .collect();

                if let Err(error) = store.forget_uv_builds(cache, &forgotten) {
                    tracing::warn!(%error, "forgetting the builds cleaned from the uv cache {cache} failed");
                }

                if whole {
                    let key = format!("{}{cache}", uv_cache::CLEANED);

                    if let Err(error) = store.set_node_value(&key, &now_unix_ms().to_string()) {
                        tracing::warn!(%error, "recording the clean of the uv cache {cache} failed");
                    }
                }

                if freed > 0 {
                    self.handle.events.emit(
                        "cache.pruned",
                        &name,
                        "notice",
                        &uv_cache::cleaned_message(&how, freed, &why),
                    );
                }

                entry.freed = freed;
            }
            Err(error) => {
                self.handle.events.emit(
                    "cache.prune_failed",
                    &name,
                    "warning",
                    &format!(
                        "cleaning {} {} failed: {error}",
                        how.describe(),
                        why.describe()
                    ),
                );
                entry.error = error;
            }
        }

        Some(entry)
    }

    /// Issue 1202: prune the daemon's cache as `muructl cache prune
    /// daemon` does, when `[daemon] prune_cache` says to. What went is
    /// an event, and so is a prune that fails, which is nothing more.
    async fn prune_cache_when_set(&self, why: crate::cache::Why) {
        let (prune, _) = *self.handle.info.prune_cache.read().expect("cache poisoned");

        if !prune {
            return;
        }

        if let Err(error) = self.prune_cache_for(why.clone(), None, None, false).await {
            self.handle.events.emit(
                "cache.prune_failed",
                "cache",
                "warning",
                &format!("the prune {} failed: {}", why.describe(), error.message()),
            );
        }
    }

    /// Prune the daemon's cache: the runtime libraries of other
    /// versions, or of the version or tag named, and, with neither
    /// named, the downloaded Pythons no release uses. What went is a
    /// `cache.pruned` event saying `why`, and what could not be removed
    /// a `cache.prune_failed` one.
    async fn prune_cache_for(
        &self,
        why: crate::cache::Why,
        version: Option<String>,
        tag: Option<String>,
        dry_run: bool,
    ) -> Result<pb::RemoveCacheResponse, Status> {
        let releases = self.handle.store.releases(None).map_err(internal)?;
        let locations = self.handle.info.locations.clone();

        let answer = tokio::task::spawn_blocking(move || {
            crate::cache::prune_state(&locations, &releases, version, tag, dry_run)
        })
        .await
        .map_err(internal)?;

        if let Some(message) = crate::cache::pruned_message(&answer, &why) {
            self.handle
                .events
                .emit("cache.pruned", "cache", "notice", &message);
        }

        if let Some(message) = crate::cache::failed_message(&answer, &why) {
            self.handle
                .events
                .emit("cache.prune_failed", "cache", "warning", &message);
        }

        Ok(answer)
    }

    /// The releases kept of an application beside the serving and
    /// rollback ones (issue 1157), with where the number is set: its own
    /// `keep_releases`, else the daemon's; none when every release is
    /// kept.
    fn keep_releases(&self, app: &str) -> Option<(u32, &'static str)> {
        let own = self
            .handle
            .store
            .app(app)
            .ok()
            .and_then(|record| record.settings.keep_releases);

        own.map(|keep| (keep, crate::app_settings::LAYER))
            .or_else(|| {
                self.handle
                    .info
                    .keep_releases
                    .read()
                    .expect("retention poisoned")
                    .map(|keep| (keep, "daemon configuration"))
            })
    }

    /// Issue 1157: prune the application to its `keep_releases`, as
    /// `muructl release prune --keep` would, and the logs of the
    /// releases that are gone with them. What was removed is an event
    /// with the bytes given back, and a prune that fails is a warning
    /// event and nothing more.
    async fn apply_retention(&self, app: &str) {
        let Some((keep, _)) = self.keep_releases(app) else {
            return;
        };

        let pruned = Admin::prune_releases(
            self,
            Request::new(pb::PruneReleasesRequest {
                app: app.to_owned(),
                keep,
                force: false,
                keep_logs: false,
                dry_run: false,
            }),
        )
        .await
        .map(Response::into_inner);

        let answer = match pruned {
            Ok(answer) => answer,
            Err(status) => {
                self.handle.events.emit(
                    "release.retention_failed",
                    app,
                    "warning",
                    &format!(
                        "keep_releases = {keep} was not applied: {}",
                        status.message()
                    ),
                );
                return;
            }
        };

        let removed: Vec<&str> = answer
            .removed
            .iter()
            .filter(|release| release.error.is_empty())
            .map(|release| release.id.as_str())
            .collect();
        let failed: Vec<String> = answer
            .removed
            .iter()
            .filter(|release| !release.error.is_empty())
            .map(|release| format!("{}: {}", release.id, release.error))
            .collect();

        if !failed.is_empty() {
            self.handle.events.emit(
                "release.retention_failed",
                app,
                "warning",
                &format!(
                    "keep_releases = {keep} could not remove {}",
                    failed.join("; ")
                ),
            );
        }

        if removed.is_empty() {
            return;
        }

        // The logs of releases that are gone, these and any removed
        // before, with their archives.

        let logs = Admin::prune_logs(
            self,
            Request::new(pb::PruneLogsRequest {
                keep: None,
                older_than_s: 0,
                orphaned: true,
                dry_run: false,
            }),
        )
        .await
        .map(Response::into_inner);

        let logs_freed = match logs {
            Ok(logs) => logs.freed,
            Err(status) => {
                self.handle.events.emit(
                    "release.retention_failed",
                    app,
                    "warning",
                    &format!(
                        "the logs of releases that are gone were not removed: {}",
                        status.message()
                    ),
                );
                0
            }
        };

        self.handle.events.emit(
            "release.retention",
            app,
            "notice",
            &format!(
                "keep_releases = {keep}: removed {}, freeing {}",
                removed.join(", "),
                muru_config::format_size_approx(answer.freed + logs_freed)
            ),
        );
    }

    /// What the plan's deploys and promotions would do beyond starting
    /// their releases, for the report: nothing for a held release, since
    /// traffic stays where it is, and otherwise what becomes of the
    /// release each application's last deploy or promotion takes over
    /// from.
    fn deploy_notes(&self, plan: &Plan, deploying: &Deploying) -> Vec<String> {
        let mut last: BTreeMap<&str, &str> = BTreeMap::new();

        for change in &plan.changes {
            match &change.action {
                Action::Deploy {
                    app,
                    id,
                    added: Added::Serving,
                    ..
                }
                | Action::Promote { app, id } => {
                    last.insert(app, id);
                }
                _ => {}
            }
        }

        last.into_iter()
            .filter_map(|(app, id)| {
                let serving = self.handle.store.app(app).ok()?.current?;
                let spec = self.handle.store.release(app, &serving).ok()?.spec;

                Some(if deploying.retain.lasts.is_zero() {
                    format!(
                        "{app}@{serving} stops once it has drained, when {app}@{id} takes its place"
                    )
                } else {
                    format!(
                        "{app}@{serving} stays warm for {} with {}, when {app}@{id} takes its place",
                        muru_config::format_duration(deploying.retain.lasts),
                        crate::daemon::retained_workers_phrase(&spec, deploying.retain.workers)
                    )
                })
            })
            .collect()
    }

    /// The prepare phase's records (section 10.10): the applications the
    /// plan creates, with the identity and priority their processes start
    /// with, and the releases it adds, a stopped one as it stays. Fails
    /// with the change that failed and why.
    fn record(
        &self,
        plan: &Plan,
        report: &mut pb::ConfigReport,
        prepared: &mut Prepared,
    ) -> Result<(), String> {
        let store = &self.handle.store;

        for (change, message) in plan.changes.iter().zip(report.changes.iter_mut()) {
            // An application's identity and priority are kept as they
            // were, to put back should the apply fail.

            if let Action::SetAppIdentity { app, .. }
            | Action::SetAppPriority { app, .. }
            | Action::SetAppData { app, .. }
            | Action::SetAppPlaces { app, .. }
            | Action::SetAppVars { app, .. } = &change.action
                && !prepared.apps.contains(app)
                && !prepared.settings.iter().any(|kept| &kept.name == app)
                && let Ok(kept) = store.app(app)
            {
                prepared.settings.push(kept);
            }

            let outcome = match &change.action {
                Action::CreateApp { app } => store.ensure_app(app).map(|_| {
                    prepared.apps.push(app.clone());
                    "created".to_owned()
                }),
                Action::SetAppIdentity {
                    app,
                    user,
                    group,
                    umask,
                } => store
                    .set_app_identity(app, user.as_deref(), group.as_deref(), umask.as_deref())
                    .map(|()| "set".to_owned()),
                Action::SetAppPriority { app, priority } => store
                    .set_app_priority(app, *priority)
                    .map(|()| "set".to_owned()),
                Action::SetAppData {
                    app,
                    data_dir,
                    media_dir,
                    uploads_dir,
                } => store
                    .set_app_data(
                        app,
                        data_dir.as_deref(),
                        media_dir.as_deref(),
                        uploads_dir.as_deref(),
                    )
                    .map(|()| "set".to_owned()),
                Action::SetAppPlaces { app, places } => {
                    store.set_app_places(app, places).map(|()| "set".to_owned())
                }
                Action::SetAppVars { app, vars } => {
                    store.set_app_vars(app, vars).map(|()| "set".to_owned())
                }
                Action::Deploy {
                    app,
                    id,
                    spec,
                    added,
                } => self.record_release(app, id, spec, *added).inspect(|_| {
                    prepared.releases.push((app.clone(), id.clone()));
                }),
                _ => continue,
            };

            match outcome {
                Ok(outcome) => message.outcome = outcome,
                Err(error) => {
                    message.outcome = format!("failed: {error}");
                    return Err(format!("{}: {error}", change.subject()));
                }
            }
        }

        Ok(())
    }

    /// Record a release the plan adds: left stopped, for a rollout, a
    /// promotion or a route split to start (section 10.4), or pending,
    /// for the prepare phase to start.
    fn record_release(
        &self,
        app: &str,
        id: &str,
        spec: &ReleaseSpec,
        added: Added,
    ) -> Result<String, crate::store::StoreError> {
        let store = &self.handle.store;

        // Issues 849 and 850: what the release serves is checked against
        // the application's data directory, and its static directory is
        // made empty.

        crate::places::prepare_release(
            &self.handle.info.locations.state.path,
            store,
            &self.handle.info.shared.read().expect("shared poisoned"),
            app,
            id,
            spec,
        )
        .map_err(crate::store::StoreError::Decode)?;
        store.create_release(app, id, spec)?;
        let source = crate::model::created_from(spec);

        if added == Added::Stopped {
            store.set_release_state(app, id, ReleaseState::Stopped, "declared and not started")?;
            self.handle.events.emit(
                "release.created",
                &format!("{app}@{id}"),
                "info",
                &format!("from {source}, left stopped"),
            );
            return Ok("recorded and stopped".to_owned());
        }

        self.handle.events.emit(
            "release.created",
            &format!("{app}@{id}"),
            "info",
            &format!("from {source}"),
        );
        Ok(format!("recorded ({})", ReleaseState::Pending))
    }

    /// The rest of an apply once its releases are recorded: the prepare
    /// phase starts them, the commit phase writes the rest and gives the
    /// edge one snapshot, and the releases and applications `--prune`
    /// removes go last. A release that does not start, or a commit that
    /// cannot be written, undoes the prepare phase.
    async fn complete(
        &self,
        plan: &Plan,
        report: &mut pb::ConfigReport,
        mut prepared: Prepared,
        deploying: &Deploying,
        tls: bool,
    ) {
        // Issue 1246: the releases' templates name the deployment the
        // files place each application in, which is recorded once the
        // apply is committed.

        let placed = plan
            .owners
            .iter()
            .filter(|((kind, _), _)| *kind == Kind::App)
            .map(|((_, app), deployment)| (app.clone(), deployment.clone()));
        let _placed = self.handle.info.place(placed);

        if let Err(error) = self.start_releases(plan, report, &mut prepared).await {
            self.undo(report, prepared, error).await;
            return;
        }

        if let Err(error) = self.commit(plan, report, deploying, tls).await {
            self.undo(report, prepared, error).await;
            return;
        }

        report.applied = true;
        let mut failures = 0;

        // ADR 0080: who owns what the files declared.

        for (kind, app) in plan.owners.keys() {
            if *kind == Kind::App {
                let _ = self.handle.store.mark_deployed(app, false);
            }
        }

        if let Err(error) = self.handle.store.set_owners(&plan.owners, &plan.files) {
            tracing::warn!(%error, "recording the deployments of what was applied failed");
        }

        // Section 9.1: what the files declare, for release prune to leave.

        for (app, ids) in &plan.declared {
            if let Err(error) = self.handle.store.set_declared_releases(app, ids) {
                tracing::warn!(%error, "recording what the applied files declare for {app} failed");
            }
        }

        for (change, message) in plan.changes.iter().zip(report.changes.iter_mut()) {
            let outcome = match &change.action {
                Action::RemoveRelease { app, id } => {
                    self.drain_and_remove(
                        app,
                        id,
                        "pruned: the applied files do not declare it",
                        false,
                    )
                    .await
                }
                Action::RemoveApp { app } => {
                    // Issue 943: its data directory goes with it when
                    // asked, found before the record that says where it
                    // is has gone.

                    let data = self
                        .data_dir(app)
                        .filter(|data| deploying.remove_data && data.exists());

                    match self.handle.store.delete_app(app) {
                        Ok(()) => self.remove_data(app, data).await,
                        Err(error) => Err(error.to_string()),
                    }
                }
                _ => continue,
            };

            message.outcome = outcome.unwrap_or_else(|error| format!("failed: {error}"));
        }

        for message in &report.changes {
            if message.outcome.starts_with("failed") {
                failures += 1;
            }
        }

        if !report.snapshot_error.is_empty() {
            failures += 1;
        }

        let summary = format!(
            "{} changes applied, {} failed, {} releases unchanged",
            plan.changes.len(),
            failures,
            plan.unchanged
        );
        self.handle.events.emit(
            "config.applied",
            "config",
            if failures == 0 { "notice" } else { "warning" },
            &summary,
        );
    }

    /// Start the releases the plan adds, held, and the releases it
    /// promotes that do not run, each in turn; the first that does not
    /// start stops the apply, with why.
    async fn start_releases(
        &self,
        plan: &Plan,
        report: &mut pb::ConfigReport,
        prepared: &mut Prepared,
    ) -> Result<(), String> {
        for (change, message) in plan.changes.iter().zip(report.changes.iter_mut()) {
            let (app, id) = match &change.action {
                Action::Deploy {
                    app,
                    id,
                    added: Added::Held | Added::Serving,
                    ..
                }
                | Action::Promote { app, id } => (app, id),
                _ => continue,
            };

            let (done_tx, done_rx) = oneshot::channel();
            self.handle
                .commands
                .send(Command::StartHeld {
                    app: app.clone(),
                    id: id.clone(),
                    done: done_tx,
                })
                .await
                .map_err(|_| STOPPING.to_owned())?;
            let started = done_rx.await.map_err(|_| STOPPING.to_owned())?;
            let release = self.handle.store.release(app, id);

            match started {
                Ok(started) => {
                    if started && matches!(change.action, Action::Promote { .. }) {
                        prepared.started.push((app.clone(), id.clone()));
                    }

                    if change.action.serves().is_none() {
                        let state = release.map_or(ReleaseState::Ready, |release| release.state);
                        message.outcome = format!("{state} and held: not serving");
                    }
                }
                Err(error) => {
                    // A release that failed says why, as `release show`
                    // and the events do.

                    let why = match release {
                        Ok(release)
                            if release.state == ReleaseState::Failed
                                && !release.message.is_empty() =>
                        {
                            release.message
                        }
                        _ => error,
                    };

                    message.outcome = format!("failed: {why}");
                    return Err(format!("{} did not start: {why}", change.subject()));
                }
            }
        }

        Ok(())
    }

    /// The commit phase (section 10.10): the daemon writes the plan's
    /// hosts, routes, upstreams, overlays, client classes, rate limits,
    /// access logs and promotions in one transaction and pushes one
    /// snapshot. A plan without any reads the TLS hosts' certificate
    /// files again (section 4.2), so applying the same file after a
    /// renewal is enough. A snapshot the edge does not take fails the
    /// apply, though the changes were made.
    async fn commit(
        &self,
        plan: &Plan,
        report: &mut pb::ConfigReport,
        deploying: &Deploying,
        tls: bool,
    ) -> Result<(), String> {
        let commits = plan.changes.iter().any(|change| {
            change.action.phase() == config::Phase::Commit || change.action.serves().is_some()
        });

        if !commits {
            if tls {
                self.renew_certificates(report).await;
            }

            return Ok(());
        }

        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::CommitApply {
                changes: plan.changes.clone(),
                retain: deploying.retain,
                done: done_tx,
            })
            .await
            .map_err(|_| STOPPING.to_owned())?;
        let committed = done_rx
            .await
            .map_err(|_| STOPPING.to_owned())?
            .map_err(|error| format!("nothing was written: {error}"))?;

        for ((change, message), outcome) in plan
            .changes
            .iter()
            .zip(report.changes.iter_mut())
            .zip(committed.outcomes)
        {
            let Some(outcome) = outcome else {
                continue;
            };

            message.outcome = match change.action.serves() {
                Some((app, id)) => {
                    let state = self
                        .handle
                        .store
                        .release(app, id)
                        .map_or(ReleaseState::Ready, |release| release.state);
                    format!("{state} and serving")
                }
                None => outcome,
            };
        }

        if let Some(error) = committed.snapshot_error {
            report.snapshot_error = error;
        }

        Ok(())
    }

    /// Read the TLS hosts' certificate files again and give the edge what
    /// was renewed, for an apply that changes nothing else.
    async fn renew_certificates(&self, report: &mut pb::ConfigReport) {
        match self.refresh_certificates().await {
            Ok(changes) => {
                if let Some(error) = changes.refused {
                    report.snapshot_error = format!(
                        "the renewed certificates of {}: {error}",
                        changes.renewed.join(", ")
                    );
                } else if !changes.renewed.is_empty() {
                    report.notes.push(format!(
                        "certificates of {} renewed; the edge has them",
                        changes.renewed.join(", ")
                    ));
                }

                for (subject, why) in changes.kept {
                    report
                        .warnings
                        .push(format!("{subject} keeps its certificate: {why}"));
                }
            }
            Err(error) => report.warnings.push(error),
        }
    }

    /// Undo an apply's prepare phase, which stopped at `error` (section
    /// 10.10): the releases it started that the daemon had are drained,
    /// the releases it recorded are removed, the identities and
    /// priorities it set are put back, and the applications it created
    /// are removed. The report says nothing was applied, and why.
    async fn undo(&self, report: &mut pb::ConfigReport, prepared: Prepared, error: String) {
        let store = &self.handle.store;

        for (app, id) in &prepared.started {
            let (done_tx, done_rx) = oneshot::channel();

            if self
                .handle
                .commands
                .send(Command::Drain {
                    app: app.clone(),
                    id: id.clone(),
                    done: done_tx,
                })
                .await
                .is_ok()
            {
                let _ = done_rx.await;
            }
        }

        let why = format!("the apply that added it was undone: {error}");

        // Its log is left, since it may say why the apply failed.

        for (app, id) in prepared.releases.iter().rev() {
            if let Err(why) = self.drain_and_remove(app, id, &why, true).await {
                tracing::warn!(%why, "removing {app}@{id} after a failed apply failed");
            }
        }

        for kept in &prepared.settings {
            let restored = store
                .set_app_identity(
                    &kept.name,
                    kept.user.as_deref(),
                    kept.group.as_deref(),
                    kept.umask.as_deref(),
                )
                .and_then(|()| store.set_app_priority(&kept.name, kept.priority))
                .and_then(|()| {
                    store.set_app_data(
                        &kept.name,
                        kept.data_dir.as_deref(),
                        kept.media_dir.as_deref(),
                        kept.uploads_dir.as_deref(),
                    )
                })
                .and_then(|()| store.set_app_places(&kept.name, &kept.places))
                .and_then(|()| store.set_app_vars(&kept.name, &kept.vars));

            if let Err(why) = restored {
                tracing::warn!(%why, "restoring {} after a failed apply failed", kept.name);
            }
        }

        for app in prepared.apps.iter().rev() {
            if let Err(why) = store.delete_app(app) {
                tracing::warn!(%why, "removing {app} after a failed apply failed");
            }
        }

        for message in &mut report.changes {
            if !message.outcome.starts_with("failed") {
                message.outcome = "not applied".to_owned();
            }
        }

        report.applied = false;
        self.handle.events.emit(
            "config.apply_failed",
            "config",
            "error",
            &format!("nothing applied: {error}"),
        );
        report.errors.push(error);
    }

    /// Drain a release if it runs, then drop its record and its files,
    /// with a `release.removed` event saying `why`. This is the path of an
    /// apply; what the protected releases of section 9.1 are does not
    /// apply to it, since a prune there removes what the files do not name.
    async fn drain_and_remove(
        &self,
        app: &str,
        id: &str,
        why: &str,
        keep_logs: bool,
    ) -> Result<String, String> {
        let running = self
            .handle
            .store
            .release(app, id)
            .is_ok_and(|release| release.state.is_running());

        let stored = self
            .handle
            .store
            .release(app, id)
            .ok()
            .and_then(|release| release.spec.stored);

        let mut outcome = "removed";

        if running {
            let (done_tx, done_rx) = oneshot::channel();
            self.handle
                .commands
                .send(Command::Drain {
                    app: app.to_owned(),
                    id: id.to_owned(),
                    done: done_tx,
                })
                .await
                .map_err(|_| STOPPING.to_owned())?;
            done_rx.await.map_err(|_| STOPPING.to_owned())??;
            outcome = "stopped and removed";
        }

        self.handle
            .store
            .delete_release(app, id)
            .map_err(|error| error.to_string())?;
        self.handle
            .events
            .emit("release.removed", &format!("{app}@{id}"), "notice", why);
        self.told_removed();

        for failure in self.remove_files(app, id, keep_logs).await {
            tracing::warn!("removing a file of {app}@{id} failed: {failure}");
        }

        // Section 8.8: the stored source it ran from goes with it when
        // no other release runs from it.

        for failure in self.settle_sources(app, stored.into_iter().collect()).await {
            tracing::warn!("removing the source of {app}@{id} failed: {failure}");
        }

        Ok(outcome.to_owned())
    }

    /// Remove a release's files off the async workers, saying what could
    /// not be removed.
    async fn remove_files(&self, app: &str, id: &str, keep_logs: bool) -> Vec<String> {
        let locations = self.handle.info.locations.clone();
        let (app, id) = (app.to_owned(), id.to_owned());

        tokio::task::spawn_blocking(move || removal::remove_files(&locations, &app, &id, keep_logs))
            .await
            .unwrap_or_else(|error| vec![error.to_string()])
    }

    /// What the daemon's command loop says is referenced now.
    async fn referenced_releases(&self) -> Result<BTreeSet<(String, String)>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::ReferencedReleases { done: done_tx })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;

        done_rx.await.map_err(|_| Status::unavailable(STOPPING))
    }

    /// What deciding a removal needs to know of an application's releases.
    fn candidates(
        &self,
        app: &str,
        referenced: &BTreeSet<(String, String)>,
    ) -> Result<Vec<removal::Candidate>, Status> {
        let store = &self.handle.store;
        let declared = store.declared_releases(app).map_err(internal)?;

        Ok(store
            .releases(Some(app))
            .map_err(internal)?
            .into_iter()
            .map(|release| removal::Candidate {
                declared: declared.contains(&release.id),
                referenced: referenced.contains(&(app.to_owned(), release.id.clone())),
                id: release.id,
                state: release.state,
                created_unix_ms: release.created_unix_ms,
            })
            .collect())
    }

    /// What the planned releases take, as the answer a removal gives
    /// before anything has gone.
    async fn measured(
        &self,
        planned: &[Planned],
        keep_logs: bool,
        dry_run: bool,
    ) -> Result<pb::RemoveReleasesResponse, Status> {
        let locations = self.handle.info.locations.clone();
        let keys: Vec<(String, String)> = planned
            .iter()
            .map(|item| (item.app.clone(), item.id.clone()))
            .collect();

        // Section 8.8: a stored source goes with the last release that
        // runs from it, and is counted with that release.

        let sources: Vec<Option<PathBuf>> = self
            .sources_freed(planned)
            .into_iter()
            .map(|freed| freed.map(|(tree, _)| tree))
            .collect();

        let (each, together) = tokio::task::spawn_blocking(move || {
            removal::measure_releases(&locations, &keys, &sources, keep_logs)
        })
        .await
        .map_err(internal)?;

        Ok(pb::RemoveReleasesResponse {
            removed: planned
                .iter()
                .zip(&each)
                .map(|(item, disk)| pb::RemovedRelease {
                    app: item.app.clone(),
                    id: item.id.clone(),
                    state: item.state.to_string(),
                    created_unix_ms: item.created_unix_ms,
                    disk_bytes: disk.freed,
                    why: item.why.as_str().to_owned(),
                    error: String::new(),
                })
                .collect(),
            kept: Vec::new(),
            freed: together.freed,
            dry_run,
            ..Default::default()
        })
    }

    /// Measure what the planned releases take and, unless this is a dry
    /// run, remove them one at a time. The daemon checks each again as it
    /// drops the record, so one that became protected since it was chosen
    /// is reported and left.
    async fn carry_out(
        &self,
        planned: Vec<Planned>,
        keep_logs: bool,
        dry_run: bool,
    ) -> Result<pb::RemoveReleasesResponse, Status> {
        let mut answer = self.measured(&planned, keep_logs, dry_run).await?;

        if dry_run {
            return Ok(answer);
        }

        let freed = self.sources_freed(&planned);
        let apps: BTreeSet<&str> = planned.iter().map(|item| item.app.as_str()).collect();

        for ((item, message), freed) in planned.iter().zip(answer.removed.iter_mut()).zip(freed) {
            let (done_tx, done_rx) = oneshot::channel();
            self.handle
                .commands
                .send(Command::ForgetRelease {
                    app: item.app.clone(),
                    id: item.id.clone(),
                    done: done_tx,
                })
                .await
                .map_err(|_| Status::unavailable(STOPPING))?;

            if let Err(why) = done_rx.await.map_err(|_| Status::unavailable(STOPPING))? {
                message.error = why;
                continue;
            }

            self.handle.events.emit(
                "release.removed",
                &format!("{}@{}", item.app, item.id),
                "notice",
                item.why.event_message(),
            );

            let mut failures = self.remove_files(&item.app, &item.id, keep_logs).await;

            if let Some((_, digest)) = freed {
                failures.extend(self.settle_sources(&item.app, vec![digest]).await);
            }

            message.error = failures.join("; ");
        }

        // Section 8.8: after each prune, the sources no release has
        // used within an hour go too.

        for app in apps {
            for failure in self.settle_sources(app, Vec::new()).await {
                tracing::warn!("removing an unused source of {app} failed: {failure}");
            }
        }

        if answer
            .removed
            .iter()
            .any(|release| release.error.is_empty())
        {
            self.told_removed();
        }

        settle_freed(&mut answer);
        Ok(answer)
    }

    /// The daemon's source store (section 8.8).
    fn sources(&self) -> Result<crate::sources::Sources, Status> {
        self.handle
            .info
            .provisioning
            .sources
            .clone()
            .ok_or_else(|| Status::unimplemented("there is no source store here"))
    }

    /// A stored source as the API gives it, with the releases that run
    /// from it and without what it takes on disk, which a caller that
    /// wants it measures.
    fn stored_source(&self, stored: &crate::sources::Stored, new: bool) -> pb::StoredSource {
        stored_source_message(&self.handle.store, stored, new)
    }

    /// The stored sources the planned removals would leave with no
    /// release (section 8.8), each beside the last of the planned
    /// releases that uses it, which is the one it is counted with and
    /// removed after: the directory, and the digest.
    fn sources_freed(&self, planned: &[Planned]) -> Vec<Option<(PathBuf, String)>> {
        let mut freed = vec![None; planned.len()];

        let Ok(sources) = self.sources() else {
            return freed;
        };

        let mut apps: Vec<&str> = planned.iter().map(|item| item.app.as_str()).collect();
        apps.sort_unstable();
        apps.dedup();

        for app in apps {
            let releases = self.handle.store.releases(Some(app)).unwrap_or_default();
            let going = |id: &str| planned.iter().any(|item| item.app == app && item.id == id);

            let staying: BTreeSet<&str> = releases
                .iter()
                .filter(|release| !going(&release.id))
                .filter_map(|release| release.spec.stored.as_deref())
                .collect();

            // A later planned release that uses the same source takes
            // it from an earlier one.

            let mut last: BTreeMap<&str, usize> = BTreeMap::new();

            for (index, item) in planned.iter().enumerate() {
                let stored = releases
                    .iter()
                    .find(|release| item.app == app && release.id == item.id)
                    .and_then(|release| release.spec.stored.as_deref());

                if let Some(digest) = stored.filter(|digest| !staying.contains(digest)) {
                    last.insert(digest, index);
                }
            }

            for (digest, index) in last {
                if let Ok(tree) = sources.tree(app, digest) {
                    freed[index] = Some((tree, digest.to_owned()));
                }
            }
        }

        freed
    }

    /// Remove the stored sources of `app` that no release names
    /// (section 8.8): those in `released`, which releases just removed
    /// ran from, at once, and any other once it has gone unused for an
    /// hour. Each is a `source.removed` event with what it gave back.
    /// What could not be removed is given, for the caller to report.
    async fn settle_sources(&self, app: &str, released: Vec<String>) -> Vec<String> {
        let Ok(sources) = self.sources() else {
            return Vec::new();
        };

        let named: Vec<String> = self
            .handle
            .store
            .releases(Some(app))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|release| release.spec.stored)
            .collect();
        let app = app.to_owned();
        let events = self.handle.events.clone();

        tokio::task::spawn_blocking(move || {
            let held = sources.of(&app);
            let unused =
                crate::sources::unused(&held, &named, &released, std::time::SystemTime::now());
            let mut failures = Vec::new();

            for stored in unused {
                let digest = &stored.record.digest;

                match sources.remove(&app, digest) {
                    Ok(bytes) => events.emit(
                        "source.removed",
                        &app,
                        "notice",
                        &format!(
                            "{digest}, freeing {}: {}",
                            muru_config::format_size_approx(bytes),
                            if released.contains(digest) {
                                "the last release that ran from it was removed"
                            } else {
                                "no release used it within an hour of its upload"
                            }
                        ),
                    ),
                    Err(error) => failures.push(error),
                }
            }

            failures
        })
        .await
        .unwrap_or_else(|error| vec![error.to_string()])
    }

    /// At start, when no upload can be under way: remove what uploads
    /// that never finished left, and the sources no release has used
    /// within an hour.
    async fn settle_sources_at_start(&self) {
        let Ok(sources) = self.sources() else {
            return;
        };

        let apps = tokio::task::spawn_blocking(move || {
            sources.clear_incoming();
            sources.apps()
        })
        .await
        .unwrap_or_default();

        for app in apps {
            for failure in self.settle_sources(&app, Vec::new()).await {
                tracing::warn!("removing an unused source of {app} failed: {failure}");
            }
        }
    }

    /// The daemon's certificate store, whether the daemon is the
    /// system's, and what names a certificate.
    fn certificate_uses(
        &self,
    ) -> Result<(crate::certs::Store, bool, Vec<crate::certs::Use>), Status> {
        let hosts = self.handle.store.hosts().map_err(internal)?;
        let info = &self.handle.info;

        let (store, system) = {
            let defined = info.defined.read().expect("defined poisoned");
            (defined.certs.clone(), defined.system)
        };

        let listeners = info
            .listener_certificates
            .read()
            .expect("listener certificates poisoned")
            .clone();

        Ok((store, system, crate::certs::uses(&hosts, &listeners)))
    }

    /// Push a snapshot with the hosts and routes as they now are.
    async fn refresh_certificates(&self) -> Result<CertificateChanges, String> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::RefreshCertificates { done: done_tx })
            .await
            .map_err(|_| STOPPING.to_owned())?;

        done_rx.await.map_err(|_| STOPPING.to_owned())
    }
}

/// A stored source as the API gives it: its record, and the releases
/// of its application that run from it.
fn stored_source_message(
    store: &crate::store::Store,
    stored: &crate::sources::Stored,
    new: bool,
) -> pb::StoredSource {
    let mut releases: Vec<String> = store
        .releases(Some(&stored.app))
        .unwrap_or_default()
        .into_iter()
        .filter(|release| release.spec.stored.as_deref() == Some(stored.record.digest.as_str()))
        .map(|release| release.id)
        .collect();
    releases.sort_by_key(|id| config::release_order(id));

    pb::StoredSource {
        app: stored.app.clone(),
        digest: stored.record.digest.clone(),
        held: true,
        stored: new,
        archive_bytes: stored.record.archive_bytes,
        files: stored.record.files,
        bytes: stored.record.bytes,
        disk_bytes: 0,
        stored_unix_ms: stored.record.stored_unix_ms,
        packed_from: stored.record.packed_from.clone(),
        path: stored.path.display().to_string(),
        releases,
    }
}

/// The outcome when the daemon's command loop has gone.
const STOPPING: &str = "the daemon is stopping";

/// A release that was not removed gave nothing back, so with any left
/// the total is what those that went gave back.
fn settle_freed(answer: &mut pb::RemoveReleasesResponse) {
    if answer.removed.iter().any(|item| !item.error.is_empty()) {
        answer.freed = answer
            .removed
            .iter()
            .filter(|item| item.error.is_empty())
            .map(|item| item.disk_bytes)
            .sum();
    }
}

/// A release chosen for removal, before its disk use is known.
struct Planned {
    app: String,
    id: String,
    state: ReleaseState,
    created_unix_ms: u64,
    why: removal::Reason,
}

/// A report with one parse error and nothing else.
/// What an apply's request declares: its documents, one to a deployment,
/// or the single document of a request that names no deployments.
fn declared_by(
    document: &str,
    documents: &[String],
    files: &[String],
    owned: &crate::deployments::Owners,
) -> Result<crate::deployments::Declared, String> {
    let texts: Vec<&str> = if documents.is_empty() {
        vec![document]
    } else {
        documents.iter().map(String::as_str).collect()
    };
    let parsed = texts
        .into_iter()
        .enumerate()
        .map(|(index, text)| {
            let file = files.get(index).cloned().unwrap_or_default();
            muru_config::Document::parse(text).map(|document| (document, file))
        })
        .collect::<Result<Vec<_>, _>>()?;

    crate::deployments::fold(parsed, owned)
}

fn parse_failure(error: String) -> pb::ConfigReport {
    pb::ConfigReport {
        errors: vec![error],
        ..Default::default()
    }
}

/// The answer to a --no-wait apply, once its releases are recorded: what
/// is still to happen reads as pending.
fn early_report(report: &pb::ConfigReport) -> pb::ConfigReport {
    let mut early = report.clone();
    early.applied = true;

    for message in &mut early.changes {
        if message.outcome.is_empty() {
            message.outcome = "pending".to_owned();
        }
    }

    early.notes.push(
        "the rest of the apply waits for its releases to start; a config.applied or \
         config.apply_failed event says how it ended"
            .to_owned(),
    );
    early
}

/// The deployment that owns an object, `default` when none is recorded.
fn owner_of(owners: &crate::deployments::Owners, kind: Kind, key: &str) -> String {
    owners
        .get(&(kind, key.to_owned()))
        .map_or(crate::deployments::DEFAULT, String::as_str)
        .to_owned()
}

fn report_message(plan: &Plan) -> pb::ConfigReport {
    pb::ConfigReport {
        errors: plan.errors.clone(),
        warnings: plan.warnings.clone(),
        changes: plan
            .changes
            .iter()
            .map(|change| pb::ConfigChange {
                action: change.action.name().to_owned(),
                subject: change.subject(),
                detail: change.detail.clone(),
                outcome: String::new(),
            })
            .collect(),
        unchanged: plan.unchanged,
        applied: false,
        notes: plan.notes.clone(),
        snapshot_error: String::new(),
    }
}

/// Issue 759: how the routes that split traffic, with the active
/// overlays laid over them, share it by application and release, where
/// that differs from what serving implies.
fn traffic_lines(
    store: &crate::store::Store,
) -> Result<std::collections::BTreeMap<(String, String), String>, crate::store::StoreError> {
    let overlays = store.overlays()?;
    let states = store.overlay_states()?;
    let serving = store
        .apps()?
        .into_iter()
        .filter_map(|app| app.current.map(|current| (app.name, current)))
        .collect();
    Ok(crate::overlays::traffic_lines(
        &store.routes()?,
        &crate::overlays::ordered(&overlays, &states),
        &serving,
    ))
}

/// Section 4.12 (issue 757): each application's maintenance as the edge
/// serves it, by name: whether it is on, and the active overlay whose
/// setting is in force, if one is, over `muructl maintenance`'s.
fn app_maintenance(
    store: &crate::store::Store,
) -> Result<impl Fn(&str) -> (bool, String) + use<>, crate::store::StoreError> {
    let base: std::collections::BTreeSet<String> = store
        .maintenance()?
        .into_iter()
        .map(|(app, _)| app)
        .collect();
    let overlays = store.overlays()?;
    let states = store.overlay_states()?;
    let settings =
        crate::overlays::maintenance_settings(&crate::overlays::ordered(&overlays, &states));

    Ok(move |app: &str| {
        settings
            .get(app)
            .cloned()
            .unwrap_or_else(|| (base.contains(app), String::new()))
    })
}

fn app_message(app: crate::model::App, (maintenance, by): (bool, String)) -> pb::App {
    pb::App {
        deployment: String::new(),
        caps_in_force: Vec::new(),
        name: app.name,
        current_release: app.current.unwrap_or_default(),
        previous_release: app.previous.unwrap_or_default(),
        resource_version: app.resource_version,
        created_unix_ms: app.created_unix_ms,
        user: app.user.unwrap_or_default(),
        group: app.group.unwrap_or_default(),
        umask: app.umask.unwrap_or_default(),
        maintenance,
        maintenance_overlay: by,
        priority: app.priority,
        settings: Some(app.settings.to_message()),
    }
}

impl Service {
    /// Issue 1255: the caps in force on what an application may ask
    /// for a request, the node's alone for one that does not exist.
    fn caps_in_force(&self, around: &crate::caps::Around) -> Vec<pb::RequestCap> {
        let info = &self.handle.info;

        around.in_force(
            &info.limits.read().expect("limits poisoned"),
            &info.caps_stated.read().expect("caps poisoned"),
        )
    }

    /// The release named, or the application's current release when none
    /// is; checked to exist.
    /// Section 9.6: the applications whose deploys and rollouts an active
    /// overlay freezes, with the overlays that do.
    fn frozen(&self) -> Result<BTreeMap<String, Vec<String>>, crate::store::StoreError> {
        let overlays = self.handle.store.overlays()?;
        let states = self.handle.store.overlay_states()?;
        Ok(crate::overlays::freezes(&crate::overlays::ordered(
            &overlays, &states,
        )))
    }

    /// Refuse to `what` an application an active overlay freezes, unless
    /// overridden, which is recorded as a warning event.
    fn check_freeze(&self, app: &str, what: &str, override_freeze: bool) -> Result<(), Status> {
        let frozen = self.frozen().map_err(internal)?;

        let Some(by) = frozen.get(app) else {
            return Ok(());
        };

        let by = by.join(", ");

        if !override_freeze {
            return Err(Status::failed_precondition(format!(
                "deploys of {app} are frozen by overlay {by}; give --override-freeze to {what} anyway"
            )));
        }

        self.handle.events.emit(
            "deploy.freeze_overridden",
            app,
            "warning",
            &format!("{what} despite the freeze set by overlay {by}"),
        );
        Ok(())
    }

    /// What the workers of a release say of the requests they have
    /// (section 11.7); nothing for one that cannot be asked.
    async fn bookkeeping(&self, app: String, release: String) -> Vec<crate::host::WorkerReply> {
        let (done_tx, done_rx) = oneshot::channel();
        let sent = self
            .handle
            .commands
            .send(Command::Debug {
                app,
                id: release,
                op: crate::in_worker::OPERATION.to_owned(),
                worker: None,
                args: crate::in_worker::arguments(),
                done: done_tx,
            })
            .await;

        if sent.is_err() {
            return Vec::new();
        }

        done_rx.await.ok().and_then(Result::ok).unwrap_or_default()
    }

    fn current_release(&self, app: &str, release: &str) -> Result<String, Status> {
        if app.is_empty() {
            return Err(Status::invalid_argument(
                "name the application: the daemon serves any number of them",
            ));
        }

        let release = if release.is_empty() {
            let record = self.handle.store.app(app).map_err(not_found)?;
            record.current.ok_or_else(|| {
                Status::failed_precondition(format!("{app} has no current release"))
            })?
        } else {
            release.to_owned()
        };
        self.handle
            .store
            .release(app, &release)
            .map_err(not_found)?;
        Ok(release)
    }

    /// Whether a release runs a managed HTTP server.
    fn is_managed(&self, app: &str, release: &str) -> bool {
        self.handle
            .store
            .release(app, release)
            .is_ok_and(|release| release.spec.http.is_some())
    }

    /// Ask the daemon to restart a managed server release's instances
    /// one at a time, or to end such a restart, and answer with the
    /// instances it names as workers of the group `http`.
    async fn ask_servers(
        &self,
        app: &str,
        release: &str,
        cancel: bool,
        index: Option<u32>,
        force: bool,
    ) -> Result<Vec<pb::Worker>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::RestartServers {
                app: app.to_owned(),
                id: release.to_owned(),
                cancel,
                index,
                force,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let instances = done_rx
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;

        Ok(instances
            .into_iter()
            .map(|(index, pid)| pb::Worker {
                index,
                pid,
                group: "http".to_owned(),
                ..pb::Worker::default()
            })
            .collect())
    }

    /// Section 9.9 (issue 393): every instance of a managed server
    /// release restarted in turn by the daemon's supervisor, each
    /// waiting for its readiness probe. A restart that stops early, an
    /// instance not coming back, fails the call that waited for it.
    async fn restart_servers(
        &self,
        request: pb::RestartReleaseRequest,
        release: String,
    ) -> Result<Response<pb::RestartReleaseResponse>, Status> {
        if !request.group.is_empty() {
            return Err(Status::invalid_argument(format!(
                "release {}@{release} runs a managed HTTP server, which has no worker groups",
                request.app
            )));
        }

        let marked = self
            .ask_servers(&request.app, &release, false, request.index, request.force)
            .await?;

        if request.wait {
            let deadline = tokio::time::Instant::now() + restart_wait(request.wait_timeout_ms);

            while self.restart_of(&request.app, &release).is_some()
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(RESTART_POLL).await;
            }

            let failure = self
                .handle
                .info
                .server_restarts
                .lock()
                .expect("server restarts poisoned")
                .get(&(request.app.clone(), release.clone()))
                .and_then(|restart| restart.failure.clone());

            if let Some(why) = failure {
                return Err(Status::aborted(format!(
                    "the restart of {}@{release} stopped: {why}",
                    request.app
                )));
            }
        }

        Ok(Response::new(pb::RestartReleaseResponse {
            restart: self.restart_of(&request.app, &release),
            app: request.app,
            release,
            workers: marked,
            instances: true,
        }))
    }

    /// Ask a release's host something of its own (section 10.14), and
    /// answer with the workers it names.
    async fn ask_host(
        &self,
        app: &str,
        release: &str,
        op: &str,
        args: serde_json::Value,
    ) -> Result<Vec<pb::Worker>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::Debug {
                app: app.to_owned(),
                id: release.to_owned(),
                op: op.to_owned(),
                worker: None,
                args,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable("the daemon is stopping"))?;
        let answered = tokio::time::timeout(HOST_ANSWER_WAIT, done_rx)
            .await
            .map_err(|_| {
                Status::deadline_exceeded(format!(
                    "the host did not answer in {} seconds",
                    HOST_ANSWER_WAIT.as_secs()
                ))
            })?
            .map_err(|_| Status::unavailable("the daemon is stopping"))?
            .map_err(Status::failed_precondition)?;

        Ok(answered
            .into_iter()
            .map(|reply| pb::Worker {
                index: reply.index,
                pid: reply.pid,
                group: reply.group,
                ..pb::Worker::default()
            })
            .collect())
    }

    /// The restart of every worker a release's host has under way, as
    /// the daemon last published it.
    fn restart_of(&self, app: &str, release: &str) -> Option<pb::RestartStatus> {
        let key = (app.to_owned(), release.to_owned());

        // A managed server's restart is the daemon's own to report.

        let servers = self
            .handle
            .info
            .server_restarts
            .lock()
            .expect("server restarts poisoned")
            .get(&key)
            .and_then(|restart| restart.progress.as_ref().map(restart_status));

        if servers.is_some() {
            return servers;
        }

        self.handle
            .info
            .live
            .lock()
            .expect("live poisoned")
            .get(&key)
            .and_then(|live| live.restart.as_ref())
            .map(restart_status)
    }

    /// Send a rollout action to the daemon and answer with the rollout.
    async fn control_rollout(
        &self,
        app: String,
        action: RolloutAction,
    ) -> Result<Response<pb::Rollout>, Status> {
        let (done_tx, done_rx) = oneshot::channel();
        self.handle
            .commands
            .send(Command::ControlRollout {
                app,
                action,
                done: done_tx,
            })
            .await
            .map_err(|_| Status::unavailable(STOPPING))?;
        let rollout = done_rx
            .await
            .map_err(|_| Status::unavailable(STOPPING))?
            .map_err(Status::failed_precondition)?;
        Ok(Response::new(rollout_message(&rollout)))
    }
}

/// The scaling state of a release's groups as the API shows it.
/// A release's groups' scaling as the admin API answers it.
pub fn scale_message(
    app: &str,
    release: &str,
    groups: Vec<(String, crate::scaling::ScaleStatus)>,
) -> pb::ScaleStatus {
    pb::ScaleStatus {
        app: app.to_owned(),
        release: release.to_owned(),
        traffic: String::new(),
        groups: groups
            .into_iter()
            .map(|(group, status)| pb::GroupScale {
                group,
                mode: status.spec.mode.as_str().to_owned(),
                min_workers: status.spec.min_workers,
                max_workers: status.spec.max_workers,
                desired: status.desired,
                ready: status.ready,
                pinned: status.pinned.is_some(),
                advisory: status.spec.advisory,
                slots_busy: status.busy,
                slots_total: status.total,
                idle_workers: status.idle,
                queue_wait_p95_ms: status.queue_wait_p95_ms,
                last_decision: status
                    .last
                    .as_ref()
                    .map(|(_, what)| what.clone())
                    .unwrap_or_default(),
                last_decision_age_ms: status
                    .last
                    .as_ref()
                    .map(|(age, _)| age.as_millis() as u64)
                    .unwrap_or_default(),
                reaps_last_hour: status.reaps,
                churn_budget: status.spec.churn_budget,
                suspended: status.suspended,
                policy: status.spec.describe(),
                scale_outs: status.decisions.0,
                scale_ins: status.decisions.1,
                floor: status.floor,
                ceiling: status.ceiling,
                capacity_from: status
                    .capacity
                    .as_ref()
                    .map(|capacity| capacity.sources.clone())
                    .unwrap_or_default(),
                scale_in_held: status
                    .capacity
                    .as_ref()
                    .is_some_and(|capacity| capacity.hold),
                cap: status.capacity.as_ref().map_or(0, |capacity| capacity.cap),
                cap_from: status
                    .capacity
                    .as_ref()
                    .filter(|capacity| capacity.cap > 0)
                    .map(|capacity| capacity.cap_from.clone())
                    .unwrap_or_default(),
                worker_cpu: status.workers.worker_cpu,
                gil_wait_p95_ms: status.workers.gil_wait_p95_ms,
                loop_lag_p95_ms: status.workers.loop_lag_p95_ms,
                handoff_queue_wait_p95_ms: status.workers.handoff_queue_wait_p95_ms,
                loop_wait_p95_ms: status.loop_wait_p95_ms,
                gc_share: status.workers.gc_share,
                bottleneck: status.diagnosis.bottleneck.to_owned(),
                diagnosis: status.diagnosis.summary.to_owned(),
                advice: status.diagnosis.advice.to_owned(),
            })
            .collect(),
    }
}

/// A rollout record as the API shows it.
fn rollout_message(rollout: &Rollout) -> pb::Rollout {
    pb::Rollout {
        app: rollout.app.clone(),
        id: rollout.id.clone(),
        candidate: rollout.candidate.clone(),
        baseline: rollout.baseline.clone(),
        steps: rollout
            .steps
            .iter()
            .map(|step| pb::RolloutStep {
                percent: step.percent,
                hold_ms: step.hold_ms,
            })
            .collect(),
        state: rollout.state.as_str().to_owned(),
        step: rollout.step as u32,
        percent: rollout.percent(),
        message: rollout.message.clone(),
        created_unix_ms: rollout.created_unix_ms,
        updated_unix_ms: rollout.updated_unix_ms,
        max_error_rate: rollout.gates.max_error_rate,
        max_p95_ms: rollout.gates.max_p95_ms.unwrap_or(0),
        max_p99_ms: rollout.gates.max_p99_ms.unwrap_or(0),
        max_worker_faults: rollout.gates.max_worker_faults,
        max_queue_wait_p95_ms: rollout.gates.max_queue_wait_p95_ms.unwrap_or(0),
        probes: rollout.gates.probes.clone(),
        min_requests: rollout.gates.min_requests,
        approve_each_step: rollout.approve_each_step,
        capacity: if rollout.shared.is_some() {
            "shared"
        } else {
            "own"
        }
        .to_owned(),
        totals: shared_counts(rollout, |shared| &shared.totals),
        baseline_workers: shared_counts(rollout, |shared| &shared.baseline),
        candidate_workers: shared_counts(rollout, |shared| &shared.candidate),
        sizing: rollout
            .shared
            .as_ref()
            .is_some_and(|shared| shared.sizing || shared.finishing),
    }
}

/// One of the maps of a rollout that shares capacity, by group; empty
/// for a rollout that does not.
fn shared_counts(
    rollout: &Rollout,
    of: impl Fn(&crate::model::SharedCapacity) -> &BTreeMap<String, u32>,
) -> BTreeMap<String, u32> {
    rollout
        .shared
        .as_ref()
        .map(|shared| of(shared).clone())
        .unwrap_or_default()
}

/// Section 8.7: the variables a planned release would get, by name and
/// never by value, with where each comes from: what it declares, then
/// what the daemon would pass on, through the code a start uses. Under
/// another user, `HOME`, `USER` and `LOGNAME` are that user's and so are
/// Muru's rather than the daemon's. A template (section 8.7.1) is the
/// exception to never by value: it is given as written with the value
/// it has now, which holds no secret, or why it has none.
fn planned_env(
    app: &str,
    id: &str,
    spec: &crate::model::ReleaseSpec,
    handle: &Handle,
    record: Option<&crate::model::App>,
) -> Vec<pb::DeployEnv> {
    let templates = planned_templates(app, id, spec, handle, record);

    let mut planned: Vec<pb::DeployEnv> = spec
        .env
        .iter()
        .map(|entry| pb::DeployEnv {
            template: entry.template.clone().unwrap_or_default(),
            value: match templates.get(&entry.name) {
                Some(Ok(value)) => value.clone(),
                _ => String::new(),
            },
            error: match templates.get(&entry.name) {
                Some(Err(error)) => error.clone(),
                _ => String::new(),
            },
            name: entry.name.clone(),
            secret: match (&entry.secret_store, &entry.secret_key) {
                (Some(store), Some(key)) => format!("{store}/{key}"),
                _ => String::new(),
            },
            as_file: entry.as_file,
            place: entry.place.clone().unwrap_or_default(),
            layer: spec
                .layers
                .0
                .get(&config::env_layer(&entry.name))
                .cloned()
                .unwrap_or_default(),
        })
        .collect();

    let pass_env = handle
        .info
        .pass_env
        .read()
        .expect("pass_env poisoned")
        .clone();
    let bytecode = spec.http.is_none().then(|| spec.bytecode.effective());
    let identity = planned_identity(app, handle, record);
    let mut passed: Vec<String> =
        crate::commands::passed_from_daemon(std::env::vars(), &pass_env, bytecode, identity)
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| !planned.iter().any(|entry| &entry.name == name))
            .collect();
    passed.sort();

    planned.extend(passed.into_iter().map(|name| {
        let account =
            identity.is_some() && crate::commands::ACCOUNT_VARIABLES.contains(&name.as_str());

        pb::DeployEnv {
            name,
            layer: if account {
                "set by Muru"
            } else {
                "passed from the daemon"
            }
            .to_owned(),
            ..Default::default()
        }
    }));
    planned
}

/// Section 8.7.1: the value each template of a planned release has now,
/// or why it has none, resolved as a start resolves it but for the
/// secrets, which no template may refer to, and the interpreter of an
/// environment that is not built yet, for which the release's own
/// stands.
fn planned_templates(
    app: &str,
    id: &str,
    spec: &crate::model::ReleaseSpec,
    handle: &Handle,
    record: Option<&crate::model::App>,
) -> BTreeMap<String, Result<String, String>> {
    if spec.env.iter().all(|entry| entry.template.is_none()) {
        return BTreeMap::new();
    }

    let identity = planned_identity(app, handle, record);
    let places = crate::places::release_places_of(
        &handle.info.locations.state.path,
        planned_record(app, handle, record),
        &handle.info.deployment_of(&handle.store, app),
        &handle.info.shared.read().expect("shared poisoned"),
        app,
        id,
        spec,
        None,
    );
    let place = |variable: &str, place: &str| places.env_value(&spec.source, variable, place);

    // The variables with a value as written, and those that are places.

    let env: Vec<(String, String)> = spec
        .env
        .iter()
        .filter_map(|entry| {
            match (&entry.place, &entry.value) {
                (Some(reference), _) => place(&entry.name, reference).ok(),
                (None, Some(value)) if entry.template.is_none() => Some(value.clone()),
                _ => None,
            }
            .map(|value| (entry.name.clone(), value))
        })
        .collect();

    let pass_env = handle
        .info
        .pass_env
        .read()
        .expect("pass_env poisoned")
        .clone();
    let bytecode = spec.http.is_none().then(|| spec.bytecode.effective());
    let base = crate::commands::passed_from_daemon(std::env::vars(), &pass_env, bytecode, identity);

    crate::commands::template_values(
        &env,
        &spec.env,
        &crate::commands::Interpreter {
            python: &spec.python,
            runtime: None,
            pycache: None,
            bytecode,
            base: Some(&base),
            places: &places.variables(),
        },
        app,
        id,
        &spec.source,
        &places.of(&spec.source),
    )
    .into_iter()
    .collect()
}

/// Issue 1053: the command lines a planned release would run, resolved
/// against what its processes would start with now: the daemon's base,
/// the release's variables that are text, a place or a template with a
/// value, and what Muru sets, its secrets left out (`command_plan`).
fn planned_commands(
    app: &str,
    id: &str,
    spec: &crate::model::ReleaseSpec,
    handle: &Handle,
    record: Option<&crate::model::App>,
) -> Vec<pb::PlannedCommand> {
    if spec.http.is_none() && spec.services.is_empty() && spec.commands.is_empty() {
        return Vec::new();
    }

    let identity = planned_identity(app, handle, record);
    let places = crate::places::release_places_of(
        &handle.info.locations.state.path,
        planned_record(app, handle, record),
        &handle.info.deployment_of(&handle.store, app),
        &handle.info.shared.read().expect("shared poisoned"),
        app,
        id,
        spec,
        None,
    );

    // The variables with a value as written, those that are places and
    // the templates that have a value now.

    let mut env: Vec<(String, String)> = spec
        .env
        .iter()
        .filter(|entry| entry.template.is_none())
        .filter_map(|entry| {
            match crate::commands::given(entry, &spec.source, &places) {
                Ok(crate::commands::Given::Value(value)) => Some(value),
                _ => None,
            }
            .map(|value| (entry.name.clone(), value))
        })
        .collect();

    env.extend(
        planned_templates(app, id, spec, handle, record)
            .into_iter()
            .filter_map(|(name, value)| value.ok().map(|value| (name, value))),
    );

    let pass_env = handle
        .info
        .pass_env
        .read()
        .expect("pass_env poisoned")
        .clone();
    let bytecode = spec.http.is_none().then(|| spec.bytecode.effective());
    let base = crate::commands::passed_from_daemon(std::env::vars(), &pass_env, bytecode, identity);
    let env = crate::commands::environment(
        env,
        &crate::commands::Interpreter {
            python: &spec.python,
            runtime: None,
            pycache: None,
            bytecode,
            base: Some(&base),
            places: &places.variables(),
        },
        app,
        id,
        &spec.source,
    );

    crate::command_plan::planned(
        spec,
        &crate::command_plan::Context {
            env: &env,
            places: &places,
            source: &spec.source,
            layers: &spec.layers.0,
        },
    )
}

/// Section 10.9: whom a release of the application would run as, as a
/// start decides it, without the events a start raises. A user the
/// system does not have is left to the start to report.
fn planned_identity(
    app: &str,
    handle: &Handle,
    record: Option<&crate::model::App>,
) -> Option<crate::host::Identity> {
    let named = planned_record(app, handle, record)
        .and_then(|record| record.user.map(|user| (user, record.group)));

    match named {
        Some((user, group)) if crate::host::Identity::can_switch() => {
            crate::host::Identity::lookup(&user, group.as_deref(), None).ok()
        }
        Some(_) => None,
        None => handle.info.service,
    }
}

/// Section 9.17: wait until the services of a release that start
/// automatically are running, each within its readiness timeout from
/// now and a little more for the changeover, and say which is not when
/// one is not. A service stopped by hand is not waited for.
async fn await_services(handle: &Handle, release: &Release) -> Result<(), String> {
    let wanted: Vec<(String, Duration)> = release
        .spec
        .services
        .iter()
        .filter(|(_, table)| crate::services::autostart_of(table))
        .map(|(name, table)| {
            let readiness = table
                .readiness
                .as_ref()
                .and_then(|readiness| readiness.timeout.as_deref())
                .and_then(|text| muru_config::parse_duration(text).ok())
                .unwrap_or(muru_config::DEFAULT_SERVICE_READINESS_TIMEOUT);
            (
                format!("{}/{name}", release.app),
                readiness + crate::services::stop_timeout_of(table) + Duration::from_secs(5),
            )
        })
        .collect();
    let began = tokio::time::Instant::now();

    loop {
        let waiting: Vec<(String, String, bool)> = {
            let services = handle.info.services.lock().expect("services poisoned");

            wanted
                .iter()
                .filter_map(|(address, within)| {
                    let status = services.iter().find(|status| &status.name == address);
                    let of_release = status
                        .and_then(|status| status.owner.as_ref())
                        .is_some_and(|(_, id)| id == &release.id);

                    match status {
                        Some(status) if status.held => None,
                        Some(status) if of_release && status.state == "running" => None,
                        Some(status) if of_release => Some((
                            address.clone(),
                            status.state.to_owned(),
                            began.elapsed() >= *within || status.state == "failed",
                        )),
                        _ => Some((
                            address.clone(),
                            "not started".to_owned(),
                            began.elapsed() >= *within,
                        )),
                    }
                })
                .collect()
        };

        if waiting.is_empty() {
            return Ok(());
        }

        if let Some((address, state, _)) = waiting.iter().find(|(_, _, late)| *late) {
            return Err(format!(
                "release {}@{} is serving, and its service {address} is not running ({state}); \
                 muructl service status {address} says where it stands",
                release.app, release.id
            ));
        }

        tokio::time::sleep(RESTART_POLL).await;
    }
}

/// How long a deploy's answer waits for what the host has to say.
const HOST_REPORT_WAIT: Duration = Duration::from_secs(2);

/// Wait, within reason, until a release's host has said which workers it
/// runs and what the application turned out to be, which it tells the
/// daemon once the daemon's loop is free again after the deploy.
async fn await_host_report(handle: &Handle, release: &Release) {
    let deadline = tokio::time::Instant::now() + HOST_REPORT_WAIT;
    let key = (release.app.clone(), release.id.clone());

    loop {
        let live = handle
            .info
            .live
            .lock()
            .expect("live poisoned")
            .get(&key)
            .cloned();
        let reported = live
            .as_ref()
            .is_some_and(|live| !live.host || live.announced);

        // A release at zero workers has nothing to settle its interface.

        let settled = release.spec.interface != muru_config::Interface::Auto
            || live.is_some_and(|live| live.workers.is_empty())
            || !handle
                .info
                .interfaces
                .announced(&release.app, &release.id)
                .is_empty();

        if release.spec.http.is_some() || (reported && settled) {
            return;
        }

        if tokio::time::Instant::now() >= deadline {
            return;
        }

        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// How long a host gets to answer a request of its own.
const HOST_ANSWER_WAIT: Duration = Duration::from_secs(20);

/// How often a waiting RestartRelease looks at how far the restart has
/// got.
const RESTART_POLL: Duration = Duration::from_millis(200);

/// How long RestartRelease waits when asked to: what the request says,
/// or ten minutes.
pub fn restart_wait(wait_timeout_ms: u64) -> Duration {
    if wait_timeout_ms == 0 {
        Duration::from_secs(600)
    } else {
        Duration::from_millis(wait_timeout_ms)
    }
}

/// Section 10.14: the requests a host takes for itself are not debug
/// operations, and are refused as one with what to call instead.
pub fn refuse_host_request(op: &str) -> Result<(), String> {
    match op {
        "restart_all" | "restart_cancel" => Err(format!(
            "{op} is not a debug operation: call RestartRelease or CancelRestart"
        )),
        "surge" => Err("surge is not a debug operation".to_owned()),
        _ => Ok(()),
    }
}

/// A service as the admin API gives it.
pub fn service_status(
    status: &crate::services::Status,
    owners: &crate::deployments::Owners,
) -> pb::ServiceStatus {
    let table = &status.table;

    pb::ServiceStatus {
        name: status.name.clone(),
        description: table.description.clone().unwrap_or_default(),
        state: status.state.to_owned(),
        since_unix_ms: status.since_unix_ms,
        autostart: crate::services::autostart_of(table),
        held: status.held,
        instances: crate::services::instances_of(table),
        running: status
            .instances
            .iter()
            .filter(|instance| instance.state == "running")
            .count() as u32,
        restarts: status.restarts,
        command: table.command.clone(),
        cwd: status.cwd.display().to_string(),
        user: table.user.clone().unwrap_or_default(),
        restart: status.restart.clone(),
        readiness: status.readiness.clone(),
        liveness: status.liveness.clone(),
        stop_signal: table
            .stop_signal
            .clone()
            .unwrap_or_else(|| "TERM".to_owned()),
        stop_timeout_ms: crate::services::stop_timeout_of(table).as_millis() as u64,
        log: status.log.display().to_string(),
        deployment: match &status.owner {
            Some((app, _)) => owner_of(owners, Kind::App, app),
            None => owner_of(owners, Kind::Service, &status.name),
        },
        app: status
            .owner
            .as_ref()
            .map(|(app, _)| app.clone())
            .unwrap_or_default(),
        release: status
            .owner
            .as_ref()
            .map(|(_, release)| release.clone())
            .unwrap_or_default(),
        instance_list: status
            .instances
            .iter()
            .map(|instance| pb::ServiceInstance {
                index: instance.index,
                pid: instance.pid,
                state: instance.state.to_owned(),
                started_unix_ms: instance.started_unix_ms,
                next_start_unix_ms: instance.next_start_unix_ms,
                quick_exits: instance.quick_exits,
                exits: instance
                    .exits
                    .iter()
                    .map(|(unix_ms, message)| pb::ServiceExit {
                        unix_ms: *unix_ms,
                        message: message.clone(),
                    })
                    .collect(),
                memory_bytes: instance.memory,
                memory_measure: crate::instance_memory::MEASURE.to_owned(),
            })
            .collect(),
    }
}

/// A restart's progress as the admin API gives it.
pub fn restart_status(progress: &crate::daemon::RestartProgress) -> pb::RestartStatus {
    pb::RestartStatus {
        total: progress.total,
        left: progress.left,
        started_unix_ms: progress.started_unix_ms,
        group: progress.group.clone(),
    }
}

/// What left a group's surge allowance short of its `max_surge`, as the
/// API names it, or empty (section 7.9).
fn surge_short(surge: Option<&crate::budget::Surge>) -> String {
    surge
        .and_then(|surge| surge.short)
        .map_or("", crate::budget::Short::as_str)
        .to_owned()
}

/// Issue 1054: a line for each place and var of each release the
/// exported document holds, with its value as a start would resolve it
/// now and its layer, as for its settings, and the note that says when
/// a change is taken.
fn named_layers(document: &muru_config::Document, handle: &Handle) -> Vec<String> {
    let mut lines = Vec::new();

    for (app, table) in &document.app {
        for id in table.release.keys() {
            let Ok(release) = handle.store.release(app, id) else {
                continue;
            };

            let listing = release_listing(app, id, &release.spec, handle);

            if !listing.error.is_empty() {
                lines.push(format!(
                    "{app}@{id}: its places and vars cannot be resolved now: {}",
                    listing.error
                ));
            }

            for place in &listing.places {
                lines.push(format!(
                    "{app}@{id}: place {} = {} ({})",
                    place.name,
                    place.value,
                    crate::places::described(place, true)
                ));
            }

            for var in &listing.vars {
                lines.push(format!(
                    "{app}@{id}: var {} = {:?} ({})",
                    var.name,
                    var.value,
                    crate::places::described(var, false)
                ));
            }
        }
    }

    if !lines.is_empty() {
        lines.push(crate::places::LISTING_NOTE.to_owned());
    }

    lines
}

/// A release's places and vars as a start would resolve them now, with
/// the layer of each (issue 1054).
fn release_listing(
    app: &str,
    id: &str,
    spec: &crate::model::ReleaseSpec,
    handle: &Handle,
) -> crate::places::Listing {
    release_listing_of(app, id, spec, handle, None)
}

/// [`release_listing`] against an application's record as a deploy's
/// file would leave it (issue 1200), where one is given.
fn release_listing_of(
    app: &str,
    id: &str,
    spec: &crate::model::ReleaseSpec,
    handle: &Handle,
    record: Option<&crate::model::App>,
) -> crate::places::Listing {
    crate::places::release_listing_of(
        &handle.info.locations.state.path,
        planned_record(app, handle, record),
        &handle.info.deployment_of(&handle.store, app),
        &handle.info.shared.read().expect("shared poisoned"),
        app,
        id,
        spec,
    )
}

/// The application's record a plan is made against: the one given, which
/// a deploy's file would leave, else the one the daemon has.
fn planned_record(
    app: &str,
    handle: &Handle,
    record: Option<&crate::model::App>,
) -> Option<crate::model::App> {
    record.cloned().or_else(|| handle.store.app(app).ok())
}

fn release_message(release: Release, handle: &Handle) -> pb::Release {
    let serving = handle
        .store
        .app(&release.app)
        .ok()
        .and_then(|app| app.current)
        .as_deref()
        == Some(release.id.as_str());
    let detected = handle.info.interfaces.announced(&release.app, &release.id);
    let websockets = handle
        .info
        .websockets
        .lock()
        .expect("websockets poisoned")
        .get(&(release.app.clone(), release.id.clone()))
        .copied()
        .unwrap_or(0) as u32;
    let gates = handle
        .store
        .gates_passed(&release.app, &release.id)
        .unwrap_or_default()
        .into_iter()
        .map(|(name, stage, run, passed_unix_ms)| pb::GatePassed {
            name,
            stage,
            run,
            passed_unix_ms,
        })
        .collect();
    let server_instances = handle
        .info
        .servers
        .lock()
        .expect("servers poisoned")
        .get(&(release.app.clone(), release.id.clone()))
        .map(|instances| {
            instances
                .iter()
                .map(|instance| pb::ServerInstance {
                    index: instance.index,
                    pid: instance.pid,
                    address: instance.address.clone(),
                    started_unix_ms: instance.started_unix_ms,
                    state: instance.state.to_owned(),
                    next_start_unix_ms: instance.next_start_unix_ms,
                    quick_exits: instance.quick_exits,
                    memory_bytes: instance.memory,
                    memory_measure: crate::instance_memory::MEASURE.to_owned(),
                    exits: instance
                        .exits
                        .iter()
                        .map(|(unix_ms, message)| pb::ServiceExit {
                            unix_ms: *unix_ms,
                            message: message.clone(),
                        })
                        .collect(),
                })
                .collect()
        })
        .unwrap_or_default();
    let live = handle
        .info
        .live
        .lock()
        .expect("live poisoned")
        .get(&(release.app.clone(), release.id.clone()))
        .cloned()
        .unwrap_or_default();

    // What the host announced, and a declared interface until it has.

    let detected_for = |mount: &str, declared: muru_config::Interface| {
        detected
            .iter()
            .find(|(name, _)| name == mount)
            .map(|(_, interface)| interface.clone())
            .unwrap_or_else(|| match declared {
                muru_config::Interface::Auto => String::new(),
                other => other.as_str().to_owned(),
            })
    };
    let detected_interface = detected_for("", release.spec.interface);

    let bytecode = match release.spec.bytecode.effective() {
        muru_config::Bytecode::Redirect => format!(
            "redirect, under {}",
            crate::provision::Provisioning::pycache_dir(
                &handle.info.locations.state.path,
                &release.app,
                &release.id,
            )
            .display()
        ),
        _ => release.spec.bytecode.describe(),
    };

    let environment = if release.spec.build.builds {
        crate::provision::Provisioning::environment_dir(
            &handle.info.locations.state.path,
            &release.app,
            &release.id,
        )
        .display()
        .to_string()
    } else {
        String::new()
    };

    // Section 7.8: a managed server's instances are not swapped.

    let (max_surge, max_unavailable) = if release.spec.http.is_some() {
        (0, 0)
    } else {
        release.spec.swap()
    };

    // A managed server's restart by hand is the daemon's own to report.

    let server_restart = handle
        .info
        .server_restarts
        .lock()
        .expect("server restarts poisoned")
        .get(&(release.app.clone(), release.id.clone()))
        .and_then(|restart| restart.progress.as_ref().map(restart_status));

    // Section 4.6: what it asks for a request that a cap lowers now.

    let lowered = crate::caps::lowered_for(
        &handle.store,
        &release.app,
        &release.spec,
        &handle.info.limits.read().expect("limits poisoned"),
    );

    // Section 8.8: the stored source it runs from, when it is one the
    // store still holds.

    let stored_source = release.spec.stored.as_deref().and_then(|digest| {
        let sources = handle.info.provisioning.sources.as_ref()?;
        let stored = sources.held(&release.app, digest)?;
        Some(stored_source_message(&handle.store, &stored, false))
    });

    pb::Release {
        deployment: String::new(),
        deployment_origin: String::new(),
        deploy_notes: Vec::new(),
        deploy_warnings: Vec::new(),
        client_classes: own_classes(&release, handle),
        secrets: crate::app_settings::secret_lines(&release.spec),
        revision_note: crate::places::revision_note(&release.spec).unwrap_or_default(),
        stored_source,
        restart: server_restart.or_else(|| live.restart.as_ref().map(restart_status)),
        max_surge,
        max_unavailable,
        surge_allowance: live
            .surge
            .get(muru_edge::routing::DEFAULT_GROUP)
            .map(|surge| surge.allowance),
        surge_short: surge_short(live.surge.get(muru_edge::routing::DEFAULT_GROUP)),
        traffic: String::new(),
        detour: None,
        metadata: release.spec.metadata.clone(),
        notice: String::new(),
        app: release.app,
        id: release.id,
        state: release.state.as_str().to_owned(),
        message: release.message,
        source: release.spec.source.display().to_string(),
        entrypoint: release.spec.entrypoint,
        instrumentation: release
            .spec
            .instrumentation
            .iter()
            .map(|entry| entry.module.clone())
            .collect(),
        interface: release.spec.interface.as_str().to_owned(),
        python: release.spec.python.display().to_string(),
        python_version: release
            .spec
            .interpreter
            .as_ref()
            .map(|interpreter| interpreter.version.clone())
            .unwrap_or_default(),
        python_tag: release
            .spec
            .interpreter
            .as_ref()
            .map(|interpreter| {
                if interpreter.free_threaded {
                    format!("{}, free-threaded", interpreter.tag)
                } else {
                    interpreter.tag.clone()
                }
            })
            .unwrap_or_default(),
        python_request: release
            .spec
            .interpreter
            .as_ref()
            .and_then(|interpreter| interpreter.request.clone())
            .unwrap_or_default(),
        environment,
        number: release.number,
        build_when: release.spec.build.when.as_str().to_owned(),
        bytecode,
        gates,
        server_instances,
        processes: release.spec.processes,
        threads: release.spec.threads,
        sync_threads: release.spec.sync_threads,
        r#loop: if release.spec.http.is_some() {
            String::new()
        } else {
            release.spec.event_loop.as_str().to_owned()
        },
        concurrency: release.spec.concurrency,
        max_queued_requests: release.spec.max_queued_requests,
        serving,
        created_unix_ms: release.created_unix_ms,
        resource_version: release.resource_version,
        workers: live
            .workers
            .into_iter()
            .map(|worker| pb::Worker {
                index: worker.index,
                pid: worker.pid,
                socket: worker.socket,
                group: worker.group,
                state: worker.state,
            })
            .collect(),
        host_running: live.host,
        disk_bytes: 0,
        disk_freed_bytes: 0,
        retained_until_unix_ms: live.retained_until_unix_ms,
        kind: if release.spec.http.is_some() {
            "http".to_owned()
        } else {
            "workers".to_owned()
        },
        profile: release
            .spec
            .http
            .as_ref()
            .map(|http| http.profile.as_str().to_owned())
            .unwrap_or_default(),
        instances: release.spec.http.as_ref().map_or(0, |http| http.instances),
        command: release
            .spec
            .http
            .as_ref()
            .map(|http| http.command.clone())
            .unwrap_or_default(),
        mounts: release
            .spec
            .mounts
            .iter()
            .map(|mount| pb::ReleaseMount {
                name: mount.name.clone(),
                path: mount.path.clone(),
                entrypoint: mount.entrypoint.clone(),
                interface: mount.interface.as_str().to_owned(),
                internal: mount.internal,
                threads: mount
                    .threads
                    .map_or(0, |threads| saturate(threads.reserved())),
                max_threads: mount.threads.map_or(0, |threads| saturate(threads.max())),
                detected_interface: detected_for(&mount.name, mount.interface),
            })
            .collect(),
        groups: release
            .spec
            .groups
            .iter()
            .map(|group| pb::ReleaseGroup {
                name: group.name.clone(),
                paths: group.paths.clone(),
                client_classes: group.client_class.clone(),
                processes: group.processes,
                threads: group.threads,
                sync_threads: group.sync_threads,
                r#loop: group.event_loop.as_str().to_owned(),
                concurrency: group.concurrency,
                max_queued_requests: group.max_queued_requests,
                optional: group.optional,
                hosts: group.host.clone(),
                methods: group.method.clone(),
                mounts: group.mounts.clone(),
                max_surge: group.max_surge.unwrap_or(max_surge),
                max_unavailable: group.max_unavailable.unwrap_or(max_unavailable),
                surge_allowance: live.surge.get(&group.name).map(|surge| surge.allowance),
                surge_short: surge_short(live.surge.get(&group.name)),
                initial_processes: group.initial_processes,
            })
            .collect(),
        initial_processes: release.spec.initial_processes,
        lowered,
        places: Vec::new(),
        vars: Vec::new(),
        named_error: String::new(),
        detected_interface,
        websockets,
    }
}

fn saturate(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn event_message(event: Event) -> pb::Event {
    pb::Event {
        sequence: event.sequence,
        time_unix_ms: event.time_unix_ms,
        r#type: event.kind,
        subject: event.subject,
        level: event.level.to_owned(),
        message: event.message,
        data: event.data,
    }
}

/// Who sent a request over the admin socket: the user its peer runs as,
/// or `unknown` when the socket does not say.
fn requested_by<T>(request: &Request<T>) -> String {
    request
        .extensions()
        .get::<tonic::transport::server::UdsConnectInfo>()
        .and_then(|info| info.peer_cred)
        .map_or_else(
            || "unknown".to_owned(),
            |credentials| crate::processes::user_name(credentials.uid()),
        )
}

/// A condition's state as the admin API gives it.
fn condition_message(status: &crate::conditions::Status) -> pb::ConditionStatus {
    pb::ConditionStatus {
        name: status.name.clone(),
        state: status.state.as_str().to_owned(),
        held: status.held.as_str().to_owned(),
        since_unix_ms: status.since_unix_ms,
        source: status.source.to_owned(),
        when: status.table.when.clone(),
        r#for: status.table.for_.clone().unwrap_or_default(),
        clear_when: status.table.clear_when.clone().unwrap_or_default(),
        clear_for: status.table.clear_for.clone().unwrap_or_default(),
        min_requests: status
            .table
            .min_requests
            .unwrap_or(muru_config::condition::DEFAULT_MIN_REQUESTS),
        unknown: status.unknown.clone().unwrap_or_default(),
        pending_since_unix_ms: status.pending_since_unix_ms.unwrap_or(0),
        terms: status
            .terms
            .iter()
            .map(|(term, value)| match value {
                crate::conditions::Value::Known(value) => pb::ConditionTerm {
                    term: term.clone(),
                    known: true,
                    value: *value,
                    unknown: String::new(),
                },
                crate::conditions::Value::Unknown(why) => pb::ConditionTerm {
                    term: term.clone(),
                    known: false,
                    value: 0.0,
                    unknown: why.clone(),
                },
            })
            .collect(),
    }
}

/// A run as the admin API gives it.
fn run_message(run: &crate::model::RunRecord) -> pb::CommandRunRecord {
    pb::CommandRunRecord {
        run: run.id,
        app: run.app.clone(),
        release: run.release.clone(),
        name: run.name.clone(),
        trigger: run.trigger.clone(),
        requested_by: run.requested_by.clone(),
        detached: run.detached,
        inputs: run.inputs.clone(),
        started_unix_ms: run.started_unix_ms,
        ended_unix_ms: run.ended_unix_ms,
        under_way: run.under_way(),
        exit_code: run.exit_code,
        ok: run.ok,
        message: run.message.clone(),
        log: crate::runs::Runs::log_name(&run.app, &run.name, run.id)
            .display()
            .to_string(),
        pid: if run.under_way() { run.pid } else { 0 },
        stopping: if run.under_way() {
            run.stopping.clone()
        } else {
            String::new()
        },
    }
}

fn internal(error: impl std::fmt::Display) -> Status {
    Status::internal(error.to_string())
}

fn not_found(error: impl std::fmt::Display) -> Status {
    Status::not_found(error.to_string())
}

/// An address an application can be reached at, as the admin API gives it.
pub fn application_url(candidate: crate::urls::Candidate) -> pb::ApplicationUrl {
    pb::ApplicationUrl {
        url: candidate.url,
        scheme: candidate.scheme,
        name: candidate.name,
        port: u32::from(candidate.port),
        path: candidate.path,
        route: candidate.route,
        host: candidate.host,
        listener: candidate.listener,
        bound: candidate.bound.to_string(),
        canonical: candidate.canonical,
        why: candidate.why,
    }
}
